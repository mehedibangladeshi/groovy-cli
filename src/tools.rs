//! Pinned playback tools. The downloaded bytes must match a pin before tar sees them.
use crate::{commands, log, platform};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, Metadata},
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

pub(crate) const UPDATE_SETUP_ENV: &str = "GROOVY_CLI_UPDATE_SETUP";
pub(crate) const YTDLP_VERSION_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
struct Pin {
    name: &'static str,
    version: &'static str,
    url: &'static str,
    sha256: &'static str,
    executable: &'static str,
}

macro_rules! pin {
    ($name:literal, $repo:literal, $version:literal, $asset:literal, $hash:literal, $exe:literal) => {
        Pin {
            name: $name,
            version: $version,
            url: concat!(
                "https://github.com/",
                $repo,
                "/releases/download/",
                $version,
                "/",
                $asset
            ),
            sha256: $hash,
            executable: $exe,
        }
    };
}

// Digests checked against the release asset digests and the downloaded bytes.
const MAC_ARM: [Pin; 3] = [
    pin!(
        "mpv",
        "mpv-player/mpv",
        "v0.42.0",
        "mpv-v0.42.0-macos-15-arm.zip",
        "be1b8d2445e6880860869c080b8710dee189721f1fa4689840db6a2c10d7be69",
        "mpv.app/Contents/MacOS/mpv"
    ),
    pin!(
        "yt-dlp",
        "yt-dlp/yt-dlp",
        "2026.12.12",
        "yt-dlp_macos.zip",
        "29148ce37b511c90c7df1972b0c42746b20eef22dfc307224a1364ca3b5e1991",
        "yt-dlp_macos"
    ),
    pin!(
        "deno",
        "denoland/deno",
        "v2.9.10",
        "deno-aarch64-apple-darwin.zip",
        "ca251cc3a3e5372d6e3e45fe897f618b85b810996d23397d5c07c2581e7d0b85",
        "deno"
    ),
];
const MAC_INTEL: [Pin; 3] = [
    pin!(
        "mpv",
        "mpv-player/mpv",
        "v0.42.0",
        "mpv-v0.42.0-macos-15-intel.zip",
        "2d2f34350ff844b6014c35f21ca142937275e19c0c673150a8564fcd2f3bfa14",
        "mpv.app/Contents/MacOS/mpv"
    ),
    MAC_ARM[1],
    pin!(
        "deno",
        "denoland/deno",
        "v2.9.10",
        "deno-x86_64-apple-darwin.zip",
        "23cf3f22b41bed39eb3b417f75420125241a6813f82d2e13c582b3d7da54f26c",
        "deno"
    ),
];
const WINDOWS: [Pin; 3] = [
    pin!(
        "mpv",
        "mpv-player/mpv",
        "v0.42.0",
        "mpv-v0.42.0-x86_64-pc-windows-msvc.zip",
        "8dd69cbab079086765fa5d873c09513b2834b85d146c1301718a757e8c0595ef",
        "mpv.exe"
    ),
    pin!(
        "yt-dlp",
        "yt-dlp/yt-dlp",
        "2026.12.12",
        "yt-dlp_win.zip",
        "838224680e56894d2873fad6441c29a6f52641d96f7ecfd03dd3c799be53a9d7",
        "yt-dlp.exe"
    ),
    pin!(
        "deno",
        "denoland/deno",
        "v2.9.10",
        "deno-x86_64-pc-windows-msvc.zip",
        "a450f28de01bcad49005eb4a1963883e871c19a0a1f642292882e5d079f3482d",
        "deno.exe"
    ),
];

fn pins() -> &'static [Pin] {
    match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64" | "x86_64") => {
            static HAS_MPV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let has_mpv = *HAS_MPV.get_or_init(|| {
                let major = commands::macos_version().and_then(|version| {
                    version
                        .split('.')
                        .next()
                        .unwrap_or_default()
                        .parse::<u32>()
                        .map_err(|_| io::Error::other(format!("invalid macOS version: {version}")))
                });
                match major {
                    Ok(major) => major >= 15,
                    Err(error) => {
                        log::event(&format!("sw_vers failed; private mpv unavailable: {error}"));
                        false
                    }
                }
            });
            let table = if cfg!(target_arch = "aarch64") {
                &MAC_ARM
            } else {
                &MAC_INTEL
            };
            &table[usize::from(!has_mpv)..]
        }
        ("windows", "x86_64") => &WINDOWS,
        _ => &[],
    }
}

pub(crate) fn absolute_env(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn data_home() -> Option<PathBuf> {
    if cfg!(windows) {
        absolute_env("LOCALAPPDATA")
    } else {
        absolute_env("XDG_DATA_HOME").or_else(|| Some(absolute_env("HOME")?.join(".local/share")))
    }
}

pub(crate) fn uninstall_path(base: Option<PathBuf>, suffix: &str) -> io::Result<Option<PathBuf>> {
    let Some(base) = base else { return Ok(None) };
    // Like setup and config migration, resolve only the user-selected base.
    // The app path beneath it is subsequently checked without following links.
    match base.canonicalize() {
        Ok(base) => Ok(Some(base.join(suffix))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn tools_dir() -> io::Result<Option<PathBuf>> {
    uninstall_path(data_home(), "groovy-cli/tools")
}

pub(crate) fn is_reparse(data: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        data.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    data.file_type().is_symlink()
}

pub(crate) struct PathGuard {
    #[cfg(windows)]
    _directories: Vec<File>,
}

impl PathGuard {
    fn release(self) {} // Close Windows directory handles before removing their directories.
}

// Walk from the root down. On Windows hold directory handles without delete
// sharing; on Unix require trusted owners and reject non-sticky writable parents.
// Leave the last component unpinned when the caller needs to rename or remove it.
pub(crate) fn guard_path(path: &Path, pin_leaf: bool) -> io::Result<PathGuard> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(io::Error::other("Expected an absolute path without '..'"));
    }
    let parts: Vec<_> = path.ancestors().filter(|part| part.has_root()).collect();
    #[cfg(windows)]
    let mut directories = Vec::new();
    for part in parts.into_iter().rev() {
        let pin = part != path || pin_leaf;
        let data = fs::symlink_metadata(part)?;
        if is_reparse(&data) || (pin && !data.is_dir()) {
            return Err(io::Error::other(format!(
                "Refusing linked or invalid path: {part:?}"
            )));
        }
        #[cfg(unix)]
        if pin {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid has no preconditions.
            let uid = unsafe { libc::geteuid() };
            if (data.uid() != uid && data.uid() != 0)
                || (data.mode() & 0o022 != 0 && data.mode() & 0o1000 == 0)
            {
                let fix = if data.uid() == uid && data.mode() & 0o022 == 0o020 {
                    "; remove group write permission (chmod g-w) and retry"
                } else {
                    ""
                };
                return Err(io::Error::other(format!(
                    "Untrusted parent directory: {part:?}{fix}"
                )));
            }
        }
        #[cfg(windows)]
        if pin {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
                FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            let dir = File::options()
                .access_mode(FILE_LIST_DIRECTORY)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(part)?;
            let info = dir.metadata()?;
            if !info.is_dir() || is_reparse(&info) {
                return Err(io::Error::other(format!(
                    "Refusing linked or invalid directory: {part:?}"
                )));
            }
            directories.push(dir);
        }
    }
    Ok(PathGuard {
        #[cfg(windows)]
        _directories: directories,
    })
}

pub(crate) fn directory(path: &Path) -> io::Result<()> {
    let data = fs::symlink_metadata(path)?;
    if !data.is_dir() || is_reparse(&data) {
        return Err(io::Error::other(format!(
            "Not a real directory: {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        if data.uid() != unsafe { libc::geteuid() } || data.mode() & 0o022 != 0 {
            return Err(io::Error::other(format!(
                "Not a user-controlled directory: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn make_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(path);
    match created {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => directory(path),
        Err(error) => Err(error),
    }
}

pub(crate) fn executable(path: &Path) -> bool {
    check_executable(path).is_ok()
}

fn check_executable(path: &Path) -> io::Result<()> {
    let data = fs::symlink_metadata(path)?;
    if !data.is_file() || is_reparse(&data) {
        return Err(io::Error::other("not a regular, unlinked file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if data.permissions().mode() & 0o100 == 0 {
            return Err(io::Error::other("missing owner execute permission"));
        }
    }
    Ok(())
}

fn lookup<T>(path: &Path, result: io::Result<T>) -> Option<T> {
    result
        .inspect_err(|error| {
            if error.kind() != io::ErrorKind::NotFound {
                log::event(&format!(
                    "Private tool lookup at {}: {error}",
                    path.display()
                ));
            }
        })
        .ok()
}

fn installed(root: &Path, pin: Pin, version: &str) -> Option<PathBuf> {
    let path = root.join(pin.name).join(version).join(pin.executable);
    let parents: Vec<_> = path
        .parent()?
        .ancestors()
        .take_while(|parent| parent.starts_with(root))
        .collect();
    for parent in parents.into_iter().rev() {
        lookup(parent, directory(parent))?;
    }
    lookup(&path, check_executable(&path)).map(|()| path)
}

// GitHub app tags are stable semver; yt-dlp uses dates and sometimes a
// fourth numeric revision. No suffixes may become URL or directory components.
pub(crate) fn version(text: &str, dated: bool) -> Option<[u32; 4]> {
    let mut numbers = [0; 4];
    let count = text.split('.').count();
    if count != 3 && !(dated && count == 4) {
        return None;
    }
    for (slot, part) in numbers.iter_mut().zip(text.split('.')) {
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (!dated && part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    Some(numbers)
}

fn selected(root: &Path, pin: Pin) -> Option<(String, PathBuf)> {
    let pinned = installed(root, pin, pin.version).map(|path| (pin.version.to_owned(), path));
    if pin.name != "yt-dlp" {
        return pinned;
    }
    let parent = root.join(pin.name);
    if lookup(root, directory(root)).is_none() || lookup(&parent, directory(&parent)).is_none() {
        return pinned;
    }
    let minimum = version(pin.version, true)?;
    lookup(&parent, fs::read_dir(&parent))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = lookup(&parent, entry)?.file_name().into_string().ok()?;
            let number = version(&name, true)?;
            (number > minimum).then_some(())?;
            Some((number, installed(root, pin, &name)?, name))
        })
        .max()
        .map(|(_, path, name)| (name, path))
        .or(pinned)
}

pub fn has_pin(name: &str) -> bool {
    pins().iter().any(|pin| pin.name == name)
}

pub fn private(name: &str) -> Option<PathBuf> {
    let &pin = pins().iter().find(|pin| pin.name == name)?;
    let base = data_home()?;
    let base = lookup(&base, base.canonicalize())?;
    lookup(&base, directory(&base))?;
    let app = base.join("groovy-cli");
    lookup(&app, directory(&app))?;
    selected(&app.join("tools"), pin).map(|(_, path)| path)
}

pub fn resolve(name: &str, system: bool) -> Option<PathBuf> {
    (!system)
        .then(|| private(name))
        .flatten()
        .or_else(|| platform::find_tool(name))
}

pub(crate) fn trusted_command(name: &str, work: &Path) -> io::Result<Command> {
    #[cfg(windows)]
    let executable = platform::system_directory()?.join(format!("{name}.exe"));
    #[cfg(unix)]
    let executable = Path::new("/usr/bin").join(name);
    let mut command = Command::new(&executable);
    command
        .current_dir(work)
        .env("PATH", executable.parent().unwrap())
        .env("NoDefaultCurrentDirectoryInExePath", "1")
        .env("LC_ALL", "C");
    Ok(command)
}

fn download_url(url: &str) -> io::Result<String> {
    #[cfg(debug_assertions)]
    if let Ok(base) = env::var("GROOVY_CLI_DEBUG_DOWNLOAD_BASE") {
        if !base.starts_with("https://") {
            return Err(io::Error::other("The debug download base must use https"));
        }
        return Ok(format!(
            "{}/{}",
            base.trim_end_matches('/'),
            url.rsplit('/').next().unwrap()
        ));
    }
    Ok(url.to_owned())
}

fn curl(work: &Path, local: bool) -> io::Result<Command> {
    let mut command = trusted_command("curl", work)?;
    // -q must be first: never read config flags from the environment's home.
    command.args([
        "-q",
        "--proto",
        if local { "=http" } else { "=https" },
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "--globoff",
        "--max-redirs",
        "10",
        "--connect-timeout",
        "15",
        "--speed-limit",
        "1",
        "--speed-time",
        "60",
        "-fsS",
    ]);
    if local {
        command.args(["--noproxy", "*"]);
    }
    Ok(command)
}

fn download(url: &str, path: &Path, local: bool, limit: &str) -> io::Result<()> {
    let work = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if !curl(work, local)?
        .args(["-L", "--max-filesize", limit, "-o"])
        .arg(path)
        .arg("--")
        .arg(url)
        .status()?
        .success()
    {
        return Err(io::Error::other(format!("Download failed: {url}")));
    }
    Ok(())
}

pub(crate) struct Release {
    base: String,
    tag: String,
    local: bool,
}

impl Release {
    pub(crate) fn latest(repo: &str, dated: bool, work: &Path) -> io::Result<Self> {
        let origin = "https://github.com".to_owned();
        #[cfg(debug_assertions)]
        let origin = if let Ok(base) = env::var("GROOVY_CLI_DEBUG_RELEASE_BASE") {
            // Parse and reconstruct it: no credentials, other hosts, or paths.
            let port = base
                .strip_prefix("http://127.0.0.1:")
                .and_then(|p| p.parse::<u16>().ok())
                .filter(|p| *p != 0)
                .ok_or_else(|| {
                    io::Error::other("Debug release base must be http://127.0.0.1:<port>")
                })?;
            format!("http://127.0.0.1:{port}")
        } else {
            origin
        };
        let local = origin.starts_with("http:");
        let base = format!("{origin}/{repo}/releases");
        // Never follow /latest. Accept just a redirect to this repo's tag path.
        let output = curl(work, local)?
            .args([
                "--head",
                "--max-time",
                "30",
                "--output",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
                "--write-out",
                "%{http_code} %{redirect_url}",
                "--",
            ])
            .arg(format!("{base}/latest"))
            .output()?;
        let invalid = || io::Error::other("Invalid latest-release redirect");
        if !output.status.success() {
            return Err(io::Error::other("Could not check latest release"));
        }
        let text = std::str::from_utf8(&output.stdout).map_err(|_| invalid())?;
        let (status, location) = text.split_once(' ').ok_or_else(invalid)?;
        if !matches!(status, "301" | "302" | "303" | "307" | "308") {
            return Err(invalid());
        }
        let tag = location
            .strip_prefix(&format!("{base}/tag/"))
            .ok_or_else(invalid)?;
        let number = if dated {
            tag
        } else {
            tag.strip_prefix('v').ok_or_else(invalid)?
        };
        version(number, dated).ok_or_else(invalid)?;
        Ok(Self {
            base,
            tag: tag.into(),
            local,
        })
    }

    pub(crate) fn number(&self) -> &str {
        self.tag.strip_prefix('v').unwrap_or(&self.tag)
    }

    pub(crate) fn stage_app(
        &self,
        asset: &str,
        executable: &'static str,
        work: &Path,
    ) -> io::Result<PathBuf> {
        let pin = Pin {
            name: "groovy-cli",
            version: "",
            url: "",
            sha256: "",
            executable,
        };
        self.stage(asset, "SHA256SUMS", pin, work)
            .map(|(payload, _)| payload.join(executable))
    }

    fn stage(&self, asset: &str, sums: &str, pin: Pin, work: &Path) -> io::Result<(PathBuf, u64)> {
        let url = format!("{}/download/{}", self.base, self.tag);
        let manifest = work.join(sums);
        download(&format!("{url}/{sums}"), &manifest, self.local, "1048576")?;
        let mut text = String::new();
        File::open(manifest)?
            .take(1048577)
            .read_to_string(&mut text)?;
        if text.len() > 1048576 {
            return Err(io::Error::other("Checksum list is too large"));
        }
        let mut matches = text.lines().filter_map(|line| {
            let (digest, file) = line.split_once(char::is_whitespace)?;
            let file = file.trim_start();
            (file.strip_prefix('*').unwrap_or(file) == asset).then_some(digest)
        });
        let digest = matches
            .next()
            .filter(|digest| digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| io::Error::other(format!("No valid checksum for {asset}")))?;
        if matches.next().is_some() {
            return Err(io::Error::other(format!("Duplicate checksum for {asset}")));
        }
        stage_asset(
            pin,
            work,
            &format!("{url}/{asset}"),
            &digest.to_ascii_lowercase(),
            self.local,
            self.number(),
        )
    }
}

fn verify(archive: &Path, name: &str, expected: &str) -> io::Result<u64> {
    let mut file = File::open(archive)?;
    let mut hash = Sha256::new();
    let bytes = io::copy(&mut file, &mut hash)?;
    if format!("{:x}", hash.finalize()) != expected {
        return Err(io::Error::other(format!("Checksum mismatch for {name}")));
    }
    Ok(bytes)
}

fn safe_member(path: &str) -> bool {
    !path.starts_with('/')
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.trim_end_matches('/').split('/').all(|part| {
            !matches!(part, "" | "." | "..") && (!cfg!(windows) || platform::is_local_path(part))
        })
}

fn extract(archive: &Path, dest: &Path) -> io::Result<()> {
    let tar = || -> io::Result<Command> {
        let mut command = trusted_command("tar", dest)?;
        command
            .env_remove("TAR_OPTIONS")
            .env("COPYFILE_DISABLE", "1");
        Ok(command)
    };
    // bsdtar escapes non-printing bytes and backslashes in its listings. These
    // pins need only plain relative file names, regular files and directories.
    for (flag, safe) in [
        ("-tf", safe_member as fn(&str) -> bool),
        ("-tvf", |line| {
            line.starts_with(['-', 'd']) && !line.contains(" link to ")
        }),
    ] {
        let output = tar()?.arg(flag).arg(archive).output()?;
        let valid = std::str::from_utf8(&output.stdout)
            .is_ok_and(|listing| !listing.is_empty() && listing.lines().all(safe));
        if !output.status.success() || !output.stderr.is_empty() || !valid {
            return Err(io::Error::other("Invalid or unsafe archive member"));
        }
    }
    // Keep bsdtar's default secure path checks (never -P) and don't overwrite
    // files, even if the filesystem aliases distinct names from the listing.
    let status = tar()?
        .args(["-xkf"])
        .arg(archive)
        .args(["--no-same-owner", "--no-same-permissions"])
        .status()?;
    if !status.success() {
        return Err(io::Error::other("Archive extraction failed"));
    }
    Ok(())
}

fn tree_size(path: &Path, _tighten_dirs: bool) -> io::Result<u64> {
    let data = fs::symlink_metadata(path)?;
    if is_reparse(&data) {
        return Err(io::Error::other("Unexpected link in tool directory"));
    }
    if data.is_dir() {
        #[cfg(unix)]
        if _tighten_dirs {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        fs::read_dir(path)?.try_fold(0, |bytes, entry| {
            Ok(bytes + tree_size(&entry?.path(), _tighten_dirs)?)
        })
    } else if data.is_file() {
        #[cfg(unix)]
        if _tighten_dirs {
            use std::os::unix::fs::MetadataExt;
            if data.nlink() != 1 || data.mode() & 0o7022 != 0 {
                return Err(io::Error::other(
                    "Unexpected file permissions or hard link in archive",
                ));
            }
        }
        Ok(data.len())
    } else {
        Err(io::Error::other(
            "Unexpected special file in tool directory",
        ))
    }
}

fn stage(pin: Pin, work: &Path) -> io::Result<(PathBuf, u64)> {
    stage_asset(
        pin,
        work,
        &download_url(pin.url)?,
        pin.sha256,
        false,
        pin.version,
    )
}

fn stage_asset(
    pin: Pin,
    work: &Path,
    url: &str,
    digest: &str,
    local: bool,
    version: &str,
) -> io::Result<(PathBuf, u64)> {
    let archive = work.join(format!("{}.archive", pin.name));
    download(url, &archive, local, "536870912")?;
    let downloaded = verify(&archive, pin.name, digest)?;
    let payload = work.join(pin.name);
    make_directory(&payload)?;
    if pin.executable.starts_with("mpv.app/") {
        let outer = work.join("mpv-outer");
        make_directory(&outer)?;
        extract(&archive, &outer)?;
        let inner = outer.join("mpv.tar.gz");
        if !fs::symlink_metadata(&inner)?.is_file() {
            return Err(io::Error::other("Missing mpv.tar.gz in mpv archive"));
        }
        extract(&inner, &payload)?;
    } else {
        extract(&archive, &payload)?;
    }
    if !executable(&payload.join(pin.executable)) {
        return Err(io::Error::other(format!(
            "No executable in {} archive",
            pin.name
        )));
    }
    let size = tree_size(&payload, true)?;
    println!(
        "Verified {} {} ({} download bytes)",
        pin.name, version, downloaded
    );
    Ok((payload, size))
}

fn old_versions(root: &Path, pin: Pin, installed: &str) -> io::Result<()> {
    for entry in fs::read_dir(root.join(pin.name))? {
        let entry = entry?;
        let filename = entry.file_name();
        let Some(text) = filename.to_str() else {
            continue;
        };
        let dated = pin.name == "yt-dlp";
        let number = version(text.strip_prefix('v').unwrap_or(text), dated);
        if text != installed
            && number.is_some()
            && (!dated || number < version(installed, true))
            && directory(&entry.path()).is_ok()
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

pub(crate) fn setup_root() -> io::Result<PathBuf> {
    let base = data_home().ok_or_else(|| io::Error::other("No absolute user data directory"))?;
    let mut directories = fs::DirBuilder::new();
    directories.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directories.mode(0o755);
    }
    directories.create(&base)?;
    let base = base.canonicalize()?;
    directory(&base)?;
    let app = base.join("groovy-cli");
    make_directory(&app)?;
    let root = app.join("tools");
    make_directory(&root)?;
    Ok(root)
}

pub(crate) fn lock_file(path: &Path) -> io::Result<File> {
    // The OS releases this lock on exit, including an unclean exit.
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let lock = options.open(path)?;
    let metadata = lock.metadata()?;
    if !metadata.is_file() || is_reparse(&metadata) {
        return Err(io::Error::other(format!("Invalid lock file: {path:?}")));
    }
    lock.lock()?;
    Ok(lock)
}

fn setup_lock(root: &Path) -> io::Result<File> {
    lock_file(&root.join(".setup.lock"))
}

pub(crate) fn private_work(parent: &Path, prefix: &str) -> io::Result<tempfile::TempDir> {
    let mut temp = tempfile::Builder::new();
    temp.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.permissions(fs::Permissions::from_mode(0o700));
    }
    temp.tempdir_in(parent)
}

pub fn setup() -> io::Result<()> {
    let pins = pins();
    if pins.is_empty() {
        println!("No private playback tools for this platform; use system packages on PATH.");
        return Ok(());
    }
    if !has_pin("mpv") {
        println!("Private mpv requires macOS 15 or newer; use system mpv on PATH.");
    }
    let root = setup_root()?;
    let _lock = setup_lock(&root)?;
    let mode = env::var_os(UPDATE_SETUP_ENV);
    if mode.as_deref().is_some_and(|mode| mode == "prune") {
        for &pin in pins {
            if let Some((version, _)) = selected(&root, pin) {
                old_versions(&root, pin, &version)?;
            }
        }
        return Ok(());
    }
    let work = private_work(&root, ".setup-")?;
    let mut ready = Vec::new();
    for &pin in pins {
        if pin.name == "deno"
            && let Some(system) = platform::find_tool("deno")
        {
            println!(
                "deno: found on PATH at {} ({} bytes); no download",
                system.display(),
                system.metadata()?.len()
            );
            continue;
        }
        let parent = root.join(pin.name);
        let dest = parent.join(pin.version);
        if let Some((version, _)) = selected(&root, pin) {
            let dest = parent.join(&version);
            let size = tree_size(&dest, false)?;
            ready.push((pin, version, dest, size, None));
        } else {
            // Reject existing unexpected nodes instead of following or replacing them.
            match fs::symlink_metadata(&dest) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
                Ok(_) => {
                    return Err(io::Error::other(format!(
                        "Invalid existing installation: {}",
                        dest.display()
                    )));
                }
            }
            match directory(&parent) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            let (payload, size) = stage(pin, work.path())?;
            ready.push((pin, pin.version.to_owned(), dest, size, Some(payload)));
        }
    }
    // Finish all downloads and validation before publishing any executable.
    let mut published = Vec::new();
    for (pin, _, dest, _, payload) in &ready {
        if let Some(payload) = payload {
            let result =
                make_directory(&root.join(pin.name)).and_then(|()| fs::rename(payload, dest));
            if let Err(error) = result {
                for path in published {
                    if let Err(rollback) = fs::remove_dir_all(path) {
                        eprintln!("Could not roll back tool installation: {rollback}");
                    }
                }
                return Err(error);
            }
            published.push(dest);
        }
    }
    let mut ytdlp = None;
    for (pin, version, dest, size, _) in ready {
        println!("{} {}: {} installed bytes", pin.name, version, size);
        if !mode.as_deref().is_some_and(|mode| mode == "keep")
            && let Err(error) = old_versions(&root, pin, &version)
        {
            eprintln!("Could not remove old {} versions: {error}", pin.name);
        }
        if pin.name == "yt-dlp" {
            ytdlp = Some(dest.join(pin.executable));
        }
    }
    if let Some(path) = ytdlp
        && let Err(error) = commands::tool_version(&path, YTDLP_VERSION_TIMEOUT)
    {
        let message = format!("Warning: could not warm up private yt-dlp: {error}");
        log::event(&message);
        eprintln!("{}", log::redact_default(&message));
    }
    Ok(())
}

pub(crate) fn refresh_ytdlp(prune_older: bool) -> io::Result<()> {
    let Some(&pin) = pins().iter().find(|pin| pin.name == "yt-dlp") else {
        return Ok(());
    };
    let root = setup_root()?;
    let _lock = setup_lock(&root)?;
    let work = private_work(&root, ".setup-")?;
    let release = Release::latest("yt-dlp/yt-dlp", true, work.path())?;
    let active = if let Some((current, _)) = selected(&root, pin)
        && version(release.number(), true) <= version(&current, true)
    {
        println!("Private yt-dlp is up to date");
        current
    } else {
        let asset = pin.url.rsplit('/').next().unwrap();
        let (payload, _) = release.stage(asset, "SHA2-256SUMS", pin, work.path())?;
        let parent = root.join(pin.name);
        make_directory(&parent)?;
        let dest = parent.join(release.number());
        match fs::symlink_metadata(&dest) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(payload, dest)?,
            Err(error) => return Err(error),
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "Refusing to replace {}",
                    dest.display()
                )));
            }
        }
        release.number().to_owned()
    };
    if prune_older && let Err(error) = old_versions(&root, pin, &active) {
        eprintln!("Warning: could not prune old private yt-dlp: {error}");
    }
    Ok(())
}

struct ToolRemoval {
    parent: PathBuf,
    guard: PathGuard,
    versions: Vec<PathBuf>,
}

pub(crate) struct ToolsRemoval {
    root: PathBuf,
    _base: PathGuard,
    pinned: PathGuard,
    lock: File,
    tools: Vec<ToolRemoval>,
}

pub(crate) fn plan_tools_removal(root: &Path) -> io::Result<Option<ToolsRemoval>> {
    let base = match guard_path(root, false) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let pinned = guard_path(root, true)?;
    directory(root)?;
    directory(root.parent().unwrap())?;
    let lock = setup_lock(root)?;
    let mut tools = Vec::new();
    for name in ["mpv", "yt-dlp", "deno"] {
        let parent = root.join(name);
        let guard = match guard_path(&parent, true) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        directory(&parent)?;
        let executables: &[&str] = match name {
            "mpv" => &["mpv.exe", "mpv.app/Contents/MacOS/mpv"],
            "yt-dlp" => &["yt-dlp.exe", "yt-dlp_macos"],
            _ => &["deno.exe", "deno"],
        };
        let mut versions = Vec::new();
        for entry in fs::read_dir(&parent)? {
            let entry = entry?;
            let name = entry.file_name();
            if !name
                .to_str()
                .is_some_and(|text| version(text.strip_prefix('v').unwrap_or(text), true).is_some())
            {
                continue;
            }
            let path = entry.path();
            // Unknown directories, even if version-shaped, do not belong to us.
            if directory(&path).is_ok()
                && executables.iter().any(|exe| {
                    let exe = path.join(exe);
                    guard_path(&exe, false).is_ok() && executable(&exe)
                })
            {
                versions.push(path);
            }
        }
        tools.push(ToolRemoval {
            parent,
            guard,
            versions,
        });
    }
    Ok(Some(ToolsRemoval {
        root: root.to_owned(),
        _base: base,
        pinned,
        lock,
        tools,
    }))
}

impl ToolsRemoval {
    pub(crate) fn remove(self) -> io::Result<()> {
        for tool in self.tools {
            for version in tool.versions {
                // remove_dir_all does not follow links, including nested links.
                fs::remove_dir_all(version)?;
            }
            tool.guard.release();
            remove_empty(&tool.parent)?;
        }
        drop(self.lock);
        fs::remove_file(self.root.join(".setup.lock"))?;
        self.pinned.release();
        remove_empty(&self.root)
    }
}

fn remove_empty(path: &Path) -> io::Result<()> {
    match fs::remove_dir(path) {
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn path_guard_blocks_directory_rename() {
        let temp = tempfile::tempdir().unwrap();
        let from = temp.path().join("from");
        let to = temp.path().join("to");
        fs::create_dir(&from).unwrap();
        let guard = guard_path(&from, true).unwrap();
        assert!(fs::rename(&from, &to).is_err());
        guard.release();
        fs::rename(&from, &to).unwrap();
    }

    #[test]
    fn rejects_unsafe_member_names() {
        for path in [
            "/absolute",
            "../outside",
            "a/../outside",
            "C:/outside",
            "a\\..\\outside",
            "a\nb",
            "a//b",
        ] {
            assert!(!safe_member(path), "{path:?}");
        }
        assert!(safe_member("mpv.app/Contents/MacOS/"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn refuses_links_before_extraction() {
        let work = tempfile::tempdir().unwrap();
        let archive = work.path().join("fixture.tar");
        let dest = work.path().join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(work.path().join("file"), b"fixture").unwrap();
        std::os::unix::fs::symlink("../file", work.path().join("link")).unwrap();
        fs::hard_link(work.path().join("file"), work.path().join("hard")).unwrap();
        for entry in ["link", "hard"] {
            let status = trusted_command("tar", work.path())
                .unwrap()
                .arg("-cf")
                .arg(&archive)
                .args(["file", entry])
                .status()
                .unwrap();
            assert!(status.success());
            assert!(extract(&archive, &dest).is_err());
            assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
        }
    }

    #[test]
    fn rejects_bytes_that_do_not_match_pin() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("asset.zip");
        fs::write(&archive, b"abc").unwrap();
        assert!(verify(&archive, MAC_ARM[0].name, MAC_ARM[0].sha256).is_err());
        let matching = Pin {
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ..MAC_ARM[0]
        };
        assert_eq!(verify(&archive, matching.name, matching.sha256).unwrap(), 3);
    }
}
