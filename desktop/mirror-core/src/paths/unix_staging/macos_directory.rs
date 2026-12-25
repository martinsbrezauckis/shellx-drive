//! Open private directories through pinned, no-follow parent descriptors.

use std::{
    ffi::{CString, OsStr},
    fs,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path},
};

use crate::{DesktopError, Result};

use super::{disk_keeps_nothing_private, is_owner_private, macos_acl};

const DIRECTORY_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW;

fn name(value: &OsStr) -> Result<CString> {
    CString::new(value.as_bytes())
        .map_err(|_| DesktopError::UnsafePath("private staging path contains a NUL".into()))
}

fn from_fd(fd: libc::c_int) -> Result<fs::File> {
    if fd < 0 {
        return Err(DesktopError::Io(std::io::Error::last_os_error()));
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

pub(super) fn open_directory(path: &Path) -> Result<fs::File> {
    let base = if path.is_absolute() { c"/" } else { c"." };
    let mut directory = from_fd(unsafe { libc::open(base.as_ptr(), DIRECTORY_FLAGS) })?;
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(part) => {
                let part = name(part)?;
                directory = from_fd(unsafe {
                    libc::openat(directory.as_raw_fd(), part.as_ptr(), DIRECTORY_FLAGS)
                })?;
            }
            _ => {
                return Err(DesktopError::UnsafePath(
                    "private staging has an unsafe directory component".into(),
                ))
            }
        }
    }
    Ok(directory)
}

pub(in crate::paths) fn validate_private_directory(path: &Path) -> Result<()> {
    super::validate_open_directory(&open_directory(path)?, path)
}

pub(in crate::paths) fn create_private_directory(path: &Path) -> Result<()> {
    let parent_path = path.parent().ok_or_else(|| {
        DesktopError::UnsafePath("private staging directory has no parent".into())
    })?;
    let leaf = name(path.file_name().ok_or_else(|| {
        DesktopError::UnsafePath("private staging directory has no leaf".into())
    })?)?;
    let parent = open_directory(parent_path)?;
    if unsafe { libc::mkdirat(parent.as_raw_fd(), leaf.as_ptr(), 0o700) } != 0 {
        return Err(DesktopError::Io(std::io::Error::last_os_error()));
    }
    let mut created = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            leaf.as_ptr(),
            &mut created,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(DesktopError::Io(std::io::Error::last_os_error()));
    }
    let directory =
        from_fd(unsafe { libc::openat(parent.as_raw_fd(), leaf.as_ptr(), DIRECTORY_FLAGS) })?;
    let before = directory.metadata()?;
    if !is_owner_private(&before) {
        return Err(disk_keeps_nothing_private(path));
    }
    if before.dev() != created.st_dev as u64
        || before.ino() != created.st_ino
        || before.nlink() == 0
    {
        return Err(DesktopError::UnsafePath(
            "new private staging directory changed before protection".into(),
        ));
    }
    ensure_empty(&directory)?;
    // A disk without these entries refuses this.
    macos_acl::clear(&directory).map_err(|_| disk_keeps_nothing_private(path))?;
    let after = directory.metadata()?;
    if (
        before.dev(),
        before.ino(),
        before.uid(),
        before.mode(),
        before.nlink(),
    ) != (
        after.dev(),
        after.ino(),
        after.uid(),
        after.mode(),
        after.nlink(),
    ) {
        return Err(DesktopError::UnsafePath(
            "new private staging directory changed during protection".into(),
        ));
    }
    ensure_empty(&directory)?;
    macos_acl::validate(&directory).map_err(|_| disk_keeps_nothing_private(path))?;
    let current = open_directory(path)?.metadata()?;
    if current.dev() != before.dev() || current.ino() != before.ino() {
        return Err(DesktopError::UnsafePath(
            "new private staging directory path changed during protection".into(),
        ));
    }
    Ok(())
}

fn ensure_empty(directory: &fs::File) -> Result<()> {
    if !super::names_in_folder(directory)?.is_empty() {
        return Err(DesktopError::UnsafePath(
            "new private staging directory is not empty".into(),
        ));
    }
    Ok(())
}
