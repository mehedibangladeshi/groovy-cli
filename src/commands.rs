//! Health checks and standalone installation lifecycle.
use crate::{config, log, platform, tools};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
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

const SHORT_PROBE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(20);
const PROBE_BYTES: u64 = 4096;

fn capture() -> io::Result<(io::PipeWriter, mpsc::Receiver<String>)> {
    let (reader, writer) = io::pipe()?;
    let (send, receive) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let mut reader = reader;
        let mut bytes = Vec::new();
        let _ = reader
            .by_ref()
            .take(PROBE_BYTES + 1)
            .read_to_end(&mut bytes);
        if bytes.len() as u64 > PROBE_BYTES {
            // Do not print a cut-off line (which may include a partial secret).
            bytes.truncate(
                bytes[..PROBE_BYTES as usize]
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .unwrap_or(0),
            );
        }
        let _ = send.send(String::from_utf8_lossy(&bytes).trim().to_owned());
        // A closed pipe could end the tool with an error of our making.
        let _ = io::copy(&mut reader, &mut io::sink());
    })?;
    Ok((writer, receive))
}

fn captured(output: mpsc::Receiver<String>) -> String {
    output
        .recv_timeout(Duration::from_millis(100))
        .unwrap_or_default()
}

fn with_output(error: io::Error, output: &str) -> io::Error {
    if output.is_empty() {
        error
    } else {
        io::Error::new(error.kind(), format!("{error}: {}", log::redact(output)))
    }
}

// Dropping a probe's process stops it.
fn check_interrupt() -> io::Result<()> {
    if platform::shutdown_requested() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted"));
    }
    Ok(())
}

fn probe_text(mut command: Command, timeout: Duration) -> io::Result<String> {
    let (stdout, out) = capture()?;
    let (stderr, err) = capture()?;
    command.stdin(Stdio::null()).stdout(stdout).stderr(stderr);
    let mut process = platform::Process::spawn(command)?;
    let end = Instant::now() + timeout;
    let result = loop {
        check_interrupt()?;
        if process.exited()? {
            process.stop()?;
            break match process.status() {
                Some(status) if status.success() => Ok(()),
                Some(status) => Err(io::Error::other(status.to_string())),
                None => Err(io::Error::other("no exit status")),
            };
        }
        if Instant::now() >= end {
            process.stop()?;
            break Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        }
        thread::sleep(POLL);
    };
    let stdout = captured(out);
    let stderr = captured(err);
    let printed = if stderr.is_empty() { &stdout } else { &stderr };
    result.map_err(|error| with_output(error, printed))?;
    stdout
        .lines()
        .next()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| with_output(io::Error::other("no version reported"), &stderr))
}

fn probe_command(path: &Path) -> io::Result<Command> {
    let mut command = platform::player_command(path.to_owned())?;
    command
        .current_dir(path.parent().ok_or(io::ErrorKind::InvalidInput)?)
        .env("NoDefaultCurrentDirectoryInExePath", "1");
    Ok(command)
}

pub(crate) fn tool_version(path: &Path, timeout: Duration) -> io::Result<String> {
    let mut command = probe_command(path)?;
    command.arg("--version").env("DENO_NO_UPDATE_CHECK", "1");
    if path
        .file_stem()
        .is_some_and(|name| name.to_string_lossy().starts_with("yt-dlp"))
    {
        command.arg("--ignore-config");
    }
    probe_text(command, timeout)
}

pub(crate) fn macos_version() -> io::Result<String> {
    let mut command = probe_command(Path::new("/usr/bin/sw_vers"))?;
    command
        .arg("-productVersion")
        .env_remove("SYSTEM_VERSION_COMPAT");
    probe_text(command, SHORT_PROBE)
}

fn os_version() -> io::Result<String> {
    match env::consts::OS {
        "macos" => macos_version(),
        _ => {
            #[cfg(unix)]
            let mut command = {
                let mut command = probe_command(Path::new("/usr/bin/uname"))?;
                command.arg("-sr");
                command
            };
            #[cfg(windows)]
            let mut command = {
                let mut command = probe_command(&platform::system_directory()?.join("cmd.exe"))?;
                command.args(["/d", "/c", "ver"]);
                command
            };
            command.env("LC_ALL", "C");
            probe_text(command, SHORT_PROBE)
        }
    }
}

// A local WAV containing only zero-valued samples. Muting mpv is a second guard.
fn silence(path: &Path) -> io::Result<()> {
    const SAMPLES: u32 = 48000;
    const BYTES: u32 = SAMPLES * 2;
    let mut file = fs::File::create_new(path)?;
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + BYTES).to_le_bytes())?;
    file.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0")?;
    file.write_all(&SAMPLES.to_le_bytes())?;
    file.write_all(&BYTES.to_le_bytes())?;
    file.write_all(b"\x02\0\x10\0data")?;
    file.write_all(&BYTES.to_le_bytes())?;
    file.write_all(&[0; BYTES as usize])
}

fn wait_for_ipc(
    endpoint: &platform::Endpoint,
    process: &platform::Process,
    end: Instant,
) -> io::Result<platform::IpcStream> {
    loop {
        check_interrupt()?;
        match endpoint.connect(process) {
            Ok(stream) => return Ok(stream),
            Err(error) if process.exited()? => {
                return Err(io::Error::other(format!(
                    "mpv exited before IPC connected: {error}"
                )));
            }
            Err(error) if Instant::now() >= end => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("IPC connection timed out: {error}"),
                ));
            }
            Err(_) => thread::sleep(POLL),
        }
    }
}

// Read bounded newline-delimited replies, tolerating partial nonblocking reads.
fn property(
    socket: &mut BufReader<platform::IpcStream>,
    id: u64,
    name: &str,
    end: Instant,
) -> io::Result<Option<String>> {
    let mut request = json!({"command": ["get_property", name], "request_id": id}).to_string();
    request.push('\n');
    socket.get_mut().write_all(request.as_bytes())?;
    let mut frame = Vec::new();
    let mut remaining = PROBE_BYTES;
    loop {
        check_interrupt()?;
        if Instant::now() >= end {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("IPC reply for {name} timed out"),
            ));
        }
        // Limit both the frame and all unrelated messages received for this reply.
        let mut bounded = socket.by_ref().take(remaining);
        let before = frame.len();
        let read = bounded.read_until(b'\n', &mut frame);
        remaining -= (frame.len() - before) as u64;
        if remaining == 0 {
            return Err(io::Error::other("IPC reply exceeded output limit"));
        }
        match read {
            Ok(0) => return Err(io::Error::other("mpv closed IPC")),
            Ok(_) => {
                let reply: Value = serde_json::from_slice(&frame)?;
                if reply["request_id"].as_u64() == Some(id) {
                    return Ok(reply["data"]
                        .as_str()
                        .filter(|_| reply["error"] == "success")
                        .map(str::to_owned));
                }
                frame.clear();
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
            Err(error) => return Err(error),
        }
    }
}

fn mpv_checks(path: &Path) -> (io::Result<()>, Option<io::Result<String>>) {
    let mut audio = None;
    let ipc = (|| {
        let endpoint = platform::Endpoint::new()?;
        let wav = endpoint.dir().join("silence.wav");
        silence(&wav)?;
        let (writer, output) = capture()?;
        let mut command = probe_command(path)?;
        command
            .args([
                "--no-config",
                "--load-scripts=no",
                "--ytdl=no",
                "--input-terminal=no",
                "--no-video",
                "--mute=yes",
                "--volume=0",
                "--loop-file=inf",
                "--idle=yes",
                "--quiet",
            ])
            .arg(format!("--input-ipc-server={}", endpoint.path().display()))
            .arg("--")
            .arg(&wav)
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer);
        let mut process = platform::Process::spawn(command)?;
        let end = Instant::now() + Duration::from_secs(3);
        let ipc = (|| {
            let mut socket = BufReader::new(wait_for_ipc(&endpoint, &process, end)?);
            property(&mut socket, 1, "mpv-version", end)?
                .filter(|version| !version.is_empty())
                .ok_or_else(|| io::Error::other("mpv did not report its version over IPC"))?;
            audio = Some((|| {
                let end = Instant::now() + Duration::from_secs(3);
                for id in 2.. {
                    if let Some(driver) = property(&mut socket, id, "current-ao", end)? {
                        return if driver.is_empty() || driver == "null" {
                            Err(io::Error::other("mpv did not open a real audio output"))
                        } else {
                            Ok(driver)
                        };
                    }
                    if Instant::now() >= end || process.exited()? {
                        break;
                    }
                    thread::sleep(POLL);
                }
                Err(io::Error::other("mpv did not open an audio output"))
            })());
            Ok(())
        })();
        let was_exited = process.exited().unwrap_or(false);
        process.stop()?;
        let mut output = captured(output);
        if was_exited && let Some(status) = process.status() {
            output = format!("{status} {output}");
        }
        if let Some(Err(error)) = audio.take_if(|result| result.is_err()) {
            audio = Some(Err(with_output(error, &output)));
        }
        ipc.map_err(|error| with_output(error, &output))
    })();
    (ipc, audio)
}

fn writable(path: &Path) -> io::Result<()> {
    // Create a throwaway file in the actual folder instead of inspecting mode bits.
    let mut probe = tempfile::NamedTempFile::new_in(path)?;
    probe.write_all(b"doctor")?;
    probe.close()
}

// Whether only group write permission (umask 002) keeps private tools out of the
// data folder. Playback with system tools still works.
#[cfg(unix)]
fn only_shared(root: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let mut folders = root
        .ancestors()
        .take(3)
        .filter_map(|dir| Some((dir, fs::symlink_metadata(dir).ok()?)))
        .peekable();
    folders.peek().is_some_and(|(dir, _)| writable(dir).is_ok())
        && folders.all(|(_, info)| info.is_dir() && info.uid() == uid && info.mode() & 0o002 == 0)
}

#[cfg(windows)]
fn only_shared(_: &Path) -> bool {
    false
}

pub fn doctor(system: bool, report: bool) -> bool {
    use std::fmt::Write as _;
    // mpv runs in its own process group: a signal must not leave it behind.
    if let Err(error) = platform::install_shutdown_handlers() {
        log::event(&format!("cannot handle signals: {error}"));
    }
    let mut text = format!(
        "groovy-cli {APP_VERSION}\nOS: {} {} — {}\n",
        env::consts::OS,
        env::consts::ARCH,
        os_version().unwrap_or_else(|error| format!(
            "version unavailable: {error}; Fix: check system utilities"
        ))
    );
    let (stdin, stdout) = (io::stdin().is_terminal(), io::stdout().is_terminal());
    let term = env::var("TERM").unwrap_or_else(|_| "unset".into());
    let _ = writeln!(
        text,
        "Terminal: stdin={stdin}, stdout={stdout}, TERM={term}"
    );
    let mut ready = true;
    let mut check = |name: &str, result: io::Result<String>, fix: &str, required: bool| match result
    {
        Ok(message) => {
            let _ = writeln!(text, "{name}: {message}");
        }
        Err(error) => {
            ready &= !required;
            let label = if required { "FAIL" } else { "Warning" };
            let _ = writeln!(text, "{name}: {label}: {error}. Fix: {fix}");
        }
    };
    check(
        "Terminal playback",
        if stdin && stdout {
            Ok("OK".into())
        } else {
            Err(io::Error::other("input or output is redirected"))
        },
        "run playback in an interactive terminal",
        false,
    );
    for name in PLAYBACK_TOOLS {
        if platform::shutdown_requested() {
            break;
        }
        let fix = format!(
            "repair or install {name} (`groovy-cli setup` or put a working {name} on PATH)"
        );
        let required = name != "deno";
        let Some((path, source)) = locate(name, system) else {
            check(name, Err(io::Error::other("missing")), &fix, required);
            continue;
        };
        let timeout = if name == "yt-dlp" {
            tools::YTDLP_VERSION_TIMEOUT
        } else {
            SHORT_PROBE
        };
        let version = tool_version(&path, timeout);
        let usable = version.is_ok();
        let found = format!("{source} {}", path.display());
        check(
            name,
            version
                .map(|version| format!("{found} — {version}"))
                .map_err(|error| {
                    io::Error::other(format!("{found} — version unavailable: {error}"))
                }),
            &fix,
            required,
        );
        if name == "mpv" && usable {
            let (ipc, audio) = mpv_checks(&path);
            check(
                "mpv IPC",
                ipc.map(|()| "OK".into()),
                "repair mpv and check that your temporary directory allows local IPC",
                true,
            );
            if let Some(audio) = audio {
                check(
                    "Audio output",
                    audio.map(|driver| format!("OK ({driver})")),
                    "connect or select a working system audio device and check the audio service",
                    false, // A machine without speakers is not broken.
                );
            }
        }
    }
    if platform::shutdown_requested() {
        eprintln!("Interrupted.");
        return false;
    }
    let config = config::dir()
        .ok_or_else(|| io::Error::other("no usable config directory"))
        .and_then(|dir| {
            fs::create_dir_all(&dir)?;
            Ok(dir)
        });
    check(
        "Config/log folder",
        config.and_then(|dir| {
            writable(&dir)?;
            Ok(format!("OK ({})", dir.display()))
        }),
        "check permissions and set a writable XDG_CONFIG_HOME (Unix) or APPDATA (Windows)",
        true,
    );
    let root = tools::setup_root();
    let shared = root.is_err() && matches!(tools::tools_dir(), Ok(Some(dir)) if only_shared(&dir));
    check(
        "Tool folder",
        root.and_then(|dir| {
            writable(&dir)?;
            Ok(format!("OK ({})", dir.display()))
        }),
        if shared {
            "remove group write permission (chmod g-w) to use private tools"
        } else {
            "check permissions and set a writable XDG_DATA_HOME (Unix) or LOCALAPPDATA (Windows)"
        },
        !shared,
    );
    println!("{}", log::redact_default(text.trim_end()));
    if report {
        let _ = write!(text, "\nLog tail:\n{}", log::tail());
        let path = Path::new("groovy-cli-report.txt");
        match create_report(path)
            .and_then(|mut file| file.write_all(log::redact_default(&text).as_bytes()))
        {
            Ok(()) => println!(
                "Wrote {}. Read it before sending it to the maintainer.",
                path.display()
            ),
            Err(error) => {
                let reason = if error.kind() == io::ErrorKind::AlreadyExists {
                    "file already exists; move it or choose another directory".to_owned()
                } else {
                    format!("{error}; choose a writable directory")
                };
                eprintln!("Could not write {}: {reason}", path.display());
                ready = false;
            }
        }
    }
    ready
}

#[cfg(unix)]
fn create_report(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

#[cfg(windows)]
pub(crate) fn create_report(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use std::{mem::size_of_val, ptr::null_mut};
    use windows_sys::Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::{
            ACL_REVISION, AddAccessAllowedAce, CreateWellKnownSid, InitializeAcl,
            InitializeSecurityDescriptor, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
            SECURITY_DESCRIPTOR, SetSecurityDescriptorControl, SetSecurityDescriptorDacl,
            WinCreatorOwnerRightsSid,
        },
        Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OPEN_REPARSE_POINT,
            GetVolumeInformationByHandleW,
        },
    };
    const FILE_PERSISTENT_ACLS: u32 = 8;
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut sid = [0u32; 17];
    let mut acl = [0u32; 32];
    let mut len = size_of_val(&sid) as u32;
    let sid = sid.as_mut_ptr().cast();
    let acl_len = size_of_val(&acl) as u32;
    let acl = acl.as_mut_ptr().cast();
    let mut sd = SECURITY_DESCRIPTOR::default();
    let sd = (&mut sd as *mut SECURITY_DESCRIPTOR).cast();
    // SAFETY: Aligned buffers and the descriptor remain live through CreateFileW.
    // The protected DACL grants read/write only to the owner, not inherited groups.
    unsafe {
        if CreateWellKnownSid(WinCreatorOwnerRightsSid, null_mut(), sid, &mut len) == 0
            || InitializeAcl(acl, acl_len, ACL_REVISION) == 0
            || AddAccessAllowedAce(acl, ACL_REVISION, GENERIC_READ | GENERIC_WRITE, sid) == 0
            || InitializeSecurityDescriptor(sd, 1) == 0
            || SetSecurityDescriptorDacl(sd, 1, acl, 0) == 0
            || SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let handle = CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let file = fs::File::from_raw_handle(handle);
        let mut flags = 0;
        if GetVolumeInformationByHandleW(
            handle,
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        if flags & FILE_PERSISTENT_ACLS == 0 {
            return Err(io::Error::other(
                "this filesystem cannot store private permissions",
            ));
        }
        Ok(file)
    }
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
