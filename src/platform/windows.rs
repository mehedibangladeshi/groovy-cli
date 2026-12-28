use std::{
    ffi::{OsStr, OsString, c_void},
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::{
        ffi::OsStringExt,
        fs::{FileExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    ptr::{null, null_mut},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_BROKEN_PIPE, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_NO_DATA,
            ERROR_PIPE_NOT_CONNECTED, HANDLE, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0,
        },
        Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
        Storage::FileSystem::{
            FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_TYPE_DISK, GetFileType,
            GetFinalPathNameByHandleW, ReadFile, SECURITY_IDENTIFICATION, WriteFile,
        },
        System::{
            Console::{
                CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT, ENABLE_PROCESSED_OUTPUT,
                ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE,
                STD_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
                WriteConsoleW,
            },
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
                JobObjectExtendedLimitInformation, QueryInformationJobObject,
                SetInformationJobObject, TerminateJobObject,
            },
            Pipes::GetNamedPipeServerProcessId,
            SystemInformation::GetSystemDirectoryW,
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateEventW, OpenProcess, OpenThread,
                PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, THREAD_SUSPEND_RESUME,
                WaitForSingleObject,
            },
        },
    },
    core::BOOL,
};

pub use super::windows_path::is_local_path;

fn check(result: BOOL) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Takes ownership of a handle returned by a creating or opening call.
fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The caller passes a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn last_code() -> u32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32
}

// Terminal output.

// Console writes block while the user selects text, so one thread does them.
static WRITER: OnceLock<mpsc::SyncSender<Vec<u8>>> = OnceLock::new();
static PENDING: AtomicUsize = AtomicUsize::new(0);
static WRITE_FAILED: AtomicBool = AtomicBool::new(false);

/// A console with ANSI processing enabled; restores its mode on drop.
pub struct Output {
    handle: HANDLE,
    mode: u32,
}

// SAFETY: A console handle is a process-wide value usable from any thread.
unsafe impl Send for Output {}

fn console(id: STD_HANDLE) -> io::Result<(HANDLE, u32)> {
    let mut mode = 0;
    // SAFETY: Both calls accept any handle value; mode is writable.
    let handle = unsafe { GetStdHandle(id) };
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
        return Err(io::Error::other("output must be a terminal"));
    }
    Ok((handle, mode))
}

impl Output {
    fn ansi_console(id: STD_HANDLE) -> io::Result<Self> {
        let (handle, mode) = console(id)?;
        let wanted = mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        // SAFETY: GetConsoleMode proved this is a console handle.
        check(unsafe { SetConsoleMode(handle, wanted) })?;
        Ok(Self { handle, mode })
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // Give the last frame a moment, but never wait on a frozen console.
        let deadline = Instant::now() + Duration::from_millis(500);
        while PENDING.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        // SAFETY: The inherited console handle outlives the guard.
        unsafe { SetConsoleMode(self.handle, self.mode) };
    }
}

// WriteConsoleW is independent of the console code page.
fn write_console(handle: HANDLE, bytes: &[u8]) -> io::Result<()> {
    let wide: Vec<u16> = String::from_utf8_lossy(bytes).encode_utf16().collect();
    let mut rest = wide.as_slice();
    while !rest.is_empty() {
        let mut written = 0;
        // SAFETY: The pointer and length describe the remaining slice.
        check(unsafe {
            WriteConsoleW(
                handle,
                rest.as_ptr(),
                rest.len() as u32,
                &mut written,
                null(),
            )
        })?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        rest = &rest[written as usize..];
    }
    Ok(())
}

pub fn nonblocking_stdout() -> io::Result<Output> {
    let output = Output::ansi_console(STD_OUTPUT_HANDLE)?;
    if WRITER.get().is_none() {
        let (send, frames) = mpsc::sync_channel::<Vec<u8>>(1);
        let handle = output.handle as usize;
        thread::Builder::new().spawn(move || {
            for frame in frames {
                if write_console(handle as HANDLE, &frame).is_err() {
                    WRITE_FAILED.store(true, Ordering::Release);
                }
                PENDING.fetch_sub(1, Ordering::Release);
            }
        })?;
        let _ = WRITER.set(send);
    }
    Ok(output)
}

/// Queues the bytes or nothing without blocking; the caller holds `nonblocking_stdout`.
pub fn write_stdout(bytes: &[u8]) -> io::Result<usize> {
    let Some(writer) = WRITER.get() else {
        return Err(io::ErrorKind::NotConnected.into());
    };
    if WRITE_FAILED.load(Ordering::Acquire) {
        return Err(io::Error::other("cannot write to the console"));
    }
    PENDING.fetch_add(1, Ordering::AcqRel);
    match writer.try_send(bytes.to_vec()) {
        Ok(()) => Ok(bytes.len()),
        Err(error) => {
            PENDING.fetch_sub(1, Ordering::AcqRel);
            match error {
                mpsc::TrySendError::Full(_) => Ok(0),
                mpsc::TrySendError::Disconnected(_) => Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
    }
}

pub fn write_diagnostic(bytes: &[u8]) {
    // As on Unix, a redirected stderr is not written to.
    let Ok(stderr) = Output::ansi_console(STD_ERROR_HANDLE) else {
        return;
    };
    let bytes = bytes.to_vec();
    let (done, wait) = mpsc::sync_channel(1);
    let spawned = thread::Builder::new().spawn(move || {
        let stderr = stderr; // Move the whole guard, not just its handle.
        let _ = write_console(stderr.handle, &bytes);
        drop(stderr);
        let _ = done.send(());
    });
    if spawned.is_ok() {
        let _ = wait.recv_timeout(Duration::from_millis(200));
    }
}

// Shutdown events.

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn request_shutdown(event: u32) -> BOOL {
    SHUTDOWN.store(true, Ordering::Relaxed);
    if matches!(
        event,
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
    ) {
        // Windows ends the process when this returns. Hold it while the main
        // thread cleans up and exits; the job object covers a forced kill.
        thread::sleep(Duration::from_secs(10));
    }
    1
}

pub fn shutdown_requested() -> bool {
    SHUTDOWN.load(Ordering::Relaxed)
}

/// Closing a console sends a control event, which requests shutdown.
pub fn terminal_gone() -> bool {
    false
}

pub fn install_shutdown_handlers() -> io::Result<()> {
    // SAFETY: The handler has the required ABI and only touches an atomic.
    check(unsafe { SetConsoleCtrlHandler(Some(request_shutdown), 1) })
}

// Files.

/// Opens a disk file for reading; nobody can write, rename or delete it meanwhile.
pub fn open_file(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(path)?;
    // SAFETY: The handle is open for the duration of the call.
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// Fills `buffer` from the start of the file without moving its offset.
pub fn read_start(mut file: &File, buffer: &mut [u8]) -> io::Result<()> {
    // Unlike Unix pread, seek_read moves the file pointer, so put it back.
    let position = file.stream_position()?;
    let mut filled = 0;
    let result = loop {
        if filled == buffer.len() {
            break Ok(());
        }
        match file.seek_read(&mut buffer[filled..], filled as u64) {
            Ok(0) => break Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(error) => break Err(error),
        }
    };
    file.seek(SeekFrom::Start(position))?;
    result
}

// The path of the opened file itself, with every link and junction resolved.
fn final_path(file: &File) -> io::Result<String> {
    let mut buffer = vec![0u16; 512];
    loop {
        // SAFETY: The buffer is writable for the given length. Flags 0 ask for
        // the normalized DOS path.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                0,
            )
        } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len < buffer.len() {
            let path = OsString::from_wide(&buffer[..len]);
            let path = path
                .into_string()
                .map_err(|_| io::ErrorKind::InvalidInput)?;
            return Ok(plain_path(path));
        }
        buffer.resize(len + 1, 0);
    }
}

// Drop the \\?\ prefix only when Windows would read the plain path the same way.
fn plain_path(path: String) -> String {
    let plain = match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => match path.strip_prefix(r"\\?\") {
            Some(rest) => rest.to_owned(),
            None => return path,
        },
    };
    let unchanged = plain.encode_utf16().count() < 260
        && plain
            .split('\\')
            .all(|part| !(part.ends_with(['.', ' ']) || super::windows_path::is_device(part)));
    if unchanged { plain } else { path }
}

/// Returns the mpv URL for each file, and the files the caller must keep open
/// until mpv stops.
///
/// A single file is mpv's stdin. Windows has no documented way to pass further
/// descriptors, so a playlist uses paths, locked against replacement by the
/// open handles.
pub fn pass_files(
    command: &mut Command,
    mut files: Vec<File>,
) -> io::Result<(Vec<String>, Vec<File>)> {
    if files.len() == 1 {
        command.stdin(files.remove(0));
        return Ok((vec!["fd://0".into()], files));
    }
    let urls = files.iter().map(final_path).collect::<io::Result<_>>()?;
    Ok((urls, files))
}

// Programs.

// Only absolute PATH entries: never the current or the application directory.
fn find_in(paths: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(paths)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
}

fn find_program(name: &str) -> Option<PathBuf> {
    find_in(&std::env::var_os("PATH")?, name)
}

pub fn find_tool(name: &str) -> Option<PathBuf> {
    find_program(&format!("{name}.exe"))
}

/// The commands install.ps1 would run, and the packages they cover.
pub fn install_commands<'a>(packages: &[&'a str]) -> Option<(Vec<Vec<OsString>>, Vec<&'a str>)> {
    let argv = |program: &Path, args: &[&str]| -> Vec<OsString> {
        std::iter::once(program.into())
            .chain(args.iter().map(OsString::from))
            .collect()
    };
    // Scoop is a batch file, which std runs through the system's cmd.exe with
    // escaped arguments; ours are all fixed words.
    if let Some(scoop) = find_program("scoop.cmd") {
        let mut commands = Vec::new();
        // mpv is in the "extras" bucket.
        if packages.contains(&"mpv") {
            commands.push(argv(&scoop, &["bucket", "add", "extras"]));
        }
        commands.push(argv(&scoop, &[&["install"], packages].concat()));
        return Some((commands, packages.to_vec()));
    }
    // The winget mpv package is a third-party download: never run it for the user.
    let ytdlp = *packages.iter().find(|&&package| package == "yt-dlp")?;
    let winget = find_tool("winget")?;
    let args = ["install", "--exact", "--id", "yt-dlp.yt-dlp"];
    Some((vec![argv(&winget, &args)], vec![ytdlp]))
}

pub fn player_command(program: PathBuf) -> io::Result<Command> {
    let dir = program.parent().ok_or(io::ErrorKind::NotFound)?.to_owned();
    let mut command = Command::new(program);
    // Keep the user's directory out of every search mpv or its children make.
    command
        .current_dir(dir)
        .env("NoDefaultCurrentDirectoryInExePath", "1");
    Ok(command)
}

pub fn system_directory() -> io::Result<PathBuf> {
    let mut path = vec![0u16; 260];
    loop {
        // SAFETY: the buffer is writable for the length passed to the API.
        let written = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
        if written == 0 {
            return Err(io::Error::last_os_error());
        }
        if written < path.len() {
            return Ok(OsString::from_wide(&path[..written]).into());
        }
        path.resize(written + 1, 0);
    }
}

// IPC.

const CHUNK: usize = 4096;
const MAX_QUEUED: usize = 1024 * 1024;

// One overlapped operation. The kernel uses `state` and `buffer` while pending.
struct Operation {
    event: OwnedHandle,
    state: Box<OVERLAPPED>,
    buffer: Vec<u8>,
    pending: bool,
}

impl Operation {
    fn new() -> io::Result<Self> {
        // SAFETY: A manual-reset, unnamed event with default security.
        let event = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
        Ok(Self {
            event,
            state: Box::default(),
            buffer: Vec::new(),
            pending: false,
        })
    }

    fn prepare(&mut self) -> *mut OVERLAPPED {
        *self.state = OVERLAPPED::default();
        self.state.hEvent = self.event.as_raw_handle();
        &mut *self.state
    }

    fn started(&mut self, result: BOOL) -> io::Result<()> {
        if result == 0 && last_code() != ERROR_IO_PENDING {
            return Err(io::Error::last_os_error());
        }
        self.pending = true;
        Ok(())
    }

    /// The transferred byte count, or None while the operation is in progress.
    fn finished(&mut self, pipe: HANDLE, wait: bool) -> io::Result<Option<usize>> {
        let mut count = 0;
        // SAFETY: state belongs to the operation pending on this pipe.
        let done = unsafe { GetOverlappedResult(pipe, &*self.state, &mut count, BOOL::from(wait)) };
        if done == 0 && last_code() == ERROR_IO_INCOMPLETE {
            return Ok(None);
        }
        self.pending = false;
        check(done)?;
        Ok(Some(count as usize))
    }
}

fn disconnected(error: &io::Error) -> bool {
    let code = error.raw_os_error().unwrap_or(0) as u32;
    matches!(
        code,
        ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA
    )
}

/// A named pipe client that never blocks: at most one read and one write are
/// in flight, and later writes wait in a bounded queue.
pub struct IpcStream {
    pipe: File,
    read: Operation,
    unread: std::ops::Range<usize>,
    write: Operation,
    queued: Vec<u8>,
}

impl IpcStream {
    fn open(path: &Path) -> io::Result<Self> {
        let pipe = File::options()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            // A rogue server must not be able to impersonate us.
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(path)?;
        let mut read = Operation::new()?;
        read.buffer.resize(CHUNK, 0);
        Ok(Self {
            pipe,
            read,
            unread: 0..0,
            write: Operation::new()?,
            queued: Vec::new(),
        })
    }

    // Retires a finished write and starts the next queued one.
    fn pump(&mut self) -> io::Result<()> {
        let pipe = self.pipe.as_raw_handle();
        if self.write.pending {
            let Some(count) = self.write.finished(pipe, false)? else {
                return Ok(());
            };
            let rest = self.write.buffer.split_off(count);
            self.queued.splice(..0, rest);
        }
        if !self.queued.is_empty() {
            self.write.buffer = std::mem::take(&mut self.queued);
            let state = self.write.prepare();
            // SAFETY: The buffer and state stay untouched until completion,
            // which Drop also waits for.
            let result = unsafe {
                WriteFile(
                    pipe,
                    self.write.buffer.as_ptr(),
                    self.write.buffer.len() as u32,
                    null_mut(),
                    state,
                )
            };
            self.write.started(result)?;
        }
        Ok(())
    }
}

impl Read for IpcStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        // A broken pipe is reported by the read below, after buffered replies.
        if let Err(error) = self.pump()
            && !disconnected(&error)
        {
            return Err(error);
        }
        let pipe = self.pipe.as_raw_handle();
        if self.unread.is_empty() {
            let result = (|| {
                if !self.read.pending {
                    let state = self.read.prepare();
                    // SAFETY: The buffer and state stay untouched until
                    // completion, which Drop also waits for.
                    let result = unsafe {
                        ReadFile(
                            pipe,
                            self.read.buffer.as_mut_ptr(),
                            CHUNK as u32,
                            null_mut(),
                            state,
                        )
                    };
                    self.read.started(result)?;
                }
                self.read.finished(pipe, false)
            })();
            match result {
                Ok(Some(count)) if count > 0 => self.unread = 0..count,
                Ok(_) => return Err(io::ErrorKind::WouldBlock.into()),
                Err(error) if disconnected(&error) => return Ok(0),
                Err(error) => return Err(error),
            }
        }
        let count = out.len().min(self.unread.len());
        let start = self.unread.start;
        out[..count].copy_from_slice(&self.read.buffer[start..start + count]);
        self.unread.start += count;
        Ok(count)
    }
}

impl Write for IpcStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.pump()?;
        if self.queued.len() + bytes.len() > MAX_QUEUED {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.queued.extend_from_slice(bytes);
        self.pump()?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.pump()
    }
}

impl Drop for IpcStream {
    fn drop(&mut self) {
        let pipe = self.pipe.as_raw_handle();
        for operation in [&mut self.read, &mut self.write] {
            if operation.pending {
                // SAFETY: Cancels only this operation, then the wait below
                // ensures the kernel is done with its memory.
                unsafe { CancelIoEx(pipe, &*operation.state) };
                let _ = operation.finished(pipe, true);
            }
        }
    }
}

/// An unguessable pipe name, and a private directory removed on drop.
pub struct Endpoint {
    dir: tempfile::TempDir,
    path: PathBuf,
}

impl Endpoint {
    pub fn new() -> io::Result<Self> {
        let mut random = [0u8; 16];
        // SAFETY: The system RNG fills exactly the supplied buffer.
        let status = unsafe {
            BCryptGenRandom(
                null_mut(),
                random.as_mut_ptr(),
                random.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(io::Error::other("cannot create a random pipe name"));
        }
        let path = format!(r"\\.\pipe\groovy-cli-{:032x}", u128::from_le_bytes(random));
        Ok(Self {
            // The per-user temporary directory is private by inherited ACL.
            dir: tempfile::tempdir()?,
            path: path.into(),
        })
    }

    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Connects a nonblocking stream; fails until the server is listening, or
    /// if the server is not in the child's process tree.
    pub fn connect(&self, process: &Process) -> io::Result<IpcStream> {
        let stream = IpcStream::open(&self.path)?;
        let mut server = 0;
        // SAFETY: The pipe handle is open and server is writable.
        check(unsafe { GetNamedPipeServerProcessId(stream.pipe.as_raw_handle(), &mut server) })?;
        if !process.owns(server)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(stream)
    }
}

// Process tree.

pub struct Process {
    child: Child,
    // Closing the last handle, even by a crash, kills every process in the job.
    job: Option<OwnedHandle>,
}

fn kill_on_close_job() -> io::Result<OwnedHandle> {
    // SAFETY: An unnamed job with a non-inheritable handle.
    let job = owned(unsafe { CreateJobObjectW(null(), null()) })?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The pointer and size describe the matching information class.
    check(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast::<c_void>(),
            size_of_val(&limits) as u32,
        )
    })?;
    Ok(job)
}

fn active_processes(job: &OwnedHandle) -> io::Result<u32> {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    // SAFETY: The pointer and size describe the matching information class.
    check(unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicAccountingInformation,
            (&raw mut info).cast::<c_void>(),
            size_of_val(&info) as u32,
            null_mut(),
        )
    })?;
    Ok(info.ActiveProcesses)
}

// std does not expose the main thread of a suspended child, so find it.
fn resume(process_id: u32) -> io::Result<()> {
    // SAFETY: A thread snapshot; the handle is owned below.
    let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut resumed = false;
    // SAFETY: entry is initialized with its size, as the API requires.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while more != 0 {
        if entry.th32OwnerProcessID == process_id {
            // SAFETY: Opens the listed thread only to resume it.
            let thread =
                owned(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) })?;
            // SAFETY: The handle has suspend/resume access.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            resumed = true;
        }
        // SAFETY: Same snapshot and entry as above.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other("cannot resume mpv"))
    }
}

impl Process {
    /// Starts the child inside its own job before it can run any code, with a
    /// hidden console so no window appears and no Ctrl-C reaches it.
    pub fn spawn(mut command: Command) -> io::Result<Self> {
        let job = kill_on_close_job()?;
        let mut child = command
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            .spawn()?;
        drop(command); // Close the parent's copies of passed files.
        // SAFETY: Both handles are open.
        let started =
            check(unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) })
                .and_then(|()| resume(child.id()));
        if let Err(error) = started {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self {
            child,
            job: Some(job),
        })
    }

    pub fn exited(&self) -> io::Result<bool> {
        // SAFETY: The child handle stays open as long as the Child.
        match unsafe { WaitForSingleObject(self.child.as_raw_handle(), 0) } {
            WAIT_FAILED => Err(io::Error::last_os_error()),
            state => Ok(state == WAIT_OBJECT_0),
        }
    }

    fn owns(&self, process_id: u32) -> io::Result<bool> {
        let Some(job) = &self.job else {
            return Ok(false);
        };
        // SAFETY: Query-only access; the handle is owned below.
        let process =
            owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) })?;
        let mut inside = 0;
        // SAFETY: Both handles are open and inside is writable.
        check(unsafe {
            IsProcessInJob(process.as_raw_handle(), job.as_raw_handle(), &mut inside)
        })?;
        Ok(inside != 0)
    }

    /// How the child ended, once stopped.
    pub fn status(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    pub fn stop(&mut self) -> io::Result<()> {
        let Some(job) = self.job.take() else {
            return Ok(());
        };
        // SAFETY: The job handle is open. Dropping it later is a second guard.
        check(unsafe { TerminateJobObject(job.as_raw_handle(), 1) })?;
        let deadline = Instant::now() + Duration::from_millis(500);
        while self.child.try_wait()?.is_none() || active_processes(&job)? != 0 {
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "mpv did not exit"));
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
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
    use std::process::Stdio;
    use windows_sys::Win32::{
        Storage::FileSystem::PIPE_ACCESS_DUPLEX,
        System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_TYPE_BYTE},
    };

    fn system(program: &str) -> Command {
        let mut command = Command::new(find_program(program).unwrap());
        command.stdout(Stdio::null()).stderr(Stdio::null());
        command
    }

    #[test]
    fn stop_kills_the_whole_tree() {
        let mut command = system("cmd.exe");
        command.args(["/d", "/c", "ping -n 30 127.0.0.1"]);
        let mut process = Process::spawn(command).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while active_processes(process.job.as_ref().unwrap()).unwrap() < 2 {
            assert!(Instant::now() < deadline, "grandchild did not start");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!process.exited().unwrap());
        assert!(process.owns(process.child.id()).unwrap());
        assert!(!process.owns(std::process::id()).unwrap());
        process.stop().unwrap(); // Waits for the job to empty.
        assert!(process.exited().unwrap());
        process.stop().unwrap();
    }

    #[test]
    fn pipe_reads_and_writes_never_block_each_other() {
        let endpoint = Endpoint::new().unwrap();
        assert_ne!(endpoint.path(), Endpoint::new().unwrap().path());
        let name: Vec<u16> = endpoint
            .path()
            .to_str()
            .unwrap()
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: A terminated name and default security for a test server.
        let server = owned(unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE,
                1,
                64,
                64,
                0,
                null(),
            )
        })
        .unwrap();
        let mut client = IpcStream::open(endpoint.path()).unwrap();
        // The client connected first, so this reports "already connected".
        // SAFETY: A synchronous server handle without overlapped state.
        unsafe { ConnectNamedPipe(server.as_raw_handle(), null_mut()) };
        let mut server = File::from(server);
        let mut byte = [0; 16];
        assert_eq!(
            client.read(&mut byte).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        // Larger than the pipe buffer, with a read pending and nobody reading.
        client.write_all(&[b'a'; 10_000]).unwrap();
        client.write_all(b"end").unwrap();
        let reader = thread::spawn(move || {
            let mut received = vec![0; 10_003];
            server.read_exact(&mut received).unwrap();
            server.write_all(b"reply").unwrap();
            (received, server)
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let count = loop {
            match client.read(&mut byte) {
                Ok(count) => break count,
                Err(error) => assert_eq!(error.kind(), io::ErrorKind::WouldBlock),
            }
            assert!(Instant::now() < deadline, "no reply");
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(&byte[..count], b"reply");
        let (received, server) = reader.join().unwrap();
        assert!(received.ends_with(b"aend"));
        drop(server);
        assert_eq!(client.read(&mut byte).unwrap(), 0);
    }

    #[test]
    fn open_files_cannot_be_swapped_and_keep_their_offset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp3");
        std::fs::write(&path, b"0123456789").unwrap();
        let mut file = open_file(&path).unwrap();
        let mut start = [0; 4];
        read_start(&file, &mut start).unwrap();
        assert_eq!(&start, b"0123");
        assert_eq!(file.stream_position().unwrap(), 0);
        assert!(std::fs::write(&path, b"x").is_err());
        assert!(std::fs::remove_file(&path).is_err());
        assert!(std::fs::rename(&path, dir.path().join("b.mp3")).is_err());
        let url = final_path(&file).unwrap();
        assert!(url.ends_with(r"\a.mp3") && !url.starts_with(r"\\?\"));
        assert!(open_file(Path::new("NUL")).is_err());
    }

    #[test]
    fn programs_come_only_from_absolute_path_entries() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tool.exe"), b"").unwrap();
        let paths = std::env::join_paths([Path::new("."), dir.path()]).unwrap();
        assert_eq!(
            find_in(&paths, "tool.exe"),
            Some(dir.path().join("tool.exe"))
        );
        assert_eq!(find_in(OsStr::new(".;;"), "Cargo.toml"), None);
    }
}
