use super::{NEW, OLD, SETTINGS};
use std::{
    ffi::{CStr, CString},
    fs::{File, Permissions},
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
        },
    },
    path::Path,
};

fn checked(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn open(at: RawFd, name: &CStr, flags: libc::c_int) -> io::Result<File> {
    // SAFETY: name is NUL-terminated; a successful open returns an owned fd.
    let fd = checked(unsafe {
        libc::openat(
            at,
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600_u32,
        )
    })?;
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn directory(at: RawFd, name: &CStr) -> io::Result<File> {
    let dir = open(at, name, libc::O_RDONLY | libc::O_DIRECTORY)?;
    let info = dir.metadata()?;
    // Allow the user's shared group, but never a world-writable directory.
    if info.uid() != unsafe { libc::geteuid() } || info.mode() & 0o002 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir)
}

fn stat(at: RawFd, name: &CStr) -> io::Result<libc::stat> {
    let mut info = MaybeUninit::uninit();
    // SAFETY: the output is initialized on success, and the name is NUL-terminated.
    checked(unsafe {
        libc::fstatat(
            at,
            name.as_ptr(),
            info.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })?;
    Ok(unsafe { info.assume_init() })
}

fn same(at: RawFd, name: &CStr, file: &File) -> bool {
    let Ok(entry) = stat(at, name) else {
        return false;
    };
    let mut opened = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: file is open and fstat initializes the output on success.
    if unsafe { libc::fstat(file.as_raw_fd(), opened.as_mut_ptr()) } != 0 {
        return false;
    }
    let opened = unsafe { opened.assume_init() };
    opened.st_ino == entry.st_ino && opened.st_dev == entry.st_dev
}

fn move_file(old: RawFd, new: RawFd, name: &CStr) -> io::Result<()> {
    if stat(old, name)?.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Ok(());
    }
    let mut source = open(
        old,
        name,
        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY,
    )?;
    if !source.metadata()?.is_file() || !same(old, name, &source) {
        return Ok(());
    }
    let temp = CString::new(format!(
        ".migrate-{}-{}",
        std::process::id(),
        name.to_string_lossy()
    ))?;
    let mut staged = open(new, &temp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
    let publish = (|| -> io::Result<()> {
        staged.set_permissions(Permissions::from_mode(0o600))?;
        io::copy(&mut source, &mut staged)?;
        staged.sync_all()?;
        if !same(new, &temp, &staged) {
            return Err(io::ErrorKind::NotFound.into());
        }
        // SAFETY: the names are NUL-terminated and the directory fds are open.
        // linkat publishes the completed file atomically and never clobbers a name.
        checked(unsafe { libc::linkat(new, temp.as_ptr(), new, name.as_ptr(), 0) })?;
        Ok(())
    })();
    if same(new, &temp, &staged) {
        // SAFETY: same directory fd and name as the exclusive staging open.
        let _ = unsafe { libc::unlinkat(new, temp.as_ptr(), 0) };
    }
    publish?;
    // A group writer could change directory entries. Only remove the source if
    // the installed entry still names the file we copied.
    if same(new, name, &staged) && same(old, name, &source) {
        // SAFETY: removes only the directory entry; never follows a symlink.
        checked(unsafe { libc::unlinkat(old, name.as_ptr(), 0) })?;
    }
    Ok(())
}

pub(super) fn run(base: &Path) -> io::Result<()> {
    let base = CString::new(base.as_os_str().as_bytes())?;
    let base = directory(libc::AT_FDCWD, &base)?;
    let base_fd = base.as_raw_fd();
    let old_name = CString::new(OLD)?;
    let old = directory(base_fd, &old_name)?;
    let new_name = CString::new(NEW)?;
    // SAFETY: the base fd is open and new_name is NUL-terminated.
    let created = checked(unsafe { libc::mkdirat(base_fd, new_name.as_ptr(), 0o700) });
    if let Err(error) = created
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    let new = directory(base_fd, &new_name)?;
    for name in SETTINGS {
        let _ = move_file(old.as_raw_fd(), new.as_raw_fd(), &CString::new(name)?);
    }
    if same(base_fd, &old_name, &old) {
        // SAFETY: directory removal is non-recursive and doesn't follow links.
        checked(unsafe { libc::unlinkat(base_fd, old_name.as_ptr(), libc::AT_REMOVEDIR) })?;
    }
    Ok(())
}
