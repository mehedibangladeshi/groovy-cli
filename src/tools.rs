//! Pinned playback tools. The downloaded bytes must match a pin before tar sees them.
use crate::platform;
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, Metadata},
    io,
    path::{Path, PathBuf},
    process::Command,
};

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
                Command::new("/usr/bin/sw_vers")
                    .arg("-productVersion")
                    .env_remove("SYSTEM_VERSION_COMPAT")
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .and_then(|output| String::from_utf8(output.stdout).ok())
                    .and_then(|version| version.trim().split('.').next()?.parse::<u32>().ok())
                    .is_some_and(|major| major >= 15)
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

fn absolute_env(name: &str) -> Option<PathBuf> {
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

fn is_reparse(data: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        data.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    data.file_type().is_symlink()
}

fn directory(path: &Path) -> io::Result<()> {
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

fn executable(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|data| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if data.permissions().mode() & 0o100 == 0 {
                return false;
            }
        }
        data.is_file() && !is_reparse(&data)
    })
}

fn installed(root: &Path, pin: Pin) -> Option<PathBuf> {
    let path = root.join(pin.name).join(pin.version).join(pin.executable);
    for parent in path.parent()?.ancestors() {
        directory(parent).ok()?;
        if parent == root {
            return executable(&path).then_some(path);
        }
    }
    None
}

pub fn has_pin(name: &str) -> bool {
    pins().iter().any(|pin| pin.name == name)
}

pub fn private(name: &str) -> Option<PathBuf> {
    let &pin = pins().iter().find(|pin| pin.name == name)?;
    let base = data_home()?.canonicalize().ok()?;
    directory(&base).ok()?;
    let app = base.join("groovy-cli");
    directory(&app).ok()?;
    installed(&app.join("tools"), pin)
}

pub fn resolve(name: &str, system: bool) -> Option<PathBuf> {
    (!system)
        .then(|| private(name))
        .flatten()
        .or_else(|| platform::find_tool(name))
}

fn trusted_command(name: &str, work: &Path) -> io::Result<Command> {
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

fn verify(archive: &Path, pin: Pin) -> io::Result<u64> {
    let mut file = File::open(archive)?;
    let mut hash = Sha256::new();
    let bytes = io::copy(&mut file, &mut hash)?;
    if format!("{:x}", hash.finalize()) != pin.sha256 {
        return Err(io::Error::other(format!(
            "Checksum mismatch for {}",
            pin.name
        )));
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
    let archive = work.join(format!("{}.zip", pin.name));
    let url = download_url(pin.url)?;
    // -q must be first: do not load curl config (including proxy/header/output flags).
    let status = trusted_command("curl", work)?
        .args([
            "-q",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "--globoff",
            "--max-redirs",
            "10",
            "-fsSL",
            "-o",
        ])
        .arg(&archive)
        .arg("--")
        .arg(url)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "Download failed for {}",
            pin.name
        )));
    }
    let downloaded = verify(&archive, pin)?;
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
        pin.name, pin.version, downloaded
    );
    Ok((payload, size))
}

fn old_versions(root: &Path, pin: Pin) -> io::Result<()> {
    for entry in fs::read_dir(root.join(pin.name))? {
        let entry = entry?;
        let filename = entry.file_name();
        let Some(version) = filename
            .to_str()
            .map(|name| name.strip_prefix('v').unwrap_or(name))
        else {
            continue;
        };
        if filename != pin.version
            && version.split('.').count() == 3
            && version
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            && directory(&entry.path()).is_ok()
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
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
    let base = data_home().ok_or_else(|| io::Error::other("No absolute user data directory"))?;
    fs::create_dir_all(&base)?;
    let base = base.canonicalize()?;
    directory(&base)?;
    let app = base.join("groovy-cli");
    make_directory(&app)?;
    let root = app.join("tools");
    make_directory(&root)?;
    // Serialize setup runs, including rollback and old-version removal. The OS
    // releases this lock if the process dies; never unlink the lock file.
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
    let lock = options.open(root.join(".setup.lock"))?;
    let metadata = lock.metadata()?;
    if !metadata.is_file() || is_reparse(&metadata) {
        return Err(io::Error::other("Invalid setup lock file"));
    }
    lock.lock()?;
    let mut temp = tempfile::Builder::new();
    temp.prefix(".setup-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.permissions(fs::Permissions::from_mode(0o700));
    }
    let work = temp.tempdir_in(&root)?;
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
        if installed(&root, pin).is_some() {
            let size = tree_size(&dest, false)?;
            ready.push((pin, dest, size, None));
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
            ready.push((pin, dest, size, Some(payload)));
        }
    }
    // Finish all downloads and validation before publishing any executable.
    let mut published = Vec::new();
    for (pin, dest, _, payload) in &ready {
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
    for (pin, _, size, _) in ready {
        println!("{} {}: {} installed bytes", pin.name, pin.version, size);
        if let Err(error) = old_versions(&root, pin) {
            eprintln!("Could not remove old {} versions: {error}", pin.name);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(verify(&archive, MAC_ARM[0]).is_err());
        let matching = Pin {
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ..MAC_ARM[0]
        };
        assert_eq!(verify(&archive, matching).unwrap(), 3);
    }
}
