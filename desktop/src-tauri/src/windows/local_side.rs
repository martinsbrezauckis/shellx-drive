//! What the steps of a pass do on a Windows disk. See `LocalSide`.
//!
//! While a step works, every folder from the drive letter to its item is open, and
//! the handles let nobody rename, move or delete these folders. No handle follows a
//! link. So what a step has checked is still true when it renames.

use shellx_drive_desktop_core::{
    inspect_local_subtree, Arrival, Body, Build, CopyToSend, DirectoryIdentity, KnownFiles,
    LocalSide, LocalTreeInspection, PAYLOAD,
};
use windows_sys::Win32::{
    Foundation::GENERIC_READ,
    Storage::FileSystem::{DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE},
};

use super::{
    handle_relative_file::rename_open_file_at,
    pair_root_identity::PairRootGuard,
    replacement::{self, FrozenFile, Replaced},
    *,
};

/// The folder of a location, held for a pass or for an answer.
pub(super) struct HeldLocation<'a> {
    pair: &'a SyncPair,
    known: KnownFiles,
    _held: PairRootGuard,
}

impl<'a> HeldLocation<'a> {
    pub(super) fn hold(
        state: &DesktopState,
        pair: &'a SyncPair,
        known: KnownFiles,
    ) -> CoreResult<Self> {
        Ok(Self {
            pair,
            known,
            _held: guard_configured_pair_roots(state, &pair.local_root)?,
        })
    }

    fn root(&self) -> &Path {
        &self.pair.local_root
    }

    fn note_identities(
        &self,
        found: &mut LocalTreeInspection,
        mut check: impl FnMut() -> CoreResult<()>,
    ) -> CoreResult<()> {
        for entry in found.entries.iter_mut().filter(|entry| entry.is_directory) {
            check()?;
            let identity = capture_directory_identity(self.root(), &entry.relative_path);
            let identity = identity.map_err(|error| error.while_reading(&entry.relative_path))?;
            entry.directory_identity = Some(identity);
        }
        Ok(())
    }
}

impl LocalSide for HeldLocation<'_> {
    type Arrival = FromDrive;
    type Build = Built;

    fn known_files(&self) -> &KnownFiles {
        &self.known
    }

    fn everything(
        &self,
        reads: &mut ReadBudget,
        mut check: impl FnMut() -> CoreResult<()>,
    ) -> CoreResult<LocalTreeInspection> {
        let waiting = replacement::put_back_in(self.root());
        let mut found =
            inspect_local_tree_with_budget_and_cancellation(self.root(), reads, &mut check)?;
        self.note_identities(&mut found, check)?;
        found.issues.extend(waiting);
        Ok(found)
    }

    fn clean_up(&self) {
        remove_interrupted_transfers(self.root());
    }

    fn tell_what_has_no_place(&self, tell: impl FnMut(&Path, &Path) -> bool) {
        replacement::tell_what_has_no_place(self.root(), tell);
    }

    /// The folder itself is held.
    fn require_location(&self) -> CoreResult<()> {
        pair_marker::require_exact(self.root(), &PairMarker::from(self.pair))
    }

    fn folder_identity(&self, folder: &Path) -> CoreResult<DirectoryIdentity> {
        capture_directory_identity(self.root(), folder)
    }

    fn make_folder(&self, folder: &Path) -> CoreResult<()> {
        create_local_directory(self.root(), folder)
    }

    fn file(&self, file: &Path) -> CoreResult<LocalEntry> {
        let path = local_target(self.root(), file)?;
        let _folders = hold_folders_of(self.root(), file)?;
        let others_may = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let mut open = open_file(&path, GENERIC_READ, others_may).map_err(about(file))?;
        read_file(&mut open, file, &self.known)
    }

    fn everything_in(
        &self,
        folder: &Path,
        reads: &mut ReadBudget,
    ) -> CoreResult<LocalTreeInspection> {
        let _folders = hold_folders_of(self.root(), folder)?;
        let mut found = inspect_local_subtree(self.root(), folder, reads)?;
        self.note_identities(&mut found, || Ok(()))?;
        Ok(found)
    }

    fn name_in_the_way(&self, place: &Path, except: Option<&Path>) -> CoreResult<Option<PathBuf>> {
        let _folders = hold_folders_of(self.root(), place)?;
        let path = local_target(self.root(), place)?;
        let entries = fs::read_dir(path.parent().unwrap_or(self.root()))?;
        let names = entries.map(|entry| Ok(entry?.file_name()));
        let names = names.collect::<std::io::Result<Vec<_>>>()?;
        Ok(name_in_the_way(names, place, except))
    }

    fn free_room(&self) -> CoreResult<u64> {
        #[cfg(test)]
        if let Some(free) = story_tests::free_room() {
            return Ok(free);
        }
        free_bytes(self.root())
    }

    fn copy_to_send(&self, file: &Path, planned: &LocalEntry) -> CoreResult<CopyToSend> {
        // Nobody may write it while it is copied. A file that a program has open for
        // that waits until it is closed.
        let path = local_target(self.root(), file)?;
        let _folders = hold_folders_of(self.root(), file)?;
        let others_may = FILE_SHARE_READ | FILE_SHARE_DELETE;
        let mut source = open_file(&path, GENERIC_READ, others_may).map_err(about(file))?;
        let size = source.metadata()?.len();
        if size != planned.size_bytes {
            return Err(DesktopError::ChangedDuringSync);
        }
        let staging = upload_staging_root(self.root())?;
        let (area, batch) = create_owned_staging_batch(self.root(), &staging, "upload")?;
        let copied = (|| {
            let mut copy = create_private_file(&batch, Path::new(PAYLOAD), GENERIC_READ)?;
            let (hash, bytes) = self.known.read_and_copy(&mut source, &mut copy, size)?;
            copy.sync_all()?;
            let sent = LocalEntry {
                relative_path: file.to_path_buf(),
                content_hash: Some(hash),
                size_bytes: bytes,
                is_directory: false,
                directory_identity: None,
            };
            if !upload_precondition_matches(planned, &sent) {
                return Err(DesktopError::ChangedDuringSync);
            }
            copy.rewind()?;
            Ok((copy, bytes))
        })();
        match copied {
            Ok((file, size_bytes)) => Ok(CopyToSend {
                area,
                batch,
                file,
                size_bytes,
            }),
            Err(error) => {
                area.remove_batch(&batch).ok();
                Err(error)
            }
        }
    }

    fn move_item(
        &self,
        from: &Path,
        to: &Path,
        _is_folder: bool,
        check: impl FnOnce() -> CoreResult<()>,
    ) -> CoreResult<()> {
        move_entry(self.root(), from, self.root(), to, check)
    }

    fn receive(
        &self,
        place: &Path,
        planned: &DownloadPrecondition,
        size: u64,
    ) -> CoreResult<FromDrive> {
        let root = self.root();
        let folders = hold_folders_of(root, place)?;
        let replaces = *planned != DownloadPrecondition::Absent;
        if replaces {
            // One that another program has open would be downloaded in every pass,
            // and could not be replaced in any.
            FrozenFile::open(root, place)?;
        }
        ensure_windows_download_free_space(root, size)?;
        let staging = download_staging_root(root)?;
        let (area, batch) = create_owned_staging_batch(root, &staging, "download")?;
        let begun = (|| {
            replacement::require_one_disk(&batch, &folders)?;
            if replaces {
                replacement::note_place(&batch, place, folders.last().unwrap())?;
            }
            PrivateFile::begin(&batch, Path::new(PAYLOAD))
        })();
        match begun {
            Ok(body) => Ok(FromDrive {
                root: root.to_path_buf(),
                place: place.to_path_buf(),
                planned: planned.clone(),
                area,
                batch,
                body,
                known: self.known.clone(),
            }),
            Err(error) => {
                area.remove_batch(&batch).ok();
                Err(error)
            }
        }
    }

    #[cfg(test)]
    fn between_steps(&self) {
        story_tests::kill_point();
    }

    #[cfg(test)]
    fn step_failed(&self, item: &Path, error: &DesktopError) {
        story_tests::waits(item, error);
    }

    fn build(&self, bytes: u64) -> CoreResult<Built> {
        ensure_windows_download_free_space(self.root(), bytes)?;
        let staging = restore_staging_root(self.root())?;
        let (area, batch) = create_owned_staging_batch(self.root(), &staging, "restore")?;
        Ok(Built {
            root: self.root().to_path_buf(),
            area,
            batch,
        })
    }

    fn move_to_recovery(
        &self,
        item: &ReviewItem,
        check: impl FnOnce() -> CoreResult<()>,
    ) -> CoreResult<()> {
        let place = &item.relative_path;
        let recovery = recovery::new_place(self.root(), &item.id)?;
        let moved = (|| {
            let _above = pin_absolute_directory_chain(&recovery)?;
            if let Some(folder) = place.parent() {
                ensure_local_directory(&recovery, folder)?;
            }
            move_entry(self.root(), place, &recovery, place, check)
        })();
        if moved.is_err() {
            recovery::remove_empty(&recovery, place);
        }
        moved
    }
}

/// The content of a file on its way. Nobody else can write it: it is open from its
/// first byte until it has its place.
pub(super) struct PrivateFile {
    file: fs::File,
    hasher: Sha256,
}

impl PrivateFile {
    fn begin(batch: &Path, path: &Path) -> CoreResult<Self> {
        Ok(Self {
            file: create_private_file(batch, path, DELETE)?,
            hasher: Sha256::new(),
        })
    }
}

impl Body for PrivateFile {
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        self.hasher.update(chunk);
        self.file.write_all(chunk)
    }

    fn complete(&mut self) -> CoreResult<String> {
        self.file.sync_all()?;
        shellx_drive_desktop_core::validate_private_staging_file(&self.file)?;
        Ok(hex_digest(self.hasher.finalize_reset().as_slice()))
    }
}

pub(super) struct FromDrive {
    root: PathBuf,
    place: PathBuf,
    planned: DownloadPrecondition,
    area: OwnedStagingRoot,
    batch: PathBuf,
    body: PrivateFile,
    known: KnownFiles,
}

impl Body for FromDrive {
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        self.body.write(chunk)
    }

    fn complete(&mut self) -> CoreResult<String> {
        self.body.complete()
    }
}

impl Arrival for FromDrive {
    /// The old file is not copied: it goes aside itself.
    fn prepare(&mut self) -> CoreResult<()> {
        Ok(())
    }

    fn publish(self, check: impl FnOnce() -> CoreResult<()>) -> CoreResult<Option<PathBuf>> {
        let (root, place, new) = (&self.root, &self.place, &self.body.file);
        let result = match &self.planned {
            DownloadPrecondition::Absent => (|| {
                let folder = FolderOf::open(root, place, false)?;
                check()?;
                rename_open_file_at(new, &folder.handle, leaf_of(place)?, false)?;
                Ok(Replaced::Done)
            })(),
            planned => {
                let old = replacement::Old {
                    root,
                    place,
                    planned,
                    known: &self.known,
                };
                replacement::replace(old, new, &self.batch, check)
            }
        };
        if matches!(result, Ok(Replaced::OldOneIsAside)) {
            self.area.retain_batch(&self.batch)?;
            return Ok(Some(self.batch));
        }
        self.give_up();
        result.map(|_| None)
    }

    /// What cannot be removed now is removed when the next pass begins.
    fn give_up(self) {
        drop(self.body);
        self.area.remove_batch(&self.batch).ok();
    }
}

/// An item that comes back, in `payload` of its private folder.
pub(super) struct Built {
    root: PathBuf,
    area: OwnedStagingRoot,
    batch: PathBuf,
}

/// The item itself has no path in it.
fn in_payload(path: &Path) -> PathBuf {
    match path.as_os_str().is_empty() {
        true => PathBuf::from(PAYLOAD),
        false => Path::new(PAYLOAD).join(path),
    }
}

impl Build for Built {
    type Body = PrivateFile;

    fn make_folder(&mut self, path: &Path) -> CoreResult<()> {
        create_local_directory(&self.batch, &in_payload(path))
    }

    fn begin_file(&mut self, path: &Path, size: u64) -> CoreResult<PrivateFile> {
        ensure_windows_download_free_space(&self.batch, size)?;
        PrivateFile::begin(&self.batch, &in_payload(path))
    }

    fn publish(
        self,
        place: &Path,
        _is_folder: bool,
        check: impl FnOnce() -> CoreResult<()>,
    ) -> CoreResult<()> {
        let published = (|| {
            // Nobody can exchange something in it any more, and it is what was built.
            let _above = pin_absolute_directory_chain(&self.batch)?;
            self.area.validate_for_publication(&self.batch)?;
            move_entry(&self.batch, Path::new(PAYLOAD), &self.root, place, check)
        })();
        self.give_up();
        published
    }

    fn give_up(self) {
        self.area.remove_batch(&self.batch).ok();
    }
}

#[cfg(test)]
#[path = "local_side_tests.rs"]
pub(super) mod tests;
