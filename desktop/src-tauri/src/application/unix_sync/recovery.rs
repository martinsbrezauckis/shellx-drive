//! The private place beside a location for what a person takes out of it.

use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

use chrono::Utc;
use shellx_drive_desktop_core::{ensure_private_staging_directory, SyncPair};

use super::*;

pub(super) fn recovery_destination(
    pair: &SyncPair,
    label: &str,
    relative: Option<&Path>,
) -> CoreResult<PathBuf> {
    let parent = pair.local_root.parent().ok_or_else(|| {
        DesktopError::UnsafePath("the selected Drive root has no recovery parent".to_string())
    })?;
    let recovery_root = parent.join(".shellx-drive-recovery");
    ensure_private_staging_directory(&recovery_root)?;
    let safe_label = label
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
        .collect::<String>();
    for attempt in 0..8_u8 {
        let batch = recovery_root.join(format!(
            "{}-{}-{attempt:02}",
            Utc::now().format("%Y%m%d-%H%M%S%f"),
            if safe_label.is_empty() {
                "review"
            } else {
                &safe_label
            },
        ));
        match fs::DirBuilder::new().mode(0o700).create(&batch) {
            Ok(()) => {
                ensure_private_staging_directory(&batch)?;
                let batch_guard =
                    crate::platform::unix::filesystem::UnixRootGuard::acquire(&batch, None)?;
                let relative = relative.unwrap_or_else(|| Path::new(""));
                if let Some(parent) = relative
                    .parent()
                    .filter(|path| !path.as_os_str().is_empty())
                {
                    batch_guard.ensure_directory(parent)?;
                }
                let destination = if relative.as_os_str().is_empty() {
                    return Err(DesktopError::UnsafePath(
                        "recovery destination requires the paired root leaf".to_string(),
                    ));
                } else {
                    batch.join(relative)
                };
                return Ok(destination);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(DesktopError::Io(error)),
        }
    }
    Err(DesktopError::InvalidState(
        "could not allocate a private recovery destination; local bytes were left in place"
            .to_string(),
    ))
}

/// Remove the folders that `recovery_destination` has made for `item` when nothing
/// came into them. A folder that is not empty stays.
pub(super) fn remove_empty_recovery(recovery: &Path, item: &Path) {
    let made = recovery.ancestors().skip(1);
    for folder in made.take(item.components().count()) {
        if fs::remove_dir(folder).is_err() {
            return;
        }
    }
}

pub(in crate::application) fn rollback_retained_root(
    pair: &SyncPair,
    recovery: &Path,
) -> CoreResult<()> {
    let guard = crate::platform::unix::filesystem::UnixRootGuard::acquire(
        recovery,
        pair.local_root_identity.as_ref(),
    )?;
    guard.move_complete_root_to_recovery(
        &shellx_drive_desktop_core::PairMarker::from(pair),
        &pair.local_root,
        || Ok(()),
    )
}
