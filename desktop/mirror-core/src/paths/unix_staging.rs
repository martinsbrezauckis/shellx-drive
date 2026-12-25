//! Owner-private staging validation for macOS and Linux.

use std::{
    ffi::{CStr, OsStr, OsString},
    fs,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    path::Path,
};

use super::{disk_keeps_nothing_private, open_to_others};
use crate::{DesktopError, Result};

#[cfg(target_os = "macos")]
mod macos_acl;
#[cfg(target_os = "macos")]
mod macos_directory;

#[cfg(not(target_os = "macos"))]
pub(super) fn create_private_directory(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    fs::DirBuilder::new().mode(0o700).create(path)?;
    validate_private_directory(path).map_err(|_| disk_keeps_nothing_private(path))
}

#[cfg(target_os = "macos")]
pub(super) use macos_directory::{create_private_directory, validate_private_directory};

#[cfg(not(target_os = "macos"))]
pub(super) fn validate_private_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || !is_owner_private(&metadata) {
        return Err(open_to_others(path));
    }
    Ok(())
}

/// The same for a folder that is open.
pub(super) fn validate_open_directory(folder: &fs::File, path: &Path) -> Result<()> {
    let metadata = folder.metadata()?;
    if !metadata.is_dir() || !is_owner_private(&metadata) {
        return Err(open_to_others(path));
    }
    #[cfg(target_os = "macos")]
    macos_acl::validate(folder).map_err(|error| match error {
        DesktopError::UnsafePath(_) => open_to_others(path),
        error => error,
    })?;
    Ok(())
}

/// What is in exactly this open folder, whatever its path leads to by now.
pub fn names_in_folder(folder: &fs::File) -> Result<Vec<OsString>> {
    #[cfg(target_os = "linux")]
    let last_error = unsafe { libc::__errno_location() };
    #[cfg(target_os = "macos")]
    let last_error = unsafe { libc::__error() };
    let failed = || DesktopError::Io(std::io::Error::last_os_error());
    // The stream closes its own descriptor. A duplicate would share the position with
    // every earlier reading.
    let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY;
    let own = unsafe { libc::openat(folder.as_raw_fd(), c".".as_ptr(), flags) };
    if own < 0 {
        return Err(failed());
    }
    let stream = unsafe { libc::fdopendir(own) };
    if stream.is_null() {
        let error = failed();
        unsafe { libc::close(own) };
        return Err(error);
    }
    let mut names = Vec::new();
    let result = loop {
        // Nothing but this number tells the end from a failure.
        unsafe { *last_error = 0 };
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break match unsafe { *last_error } {
                0 => Ok(names),
                _ => Err(failed()),
            };
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            names.push(OsStr::from_bytes(name).to_os_string());
        }
    };
    unsafe { libc::closedir(stream) };
    result
}

pub(super) fn validate_private_file(file: &fs::File) -> Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || !is_owner_private(&metadata) {
        return Err(DesktopError::UnsafePath(
            "others may open a private file".to_string(),
        ));
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(DesktopError::UnsafePath(
                "private staging file has another name".into(),
            ));
        }
        macos_acl::validate(file)?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) use macos_acl::{acl_entries, protect_new_private_file};

fn is_owner_private(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;

    metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0
}
