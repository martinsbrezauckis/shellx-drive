//! The private folders of the app beside a location: made, checked, and cleaned.

use super::*;

#[cfg(target_os = "windows")]
pub fn validate_private_staging_file(file: &fs::File) -> Result<()> {
    private_staging::protect_and_validate_file(file)
}

#[cfg(unix)]
pub fn validate_private_staging_file(file: &fs::File) -> Result<()> {
    unix_staging::validate_private_file(file)
}

/// Protect a create-new, empty staging payload inside an admitted private
/// directory before copying bytes. Existing bodies are only validated.
#[cfg(target_os = "macos")]
pub fn protect_new_private_staging_file(file: &fs::File) -> Result<()> {
    unix_staging::protect_new_private_file(file)
}

#[cfg(target_os = "windows")]
pub fn ensure_private_staging_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure_not_link(path)?;
            if !metadata.is_dir() {
                return Err(DesktopError::UnsafePath(format!(
                    "private staging path is not a directory: {}",
                    path.display()
                )));
            }
            private_staging::validate_private_directory(path)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            private_staging::create_private_directory(path)
        }
        Err(error) => Err(DesktopError::Io(error)),
    }
}

#[cfg(unix)]
pub fn ensure_private_staging_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure_not_link(path)?;
            if !metadata.is_dir() {
                return Err(DesktopError::UnsafePath(format!(
                    "private staging path is not a directory: {}",
                    path.display()
                )));
            }
            unix_staging::validate_private_directory(path)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            unix_staging::create_private_directory(path)
        }
        Err(error) => Err(DesktopError::Io(error)),
    }
}

pub(super) const RESTORE_STAGING_DIR: &str = ".shellx-drive-restore-staging";
pub(super) const DOWNLOAD_STAGING_DIR: &str = ".shellx-drive-download-staging";
pub(super) const UPLOAD_STAGING_DIR: &str = ".shellx-drive-upload-staging";
pub(super) const STAGING_ROOT_MARKER: &str = ".shellx-drive-staging-root-v1";
pub(super) const STAGING_BATCH_MARKER: &str = ".shellx-drive-staging-batch-v1";
pub(super) const STAGING_RETAINED_MARKER: &str = ".shellx-drive-staging-retained-v1";
pub(super) const STAGING_SCHEMA: &str = "shellx-drive-desktop-staging-v1";
pub(super) const STAGING_NAMESPACE_HEX_CHARS: usize = 32;

/// A marker-bound, pair-specific sibling staging root. Markers are not a
/// secret; their purpose is to make the destructive cleanup scope explicit
/// and durable so arbitrary pre-existing sibling content is never adopted.
#[derive(Clone, Debug)]
pub struct OwnedStagingRoot {
    pub(super) root: PathBuf,
    pub(super) binding: String,
    pub(super) batch_prefix: String,
}

/// A reviewed restore is prepared beside the paired root, never inside it.
/// A sibling directory keeps the staging move on the same ordinary volume and
/// prevents a failed multi-file download from appearing in the mirror.
pub fn restore_staging_root(local_root: &Path) -> Result<PathBuf> {
    sibling_private_root(local_root, RESTORE_STAGING_DIR, "restore staging")
}

/// Ordinary downloads use a distinct app-owned sibling staging root. Nothing
/// under the paired folder is ever treated as client scratch space.
pub fn download_staging_root(local_root: &Path) -> Result<PathBuf> {
    sibling_private_root(local_root, DOWNLOAD_STAGING_DIR, "download staging")
}

/// Uploads snapshot mutable local bodies in a separate sibling directory
/// before any network transfer. It is never part of the paired tree.
pub fn upload_staging_root(local_root: &Path) -> Result<PathBuf> {
    sibling_private_root(local_root, UPLOAD_STAGING_DIR, "upload staging")
}

/// Remove what a pass or an answer that was killed left of its transfers. Only one runs
/// at a time, so at the start of a pass every batch is such a leftover, except one that
/// may hold bytes of the person. A leftover that cannot be removed does no harm.
pub fn remove_interrupted_transfers(local_root: &Path) {
    let areas = [
        (download_staging_root(local_root), "download"),
        (upload_staging_root(local_root), "upload"),
        (restore_staging_root(local_root), "restore"),
    ];
    for (root, kind) in areas {
        let existing = root.ok().filter(|root| root.exists());
        let area =
            existing.and_then(|root| initialize_owned_staging_root(local_root, &root, kind).ok());
        if let Some(area) = area {
            let _ = area.cleanup_aged_batches(Duration::ZERO);
        }
    }
}

fn sibling_private_root(local_root: &Path, name: &str, label: &str) -> Result<PathBuf> {
    let parent = local_root.parent().ok_or_else(|| {
        DesktopError::UnsafePath(format!("the selected local root has no parent for {label}"))
    })?;
    let binding = staging_pair_binding(local_root)?;
    let namespace = binding.get(..STAGING_NAMESPACE_HEX_CHARS).ok_or_else(|| {
        DesktopError::UnsafePath("private staging namespace is malformed".to_string())
    })?;
    let staging = parent.join(format!("{name}-{namespace}"));
    if staging.starts_with(local_root) {
        return Err(DesktopError::UnsafePath(format!(
            "{label} must stay outside the paired root"
        )));
    }
    Ok(staging)
}

/// The body of a transfer, in its batch.
pub const PAYLOAD: &str = "payload";

/// Windows cannot exchange two files in one step. The file of the person is in the batch
/// under this name until the new one has its place.
pub const SET_ASIDE: &str = "old";

/// While the new one is still in the batch, the item has no body at its place. Then the
/// old one is never removed. An answer that is no clear no counts as yes.
fn has_file_aside(batch: &Path) -> bool {
    [SET_ASIDE, PAYLOAD].iter().all(|name| {
        let is_there = fs::symlink_metadata(batch.join(name));
        !is_there.is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    })
}

/// Initialize or validate a staging root that belongs to this exact paired
/// directory. Existing unmarked, wrong-pair, linked, malformed, or unknown
/// sibling content is never repaired or deleted: the caller must surface a
/// review/error and leave it untouched. Only a root that was cut off when it was
/// made, with nothing in it but a part of its marker, is made again.
pub fn initialize_owned_staging_root(
    local_root: &Path,
    staging_root: &Path,
    kind: &str,
) -> Result<OwnedStagingRoot> {
    if !matches!(kind, "upload" | "download" | "restore") {
        return Err(DesktopError::UnsafePath(
            "unknown private staging kind".to_string(),
        ));
    }
    let parent = local_root.parent().ok_or_else(|| {
        DesktopError::UnsafePath("the paired local root has no sibling staging parent".to_string())
    })?;
    if staging_root.parent() != Some(parent) || staging_root.starts_with(local_root) {
        return Err(DesktopError::UnsafePath(
            "private staging root is not a sibling of the paired root".to_string(),
        ));
    }
    ensure_not_link(local_root)?;
    let local_metadata = fs::symlink_metadata(local_root)?;
    if !local_metadata.is_dir() {
        return Err(DesktopError::UnsafePath(
            "paired local root is not a directory".to_string(),
        ));
    }
    ensure_not_link(parent)?;
    let parent_metadata = fs::symlink_metadata(parent)?;
    if !parent_metadata.is_dir() {
        return Err(DesktopError::UnsafePath(
            "paired local root parent is not a directory".to_string(),
        ));
    }
    let binding = staging_pair_binding(local_root)?;
    let area = OwnedStagingRoot {
        root: staging_root.to_path_buf(),
        binding,
        batch_prefix: batch_prefix(kind),
    };

    #[cfg(target_os = "windows")]
    let _parent_pins = pin_windows_absolute_directory_chain(parent)?;
    // One that was cut off when it was made is made again.
    let _ = leftovers::remove_cut_off_area(&area);
    match fs::symlink_metadata(staging_root) {
        Ok(metadata) => {
            ensure_not_link(staging_root)?;
            if !metadata.is_dir() {
                return Err(DesktopError::UnsafePath(format!(
                    "private staging root is not a directory: {}",
                    staging_root.display()
                )));
            }
            #[cfg(target_os = "windows")]
            private_staging::validate_private_directory(staging_root)?;
            area.validate_root()?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Each admitted platform creates staging owner-private before any
            // mirrored body can enter it. Unknown platforms have no fallback.
            #[cfg(target_os = "windows")]
            private_staging::create_private_directory(staging_root)?;
            #[cfg(unix)]
            unix_staging::create_private_directory(staging_root)?;
            // Do not recursively remove a path whose post-create identity
            // could no longer be proven. A later run will fail closed.
            write_marker_new(&area.root_marker_path(), &area.root_marker())?;
            #[cfg(target_os = "windows")]
            private_staging::validate_private_directory(staging_root)?;
            #[cfg(unix)]
            unix_staging::validate_private_directory(staging_root)?;
            area.validate_root()?;
        }
        Err(error) => return Err(DesktopError::Io(error)),
    }
    Ok(area)
}

impl OwnedStagingRoot {
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Revalidate the ownership boundary immediately before a staged tree is
    /// published as a directory.  Callers that cannot retain every child file
    /// handle use this to fail closed if the trusted staging boundary changed.
    pub fn validate_for_publication(&self, batch: &Path) -> Result<()> {
        self.validate_root()?;
        self.validate_batch(batch)
    }

    /// Allocate a fresh owned batch and bind its create-new marker to this
    /// root/pair and exact strict batch identity before returning it.
    pub fn create_batch(&self, uniqueness: u64) -> Result<PathBuf> {
        #[cfg(target_os = "windows")]
        let _root_pins = pin_windows_absolute_directory_chain(&self.root)?;
        self.validate_root()?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| {
                DesktopError::InvalidState("system clock predates Unix epoch".to_string())
            })?
            .as_micros();
        for retry in 0..8_u64 {
            let name = format!(
                "{}{stamp:020}-{uniqueness:020}-{retry:02}",
                self.batch_prefix
            );
            let batch = self.root.join(&name);
            #[cfg(target_os = "windows")]
            let created = private_staging::create_private_directory(&batch);
            #[cfg(unix)]
            let created = unix_staging::create_private_directory(&batch);
            match created {
                Ok(()) => {
                    // When this is cut off, the next pass removes the batch.
                    write_marker_new(&batch.join(STAGING_BATCH_MARKER), &self.batch_marker(&name))?;
                    self.validate_batch(&batch)?;
                    return Ok(batch);
                }
                Err(DesktopError::Io(error))
                    if error.kind() == std::io::ErrorKind::AlreadyExists =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        Err(DesktopError::InvalidState(
            "could not allocate a unique owned staging batch".to_string(),
        ))
    }

    /// Delete only a currently valid marker-bound app batch. Every marker,
    /// root, batch, and descendant is revalidated immediately before the
    /// recursive deletion; any uncertainty leaves bytes untouched.
    pub fn remove_batch(&self, batch: &Path) -> Result<()> {
        #[cfg(target_os = "windows")]
        let _root_pins = pin_windows_absolute_directory_chain(&self.root)?;
        self.validate_root()?;
        self.validate_batch(batch)?;
        if self.is_retained_batch(batch)? {
            return Err(DesktopError::InvalidState(
                "a retained staging batch contains local recovery bytes and must not be deleted"
                    .to_string(),
            ));
        }
        self.validate_root()?;
        self.validate_batch(batch)?;
        fs::remove_dir_all(batch)?;
        Ok(())
    }

    /// Preserve a failed native-replacement backup only after all ordinary
    /// recovery publications failed. This marker makes aged cleanup skip the
    /// batch; the caller must surface its exact recovery path in NeedsReview.
    /// It is deliberately one batch per blocked run, never a normal-sync
    /// backup mechanism.
    pub fn retain_batch(&self, batch: &Path) -> Result<()> {
        self.validate_root()?;
        self.validate_batch(batch)?;
        write_marker_new(
            &self.retained_marker_path(batch),
            &self.retained_marker(batch)?,
        )?;
        self.validate_batch(batch)?;
        if !self.is_retained_batch(batch)? {
            return Err(DesktopError::InvalidState(
                "retained staging marker could not be verified".to_string(),
            ));
        }
        Ok(())
    }

    /// Remove only aged, strictly valid owned batches, and those that were cut off
    /// before they held anything. A batch that cannot be read or removed stays, and does
    /// not stop the next transfer. Anything that has not the name of a batch makes the
    /// entire root fail closed before any deletion.
    pub fn cleanup_aged_batches(&self, age: Duration) -> Result<usize> {
        let batches = self.batches()?;
        let now = SystemTime::now();
        let mut removed = 0;
        for batch in batches {
            // From the exchange with a local file until its outcome is judged, a
            // batch holds that file, perhaps with a last edit. The recovery copy
            // is written before the exchange, so it marks these batches.
            let exchanged = fs::symlink_metadata(batch.join("local-recovery")).is_ok();
            // So does a note that it is kept, also one that cannot be read.
            let is_kept = !matches!(self.is_retained_batch(&batch), Ok(false));
            if exchanged || is_kept || has_file_aside(&batch) {
                continue;
            }
            let metadata = fs::symlink_metadata(&batch)?;
            let old_enough = metadata
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|elapsed| elapsed >= age);
            if !old_enough {
                continue;
            }
            let gone = match self.validate_batch(&batch) {
                Ok(()) => self.remove_batch(&batch),
                Err(_) => leftovers::remove_cut_off_batch(self, &batch),
            };
            removed += usize::from(gone.is_ok());
        }
        Ok(removed)
    }

    /// The batches with a file that waits for its place, see `SET_ASIDE`.
    pub fn batches_with_a_file_aside(&self) -> Result<Vec<PathBuf>> {
        let mut batches = self.batches()?;
        batches.retain(|batch| {
            has_file_aside(batch)
                && matches!(self.is_retained_batch(batch), Ok(false))
                && self.validate_batch(batch).is_ok()
        });
        Ok(batches)
    }

    fn root_marker_path(&self) -> PathBuf {
        self.root.join(STAGING_ROOT_MARKER)
    }

    pub(super) fn root_marker(&self) -> String {
        format!("{STAGING_SCHEMA}\nroot\n{}\n", self.binding)
    }

    pub(super) fn batch_marker(&self, batch_name: &str) -> String {
        format!("{STAGING_SCHEMA}\nbatch\n{}\n{batch_name}\n", self.binding)
    }

    fn retained_marker_path(&self, batch: &Path) -> PathBuf {
        batch.join(STAGING_RETAINED_MARKER)
    }

    fn retained_marker(&self, batch: &Path) -> Result<String> {
        let name = batch
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                DesktopError::UnsafePath("retained staging batch has no Unicode name".to_string())
            })?;
        Ok(format!(
            "{STAGING_SCHEMA}\nretained\n{}\n{name}\n",
            self.binding
        ))
    }

    fn is_retained_batch(&self, batch: &Path) -> Result<bool> {
        let marker = self.retained_marker_path(batch);
        match fs::symlink_metadata(&marker) {
            Ok(_) => {
                validate_regular_marker(&marker, &self.retained_marker(batch)?)?;
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(DesktopError::Io(error)),
        }
    }

    pub(super) fn validate_root(&self) -> Result<()> {
        ensure_not_link(&self.root)?;
        let metadata = fs::symlink_metadata(&self.root)?;
        if !metadata.is_dir() {
            return Err(DesktopError::UnsafePath(
                "private staging root is not a directory".to_string(),
            ));
        }
        #[cfg(target_os = "windows")]
        private_staging::validate_private_directory(&self.root)?;
        #[cfg(unix)]
        unix_staging::validate_private_directory(&self.root)?;
        validate_regular_marker(&self.root_marker_path(), &self.root_marker())?;
        self.batches().map(|_| ())
    }

    /// Everything with the name of a batch. Each one is validated before it is used or
    /// removed. One that cannot be read says nothing about the others.
    fn batches(&self) -> Result<Vec<PathBuf>> {
        ensure_not_link(&self.root)?;
        let mut batches = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == OsStr::new(STAGING_ROOT_MARKER) {
                continue;
            }
            let name = name.to_str().ok_or_else(|| {
                DesktopError::UnsafePath("private staging child has a non-Unicode name".to_string())
            })?;
            if !self.is_strict_batch_name(name) {
                return Err(DesktopError::UnsafePath(format!(
                    "private staging root contains unowned content: {}",
                    entry.path().display()
                )));
            }
            batches.push(entry.path());
        }
        Ok(batches)
    }

    fn validate_batch(&self, batch: &Path) -> Result<()> {
        let parent = batch.parent().ok_or_else(|| {
            DesktopError::UnsafePath("owned staging batch has no parent".to_string())
        })?;
        if parent != self.root {
            return Err(DesktopError::UnsafePath(
                "owned staging batch escapes its staging root".to_string(),
            ));
        }
        ensure_not_link(batch)?;
        let metadata = fs::symlink_metadata(batch)?;
        if !metadata.is_dir() {
            return Err(DesktopError::UnsafePath(
                "owned staging batch is not a directory".to_string(),
            ));
        }
        #[cfg(target_os = "windows")]
        private_staging::validate_private_directory(batch)?;
        #[cfg(unix)]
        unix_staging::validate_private_directory(batch)?;
        let name = batch
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                DesktopError::UnsafePath("owned staging batch has a non-Unicode name".to_string())
            })?;
        if !self.is_strict_batch_name(name) {
            return Err(DesktopError::UnsafePath(
                "owned staging batch name is malformed".to_string(),
            ));
        }
        validate_regular_marker(&batch.join(STAGING_BATCH_MARKER), &self.batch_marker(name))?;
        ensure_tree_has_no_links(batch)?;
        Ok(())
    }

    pub(super) fn is_strict_batch_name(&self, name: &str) -> bool {
        let Some(rest) = name.strip_prefix(&self.batch_prefix) else {
            return false;
        };
        let mut pieces = rest.split('-');
        matches!(
            (pieces.next(), pieces.next(), pieces.next(), pieces.next()),
            (Some(stamp), Some(unique), Some(retry), None)
                if stamp.len() == 20
                    && unique.len() == 20
                    && retry.len() == 2
                    && stamp.bytes().all(|byte| byte.is_ascii_digit())
                    && unique.bytes().all(|byte| byte.is_ascii_digit())
                    && retry.bytes().all(|byte| byte.is_ascii_digit())
        )
    }
}

/// Retain no-reparse handles for every absolute staging-root ancestor while a
/// Windows create or recursive cleanup resolves child paths. The final batch
/// is still validated separately and `remove_dir_all` does not traverse a
/// final reparse point; pinning the ancestry closes the redirectable interval.
#[cfg(target_os = "windows")]
pub(super) fn pin_windows_absolute_directory_chain(path: &Path) -> Result<Vec<fs::File>> {
    use std::{
        os::windows::fs::{MetadataExt, OpenOptionsExt},
        path::Component,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_TRAVERSE,
    };

    if !path.is_absolute() {
        return Err(DesktopError::UnsafePath(format!(
            "private staging root is not absolute: {}",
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
                saw_root = true;
            }
            Component::Normal(name) if saw_root => current.push(name),
            Component::Normal(_) | Component::CurDir | Component::ParentDir => {
                return Err(DesktopError::UnsafePath(format!(
                    "private staging root has an unsafe component: {}",
                    path.display()
                )));
            }
        }
        if saw_root {
            let handle = fs::OpenOptions::new()
                .read(true)
                .access_mode(FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY | FILE_TRAVERSE)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&current)?;
            let metadata = handle.metadata()?;
            if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            {
                return Err(DesktopError::UnsafeLink(current));
            }
            handles.push(handle);
        }
    }
    if handles.is_empty() {
        return Err(DesktopError::UnsafePath(
            "private staging root has no pinnable Windows ancestry".to_string(),
        ));
    }
    Ok(handles)
}

pub(super) fn batch_prefix(kind: &str) -> String {
    format!("shellx-drive-{kind}-batch-v1-")
}

pub(super) fn staging_pair_binding(local_root: &Path) -> Result<String> {
    ensure_not_link(local_root)?;
    let canonical = fs::canonicalize(local_root)?;
    ensure_not_link(&canonical)?;
    Ok(path_binding(&canonical))
}

pub(super) fn path_binding(canonical: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(STAGING_SCHEMA.as_bytes());
    hasher.update([0]);
    hasher.update(canonical.to_string_lossy().as_bytes());
    hex_digest(hasher.finalize().as_slice())
}

fn write_marker_new(path: &Path, contents: &str) -> Result<()> {
    let mut marker = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    marker.write_all(contents.as_bytes())?;
    marker.sync_all()?;
    Ok(())
}

/// The error names the folder that has the marker, because the folder is what a
/// person can move away.
fn validate_regular_marker(path: &Path, expected: &str) -> Result<()> {
    let is_there = match fs::symlink_metadata(path) {
        Ok(_) => {
            ensure_not_link(path)?;
            fs::symlink_metadata(path)?.is_file()
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(DesktopError::Io(error)),
    };
    if !is_there || fs::read(path)? != expected.as_bytes() {
        return Err(DesktopError::UnsafePath(format!(
            "private staging marker is missing, malformed, or bound to another pair: {}",
            path.parent().unwrap_or(path).display()
        )));
    }
    Ok(())
}

/// A folder that only this account may open is open to others.
pub(super) fn open_to_others(folder: &Path) -> DesktopError {
    DesktopError::UnsafePath(format!(
        "others may open the private folder: {}",
        folder.display()
    ))
}

/// The same a moment after the folder was made: this disk cannot do better. The
/// empty folder goes again. Otherwise the next try would find it and say that the
/// person should move it away.
pub(super) fn disk_keeps_nothing_private(made: &Path) -> DesktopError {
    let _ = fs::remove_dir(made);
    DesktopError::UnsafePath(format!(
        "this disk cannot keep a folder private: {}",
        made.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staging_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let pair = directory.path().join("pair");
        fs::create_dir(&pair).unwrap();
        let staging = upload_staging_root(&pair).unwrap();
        (directory, pair, staging)
    }

    #[test]
    fn unmarked_preexisting_staging_root_is_refused_without_touching_content() {
        let (_directory, pair, staging) = staging_fixture();
        fs::create_dir(&staging).unwrap();
        let user_file = staging.join("not-ours.txt");
        fs::write(&user_file, b"preserve").unwrap();
        assert!(initialize_owned_staging_root(&pair, &staging, "upload").is_err());
        assert_eq!(fs::read(&user_file).unwrap(), b"preserve");
    }

    #[test]
    fn marked_root_with_arbitrary_child_fails_closed_and_leaves_it_untouched() {
        let (_directory, pair, staging) = staging_fixture();
        let area = initialize_owned_staging_root(&pair, &staging, "upload").unwrap();
        let arbitrary = staging.join("old-user-content");
        fs::write(&arbitrary, b"preserve").unwrap();
        assert!(area.cleanup_aged_batches(Duration::ZERO).is_err());
        assert_eq!(fs::read(&arbitrary).unwrap(), b"preserve");
    }

    #[test]
    fn spoofed_batch_name_without_marker_is_left_alone() {
        let (_directory, pair, staging) = staging_fixture();
        let area = initialize_owned_staging_root(&pair, &staging, "upload").unwrap();
        let spoof = staging
            .join("shellx-drive-upload-batch-v1-00000000000000000000-00000000000000000000-00");
        fs::create_dir(&spoof).unwrap();
        fs::write(spoof.join("payload"), b"preserve").unwrap();
        assert_eq!(area.cleanup_aged_batches(Duration::ZERO).unwrap(), 0);
        assert_eq!(fs::read(spoof.join("payload")).unwrap(), b"preserve");
    }

    #[test]
    fn valid_owned_old_batch_is_the_only_batch_cleanup_removes() {
        let (_directory, pair, staging) = staging_fixture();
        let area = initialize_owned_staging_root(&pair, &staging, "upload").unwrap();
        let batch = area.create_batch(7).unwrap();
        fs::write(batch.join("payload"), b"owned").unwrap();
        assert_eq!(area.cleanup_aged_batches(Duration::ZERO).unwrap(), 1);
        assert!(!batch.exists());
    }

    #[test]
    fn retained_recovery_batch_is_never_aged_out_or_removed() {
        let (_directory, pair, staging) = staging_fixture();
        let area = initialize_owned_staging_root(&pair, &staging, "download").unwrap();
        let batch = area.create_batch(8).unwrap();
        let payload = batch.join("previous-local");
        fs::write(&payload, b"preserve-local-bytes").unwrap();
        area.retain_batch(&batch).unwrap();

        assert_eq!(area.cleanup_aged_batches(Duration::ZERO).unwrap(), 0);
        assert_eq!(fs::read(&payload).unwrap(), b"preserve-local-bytes");
        assert!(area.remove_batch(&batch).is_err());
    }

    #[test]
    fn wrong_pair_binding_is_refused_without_altering_the_existing_root() {
        let (directory, pair, staging) = staging_fixture();
        let area = initialize_owned_staging_root(&pair, &staging, "upload").unwrap();
        let marker = staging.join(STAGING_ROOT_MARKER);
        let before = fs::read(&marker).unwrap();
        let other_pair = directory.path().join("other-pair");
        fs::create_dir(&other_pair).unwrap();
        assert!(initialize_owned_staging_root(&other_pair, &staging, "upload").is_err());
        assert_eq!(fs::read(&marker).unwrap(), before);
        drop(area);
    }

    /// Missing, damaged, or of another server: nobody can tell whose it is.
    #[test]
    fn a_work_folder_that_may_not_be_ours_is_named_and_can_be_moved_away() {
        let (_directory, pair, staging) = staging_fixture();
        initialize_owned_staging_root(&pair, &staging, "upload").unwrap();
        fs::write(staging.join("kept"), b"preserve").unwrap();
        let marker = staging.join(STAGING_ROOT_MARKER);
        let refused = || {
            let area = initialize_owned_staging_root(&pair, &staging, "upload");
            let Err(error) = area else {
                panic!("a folder without its marker was taken")
            };
            error.for_person()
        };
        let mut texts = Vec::new();
        fs::write(&marker, b"damaged").unwrap();
        texts.push(refused());
        fs::remove_file(&marker).unwrap();
        texts.push(refused());
        fs::create_dir(&marker).unwrap();
        texts.push(refused());
        for text in texts {
            let named = format!("\u{201c}{}\u{201d}", staging.display());
            assert!(text.contains(&named), "{text}");
            assert!(text.contains("cannot be sure"), "{text}");
            assert!(text.contains("Move this folder away"), "{text}");
            assert!(!text.contains("belongs to another server"), "{text}");
        }
        fs::rename(&staging, staging.with_extension("away")).unwrap();
        initialize_owned_staging_root(&pair, &staging, "upload").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_work_folder_open_to_others_is_not_blamed_on_the_disk() {
        use std::os::unix::fs::PermissionsExt;
        let (_directory, pair, staging) = staging_fixture();
        initialize_owned_staging_root(&pair, &staging, "upload").unwrap();
        fs::set_permissions(&staging, fs::Permissions::from_mode(0o755)).unwrap();
        let area = initialize_owned_staging_root(&pair, &staging, "upload");
        let text = area.err().unwrap().for_person();
        assert!(text.contains("Other users of this computer"), "{text}");
        let named = format!("\u{201c}{}\u{201d}", staging.display());
        assert!(text.contains(&named), "{text}");
        assert!(!text.contains("disk"), "{text}");
    }

    /// Every try says the same, because the folder does not stay.
    #[test]
    fn a_new_folder_that_is_open_to_others_is_a_matter_of_the_disk() {
        let directory = tempfile::tempdir().unwrap();
        let made = directory.path().join("made");
        fs::create_dir(&made).unwrap();
        let text = disk_keeps_nothing_private(&made).for_person();
        assert!(text.contains("on this disk"), "{text}");
        assert!(!made.exists());
        fs::create_dir(&made).unwrap();
        fs::write(made.join("kept"), b"preserve").unwrap();
        disk_keeps_nothing_private(&made);
        assert!(made.join("kept").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_staging_root_is_refused_without_touching_its_target() {
        use std::os::unix::fs::symlink;

        let (directory, pair, staging) = staging_fixture();
        let target = directory.path().join("unrelated");
        fs::create_dir(&target).unwrap();
        let preserved = target.join("preserve.txt");
        fs::write(&preserved, b"preserve").unwrap();
        symlink(&target, &staging).unwrap();
        assert!(initialize_owned_staging_root(&pair, &staging, "upload").is_err());
        assert_eq!(fs::read(&preserved).unwrap(), b"preserve");
    }
}
