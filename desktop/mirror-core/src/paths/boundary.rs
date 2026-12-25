//! Nothing leads out of a location: links, second names, and folders that were exchanged.

use super::*;

/// A conservative path identity checkpoint for operations that await network
/// I/O. It is not a replacement for handle-relative Windows publication, but
/// it catches a replaced root/ancestor/target before a later mutation and lets
/// the caller fail closed into review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalOperationBoundary {
    root: PathBuf,
    target: PathBuf,
    existing: Vec<BoundaryEntry>,
    target_entry: Option<BoundaryEntry>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct BoundaryEntry {
    path: PathBuf,
    is_directory: bool,
    is_file: bool,
    length: u64,
    modified: Option<SystemTime>,
}

/// Recheck the pair root and every existing ancestor immediately before an
/// open, create, rename, or publish. It rejects links/reparse points and a
/// non-directory ancestor, and never follows a target link. Windows handle-
/// relative publication would remove the final filesystem check/use interval;
/// v0.1 fails closed whenever this boundary detects a changed path.
pub fn ensure_local_operation_boundary(root: &Path, target: &Path) -> Result<()> {
    ensure_not_link(root)?;
    let relative = target.strip_prefix(root).map_err(|_| {
        DesktopError::UnsafePath(format!(
            "operation target escapes the selected local root: {}",
            target.display()
        ))
    })?;
    validate_local_relative(relative)?;
    let mut current = root.to_path_buf();
    let mut ancestors = relative.components().collect::<Vec<_>>();
    ancestors.pop();
    for component in ancestors {
        let Component::Normal(name) = component else {
            return Err(DesktopError::UnsafePath(
                "operation path must have normal relative components".to_string(),
            ));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                ensure_not_link(&current)?;
                if !metadata.is_dir() {
                    return Err(DesktopError::UnsafePath(format!(
                        "operation ancestor is not a directory: {}",
                        current.display()
                    )));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(DesktopError::Io(error)),
        }
    }
    if target.exists() {
        ensure_not_link(target)?;
        let metadata = fs::symlink_metadata(target)?;
        if metadata.is_file() {
            let file = open_local_regular_file(target)?;
            ensure_single_linked_regular_file(&file, target)?;
        }
    }
    Ok(())
}

/// Capture the checked root and all existing ancestors/target immediately
/// before an operation can await. Call `verify_local_operation_boundary` at
/// the final mutation boundary; a changed/created/replaced path is rejected.
pub fn capture_local_operation_boundary(
    root: &Path,
    target: &Path,
) -> Result<LocalOperationBoundary> {
    ensure_local_operation_boundary(root, target)?;
    let relative = target.strip_prefix(root).map_err(|_| {
        DesktopError::UnsafePath(format!(
            "operation target escapes the selected local root: {}",
            target.display()
        ))
    })?;
    let mut existing = vec![boundary_entry(root)?];
    let mut current = root.to_path_buf();
    let mut ancestors = relative.components().collect::<Vec<_>>();
    ancestors.pop();
    for component in ancestors {
        let Component::Normal(name) = component else {
            return Err(DesktopError::UnsafePath(
                "operation path must have normal relative components".to_string(),
            ));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(_) => existing.push(boundary_entry(&current)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(DesktopError::Io(error)),
        }
    }
    let target_entry = match fs::symlink_metadata(target) {
        Ok(_) => Some(boundary_entry(target)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(DesktopError::Io(error)),
    };
    Ok(LocalOperationBoundary {
        root: root.to_path_buf(),
        target: target.to_path_buf(),
        existing,
        target_entry,
    })
}

/// Verify a saved operation boundary without following a changed path. A
/// mismatch is intentionally an unsafe-path error, not a best-effort retry:
/// callers must retain bytes and surface a review.
pub fn verify_local_operation_boundary(checkpoint: &LocalOperationBoundary) -> Result<()> {
    let current = capture_local_operation_boundary(&checkpoint.root, &checkpoint.target)?;
    if &current != checkpoint {
        return Err(DesktopError::UnsafePath(format!(
            "local path or ancestor changed while the operation was in flight: {}",
            checkpoint.target.display()
        )));
    }
    Ok(())
}

fn boundary_entry(path: &Path) -> Result<BoundaryEntry> {
    ensure_not_link(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_file() {
        let file = open_local_regular_file(path)?;
        ensure_single_linked_regular_file(&file, path)?;
    }
    // Time and size of a folder change with every other item in it.
    let is_file = metadata.is_file();
    Ok(BoundaryEntry {
        path: path.to_path_buf(),
        is_directory: metadata.is_dir(),
        is_file,
        length: if is_file { metadata.len() } else { 0 },
        modified: metadata.modified().ok().filter(|_| is_file),
    })
}

/// Reject symlinks and Windows junction/reparse points before scanning or
/// publishing any local data. The walker never follows links.
pub fn ensure_tree_has_no_links(root: &Path) -> Result<()> {
    ensure_not_link(root)?;
    for entry in WalkDir::new(root).follow_links(false).min_depth(1) {
        let entry = entry.map_err(|error| DesktopError::UnsafePath(error.to_string()))?;
        ensure_not_link(entry.path())?;
        if entry.file_type().is_file() {
            let file = open_local_regular_file(entry.path())?;
            ensure_single_linked_regular_file(&file, entry.path())?;
        }
    }
    Ok(())
}

/// Open a local leaf without waiting on a FIFO swapped in after a path check.
/// The descriptor's type is authoritative; callers check its link count too.
pub(crate) fn open_local_regular_file(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    // The same: a link that has taken the name since is opened itself, and refused.
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    #[cfg(target_os = "windows")]
    if is_windows_reparse_point(&metadata) {
        return Err(DesktopError::UnsafeLink(path.to_path_buf()));
    }
    if !metadata.is_file() {
        return Err(DesktopError::UnsafePath(format!(
            "local file is not a regular file: {}",
            path.display()
        )));
    }
    Ok(file)
}

/// Reject a regular file with another filesystem name before its bytes cross
/// the selected-root boundary. The caller supplies the already-open handle so
/// Windows transfer sinks validate the exact object they will read or replace.
pub fn ensure_single_linked_regular_file(file: &fs::File, path: &Path) -> Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(DesktopError::UnsafePath(format!(
            "local file is not a regular file: {}",
            path.display()
        )));
    }
    #[cfg(target_os = "windows")]
    if is_windows_reparse_point(&metadata) {
        return Err(DesktopError::UnsafeLink(path.to_path_buf()));
    }
    if regular_file_link_count(file)? != 1 {
        return Err(DesktopError::UnsafeLink(path.to_path_buf()));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn regular_file_link_count(file: &fs::File) -> Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(DesktopError::Io(std::io::Error::last_os_error()));
    }
    Ok(u64::from(info.nNumberOfLinks))
}

#[cfg(unix)]
fn regular_file_link_count(file: &fs::File) -> Result<u64> {
    use std::os::unix::fs::MetadataExt;

    Ok(file.metadata()?.nlink())
}

#[cfg(not(any(unix, target_os = "windows")))]
fn regular_file_link_count(_: &fs::File) -> Result<u64> {
    Err(DesktopError::InvalidState(
        "the local filesystem cannot prove regular-file link count".to_string(),
    ))
}

pub(crate) fn ensure_not_link(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || is_windows_reparse_point(&metadata) {
        return Err(DesktopError::UnsafeLink(path.to_path_buf()));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
pub(super) fn is_windows_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(target_os = "windows"))]
pub(super) fn is_windows_reparse_point(_: &fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn local_regular_file_open_rejects_fifo_and_links_and_preserves_bytes() {
        use std::{
            ffi::CString,
            io::Read,
            os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
            sync::mpsc,
        };

        let directory = tempfile::tempdir().unwrap();
        let regular = directory.path().join("regular.txt");
        fs::write(&regular, b"regular bytes").unwrap();
        let mut bytes = String::new();
        open_local_regular_file(&regular)
            .unwrap()
            .read_to_string(&mut bytes)
            .unwrap();
        assert_eq!(bytes, "regular bytes");
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(&regular, &link).unwrap();
        assert!(open_local_regular_file(&link).is_err());
        assert!(open_local_regular_file(directory.path()).is_err());

        let fifo = directory.path().join("fifo");
        let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let path = fifo.clone();
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            sender
                .send(open_local_regular_file(&path).map(|_| ()))
                .unwrap();
        });
        let result = receiver.recv_timeout(Duration::from_secs(1));
        // Unblock a regressed opener before asserting the bounded result.
        let release = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        worker.join().unwrap();
        drop(release);
        assert!(matches!(
            result.expect("FIFO open must not wait for a writer"),
            Err(DesktopError::UnsafePath(_))
        ));
    }

    #[test]
    fn operation_boundary_rejects_a_non_directory_ancestor() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("pair");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("ordinary-file"), b"bytes").unwrap();
        assert!(
            ensure_local_operation_boundary(&root, &root.join("ordinary-file/child.txt")).is_err()
        );
    }

    #[test]
    fn operation_checkpoint_ignores_other_items_in_the_folder() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("pair");
        fs::create_dir_all(root.join("d")).unwrap();
        fs::write(root.join("d/one.bin"), b"one").unwrap();
        fs::write(root.join("d/two.bin"), b"two").unwrap();
        let checkpoint = capture_local_operation_boundary(&root, &root.join("d/four.bin")).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::rename(root.join("d/one.bin"), root.join("d/renamed.bin")).unwrap();
        fs::remove_file(root.join("d/two.bin")).unwrap();
        fs::write(root.join("new.txt"), b"new").unwrap();
        verify_local_operation_boundary(&checkpoint).unwrap();
        fs::rename(root.join("d"), root.join("e")).unwrap();
        assert!(verify_local_operation_boundary(&checkpoint).is_err());
    }

    #[test]
    fn operation_checkpoint_rejects_a_created_target_after_a_network_gap() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("pair");
        fs::create_dir(&root).unwrap();
        let target = root.join("report.txt");
        let checkpoint = capture_local_operation_boundary(&root, &target).unwrap();
        fs::write(&target, b"user-created-after-scan").unwrap();
        assert!(verify_local_operation_boundary(&checkpoint).is_err());
    }

    #[test]
    fn strict_tree_rejects_a_multiply_linked_regular_file() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("pair");
        fs::create_dir(&root).unwrap();
        let outside = directory.path().join("outside.txt");
        fs::write(&outside, b"outside bytes").unwrap();
        fs::hard_link(&outside, root.join("inside.txt")).unwrap();
        assert!(matches!(
            ensure_tree_has_no_links(&root),
            Err(DesktopError::UnsafeLink(_))
        ));
    }
}
