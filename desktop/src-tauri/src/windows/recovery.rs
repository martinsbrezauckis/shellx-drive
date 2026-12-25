//! Where a person finds what an answer took out of a location: a private folder
//! beside it. The app never looks into what is there already.

use super::{pair_root_identity::verify_expected_identity, *};

/// A new empty folder for one answer.
pub(super) fn new_place(root: &Path, question: &str) -> CoreResult<PathBuf> {
    let parent = root.parent().ok_or_else(|| {
        DesktopError::UnsafePath("the selected Drive root has no recovery parent".to_string())
    })?;
    let recovery = parent.join(".shellx-drive-recovery");
    ensure_private_staging_directory(&recovery)?;
    let label = question
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '-');
    let label = label.collect::<String>();
    // The time to the nanosecond: two answers never get the same folder.
    let place = recovery.join(format!("{}-{label}", Utc::now().format("%Y%m%d-%H%M%S%f")));
    if fs::symlink_metadata(&place).is_ok() {
        return Err(DesktopError::ChangedDuringSync);
    }
    ensure_private_staging_directory(&place)?;
    Ok(place)
}

/// Nothing came into it. A folder with something in it is never removed.
pub(super) fn remove_empty(recovery: &Path, place: &Path) {
    for folder in recovery.join(place).ancestors().skip(1) {
        if folder.starts_with(recovery) {
            fs::remove_dir(folder).ok();
        }
    }
}

/// The whole folder of a location goes. A link in it goes along and is not followed.
pub(super) fn move_retained_root(pair: &SyncPair) -> CoreResult<PathBuf> {
    // Nobody looks for a file of the person beside it any more after that.
    if let Some(waits) = replacement::put_back_in(&pair.local_root).pop() {
        return Err(DesktopError::InUse(waits.path));
    }
    let (parent, leaf) = parent_and_leaf(&pair.local_root)?;
    let place = new_place(&pair.local_root, "retained-root")?;
    let moved = (|| {
        let _above = pin_absolute_directory_chain(&place)?;
        move_entry(parent, leaf, &place, leaf, || {
            require_location(pair, parent, leaf)
        })
    })();
    if moved.is_err() {
        remove_empty(&place, leaf);
    }
    moved.map(|()| place.join(leaf))
}

/// The state could not be saved without the location. Its folder goes back, so that
/// the next try begins from the same.
pub(in crate::application) fn rollback_retained_root(
    pair: &SyncPair,
    place: &Path,
) -> CoreResult<()> {
    let (parent, leaf) = parent_and_leaf(&pair.local_root)?;
    let (recovery, _) = parent_and_leaf(place)?;
    move_entry(recovery, leaf, parent, leaf, || {
        require_location(pair, recovery, leaf)
    })
}

/// This is the folder of the location. The marker alone is no proof, it can be copied.
/// The folder is open for the rename, so no other one can take its path meanwhile.
fn require_location(pair: &SyncPair, parent: &Path, leaf: &Path) -> CoreResult<()> {
    let folder = parent.join(leaf);
    let identity = capture_directory_identity(parent, leaf)?;
    verify_expected_identity(&folder, &identity, pair.local_root_identity.as_ref())?;
    pair_marker::require_exact(&folder, &PairMarker::from(pair))
}

fn parent_and_leaf(root: &Path) -> CoreResult<(&Path, &Path)> {
    let leaf = root.file_name().map(Path::new);
    root.parent().zip(leaf).ok_or_else(|| {
        DesktopError::UnsafePath("the selected Drive root has no recovery parent".to_string())
    })
}
