use super::{NEW, OLD, SETTINGS, is_link};
use std::{
    fs::{self, File},
    io,
    mem::size_of,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo,
    SetFileInformationByHandle,
};

fn open(path: &Path, directory: bool, delete: bool) -> io::Result<File> {
    let access = FILE_GENERIC_READ | if delete { DELETE } else { 0 };
    let flags = FILE_FLAG_OPEN_REPARSE_POINT
        | if directory {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            0
        };
    let file = File::options()
        .access_mode(access)
        // Hold directories in place, and prevent writes to a source being copied.
        .share_mode(FILE_SHARE_READ | if directory { FILE_SHARE_WRITE } else { 0 })
        .custom_flags(flags)
        .open(path)?;
    let info = file.metadata()?;
    if !is_link(&info)
        && if directory {
            info.is_dir()
        } else {
            info.is_file()
        }
    {
        Ok(file)
    } else {
        Err(io::ErrorKind::InvalidInput.into())
    }
}

// Mark this exact object for removal on close, not whatever its name now points
// to. Windows rejects this for a nonempty directory.
fn remove(file: File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the handle is open and the input buffer matches the info class.
    let result = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn move_file(old: &Path, new: &Path, name: &str) -> io::Result<()> {
    let mut source = open(&old.join(name), false, true)?;
    // The temp file inherits the destination directory's ACL.
    let mut staged = tempfile::Builder::new()
        .prefix(".migrate-")
        .tempfile_in(new)?;
    io::copy(&mut source, &mut staged)?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(new.join(name))?;
    remove(source)
}

pub(super) fn run(base: &Path) -> io::Result<()> {
    let _base = open(base, true, false)?;
    let old_path = base.join(OLD);
    let old = open(&old_path, true, true)?;
    let new_path = base.join(NEW);
    if let Err(error) = fs::create_dir(&new_path)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    let _new = open(&new_path, true, false)?;
    for name in SETTINGS {
        let _ = move_file(&old_path, &new_path, name);
    }
    remove(old)
}
