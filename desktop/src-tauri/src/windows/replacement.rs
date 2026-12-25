//! A file of the person gives its place to a newer version from Drive.
//!
//! Windows cannot exchange two files in one step. So the old one goes aside into the
//! private folder of the download, and then the new one gets the place. All the time
//! the old one is open, and nobody else can write, rename or delete it. Its content
//! is the one that was last synced, so Drive has it among the versions of the file.
//!
//! When the app is stopped between the two renames, the place is empty. The next pass
//! begins with `put_back`, before it asks Drive or looks for what was deleted here. An
//! old file is removed only when its item has a body at its place again.

use shellx_drive_desktop_core::{
    validate_local_relative, LocalIssueKind, LocalPathIssue, PAYLOAD, SET_ASIDE as OLD,
};
use windows_sys::Win32::{
    Foundation::GENERIC_READ,
    Storage::FileSystem::{DELETE, FILE_READ_ATTRIBUTES, FILE_SHARE_READ},
};

use serde::Deserialize;

use super::{handle_relative_file::rename_open_file_at, pair_root_identity::directory_identity, *};

/// The note in the private folder of a download, see `Place`.
const PLACE: &str = "place";

pub(super) enum Replaced {
    Done,
    /// The new one could not come in, and the old one could not go back.
    OldOneIsAside,
}

/// An ordinary file that nobody else can write, rename or delete while this is held.
pub(super) struct FrozenFile {
    file: fs::File,
    folder: FolderOf,
}

impl FrozenFile {
    /// Fails when another program has the file open and does not permit all that.
    pub(super) fn open(root: &Path, item: &Path) -> CoreResult<Self> {
        let folder = FolderOf::open(root, item, false)?;
        let path = local_target(root, item)?;
        let rights = GENERIC_READ | DELETE | FILE_READ_ATTRIBUTES;
        let file = open_file(&path, rights, FILE_SHARE_READ).map_err(about(item))?;
        Ok(Self { file, folder })
    }
}

/// The app works beside the folder of the location. On another disk nothing could be
/// renamed from there.
pub(super) fn require_one_disk(batch: &Path, folders: &[fs::File]) -> CoreResult<()> {
    let batch = directory_identity(&open_checked_rename_directory(batch)?)?;
    let folder = folders.last().map(directory_identity).transpose()?;
    if folder.is_some_and(|folder| folder.volume_serial == batch.volume_serial) {
        return Ok(());
    }
    Err(DesktopError::UnsafePath(
        "private staging and the selected Drive folder are on different filesystems".to_string(),
    ))
}

/// Where the old file belongs, for `put_back`.
#[derive(Serialize, Deserialize)]
struct Place {
    item: PathBuf,
    /// Another folder may have its name by then.
    folder: WindowsDirectoryIdentity,
}

pub(super) fn note_place(batch: &Path, item: &Path, folder: &fs::File) -> CoreResult<()> {
    let place = Place {
        item: item.to_path_buf(),
        folder: directory_identity(folder)?,
    };
    let mut note = fs::File::create_new(batch.join(PLACE))?;
    note.write_all(&serde_json::to_vec(&place)?)?;
    Ok(note.sync_all()?)
}

/// The file that is replaced, as it was planned.
pub(super) struct Old<'a> {
    pub root: &'a Path,
    pub place: &'a Path,
    pub planned: &'a DownloadPrecondition,
    pub known: &'a KnownFiles,
}

/// Bring `new` to the place of `old`, which still has to be as planned.
pub(super) fn replace(
    old: Old<'_>,
    new: &fs::File,
    batch: &Path,
    check: impl FnOnce() -> CoreResult<()>,
) -> CoreResult<Replaced> {
    let Old {
        root,
        place,
        planned,
        known,
    } = old;
    let mut old = FrozenFile::open(root, place)?;
    let now = read_file(&mut old.file, place, known)?;
    if !download_precondition_matches(planned, Some(&now)) {
        return Err(DesktopError::ChangedDuringSync);
    }
    let _above = pin_absolute_directory_chain(batch)?;
    let aside = open_checked_rename_target_directory(batch, false)?;
    let (folder, leaf) = (&old.folder.handle, leaf_of(place)?);
    check()?;
    may_stop_here();
    rename_open_file_at(&old.file, &aside, OLD.as_ref(), false)?;
    may_stop_here();
    let Err(error) = rename_open_file_at(new, folder, leaf, false) else {
        may_stop_here();
        // On a network drive a file that is only for reading could not be removed.
        make_writable(&batch.join(OLD)).ok();
        return Ok(Replaced::Done);
    };
    match rename_open_file_at(&old.file, folder, leaf, false) {
        Ok(()) => Err(error),
        Err(_) => Ok(Replaced::OldOneIsAside),
    }
}

#[allow(clippy::permissions_set_readonly_false)]
fn make_writable(file: &Path) -> std::io::Result<()> {
    let mut permissions = fs::metadata(file)?.permissions();
    permissions.set_readonly(false);
    fs::set_permissions(file, permissions)
}

/// A test stops the program at one of these.
fn may_stop_here() {
    #[cfg(test)]
    story_tests::kill_point();
}

/// Before a pass or an answer, also while the server cannot be reached.
pub(super) fn put_back(state: &DesktopState) {
    for pair in state.pairs() {
        let root = &pair.local_root;
        // Only when the folder is still the one of this location.
        if !files_aside(root).is_empty() && guard_configured_pair_roots(state, root).is_ok() {
            put_back_in(root);
        }
    }
}

/// Give the files their places again that interrupted passes have put aside. Returns
/// those that wait: they are not where they belong, and nobody may take them for deleted.
pub(super) fn put_back_in(root: &Path) -> Vec<LocalPathIssue> {
    let mut waiting = Vec::new();
    for (_, batch) in files_aside(root) {
        // Without a note that can be read nothing says where it belongs. It stays.
        let Ok(Aside::Waits(path, error)) = put_back_from(&batch, root) else {
            continue;
        };
        let (kind, reason) = match error {
            DesktopError::Io(error) if error.kind() == std::io::ErrorKind::PermissionDenied => (
                LocalIssueKind::NoAccess,
                "this account may not put it back to its place",
            ),
            _ => (LocalIssueKind::Open, "it is open in another program"),
        };
        waiting.push(LocalPathIssue {
            path,
            reason: reason.to_string(),
            kind,
            is_file: true,
            size_bytes: None,
            content_hash: None,
        });
    }
    waiting
}

/// See `LocalSide`.
pub(super) fn tell_what_has_no_place(root: &Path, mut tell: impl FnMut(&Path, &Path) -> bool) {
    for (area, batch) in files_aside(root) {
        if let Ok(Aside::HasNoPlace(item)) = put_back_from(&batch, root) {
            if tell(&item, &batch) {
                // Otherwise it is told once more.
                area.retain_batch(&batch).ok();
            }
        }
    }
}

/// The private folders in which a file waits for its place.
fn files_aside(root: &Path) -> Vec<(OwnedStagingRoot, PathBuf)> {
    let staging = download_staging_root(root).ok().filter(|it| it.exists());
    let area = staging.and_then(|it| initialize_owned_staging_root(root, &it, "download").ok());
    let Some(area) = area else {
        return Vec::new();
    };
    let batches = area.batches_with_a_file_aside().unwrap_or_default();
    batches
        .into_iter()
        .map(|batch| (area.clone(), batch))
        .collect()
}

/// What becomes of an old file.
enum Aside {
    /// Its item has a body at its place, this one or another one that somebody has made
    /// there since. Then this one is removed with everything else that such a pass has
    /// left, after Drive has answered.
    Done,
    /// It is tried again.
    Waits(PathBuf, DesktopError),
    /// Its folder is not in the location any more, or something that is no file has its
    /// name.
    HasNoPlace(PathBuf),
}

fn put_back_from(batch: &Path, root: &Path) -> CoreResult<Aside> {
    let _above = pin_absolute_directory_chain(batch)?;
    let note: Place = serde_json::from_slice(&fs::read(batch.join(PLACE))?)?;
    validate_local_relative(&note.item)?;
    let place = match folder_now(root, &note) {
        Ok(Some(folder)) => folder.join(leaf_of(&note.item)?),
        Ok(None) => return Ok(Aside::HasNoPlace(note.item)),
        Err(error) => return Ok(Aside::Waits(note.item, error)),
    };
    let back = match fs::symlink_metadata(root.join(&place)) {
        Ok(there) if !there.is_file() => return Ok(Aside::HasNoPlace(place)),
        Ok(_) => {
            // Without the new one the old one may go. If this fails, the next pass looks
            // at it again.
            make_writable(&batch.join(OLD)).ok();
            fs::remove_file(batch.join(PAYLOAD)).ok();
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bring_back(batch, root, &place, &note.folder)
        }
        Err(error) => Err(DesktopError::Io(error)),
    };
    Ok(match back {
        Ok(()) => Aside::Done,
        Err(error) => Aside::Waits(place, error),
    })
}

fn bring_back(
    batch: &Path,
    root: &Path,
    place: &Path,
    folder_then: &WindowsDirectoryIdentity,
) -> CoreResult<()> {
    let rights = DELETE | FILE_READ_ATTRIBUTES;
    let old = open_file(&batch.join(OLD), rights, FILE_SHARE_READ)?;
    let folder = FolderOf::open(root, place, false)?;
    if directory_identity(&folder.handle)? != *folder_then {
        return Err(DesktopError::ChangedDuringSync);
    }
    rename_open_file_at(&old, &folder.handle, leaf_of(place)?, false)
}

/// Where the folder of the old file is now: somebody may have renamed or moved it. None
/// when it is not in the location any more.
fn folder_now(root: &Path, note: &Place) -> CoreResult<Option<PathBuf>> {
    let is_it = |folder: &Path| -> CoreResult<bool> {
        let identity = match folder.as_os_str().is_empty() {
            true => directory_identity(&open_checked_rename_directory(root)?),
            false => capture_directory_identity(root, folder),
        };
        Ok(identity? == note.folder)
    };
    let then = note.item.parent().unwrap_or(Path::new(""));
    if is_it(then).unwrap_or(false) {
        return Ok(Some(then.to_path_buf()));
    }
    let mut unread = false;
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let mut look = || -> CoreResult<bool> {
            if is_it(&folder)? {
                return Ok(true);
            }
            for entry in fs::read_dir(root.join(&folder))? {
                let entry = entry?;
                // A link is no folder here.
                if entry.file_type()?.is_dir() {
                    folders.push(folder.join(entry.file_name()));
                }
            }
            Ok(false)
        };
        match look() {
            Ok(true) => return Ok(Some(folder)),
            Ok(false) => {}
            Err(_) => unread = true,
        }
    }
    // It may be the one that cannot be read, or be in it.
    match unread {
        true => Err(DesktopError::ChangedDuringSync),
        false => Ok(None),
    }
}

#[cfg(test)]
#[path = "replacement_tests.rs"]
mod tests;
