use std::{
    ffi::OsString,
    fs::{File, Permissions},
    io,
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            fs::{FileExt, OpenOptionsExt, PermissionsExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

// Terminal output.

/// Keeps a terminal nonblocking; restores its flags on drop.
pub struct Output {
    fd: RawFd,
    restore_flags: Option<libc::c_int>,
}

impl Output {
    fn nonblocking_terminal(fd: RawFd) -> io::Result<Self> {
        // SAFETY: isatty only checks the inherited descriptor. O_NONBLOCK
        // doesn't bound writes to a redirected regular file.
        if unsafe { libc::isatty(fd) } != 1 {
            return Err(io::Error::other("output must be a terminal"));
        }
        // SAFETY: fcntl uses only the supplied fd and integer flags.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags == -1 {
            return Err(io::Error::last_os_error());
        }
        let restore_flags = if flags & libc::O_NONBLOCK == 0 {
            if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
                return Err(io::Error::last_os_error());
            }
            Some(flags)
        } else {
            None
        };
        Ok(Self { fd, restore_flags })
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if let Some(flags) = self.restore_flags {
            // SAFETY: The inherited fd stays open for the guard's lifetime.
            unsafe { libc::fcntl(self.fd, libc::F_SETFL, flags) };
        }
    }
}

pub fn nonblocking_stdout() -> io::Result<Output> {
    Output::nonblocking_terminal(libc::STDOUT_FILENO)
}

// Called only while Output has made the fd nonblocking. No stdio buffering
// (or flush during process exit), and never wait for room in the output queue.
fn try_write(fd: RawFd, bytes: &[u8]) -> io::Result<usize> {
    // SAFETY: write only reads the bytes in the supplied slice.
    let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
    if n >= 0 {
        return Ok(n as usize);
    }
    let error = io::Error::last_os_error();
    match error.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(0),
        _ => Err(error),
    }
}

/// Writes what fits without blocking; the caller holds `nonblocking_stdout`.
pub fn write_stdout(bytes: &[u8]) -> io::Result<usize> {
    try_write(libc::STDOUT_FILENO, bytes)
}

pub fn write_diagnostic(bytes: &[u8]) {
    // A redirected stderr isn't an interactive diagnostic sink. Don't
    // change its flags or write to it, including during player cleanup.
    if let Ok(_stderr) = Output::nonblocking_terminal(libc::STDERR_FILENO) {
        let _ = try_write(libc::STDERR_FILENO, bytes);
    }
}

// Shutdown signals.

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

extern "C" fn request_shutdown(_: libc::c_int) {
    // Lock-free on supported targets; the terminal loop does all cleanup.
    SHUTDOWN.store(true, Ordering::Relaxed);
}

pub fn shutdown_requested() -> bool {
    SHUTDOWN.load(Ordering::Relaxed)
}

/// Whether the terminal hung up. Without a controlling terminal no SIGHUP
/// arrives, a static screen writes nothing, and the key reader spins on EOF.
pub fn terminal_gone() -> bool {
    let mut output = libc::pollfd {
        fd: libc::STDOUT_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll gets one initialized entry and a zero timeout.
    let ready = unsafe { libc::poll(&mut output, 1, 0) };
    ready > 0 && output.revents & (libc::POLLHUP | libc::POLLERR) != 0
}

pub fn install_shutdown_handlers() -> io::Result<()> {
    // SAFETY: The action is initialized before registration and the handler
    // only stores to a lock-free atomic; no terminal or child work runs here.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = request_shutdown as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut action.sa_mask);
        for signal in [libc::SIGINT, libc::SIGHUP, libc::SIGTERM] {
            if libc::sigaction(signal, &action, std::ptr::null_mut()) == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        // Don't inherit SIG_IGN: mpv's PID must stay reserved until cleanup reaps it.
        action.sa_sigaction = libc::SIG_DFL;
        if libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

// Files.

/// Opens for reading without blocking on a FIFO or adopting a terminal.
pub fn open_file(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
}

/// Fills `buffer` from the start of the file without moving its offset.
pub fn read_start(file: &File, buffer: &mut [u8]) -> io::Result<()> {
    file.read_exact_at(buffer, 0)
}

/// Hands the open files to the child; returns the mpv URL for each, and any
/// files the caller must keep open (none here).
pub fn pass_files(
    command: &mut Command,
    mut files: Vec<File>,
) -> io::Result<(Vec<String>, Vec<File>)> {
    let mut urls = Vec::new();
    for file in &files {
        if file.as_raw_fd() <= libc::STDERR_FILENO {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let fd = if urls.is_empty() { 0 } else { file.as_raw_fd() };
        urls.push(format!("fd://{fd}"));
    }
    if !files.is_empty() {
        command.stdin(files.remove(0));
    }
    if !files.is_empty() {
        // SAFETY: The closure owns the open files through exec and only
        // calls async-signal-safe fcntl in the forked child.
        unsafe {
            command.pre_exec(move || {
                for file in files.as_slice() {
                    if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    Ok((urls, Vec::new()))
}

/// Whether the text is a path rather than a URI.
pub fn is_local_path(text: &str) -> bool {
    // Require ./ or an absolute path for names ambiguous with URI schemes.
    !text.split('/').next().unwrap_or_default().contains(':')
}

// Programs.

// Only absolute PATH entries: never the current directory.
pub fn find_tool(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|file| {
            file.metadata()
                .is_ok_and(|data| data.is_file() && data.permissions().mode() & 0o111 != 0)
        })
}

/// The commands install.sh would run, and the packages they cover.
pub fn install_commands<'a>(packages: &[&'a str]) -> Option<(Vec<Vec<OsString>>, Vec<&'a str>)> {
    // (program that identifies the manager, program to run, arguments, needs root)
    let linux: &[(&str, &str, &[&str], bool)] = &[
        ("apt-get", "apt", &["install"], true),
        ("dnf", "dnf", &["install"], true),
        ("pacman", "pacman", &["-S", "--needed"], true),
        ("brew", "brew", &["install"], false),
    ];
    let managers = if cfg!(target_os = "macos") {
        &linux[3..]
    } else {
        linux
    };
    let &(_, program, args, root) = managers
        .iter()
        .find(|manager| find_tool(manager.0).is_some())?;
    let mut command = Vec::new();
    // SAFETY: geteuid has no preconditions.
    if root && unsafe { libc::geteuid() } != 0 {
        command.push(find_tool("sudo")?.into());
    }
    command.push(find_tool(program)?.into());
    command.extend(args.iter().chain(packages).map(OsString::from));
    Some((vec![command], packages.to_vec()))
}

pub fn player_command(program: PathBuf) -> io::Result<Command> {
    Ok(Command::new(program))
}

// IPC.

pub type IpcStream = UnixStream;

/// The IPC address, inside a private directory removed on drop.
pub struct Endpoint {
    dir: tempfile::TempDir,
    path: PathBuf,
}

impl Endpoint {
    pub fn new() -> io::Result<Self> {
        // Bind only inside a directory created private, even under a permissive umask.
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let path = dir.path().join("ipc");
        Ok(Self { dir, path })
    }

    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Connects a nonblocking stream; fails until the server is listening.
    /// The private directory already limits who can serve it.
    pub fn connect(&self, _process: &Process) -> io::Result<IpcStream> {
        let stream = UnixStream::connect(&self.path)?;
        stream.set_nonblocking(true)?;
        Ok(stream)
    }
}

// Process tree.

pub struct Process {
    child: Child,
    group: Option<libc::pid_t>,
}

impl Process {
    /// Starts the child as the leader of its own process group.
    pub fn spawn(mut command: Command) -> io::Result<Self> {
        let child = command.process_group(0).spawn()?;
        drop(command); // Close the parent's copies of passed files.
        Ok(Self::from_group_leader(child))
    }

    fn from_group_leader(child: Child) -> Self {
        Self {
            group: Some(child.id() as libc::pid_t),
            child,
        }
    }

    pub fn exited(&self) -> io::Result<bool> {
        // SAFETY: waitid writes to initialized storage. WNOWAIT keeps the
        // exited child unreaped, reserving its PID until group cleanup.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(
                libc::P_PID,
                self.child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) == 0
            {
                return Ok(info.si_pid() != 0);
            }
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(error)
        }
    }

    /// How the child ended, once stopped.
    pub fn status(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    pub fn stop(&mut self) -> io::Result<()> {
        let Some(group) = self.group.take() else {
            return Ok(());
        };
        // SAFETY: process_group(0) made this mpv PID the group ID. Even if
        // mpv exited first, its unreaped PID reserves the ID while we kill
        // any remaining extractor. Taking the ID prevents a second signal.
        let signal_error = if unsafe { libc::kill(-group, libc::SIGKILL) } == -1 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::ESRCH) => None,
                // Darwin can report EPERM when the owned group has only zombies.
                Some(libc::EPERM)
                    if cfg!(target_os = "macos") && self.exited().unwrap_or(false) =>
                {
                    None
                }
                _ => Some(error),
            }
        } else {
            None
        };
        let deadline = Instant::now() + Duration::from_millis(500);
        while self.child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                return Err(signal_error.unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::TimedOut, "mpv did not exit")
                }));
            }
            thread::sleep(Duration::from_millis(10));
        }
        signal_error.map_or(Ok(()), Err)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            crate::diagnostic(format_args!("Failed to stop mpv: {error}\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_exit_probe_preserves_group_until_stop() {
        let child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as libc::pid_t;
        let mut process = Process::from_group_leader(child);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !process.exited().unwrap() {
            assert!(Instant::now() < deadline, "child did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: Signal 0 only checks the PID; the exited child still owns it.
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        process.stop().unwrap();
        assert_eq!(
            process.exited().unwrap_err().raw_os_error(),
            Some(libc::ECHILD)
        );
        assert!(process.group.is_none());
        process.stop().unwrap();
    }
}
