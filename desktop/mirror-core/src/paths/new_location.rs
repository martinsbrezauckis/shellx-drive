//! Which folders a new location may use.
//!
//! A folder that the app makes is right. One that is already there may have been
//! prepared by another user of the computer: they would keep their rights in it,
//! and what they put there goes to Drive in the name of the person.

use std::{ffi::OsStr, fs, path::Path};

use super::{ensure_not_link, PAIR_MARKER_FILE};
use crate::{DesktopError, Result};

/// What one entry of a list allows or denies somebody else to change, in one
/// place: the folder itself (0), or the folders (1) or files (2) that are made in
/// it later. The bits are those of the system.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
#[derive(Clone, Debug)]
pub(super) struct Entry {
    denied: bool,
    who: Vec<u8>,
    place: usize,
    changes: u64,
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
impl Entry {
    pub(super) fn add(to: &mut Vec<Self>, denied: bool, who: &[u8], changes: u64, at: [bool; 3]) {
        let places = (0..3).filter(|place| changes != 0 && at[*place]);
        to.extend(places.map(|place| Self {
            denied,
            who: who.to_vec(),
            place,
            changes,
        }));
    }

    fn includes(&self, other: &Self) -> bool {
        (self.denied, &self.who, self.place) == (other.denied, &other.who, other.place)
            && other.changes & !self.changes == 0
    }
}

/// `folder` was opened in `above`. It must belong to the person, and it must give
/// nobody else more than `above` gives in everything new. What `above` passes on
/// is the choice of the person who chose the local Drive folder. On Windows both
/// are open with `READ_CONTROL`.
pub fn ensure_folder_for_new_location(
    folder: &fs::File,
    above: &fs::File,
    name: &OsStr,
) -> Result<()> {
    if is_own(folder)? && gives_no_more_than(folder, above)? {
        return Ok(());
    }
    Err(DesktopError::InvalidState(format!(
        "Your local Drive folder already has a folder \u{201c}{}\u{201d} that belongs to another user of this computer or that other users can change. Rename or remove it, then add the location again.",
        name.to_string_lossy()
    )))
}

#[cfg(unix)]
fn is_own(folder: &fs::File) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(folder.metadata()?.uid() == unsafe { libc::geteuid() })
}

/// The app makes its folders with 0700, so no mode gives anybody more. On Linux
/// the group bits also hold the most that an ACL can give in the folder itself.
#[cfg(unix)]
fn gives_no_more_than(folder: &fs::File, above: &fs::File) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    if folder.metadata()?.mode() & 0o022 != 0 {
        return Ok(false);
    }
    #[cfg(target_os = "macos")]
    let no_more = covered(
        &super::unix_staging::acl_entries(folder, false)?,
        &super::unix_staging::acl_entries(above, true)?,
    );
    // The system gives every new folder an exact copy of the list for new items.
    // Without it, the folder can let others change more than with it.
    #[cfg(target_os = "linux")]
    let no_more = default_acl(folder)? == default_acl(above)?;
    Ok(no_more)
}

/// The rights that everything new in this folder gets, as the system stores them.
#[cfg(target_os = "linux")]
fn default_acl(folder: &fs::File) -> Result<Option<Vec<u8>>> {
    use std::os::fd::AsRawFd;
    // No attribute can be larger.
    let mut list = vec![0_u8; 64 * 1024];
    let length = unsafe {
        libc::fgetxattr(
            folder.as_raw_fd(),
            c"system.posix_acl_default".as_ptr(),
            list.as_mut_ptr().cast(),
            list.len(),
        )
    };
    if length < 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENODATA | libc::EOPNOTSUPP) => Ok(None),
            _ => Err(DesktopError::Io(error)),
        };
    }
    list.truncate(length as usize);
    Ok(Some(list))
}

#[cfg(target_os = "windows")]
fn is_own(folder: &fs::File) -> Result<bool> {
    super::private_staging::belongs_to_person_or_system(folder)
}

#[cfg(target_os = "windows")]
fn gives_no_more_than(folder: &fs::File, above: &fs::File) -> Result<bool> {
    Ok(covered(
        &super::private_staging::acl_entries(folder, false)?,
        &super::private_staging::acl_entries(above, true)?,
    ))
}

/// Everything that `given` allows is passed on. The first entry that fits a user
/// decides, so a denial that is passed on is there as well, and no more is
/// allowed before it.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn covered(given: &[Entry], passed_on: &[Entry]) -> bool {
    let allows_no_more = |given: &[Entry], passed_on: &[Entry]| {
        let mut allowed = given.iter().filter(|entry| !entry.denied);
        allowed.all(|entry| passed_on.iter().any(|same| same.includes(entry)))
    };
    let mut denials = passed_on.iter().enumerate().filter(|(_, one)| one.denied);
    allows_no_more(given, passed_on)
        && denials.all(|(before, denial)| {
            given.iter().enumerate().any(|(own_before, own)| {
                own.includes(denial) && allows_no_more(&given[..own_before], &passed_on[..before])
            })
        })
}

/// Requires the setup target to be a real, empty directory. The non-secret
/// marker is permitted only when recovering a previously-created pair.
pub fn ensure_empty_local_root(root: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(root)?;
    if !metadata.is_dir() {
        return Err(DesktopError::UnsafePath(format!(
            "local root is not a directory: {}",
            root.display()
        )));
    }
    ensure_not_link(root)?;
    let entries = fs::read_dir(root)?;
    for entry in entries {
        let entry = entry?;
        if entry.file_name() != OsStr::new(PAIR_MARKER_FILE) {
            return Err(DesktopError::LocalFolderNotEmpty(root.to_path_buf()));
        }
    }
    Ok(())
}

/// The marker in this folder is that of another connection, here or on another
/// computer or account that uses the same disk.
pub fn folder_of_another_connection(folder: &Path) -> DesktopError {
    DesktopError::UnsafePath(format!(
        "pair marker belongs to another Drive location: {}",
        folder.display()
    ))
}

/// The folder itself is the right one.
pub fn folder_without_marker(folder: &Path) -> DesktopError {
    DesktopError::InvalidState(format!(
        "the configured Drive folder marker is missing: {}",
        folder.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERYWHERE: [bool; 3] = [true; 3];
    const HERE: [bool; 3] = [true, false, false];

    fn list(entries: &[(bool, u8, u64, [bool; 3])]) -> Vec<Entry> {
        let mut list = Vec::new();
        for (denied, who, changes, at) in entries {
            Entry::add(&mut list, *denied, &[*who], *changes, *at);
        }
        list
    }

    #[test]
    fn nobody_gets_more_than_the_folder_above_passes_on() {
        let allowed = (false, 1, 0b011, [true, true, false]);
        let above = list(&[allowed]);
        for fine in [
            list(&[]),
            above.clone(),
            list(&[(false, 1, 0b001, HERE), (true, 2, 0b111, EVERYWHERE)]),
            // Reading is not a change.
            list(&[(false, 2, 0, EVERYWHERE)]),
        ] {
            assert!(covered(&fine, &above), "{fine:?}");
        }
        for more in [
            (false, 1, 0b100, HERE),
            (false, 1, 0b001, EVERYWHERE),
            (false, 2, 0b001, HERE),
        ] {
            assert!(!covered(&list(&[allowed, more]), &above), "{more:?}");
        }
    }

    #[test]
    fn a_denial_of_the_folder_above_still_comes_first() {
        let group = (false, 1, 0b11, EVERYWHERE);
        let other_group = (false, 2, 0b11, EVERYWHERE);
        let denial = (true, 3, 0b10, EVERYWHERE);
        // A denial of reading takes no change away.
        let above = list(&[(true, 4, 0, EVERYWHERE), denial, group]);
        assert!(covered(&above, &above));
        assert!(covered(&list(&[denial]), &above));
        for less in [
            list(&[group]),
            list(&[group, denial]),
            list(&[(true, 3, 0b10, HERE), group]),
            list(&[(true, 3, 0b01, EVERYWHERE), group]),
        ] {
            assert!(!covered(&less, &above), "{less:?}");
        }
        // A new folder has the entries in the order of the folder above.
        let unusual = list(&[group, denial, other_group]);
        assert!(covered(&unusual, &unusual));
        assert!(!covered(&list(&[group, other_group, denial]), &unusual));
    }
}
