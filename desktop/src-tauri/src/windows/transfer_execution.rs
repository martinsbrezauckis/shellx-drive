//! Files and folders of a location, opened without following a link, and the
//! private folders of the app beside it.

use windows_sys::Win32::{
    Foundation::GENERIC_WRITE,
    Storage::FileSystem::{
        DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        READ_CONTROL, SYNCHRONIZE, WRITE_DAC, WRITE_OWNER,
    },
};

use super::{
    handle_relative_file::{
        create_new_file_at, create_new_folder_at, open_create_parent, rename_open_file_at,
    },
    *,
};

/// An error about this item gets its name in the location, for the person.
pub(super) fn about(item: &Path) -> impl FnOnce(DesktopError) -> DesktopError + '_ {
    move |error| match error {
        DesktopError::Io(error) if is_open_elsewhere(&error) => {
            DesktopError::InUse(item.to_path_buf())
        }
        DesktopError::UnsafeLink(_) => DesktopError::UnsafeLink(item.to_path_buf()),
        error => error,
    }
}

pub(super) fn local_target(root: &Path, relative_path: &Path) -> CoreResult<PathBuf> {
    shellx_drive_desktop_core::validate_local_relative(relative_path)?;
    let target = root.join(relative_path);
    if !target.starts_with(root) {
        return Err(DesktopError::UnsafePath(format!(
            "target escapes the selected local root: {}",
            relative_path.display()
        )));
    }
    Ok(target)
}

/// Make one folder in its parent, which a plan has made before. A parent that is
/// gone was renamed or moved meanwhile, and is not made again under its old name.
/// Every existing ancestor is held without FILE_SHARE_DELETE, and the folder is made in
/// the open parent: an empty one can still become a junction while it is held. If
/// another process wins the create race, the immediate no-reparse open either binds a
/// real directory or rejects its junction/reparse point.
pub(super) fn create_local_directory(root: &Path, relative_path: &Path) -> CoreResult<()> {
    create_directory_after(root, relative_path, || {})
}

/// A test does something `before` it.
pub(super) fn create_directory_after(
    root: &Path,
    relative_path: &Path,
    before: impl FnOnce(),
) -> CoreResult<()> {
    let target = local_target(root, relative_path)?;
    let parent = FolderOf::open(root, relative_path, true)?;
    before();
    match create_new_folder_at(&parent.handle, leaf_of(relative_path)?) {
        Ok(_) => {}
        Err(DesktopError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    open_checked_rename_directory(&target).map(|_| ())
}

pub(super) fn ensure_local_directory(root: &Path, relative_path: &Path) -> CoreResult<()> {
    if relative_path.as_os_str().is_empty() {
        // A root-level staged payload already has its directory: the owned
        // batch itself. Pin that exact root to validate it without passing an
        // intentionally empty file path through `local_target`.
        let _root_pins = pin_checked_rename_directory_chain(root, root)?;
        return Ok(());
    }
    let target = local_target(root, relative_path)?;
    let relative = target.strip_prefix(root).map_err(|_| {
        DesktopError::UnsafePath(format!(
            "Drive folder escapes the selected root: {}",
            relative_path.display()
        ))
    })?;
    // One component after the other, and none is traversed before it is checked.
    let mut current = PathBuf::new();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(DesktopError::UnsafePath(
                "Drive folder has a non-normal path component".to_string(),
            ));
        };
        current.push(name);
        create_local_directory(root, &current)?;
    }
    Ok(())
}

/// Open one ordinary file. A link at this path is opened itself, and refused.
pub(super) fn open_file(path: &Path, rights: u32, others_may: u32) -> CoreResult<fs::File> {
    let file = open_item(path, rights, others_may)?;
    if file.metadata()?.is_dir() {
        // The file was renamed or moved, and a folder has its name now.
        return Err(DesktopError::ChangedDuringSync);
    }
    shellx_drive_desktop_core::ensure_single_linked_regular_file(&file, path)?;
    Ok(file)
}

fn open_item(path: &Path, rights: u32, others_may: u32) -> CoreResult<fs::File> {
    let item = fs::OpenOptions::new()
        .access_mode(rights | FILE_READ_ATTRIBUTES)
        .share_mode(others_may)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if item.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(DesktopError::UnsafeLink(path.to_path_buf()));
    }
    Ok(item)
}

/// What an open file holds. One that is written meanwhile has changed.
pub(super) fn read_file(
    file: &mut fs::File,
    relative_path: &Path,
    known: &KnownFiles,
) -> CoreResult<LocalEntry> {
    let size = file.metadata()?.len();
    if size > LocalScanLimits::default().max_file_bytes {
        return Err(DesktopError::ChangedDuringSync);
    }
    let (hash, bytes) = known.read(file, size)?;
    if bytes != size {
        return Err(DesktopError::ChangedDuringSync);
    }
    Ok(LocalEntry {
        relative_path: relative_path.to_path_buf(),
        content_hash: Some(hash),
        size_bytes: bytes,
        is_directory: false,
        directory_identity: None,
    })
}

/// Open one folder. While this is open, nobody can rename or delete it.
pub(super) fn open_checked_rename_directory(path: &Path) -> CoreResult<fs::File> {
    open_checked_directory(path, 0)
}

/// The same, with `more_access` than a rename needs.
pub(super) fn open_checked_directory(path: &Path, more_access: u32) -> CoreResult<fs::File> {
    let rights = FILE_LIST_DIRECTORY | FILE_TRAVERSE | more_access;
    let folder = open_item(path, rights, FILE_SHARE_READ | FILE_SHARE_WRITE)?;
    if !folder.metadata()?.is_dir() {
        return Err(DesktopError::Io(std::io::ErrorKind::NotADirectory.into()));
    }
    Ok(folder)
}

/// The same with the right to put an item into it, as a rename resolves the new name
/// from this handle and not from a path.
pub(super) fn open_checked_rename_target_directory(
    path: &Path,
    for_a_folder: bool,
) -> CoreResult<fs::File> {
    let add_child = match for_a_folder {
        true => FILE_ADD_SUBDIRECTORY,
        false => FILE_ADD_FILE,
    };
    open_checked_directory(path, SYNCHRONIZE | add_child)
}

/// Pin every absolute directory component from the Windows volume/share
/// root through `path`. Each handle rejects reparse points and withholds
/// delete sharing, so no already-checked ancestor can be renamed or
/// replaced while the returned vector remains live.
pub(super) fn pin_absolute_directory_chain(path: &Path) -> CoreResult<Vec<fs::File>> {
    open_absolute_directory_chain(path, open_checked_rename_directory)
}

/// The same folders, only to ask what they are. That holds none of them.
pub(super) fn look_at_absolute_directory_chain(path: &Path) -> CoreResult<Vec<fs::File>> {
    let everybody_may = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    open_absolute_directory_chain(path, |folder| open_item(folder, 0, everybody_may))
}

fn open_absolute_directory_chain(
    path: &Path,
    open: impl Fn(&Path) -> CoreResult<fs::File>,
) -> CoreResult<Vec<fs::File>> {
    use std::path::Component;

    if !path.is_absolute() {
        return Err(DesktopError::UnsafePath(format!(
            "local root is not absolute: {}",
            path.display()
        )));
    }

    let mut current = PathBuf::new();
    let mut handles = Vec::new();
    let mut saw_root = false;
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            Component::RootDir => {
                current.push(component.as_os_str());
                handles.push(open(&current)?);
                saw_root = true;
            }
            Component::Normal(name) if saw_root => {
                current.push(name);
                handles.push(open(&current)?);
            }
            Component::Normal(_) | Component::CurDir | Component::ParentDir => {
                return Err(DesktopError::UnsafePath(format!(
                    "local root contains an unsafe absolute component: {}",
                    path.display()
                )));
            }
        }
    }
    if !saw_root || handles.is_empty() {
        return Err(DesktopError::UnsafePath(format!(
            "local root has no pinnable Windows root: {}",
            path.display()
        )));
    }
    Ok(handles)
}

/// Hold every folder from the drive letter to `folder`, one opened after the other. So
/// they are at these paths, none is a link, and that stays so while this is held.
pub(super) fn pin_checked_rename_directory_chain(
    root: &Path,
    folder: &Path,
) -> CoreResult<Vec<fs::File>> {
    let relative = folder.strip_prefix(root).map_err(|_| {
        DesktopError::UnsafePath(format!(
            "rename parent escapes its checked root: {}",
            folder.display()
        ))
    })?;
    let mut handles = pin_absolute_directory_chain(root)?;
    let mut current = PathBuf::new();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(DesktopError::UnsafePath(
                "rename parent has a non-normal relative component".to_string(),
            ));
        };
        current.push(name);
        let folder = open_checked_rename_directory(&root.join(&current));
        handles.push(folder.map_err(about(&current))?);
    }
    Ok(handles)
}

/// The same for the folder around an item of the location.
pub(super) fn hold_folders_of(root: &Path, item: &Path) -> CoreResult<Vec<fs::File>> {
    let target = local_target(root, item)?;
    pin_checked_rename_directory_chain(root, target.parent().unwrap_or(root))
}

/// The folder that an item gets its place in, with everything above it held.
pub(super) struct FolderOf {
    pub(super) handle: fs::File,
    _above: Vec<fs::File>,
}

impl FolderOf {
    pub(super) fn open(root: &Path, item: &Path, is_folder: bool) -> CoreResult<Self> {
        let above = hold_folders_of(root, item)?;
        let path = local_target(root, item)?;
        let handle =
            open_checked_rename_target_directory(path.parent().unwrap_or(root), is_folder)?;
        Ok(Self {
            handle,
            _above: above,
        })
    }
}

pub(super) fn leaf_of(item: &Path) -> CoreResult<&std::ffi::OsStr> {
    let leaf = item.file_name();
    leaf.ok_or_else(|| DesktopError::UnsafePath("Drive path has no Unicode file name".to_string()))
}

/// Rename or move an item, from one held folder into another one of the same disk, and
/// never over another item. While it is open here, nobody else can rename or delete it.
pub(super) fn move_entry(
    from_root: &Path,
    from: &Path,
    to_root: &Path,
    to: &Path,
    check: impl FnOnce() -> CoreResult<()>,
) -> CoreResult<()> {
    let source = local_target(from_root, from)?;
    let _folders = hold_folders_of(from_root, from)?;
    let others_may = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let item = open_item(&source, DELETE, others_may).map_err(about(from))?;
    let is_folder = item.metadata()?.is_dir();
    if !is_folder {
        shellx_drive_desktop_core::ensure_single_linked_regular_file(&item, &source)
            .map_err(about(from))?;
    }
    let folder = FolderOf::open(to_root, to, is_folder)?;
    check()?;
    match rename_open_file_at(&item, &folder.handle, leaf_of(to)?, false) {
        Err(DesktopError::Io(error))
            if is_folder && error.kind() == std::io::ErrorKind::PermissionDenied =>
        {
            Err(match open_item_in(from_root, from) {
                Some(open) => DesktopError::InUse(open),
                None => DesktopError::Io(error),
            })
        }
        moved => moved,
    }
}

/// Something in this folder that a program has open. Windows does not rename such a
/// folder, and gives the same answer as for a missing right.
fn open_item_in(root: &Path, folder: &Path) -> Option<PathBuf> {
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = fs::read_dir(root.join(&folder)).into_iter().flatten();
        for entry in entries.flatten() {
            let item = folder.join(entry.file_name());
            // Whoever shares it with nobody finds out. The right to read a file is the
            // one to list a folder.
            let alone = open_item(&root.join(&item), FILE_LIST_DIRECTORY, 0);
            if matches!(&alone, Err(DesktopError::Io(error)) if is_open_elsewhere(error)) {
                return Some(item);
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(item);
            }
        }
    }
    None
}

/// Which folder on the disk has this path. The path is looked at once more afterwards,
/// so that no link above it was followed. This also runs for every folder of a scan, so
/// it holds nothing: that would disturb a program that renames one of them.
pub(super) fn capture_directory_identity(
    root: &Path,
    relative_path: &Path,
) -> CoreResult<WindowsDirectoryIdentity> {
    let target = local_target(root, relative_path)?;
    let changed = |error| match error {
        DesktopError::UnsafePath(_) => DesktopError::ChangedDuringSync,
        error => error,
    };
    let boundary = capture_local_operation_boundary(root, &target).map_err(changed)?;
    let everybody_may = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let folder = open_item(&target, 0, everybody_may)?;
    if !folder.metadata()?.is_dir() {
        return Err(DesktopError::ChangedDuringSync);
    }
    let identity = pair_root_identity::directory_identity(&folder)?;
    verify_local_operation_boundary(&boundary).map_err(changed)?;
    Ok(identity)
}

/// Make a new file in a private folder of the app. Its own rights keep it private, also
/// when those of the folder change.
pub(super) fn create_private_file(
    batch: &Path,
    path: &Path,
    more_rights: u32,
) -> CoreResult<fs::File> {
    let target = local_target(batch, path)?;
    let folder = target.parent().unwrap_or(batch);
    let _above = pin_checked_rename_directory_chain(batch, folder)?;
    let folder = open_create_parent(folder)?;
    let rights = GENERIC_WRITE | FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC | WRITE_OWNER;
    let file = create_new_file_at(&folder, leaf_of(path)?, rights | more_rights)?;
    shellx_drive_desktop_core::validate_private_staging_file(&file)?;
    Ok(file)
}

pub(super) fn ensure_windows_download_free_space(
    path: &Path,
    payload_bytes: u64,
) -> CoreResult<()> {
    let required = payload_bytes
        .checked_add(DESKTOP_SYNC_FREE_SPACE_RESERVE_BYTES)
        .ok_or_else(|| {
            DesktopError::InvalidState(
                "sync download free-space requirement overflowed".to_string(),
            )
        })?;
    let available = free_bytes(path)?;
    if available < required {
        return Err(DesktopError::InvalidState(format!(
            "sync download requires {required} free bytes including reserve; only {available} are available"
        )));
    }
    Ok(())
}

/// What this account can still write on the disk of this folder.
pub(super) fn free_bytes(folder: &Path) -> CoreResult<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide = shellx_drive_desktop_core::windows_absolute_path_wide(folder)?;
    let mut free = 0u64;
    let none = std::ptr::null_mut();
    if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, none, none) } == 0 {
        return Err(DesktopError::Io(std::io::Error::last_os_error()));
    }
    Ok(free)
}

pub(super) fn open_owned_staging(
    local_root: &Path,
    staging_root: &Path,
    kind: &str,
) -> CoreResult<OwnedStagingRoot> {
    let area = initialize_owned_staging_root(local_root, staging_root, kind)?;
    // Prevent replacement of the staging root or any absolute ancestor
    // while aged cleanup resolves batch paths.
    let _root_pins = pin_absolute_directory_chain(area.root())?;
    // A startup/next-run sweep has one fixed scope: only marker-bound
    // batches older than a day. Unknown children make this return an error
    // before anything is deleted.
    area.cleanup_aged_batches(Duration::from_secs(24 * 60 * 60))?;
    Ok(area)
}

#[cfg(test)]
#[test]
fn long_windows_download_directory_has_a_native_free_space_readback() {
    use std::os::windows::ffi::OsStrExt;

    let directory = tempfile::tempdir().unwrap();
    let mut root = directory.path().to_path_buf();
    while root.as_os_str().encode_wide().count() < 300 {
        root.push("legal-nested-download-segment");
    }
    fs::create_dir_all(&root).unwrap();
    ensure_windows_download_free_space(&root, 0).unwrap();
}

pub(super) fn create_owned_staging_batch(
    local_root: &Path,
    staging_root: &Path,
    kind: &str,
) -> CoreResult<(OwnedStagingRoot, PathBuf)> {
    let area = open_owned_staging(local_root, staging_root, kind)?;
    let batch = area.create_batch(NEXT_STAGING_BATCH.fetch_add(1, Ordering::AcqRel))?;
    Ok((area, batch))
}
