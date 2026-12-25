//! What the app leaves in a local Drive folder, and how it goes away again.
//!
//! Only folders that the app makes are looked at, by name. Each one is opened, checked
//! and removed through that handle, and only when nothing is left in it: the system
//! itself refuses to remove a folder with something in it. Nothing here follows a
//! link, and nothing removes a folder together with what is in it.

#[cfg(unix)]
use std::collections::BTreeMap;
use std::{ffi::OsString, io::Read};

use super::*;
use crate::{
    sync_roots::{OWN_FOLDER, SHARED_FOLDER},
    DisconnectMarkerCleanup,
};

/// What a review moved out of the way is kept in here, beside the location.
const RECOVERY_DIR: &str = ".shellx-drive-recovery";
const TRANSFER_DIRS: [(&str, &str); 3] = [
    (DOWNLOAD_STAGING_DIR, "download"),
    (UPLOAD_STAGING_DIR, "upload"),
    (RESTORE_STAGING_DIR, "restore"),
];

#[derive(Clone, Copy)]
enum Kind {
    /// For the transfers of one location.
    Transfers,
    Recovery,
    /// A location, or a folder above it that the app made for it.
    Location,
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// The folder that the person chose.
    Chosen,
    /// `Shared with me`, which has a folder for each owner.
    Shared,
    Owner,
}

/// Finder leaves this file in folders that the person looked into. It is not the
/// app's to remove, and it is never synced, so a folder with only this is empty.
pub fn is_finder_file(name: &OsStr) -> bool {
    cfg!(target_os = "macos") && name == ".DS_Store"
}

/// A folder that is chosen for a server has to be empty, apart from what an earlier
/// connection left in it. Nothing is changed.
pub fn ensure_only_leftovers(base: &Path) -> Result<()> {
    leftovers(base).map(|_| ())
}

/// The same, and what was left goes away. The caller made sure that no other
/// connection uses this folder. What cannot go is hidden and private, or empty, and
/// every new location is still checked by itself.
pub fn remove_leftovers(base: &Path) -> Result<()> {
    for (path, kind) in leftovers(base)? {
        let _ = remove(&path, kind);
    }
    Ok(())
}

/// For a location that is no longer used: everything that the app made for it goes,
/// and of the folders only the empty ones. `remove_marker` says whether the exact
/// folder of the location is there.
///
/// There is no error to return. Drive has signed out by then, or uses another folder
/// already, and nothing that is in this one may stop that. What cannot go stays.
pub fn remove_location(
    location: &DisconnectMarkerCleanup,
    remove_marker: impl FnOnce() -> Result<bool>,
) {
    let folder = &location.local_root;
    #[cfg(unix)]
    remove_second_names(folder);
    // The marker goes after them: it may be all that tells the exact folder when an
    // interrupted removal goes on.
    remove_transfer_folders(folder);
    let is_there = remove_marker().unwrap_or(false);
    let is_gone = fs::symlink_metadata(folder)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    if let Some(base) = location.base.as_deref().filter(|_| is_there || is_gone) {
        remove_empty_folders(folder, base);
    }
}

/// The folders that the app made for this location, from there up to the one that the
/// person chose, as far as they are empty.
pub fn remove_empty_folders(location: &Path, base: &Path) {
    let above = location.ancestors();
    for path in above.take_while(|path| *path != base && path.starts_with(base)) {
        match remove(path, Kind::Location) {
            Err(DesktopError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => break,
            Ok(()) => {}
        }
    }
}

/// Up to 0.1.17 a new file got its name in the location before it lost the one in the
/// transfer folder. When the app was stopped in between, it has both, and a file with
/// two names stops the sync. The name that the app gave goes, and only when the same
/// file is in the location: the person's name for it stays. Says how many went.
#[cfg(unix)]
pub fn remove_second_names(location: &Path) -> usize {
    use std::os::unix::fs::MetadataExt;
    let mut payloads = downloads_with_two_names(location).unwrap_or_default();
    let mut removed = 0;
    let mut files = WalkDir::new(location).into_iter().filter_map(|it| it.ok());
    while !payloads.is_empty() {
        let Some(file) = files.next() else { break };
        let Some(metadata) = file.metadata().ok().filter(|it| it.is_file()) else {
            continue;
        };
        if let Some((batch, payload)) = payloads.remove(&(metadata.dev(), metadata.ino())) {
            removed += usize::from(batch.remove(PAYLOAD.as_ref(), payload, false).is_ok());
        }
    }
    removed
}

/// By the number of the file: its transfer, and the open file.
#[cfg(unix)]
type Downloads = BTreeMap<(u64, u64), (Open, fs::File)>;

#[cfg(unix)]
fn downloads_with_two_names(location: &Path) -> Result<Downloads> {
    use std::os::unix::fs::MetadataExt;
    let folder = Open::at(&download_staging_root(location)?)?;
    let mut found = Downloads::new();
    if let Some(area) = transfer_area(&folder)? {
        for name in folder.names()? {
            if let Ok((batch, payload)) = plain_download(&folder, &area, &name) {
                let metadata = payload.metadata()?;
                if metadata.is_file() && metadata.nlink() == 2 {
                    found.insert((metadata.dev(), metadata.ino()), (batch, payload));
                }
            }
        }
    }
    Ok(found)
}

/// With anything else in it, a transfer may hold bytes of the person.
#[cfg(unix)]
fn plain_download(
    folder: &Open,
    area: &OwnedStagingRoot,
    name: &OsStr,
) -> Result<(Open, fs::File)> {
    let batch = folder.folder(name, false)?;
    batch.is_private()?;
    let marker = area.batch_marker(&name.to_string_lossy());
    if batch.names()? != [STAGING_BATCH_MARKER, PAYLOAD]
        || batch.text(STAGING_BATCH_MARKER)? != marker
    {
        return Err(DesktopError::LocalFolderNotEmpty(batch.path));
    }
    let payload = batch.item(PAYLOAD.as_ref(), false, false)?;
    Ok((batch, payload))
}

fn remove_transfer_folders(location: &Path) {
    let (Some(parent), Some(name)) = (location.parent(), location.file_name()) else {
        return;
    };
    // The location itself may be gone.
    let binding = staging_pair_binding(location)
        .or_else(|_| Ok::<_, DesktopError>(path_binding(&fs::canonicalize(parent)?.join(name))));
    if let Ok(binding) = binding {
        let namespace = &binding[..STAGING_NAMESPACE_HEX_CHARS];
        for (dir, _) in TRANSFER_DIRS {
            let path = parent.join(format!("{dir}-{namespace}"));
            let _ = remove(&path, Kind::Transfers);
        }
    }
    let _ = remove(&parent.join(RECOVERY_DIR), Kind::Recovery);
}

/// Everything in the folder, from the inside out, if the app left all of it.
fn leftovers(base: &Path) -> Result<Vec<(PathBuf, Kind)>> {
    ensure_not_link(base)?;
    if !fs::symlink_metadata(base)?.is_dir() {
        return Err(DesktopError::UnsafePath(format!(
            "local root is not a directory: {}",
            base.display()
        )));
    }
    let mut found = Vec::new();
    look_in(&Open::at(base)?, Place::Chosen, &mut found)?;
    Ok(found)
}

fn look_in(folder: &Open, place: Place, found: &mut Vec<(PathBuf, Kind)>) -> Result<()> {
    let not_empty = || DesktopError::LocalFolderNotEmpty(folder.path.clone());
    let mut folders = Vec::new();
    // The locations beside these transfer folders.
    let mut locations = Vec::new();
    for name in folder.names()? {
        let path = folder.path.join(&name);
        if transfer_folder(&name).is_some() {
            let area = folder
                .folder(&name, false)
                .and_then(|it| transfer_area(&it));
            locations.extend(area.map_err(|_| not_empty())?.map(|area| area.binding));
            found.push((path, Kind::Transfers));
        } else if name == RECOVERY_DIR {
            let private = folder.folder(&name, false).and_then(|it| it.is_private());
            private.map_err(|_| not_empty())?;
            found.push((path, Kind::Recovery));
        } else if !is_finder_file(&name) && !(place == Place::Chosen && name == PAIR_MARKER_FILE) {
            folders.push(name);
        }
    }
    for name in folders {
        let path = folder.path.join(&name);
        let below = match place {
            Place::Chosen if name == SHARED_FOLDER => Some(Place::Shared),
            Place::Shared => Some(Place::Owner),
            _ => None,
        };
        // Below an owner the name can be any. That it is empty is asked below.
        let is_location = place == Place::Owner
            || (place == Place::Chosen && name == OWN_FOLDER)
            || staging_pair_binding(&path).is_ok_and(|binding| locations.contains(&binding));
        if below.is_none() && !is_location {
            return Err(not_empty());
        }
        // It may be a file, or a link.
        let made = folder.folder(&name, false).map_err(|_| not_empty())?;
        ensure_folder_for_new_location(&made.handle, &folder.handle, &name)?;
        match below {
            Some(below) => look_in(&made, below, found)?,
            None => ensure_nothing_in(&made)?,
        }
        found.push((path, Kind::Location));
    }
    Ok(())
}

fn ensure_nothing_in(location: &Open) -> Result<()> {
    let mut names = location.names()?;
    names.retain(|name| !is_finder_file(name));
    if names.iter().any(|name| name == PAIR_MARKER_FILE) {
        return Err(folder_of_another_connection(&location.path));
    }
    if !names.is_empty() {
        return Err(DesktopError::LocalFolderNotEmpty(location.path.clone()));
    }
    Ok(())
}

/// What the name of a transfer folder says: the kind, and the start of the binding.
fn transfer_folder(name: &OsStr) -> Option<(&'static str, &str)> {
    let name = name.to_str()?;
    TRANSFER_DIRS.iter().find_map(|(dir, kind)| {
        let namespace = name.strip_prefix(dir)?.strip_prefix('-')?;
        let is_whole = namespace.len() == STAGING_NAMESPACE_HEX_CHARS && is_hex(namespace);
        is_whole.then_some((*kind, namespace))
    })
}

fn is_hex(text: &str) -> bool {
    text.bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The marker of a folder in which nothing else is, when it is only a part of one: the
/// app or the computer stopped when the folder was made. None: not even that is there.
/// After a power cut a file can also have its length and zeros where the rest was.
fn part_of_marker(
    folder: &Open,
    name: &str,
    is_part: impl Fn(&str) -> bool,
    to_remove: bool,
) -> Result<Option<fs::File>> {
    let names = folder.names()?;
    if names.is_empty() {
        return Ok(None);
    }
    let marker = folder.file(name.as_ref(), to_remove)?;
    let mut text = String::new();
    (&marker).take(1024).read_to_string(&mut text)?;
    if names != [name] || !is_part(text.trim_end_matches('\0')) {
        return Err(DesktopError::LocalFolderNotEmpty(folder.path.clone()));
    }
    Ok(Some(marker))
}

/// Takes it away. It is read through the same handle right before that, because another
/// copy of the app could be writing it.
fn remove_part_of_marker(folder: &Open, name: &str, is_part: impl Fn(&str) -> bool) -> Result<()> {
    match part_of_marker(folder, name, is_part, true)? {
        Some(marker) => folder.remove(name.as_ref(), marker, false),
        None => Ok(()),
    }
}

/// The name of a transfer folder has the first half of the binding in the marker.
fn is_part_of_root_marker(folder: &Path) -> impl Fn(&str) -> bool {
    let name = folder.file_name().unwrap_or_default();
    let start = transfer_folder(name).map(|(_, half)| format!("{STAGING_SCHEMA}\nroot\n{half}"));
    move |text| {
        start.as_ref().is_some_and(|start| {
            start.starts_with(text)
                || text.strip_prefix(start.as_str()).is_some_and(|rest| {
                    rest.len() <= 64 - STAGING_NAMESPACE_HEX_CHARS && is_hex(rest)
                })
        })
    }
}

fn is_part_of(marker: &str) -> impl Fn(&str) -> bool + '_ {
    move |text| text.len() < marker.len() && marker.starts_with(text)
}

/// The same for a transfer folder that is about to be used.
pub(super) fn remove_cut_off_area(area: &OwnedStagingRoot) -> Result<()> {
    let is_part = is_part_of_root_marker(&area.root);
    remove_cut_off(&area.root, STAGING_ROOT_MARKER, is_part)
}

/// And for one transfer in it.
pub(super) fn remove_cut_off_batch(area: &OwnedStagingRoot, batch: &Path) -> Result<()> {
    let name = batch.file_name().unwrap_or_default().to_string_lossy();
    let marker = area.batch_marker(&name);
    remove_cut_off(batch, STAGING_BATCH_MARKER, is_part_of(&marker))
}

fn remove_cut_off(path: &Path, name: &str, is_part: impl Fn(&str) -> bool) -> Result<()> {
    let (Some(parent), Some(folder)) = (path.parent(), path.file_name()) else {
        return Err(DesktopError::UnsafePath("no folder to remove".to_string()));
    };
    let parent = Open::at(parent)?;
    let open = parent.folder(folder, true)?;
    open.is_private()?;
    remove_part_of_marker(&open, name, is_part)?;
    parent.remove(folder, open.handle, true)
}

/// A transfer folder with nothing in it but what the app puts there. None: it was cut
/// off when it was made.
fn transfer_area(folder: &Open) -> Result<Option<OwnedStagingRoot>> {
    let unknown = || DesktopError::UnsafePath("this is not a transfer folder".to_string());
    let name = folder.path.file_name().unwrap_or_default();
    let (kind, namespace) = transfer_folder(name).ok_or_else(unknown)?;
    folder.is_private()?;
    let is_part = is_part_of_root_marker(&folder.path);
    if part_of_marker(folder, STAGING_ROOT_MARKER, is_part, false).is_ok() {
        return Ok(None);
    }
    let names = folder.names()?;
    let marker = folder.text(STAGING_ROOT_MARKER)?;
    let binding = marker.lines().nth(2).unwrap_or_default();
    let area = OwnedStagingRoot {
        root: folder.path.clone(),
        binding: binding.to_string(),
        batch_prefix: batch_prefix(kind),
    };
    let is_known = |name: &OsString| {
        name == STAGING_ROOT_MARKER
            || name
                .to_str()
                .is_some_and(|name| area.is_strict_batch_name(name))
    };
    if binding.len() != 64
        || !is_hex(binding)
        || !binding.starts_with(namespace)
        || marker != area.root_marker()
        || !names.iter().all(is_known)
    {
        return Err(unknown());
    }
    Ok(Some(area))
}

/// Remove one folder, if it is what it should be and nothing else is in it.
fn remove(path: &Path, kind: Kind) -> Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(DesktopError::UnsafePath("no folder to remove".to_string()));
    };
    let parent = Open::at(parent)?;
    let folder = parent.folder(name, true)?;
    match kind {
        Kind::Location => ensure_folder_for_new_location(&folder.handle, &parent.handle, name)?,
        Kind::Recovery => folder.is_private()?,
        Kind::Transfers => match transfer_area(&folder)? {
            Some(area) => {
                for batch in folder.names()? {
                    if batch != STAGING_ROOT_MARKER {
                        let _ = remove_unfinished(&folder, &area, &batch);
                    }
                }
                folder.remove_files(&[STAGING_ROOT_MARKER])?;
            }
            None => {
                let is_part = is_part_of_root_marker(path);
                remove_part_of_marker(&folder, STAGING_ROOT_MARKER, is_part)?;
            }
        },
    }
    parent.remove(name, folder.handle, true)
}

/// A transfer that was interrupted. What came from Drive is still there. The body of
/// an upload is a copy of a file of the person that may be gone by now, and beside a
/// recovery copy the body may be the file of the person itself: both stay.
fn remove_unfinished(parent: &Open, area: &OwnedStagingRoot, name: &OsStr) -> Result<()> {
    let batch = parent.folder(name, true)?;
    batch.is_private()?;
    let marker = area.batch_marker(&name.to_string_lossy());
    if remove_part_of_marker(&batch, STAGING_BATCH_MARKER, is_part_of(&marker)).is_err() {
        if batch.text(STAGING_BATCH_MARKER)? != marker {
            return Err(DesktopError::UnsafePath(
                "this is not a transfer of the app".to_string(),
            ));
        }
        // The marker goes last. Without it nobody could tell what the rest is.
        match area.batch_prefix == batch_prefix("upload") {
            true => batch.remove_files(&[STAGING_BATCH_MARKER])?,
            false => batch.remove_files(&[PAYLOAD, STAGING_BATCH_MARKER])?,
        }
    }
    parent.remove(name, batch.handle, true)
}

/// An open folder. On Unix everything in it is reached through the handle, on Windows
/// the handles keep it and the folders above it where they are.
struct Open {
    handle: fs::File,
    path: PathBuf,
    #[cfg(target_os = "windows")]
    _above: Vec<fs::File>,
}

impl Open {
    fn folder(&self, name: &OsStr, to_remove: bool) -> Result<Self> {
        Ok(Self {
            handle: self.item(name, true, to_remove)?,
            path: self.path.join(name),
            #[cfg(target_os = "windows")]
            _above: Vec::new(),
        })
    }

    fn file(&self, name: &OsStr, to_remove: bool) -> Result<fs::File> {
        let file = self.item(name, false, to_remove)?;
        ensure_single_linked_regular_file(&file, &self.path.join(name))?;
        Ok(file)
    }

    /// A marker of the app. None of them is longer.
    fn text(&self, name: &str) -> Result<String> {
        let mut text = String::new();
        let file = self.file(name.as_ref(), false)?;
        file.take(1024).read_to_string(&mut text)?;
        Ok(text)
    }

    /// Remove these files of the app, if nothing else is in the folder.
    fn remove_files(&self, files: &[&str]) -> Result<()> {
        let names = self.names()?;
        if !names
            .iter()
            .all(|name| files.iter().any(|file| name == file))
        {
            return Err(DesktopError::LocalFolderNotEmpty(self.path.clone()));
        }
        for file in files {
            if names.iter().any(|name| name == file) {
                self.remove(file.as_ref(), self.file(file.as_ref(), true)?, false)?;
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
impl Open {
    fn at(path: &Path) -> Result<Self> {
        let unsafe_path =
            || DesktopError::UnsafePath(format!("not a full path: {}", path.display()));
        let mut parts = path.components();
        if parts.next() != Some(Component::RootDir) {
            return Err(unsafe_path());
        }
        let mut open = Self {
            handle: fs::File::open("/")?,
            path: PathBuf::from("/"),
        };
        // Folder by folder, so that no link on the way is followed either.
        for part in parts {
            let Component::Normal(name) = part else {
                return Err(unsafe_path());
            };
            open = open.folder(name, false)?;
        }
        Ok(open)
    }

    fn is_private(&self) -> Result<()> {
        unix_staging::validate_open_directory(&self.handle, &self.path)
    }

    fn names(&self) -> Result<Vec<OsString>> {
        let mut names = names_in_folder(&self.handle)?;
        names.sort();
        Ok(names)
    }

    fn item(&self, name: &OsStr, is_folder: bool, _to_remove: bool) -> Result<fs::File> {
        use std::os::fd::{AsRawFd, FromRawFd};
        // Something else may stand at the name of a file and must not block.
        let kind = match is_folder {
            true => libc::O_DIRECTORY,
            false => libc::O_NONBLOCK,
        };
        let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | kind;
        let name = c_name(name)?;
        let item = unsafe { libc::openat(self.handle.as_raw_fd(), name.as_ptr(), flags) };
        if item < 0 {
            return Err(DesktopError::Io(std::io::Error::last_os_error()));
        }
        Ok(unsafe { fs::File::from_raw_fd(item) })
    }

    fn remove(&self, name: &OsStr, _item: fs::File, is_folder: bool) -> Result<()> {
        use std::os::fd::AsRawFd;
        let name = c_name(name)?;
        let flags = if is_folder { libc::AT_REMOVEDIR } else { 0 };
        if unsafe { libc::unlinkat(self.handle.as_raw_fd(), name.as_ptr(), flags) } != 0 {
            return Err(DesktopError::Io(std::io::Error::last_os_error()));
        }
        Ok(())
    }
}

#[cfg(unix)]
fn c_name(name: &OsStr) -> Result<std::ffi::CString> {
    std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(name))
        .map_err(|_| DesktopError::UnsafePath("a name contains a NUL".to_string()))
}

#[cfg(target_os = "windows")]
impl Open {
    fn at(path: &Path) -> Result<Self> {
        Ok(Self {
            _above: pin_windows_absolute_directory_chain(path)?,
            handle: open_without_link(path, true, false)?,
            path: path.to_path_buf(),
        })
    }

    fn is_private(&self) -> Result<()> {
        private_staging::validate_open_directory(&self.handle)
    }

    fn names(&self) -> Result<Vec<OsString>> {
        let entries = fs::read_dir(&self.path)?;
        let names = entries.map(|entry| Ok(entry?.file_name()));
        let mut names = names.collect::<Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    }

    fn item(&self, name: &OsStr, is_folder: bool, to_remove: bool) -> Result<fs::File> {
        open_without_link(&self.path.join(name), is_folder, to_remove)
    }

    /// The item goes when this handle is closed. Windows refuses a folder that is not
    /// empty.
    fn remove(&self, _name: &OsStr, item: fs::File, _is_folder: bool) -> Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
        };
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        let marked = unsafe {
            SetFileInformationByHandle(
                item.as_raw_handle(),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if marked == 0 {
            return Err(DesktopError::Io(std::io::Error::last_os_error()));
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn open_without_link(path: &Path, is_folder: bool, to_remove: bool) -> Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL,
    };
    // For a file, the right to list a folder is the right to read it.
    let access = READ_CONTROL | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY;
    let item = fs::OpenOptions::new()
        .access_mode(if to_remove { access | DELETE } else { access })
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = item.metadata()?;
    if is_windows_reparse_point(&metadata) || metadata.is_dir() != is_folder {
        return Err(DesktopError::UnsafeLink(path.to_path_buf()));
    }
    Ok(item)
}
