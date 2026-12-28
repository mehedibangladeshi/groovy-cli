//! Health checks and standalone installation lifecycle.
use crate::{config, platform, tools};
use std::{
    env, fs,
    io::{self, IsTerminal, Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const EXE: &str = if cfg!(windows) {
    "groovy-cli.exe"
} else {
    "groovy-cli"
};
const MARKER: &str = ".groovy-cli-standalone";
const PLAYBACK_TOOLS: [&str; 3] = ["mpv", "yt-dlp", "deno"];

fn locate(name: &str, system: bool) -> Option<(PathBuf, &'static str)> {
    (!system)
        .then(|| tools::private(name))
        .flatten()
        .map(|path| (path, "private"))
        .or_else(|| platform::find_tool(name).map(|path| (path, "system")))
}

pub(crate) fn tool_version(path: &Path, timeout: Duration) -> io::Result<String> {
    // Use a file, not a pipe that a grandchild could hold open indefinitely.
    let mut output = tempfile::tempfile()?;
    let mut child = Command::new(path)
        .arg("--version")
        .current_dir(path.parent().unwrap())
        .env("NoDefaultCurrentDirectoryInExePath", "1")
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    let end = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(20)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(result
                    .err()
                    .unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "timed out")));
            }
        }
    };
    if !status.success() {
        return Err(io::Error::other(status.to_string()));
    }
    output.rewind()?;
    let mut bytes = Vec::new();
    output.take(4096).read_to_end(&mut bytes)?;
    let version: String = String::from_utf8_lossy(&bytes)
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if version.is_empty() {
        return Err(io::Error::other("no version reported"));
    }
    Ok(version)
}

pub fn doctor(system: bool, report: bool) -> bool {
    if report {
        eprintln!("doctor --report is not yet implemented");
        return false;
    }
    println!("groovy-cli {APP_VERSION}");
    let mut ready = true;
    for name in PLAYBACK_TOOLS {
        match locate(name, system) {
            Some((path, source)) => {
                let timeout = if name == "yt-dlp" {
                    tools::YTDLP_VERSION_TIMEOUT
                } else {
                    Duration::from_secs(2)
                };
                let version = tool_version(&path, timeout).unwrap_or_else(|error| {
                    ready &= name == "deno"
                        || (name == "yt-dlp" && error.kind() == io::ErrorKind::TimedOut);
                    format!("version unavailable: {error}")
                });
                println!("{name}: {source} {path:?} — {version}");
            }
            None => {
                println!("{name}: missing");
                ready &= name == "deno";
            }
        }
    }
    ready
}

fn standalone_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(tools::absolute_env("LOCALAPPDATA")?.join("Programs/groovy-cli"))
    } else {
        Some(tools::absolute_env("HOME")?.join(".local/bin"))
    }
}

fn same_dir(path: &Path, candidate: Option<PathBuf>) -> bool {
    candidate
        .and_then(|dir| dir.canonicalize().ok())
        .is_some_and(|dir| dir == path)
}

fn standalone_marker(path: &Path) -> bool {
    const MAGIC: &[u8] = b"groovy-cli standalone v1\n";
    let read = || -> io::Result<bool> {
        let mut options = fs::File::options();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let mut file = options.open(path)?;
        let info = file.metadata()?;
        if !info.is_file() || tools::is_reparse(&info) || info.len() != MAGIC.len() as u64 {
            return Ok(false);
        }
        let mut bytes = [0u8; MAGIC.len()];
        file.read_exact(&mut bytes)?;
        Ok(bytes == MAGIC)
    };
    read().unwrap_or(false)
}

fn refuse_cargo(parent: &Path, canonical: &Path) -> io::Result<()> {
    if [
        tools::absolute_env("CARGO_INSTALL_ROOT"),
        tools::absolute_env("CARGO_HOME"),
        tools::absolute_env("HOME")
            .or_else(|| tools::absolute_env("USERPROFILE"))
            .map(|home| home.join(".cargo")),
    ]
    .into_iter()
    .any(|root| same_dir(canonical, root.map(|root| root.join("bin"))))
        || parent.parent().is_some_and(|root| {
            [".crates.toml", ".crates2.json"]
                .iter()
                .any(|name| fs::symlink_metadata(root.join(name)).is_ok())
        })
    {
        return Err(io::Error::other(
            "Cargo installation; use `cargo install --git https://github.com/mehedibangladeshi/groovy-cli --locked` to update or `cargo uninstall groovy-cli` to remove it",
        ));
    }
    Ok(())
}

struct Standalone {
    exe: PathBuf,
    marker: Option<PathBuf>,
    _path: tools::PathGuard,
}

impl Standalone {
    fn running() -> io::Result<Self> {
        let exe = env::current_exe()?;
        let parent = exe.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let canonical = parent.canonicalize()?;
        refuse_cargo(parent, &canonical)?;
        let path = tools::guard_path(&exe, false)?;
        tools::directory(parent)?;
        let marker = parent.join(MARKER);
        let marked = standalone_marker(&marker);
        if exe.file_name().and_then(|name| name.to_str()) != Some(EXE)
            || !tools::executable(&exe)
            || (!same_dir(&canonical, standalone_dir()) && !marked)
        {
            return Err(io::Error::other(
                "Not a recognized standalone installation; use the package manager or installer that provided it",
            ));
        }
        Ok(Self {
            exe,
            marker: marked.then_some(marker),
            _path: path,
        })
    }

    fn parent(&self) -> &Path {
        self.exe.parent().unwrap()
    }

    fn lock(&self) -> io::Result<fs::File> {
        // Keep the lock file in place so a waiter always locks the same object.
        // The OS releases the lock even if the process is killed.
        tools::lock_file(&self.parent().join(".groovy-cli-operation.lock"))
    }
}

fn target_asset() -> io::Result<String> {
    let target = match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin.tar.gz",
        ("macos", "x86_64") => "x86_64-apple-darwin.tar.gz",
        ("linux", "aarch64") if cfg!(target_env = "gnu") => "aarch64-unknown-linux-gnu.tar.gz",
        ("linux", "x86_64") if cfg!(target_env = "gnu") => "x86_64-unknown-linux-gnu.tar.gz",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc.zip",
        _ => return Err(io::Error::other("No standalone release for this platform")),
    };
    Ok(format!("groovy-cli-{target}"))
}

fn system_advice(system: bool) -> bool {
    let mut system_ytdlp = false;
    for name in PLAYBACK_TOOLS {
        if let Some((_, "system")) = locate(name, system) {
            println!(
                "{name} is a system tool; update it with the package manager or installer that provided it."
            );
            system_ytdlp |= name == "yt-dlp";
        }
    }
    system_ytdlp
}

fn refresh_ytdlp(system: bool, system_ytdlp: bool, prune: bool) {
    if !system
        && (!system_ytdlp || tools::private("yt-dlp").is_some())
        && let Err(error) = tools::refresh_ytdlp(prune)
    {
        eprintln!("Warning: could not refresh private yt-dlp: {error}");
    }
}

fn update_setup(install: &Standalone, mode: &str) -> io::Result<()> {
    let status = Command::new(&install.exe)
        .arg("setup")
        .current_dir(install.parent())
        .env("NoDefaultCurrentDirectoryInExePath", "1")
        .env(tools::UPDATE_SETUP_ENV, mode)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "New binary's setup failed: {status}"
        )));
    }
    Ok(())
}

pub fn update(check: bool, system: bool) -> io::Result<()> {
    let install = if check {
        let exe = env::current_exe()?;
        let parent = exe.parent().ok_or(io::ErrorKind::InvalidInput)?;
        refuse_cargo(parent, &parent.canonicalize()?)?;
        None
    } else {
        Some(Standalone::running()?)
    };
    let work = env::temp_dir().canonicalize()?;
    let release = tools::Release::latest("mehedibangladeshi/groovy-cli", false, &work)?;
    let newer = tools::version(release.number(), false) > tools::version(APP_VERSION, false);
    if newer {
        println!("{APP_VERSION} -> {}", release.number());
    } else {
        println!("groovy-cli {APP_VERSION} is up to date");
    }
    let system_ytdlp = system_advice(system);
    let Some(install) = install else {
        return Ok(());
    };
    let _lock = install.lock()?;
    // Another process may have upgraded while this old image was running.
    if tool_version(&install.exe, Duration::from_secs(2))? != format!("groovy-cli {APP_VERSION}") {
        return Err(io::Error::other("Installed binary changed; rerun update"));
    }
    if !newer {
        refresh_ytdlp(system, system_ytdlp, true);
        return Ok(());
    }
    let work = tools::private_work(install.parent(), ".groovy-cli-stage-")?;
    let new = release.stage_app(&target_asset()?, EXE, work.path())?;
    let backup = tools::private_work(install.parent(), ".groovy-cli-old-")?;
    let old = backup.path().join(EXE);
    #[cfg(unix)]
    fs::hard_link(&install.exe, &old)?;
    #[cfg(windows)]
    fs::rename(&install.exe, &old)?;
    let published = fs::rename(&new, &install.exe);
    let installed = published.is_ok();
    let result = published.and_then(|()| update_setup(&install, "keep"));
    if let Err(error) = result {
        if (installed || cfg!(windows))
            && let Err(rollback) = fs::rename(&old, &install.exe)
        {
            let path = backup.keep();
            return Err(io::Error::other(format!(
                "{error}; restore failed: {rollback}. Original binary is in {path:?}"
            )));
        }
        return Err(error);
    }
    // Setup succeeded: commit before anything can prune the rollback pins.
    #[cfg(unix)]
    drop(backup);
    refresh_ytdlp(system, system_ytdlp, false);
    if let Err(error) = update_setup(&install, "prune") {
        eprintln!("Warning: could not prune old private tools: {error}");
    }
    #[cfg(windows)]
    clean_later(backup, &old);
    Ok(())
}

fn confirm(question: &str) -> io::Result<bool> {
    let mut stdout = io::stdout();
    if !io::stdin().is_terminal() || !stdout.is_terminal() {
        return Ok(false);
    }
    write!(stdout, "{question} [y/N] ")?;
    stdout.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().eq_ignore_ascii_case("y"))
}

fn plan_settings_removal(dir: &Path) -> io::Result<Option<(tools::PathGuard, Vec<PathBuf>)>> {
    let guard = match tools::guard_path(dir, true) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    tools::directory(dir)?;
    let mut files = Vec::new();
    for name in ["history", "minimal", "volume", "log", "log.1"] {
        let file = dir.join(name);
        match fs::symlink_metadata(&file) {
            Ok(info) if info.is_file() && !tools::is_reparse(&info) => files.push(file),
            Ok(_) => println!("Leaving unexpected item {file:?}"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    Ok(Some((guard, files)))
}

pub fn uninstall() -> io::Result<()> {
    println!("System tools, PATH and package-manager installations are not changed.");
    #[cfg(windows)]
    println!("Any Windows PATH entry remains.");
    let install = Standalone::running()?;
    let root = tools::tools_dir()?;
    println!("Will remove this binary: {:?}", install.exe);
    if let Some(root) = &root {
        println!("Will remove private tools from: {root:?}");
    }
    if let Some(marker) = &install.marker {
        println!("Will remove the standalone install marker: {marker:?}");
    }
    if !confirm("Uninstall groovy-cli?")? {
        println!("Nothing removed.");
        return Ok(());
    }
    let settings = config::uninstall_dir()?;
    if let Some(dir) = &settings {
        println!(
            "History, settings and logs: {:?}, {:?}, {:?}, {:?}, {:?}",
            dir.join("history"),
            dir.join("minimal"),
            dir.join("volume"),
            dir.join("log"),
            dir.join("log.1")
        );
    }
    let clear = confirm("Also remove history and settings?")?;
    let _lock = install.lock()?;
    if !tools::executable(&install.exe) {
        return Err(io::Error::other(
            "Installed binary changed; rerun uninstall",
        ));
    }
    let settings = match settings.filter(|_| clear) {
        Some(dir) => plan_settings_removal(&dir)?,
        None => None,
    };
    let private = match root {
        Some(root) => tools::plan_tools_removal(&root)?,
        None => None,
    };
    #[cfg(windows)]
    let backup = tools::private_work(install.parent(), ".groovy-cli-removed-")?;
    // No deletions until both plans have been validated.
    if let Some(private) = private {
        private.remove()?;
    }
    if let Some((_guard, files)) = settings {
        for file in files {
            fs::remove_file(file)?;
        }
    }
    #[cfg(unix)]
    fs::remove_file(&install.exe)?;
    #[cfg(windows)]
    {
        let old = backup.path().join(EXE);
        fs::rename(&install.exe, &old)?;
        clean_later(backup, &old);
    }
    if let Some(marker) = &install.marker {
        fs::remove_file(marker)?;
    }
    println!("Uninstalled groovy-cli.");
    Ok(())
}

#[cfg(windows)]
fn clean_later(work: tempfile::TempDir, old: &Path) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let dir = work.keep();
    let result = platform::system_directory().and_then(|system| {
        Command::new(system.join("WindowsPowerShell/v1.0/powershell.exe"))
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command",
                "try { if (-not [Diagnostics.Process]::GetProcessById([int]$env:GROOVY_REMOVE_PID).WaitForExit(30000)) { exit 1 } } catch [ArgumentException] {}; [IO.File]::Delete($env:GROOVY_REMOVE_FILE); [IO.Directory]::Delete($env:GROOVY_REMOVE_DIR)"])
            .env("GROOVY_REMOVE_PID", std::process::id().to_string())
            .env("GROOVY_REMOVE_FILE", old)
            .env("GROOVY_REMOVE_DIR", &dir)
            .env("NoDefaultCurrentDirectoryInExePath", "1")
            .current_dir(system)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn()
    });
    if result.is_err() {
        eprintln!("After exiting, remove the old binary at {old:?} and its empty directory.");
    }
}
