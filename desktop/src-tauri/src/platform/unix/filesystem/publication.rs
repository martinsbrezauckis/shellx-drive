//! Staged-file publication into a descriptor-bound Unix Drive root.

use std::path::Path;

use shellx_drive_desktop_core::{
    ensure_single_linked_regular_file, validate_private_staging_file, DesktopError,
    Result as CoreResult,
};

use super::{
    descriptor::{
        destination_parent, device_number, ensure_identity, ensure_same_parent, link_at,
        open_absolute_parent, open_regular_file_at, rename_at, rename_noreplace_at, unlink_at,
    },
    UnixRootGuard,
};

pub(super) fn publish_staged_file(
    guard: &UnixRootGuard,
    staged: &Path,
    relative_destination: &Path,
    replace_existing: bool,
) -> CoreResult<()> {
    ensure_identity(guard, "publication")?;
    let (destination_parent, destination_leaf) = destination_parent(guard, relative_destination)?;
    let (staging_parent, staging_leaf) = open_absolute_parent(staged)?;
    let staging = open_regular_file_at(&staging_parent, &staging_leaf)?;
    validate_private_staging_file(&staging)?;
    ensure_single_linked_regular_file(&staging, staged)?;
    if device_number(&staging_parent)? != device_number(&destination_parent)? {
        return Err(DesktopError::UnsafePath(
            "private staging and the selected Drive folder are on different filesystems"
                .to_string(),
        ));
    }
    if replace_existing {
        let existing = open_regular_file_at(&destination_parent, &destination_leaf)?;
        ensure_single_linked_regular_file(&existing, relative_destination)?;
        ensure_same_parent(guard, relative_destination, &destination_parent)?;
        rename_at(
            &staging_parent,
            &staging_leaf,
            &destination_parent,
            &destination_leaf,
        )
    } else {
        ensure_same_parent(guard, relative_destination, &destination_parent)?;
        // One step, so that the file never has two names when the app is stopped.
        let moved = rename_noreplace_at(
            &staging_parent,
            &staging_leaf,
            &destination_parent,
            &destination_leaf,
        );
        if !moved.as_ref().is_err_and(is_not_supported) {
            return moved;
        }
        link_at(
            &staging_parent,
            &staging_leaf,
            &destination_parent,
            &destination_leaf,
        )?;
        unlink_at(&staging_parent, &staging_leaf)
    }
}

/// The disk or the system has no move that never replaces.
fn is_not_supported(error: &DesktopError) -> bool {
    let DesktopError::Io(error) = error else {
        return false;
    };
    let answers = [libc::EINVAL, libc::ENOSYS, libc::ENOTSUP, libc::EOPNOTSUPP];
    error
        .raw_os_error()
        .is_some_and(|code| answers.contains(&code))
}

#[cfg(test)]
#[test]
fn only_a_missing_ability_takes_the_way_with_two_steps() {
    let is = |code| is_not_supported(&DesktopError::Io(std::io::Error::from_raw_os_error(code)));
    assert!([libc::EINVAL, libc::ENOSYS, libc::ENOTSUP]
        .into_iter()
        .all(is));
    // The place is taken, another disk, no right to do it.
    assert!(![libc::EEXIST, libc::EXDEV, libc::EACCES, libc::EPERM]
        .into_iter()
        .any(is));
}
