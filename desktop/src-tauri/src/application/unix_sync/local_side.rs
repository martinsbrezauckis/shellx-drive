//! What the steps of a pass do on a Linux or macOS disk. See `LocalSide`.
//!
//! The folder of the location is open for the whole pass. Every item is reached from
//! there, folder by folder, and no link is followed. A rename never replaces
//! (`renameat2`, `renameatx_np`). A file is replaced by an exchange in one step, and
//! its old body is kept until that is checked.

use std::{
    fs,
    io::{Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use shellx_drive_desktop_core::{
    download_staging_root, ensure_tree_has_no_links, hash_reader_bounded,
    initialize_owned_staging_root, inspect_local_tree_with_budget_and_cancellation,
    remove_interrupted_transfers, restore_staging_root, upload_precondition_matches,
    upload_staging_root, Arrival, Body, Build, CopyToSend, DesktopError, DirectoryIdentity,
    DownloadPrecondition, KnownFiles, LocalEntry, LocalScanLimits, LocalSide, LocalTreeInspection,
    OwnedStagingRoot, PairMarker, ReadBudget, Result as CoreResult, ReviewItem, SyncPair,
};

use super::recovery::{recovery_destination, remove_empty_recovery};
use crate::platform::unix::{
    download_space::{create_private_staged_file, free_bytes, DownloadSpaceBudget},
    filesystem::{PreparedReplacement, ReplacingPublication, UnixRootGuard},
};

const PAYLOAD: &str = "payload";
const A_DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Every private folder of this app gets another number.
fn next_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::AcqRel)
}

/// The folder of a location, held for a pass or for an answer.
pub(super) struct HeldLocation<'a> {
    pair: &'a SyncPair,
    guard: Arc<UnixRootGuard>,
}

impl<'a> HeldLocation<'a> {
    pub(super) fn hold(pair: &'a SyncPair, known: KnownFiles) -> CoreResult<Self> {
        // Every version for macOS has saved which folder it is. On Linux the first ones
        // did not, and there the mark in the folder decides.
        if cfg!(target_os = "macos") && pair.local_root_identity.is_none() {
            return Err(DesktopError::InvalidState(
                "the selected Drive folder has no macOS identity; pair it again".to_string(),
            ));
        }
        let guard = UnixRootGuard::acquire(&pair.local_root, pair.local_root_identity.as_ref())?;
        let guard = guard.with_known_files(known);
        guard.require_exact_pair_marker(&PairMarker::from(pair))?;
        Ok(Self {
            pair,
            guard: Arc::new(guard),
        })
    }

    pub(super) fn guard(&self) -> &UnixRootGuard {
        &self.guard
    }

    fn root(&self) -> &Path {
        &self.pair.local_root
    }

    /// A new private folder beside the location.
    fn private_folder(&self, area: &Path, kind: &str) -> CoreResult<(OwnedStagingRoot, PathBuf)> {
        let area = initialize_owned_staging_root(self.root(), area, kind)?;
        let batch = area.create_batch(next_number())?;
        Ok((area, batch))
    }
}

impl LocalSide for HeldLocation<'_> {
    type Arrival = FromDrive;
    type Build = Built;

    fn require_location(&self) -> CoreResult<()> {
        self.guard
            .ensure_identity("paired-root terminal boundary")?;
        self.guard
            .require_exact_pair_marker(&PairMarker::from(self.pair))
    }

    fn known_files(&self) -> &KnownFiles {
        self.guard.known_files()
    }

    fn everything(
        &self,
        reads: &mut ReadBudget,
        mut check: impl FnMut() -> CoreResult<()>,
    ) -> CoreResult<LocalTreeInspection> {
        let mut found =
            inspect_local_tree_with_budget_and_cancellation(self.root(), reads, &mut check)?;
        self.guard.observe_directory_identities(&mut found, check)?;
        Ok(found)
    }

    fn clean_up(&self) {
        remove_interrupted_transfers(self.root());
    }

    fn folder_identity(&self, folder: &Path) -> CoreResult<DirectoryIdentity> {
        self.guard.local_directory_identity(folder)
    }

    fn make_folder(&self, folder: &Path) -> CoreResult<()> {
        self.guard.create_directory(folder)
    }

    fn file(&self, file: &Path) -> CoreResult<LocalEntry> {
        self.guard.local_regular_entry(file)
    }

    fn everything_in(
        &self,
        folder: &Path,
        reads: &mut ReadBudget,
    ) -> CoreResult<LocalTreeInspection> {
        self.guard.local_subtree(folder, reads)
    }

    fn name_in_the_way(&self, place: &Path, except: Option<&Path>) -> CoreResult<Option<PathBuf>> {
        self.guard.name_in_the_way(place, except)
    }

    fn free_room(&self) -> CoreResult<u64> {
        #[cfg(test)]
        if let Some(free) = super::story_tests::free_room() {
            return Ok(free);
        }
        free_bytes(&fs::File::open(self.root())?)
    }

    fn copy_to_send(&self, file: &Path, planned: &LocalEntry) -> CoreResult<CopyToSend> {
        let mut source = self.guard.open_regular_file(file)?;
        let limit = LocalScanLimits::default().max_file_bytes;
        if source.metadata()?.len() > limit {
            return Err(DesktopError::ChangedDuringSync);
        }
        let area = upload_staging_root(self.root())?;
        let (area, batch) = self.private_folder(&area, "upload")?;
        area.cleanup_aged_batches(A_DAY).ok();
        let copied = (|| {
            let mut copy = create_private_staged_file(&batch.join(PAYLOAD))?;
            let known = self.known_files();
            let (hash, bytes) = known.read_and_copy(&mut source, &mut copy, limit)?;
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
            copy.seek(SeekFrom::Start(0))?;
            area.validate_for_publication(&batch)?;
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
        is_folder: bool,
        check: impl FnOnce() -> CoreResult<()>,
    ) -> CoreResult<()> {
        self.guard.move_entry_noreplace(from, to, is_folder, check)
    }

    fn receive(
        &self,
        place: &Path,
        planned: &DownloadPrecondition,
        size: u64,
    ) -> CoreResult<FromDrive> {
        // The old body of a replaced file is copied as well, see `prepare`.
        let space = DownloadSpaceBudget::new(size, old_bytes(planned));
        space.check_path(self.root())?;
        self.guard.require_parent(place)?;
        let area = download_staging_root(self.root())?;
        let (area, batch) = self.private_folder(&area, "download")?;
        let begun = create_private_staged_file(&batch.join(PAYLOAD))
            .and_then(|file| PrivateFile::begin(file, size, space));
        match begun {
            Ok(body) => Ok(FromDrive {
                guard: Arc::clone(&self.guard),
                place: place.to_path_buf(),
                planned: planned.clone(),
                area,
                batch,
                body,
                ready: None,
            }),
            Err(error) => {
                area.remove_batch(&batch).ok();
                Err(error)
            }
        }
    }

    fn build(&self, bytes: u64) -> CoreResult<Built> {
        DownloadSpaceBudget::new(bytes, 0).check_path(self.root())?;
        let area = restore_staging_root(self.root())?;
        let (area, batch) = self.private_folder(&area, "restore")?;
        match UnixRootGuard::acquire(&batch, None) {
            Ok(inside) => Ok(Built {
                guard: Arc::clone(&self.guard),
                area,
                batch,
                inside,
            }),
            Err(error) => {
                area.remove_batch(&batch).ok();
                Err(error)
            }
        }
    }

    fn move_to_recovery(
        &self,
        item: &ReviewItem,
        check: impl FnOnce() -> CoreResult<()>,
    ) -> CoreResult<()> {
        let place = &item.relative_path;
        let recovery = recovery_destination(self.pair, &item.id, Some(place))?;
        let moved = self
            .guard
            .move_entry_to_recovery(place, &recovery, item.is_directory, check);
        if moved.is_err() {
            remove_empty_recovery(&recovery, place);
        }
        moved
    }

    #[cfg(test)]
    fn between_steps(&self) {
        super::story_tests::kill_point();
    }

    #[cfg(test)]
    fn step_failed(&self, item: &Path, error: &DesktopError) {
        super::story_tests::waits(item, error);
    }
}

fn old_bytes(planned: &DownloadPrecondition) -> u64 {
    match planned {
        DownloadPrecondition::Absent => 0,
        DownloadPrecondition::ExactLocal { size_bytes, .. } => *size_bytes,
    }
}

/// The content of a file on its way.
pub(super) struct PrivateFile {
    file: fs::File,
    size: u64,
    space: DownloadSpaceBudget,
}

impl PrivateFile {
    fn begin(file: fs::File, size: u64, space: DownloadSpaceBudget) -> CoreResult<Self> {
        space.check_file(&file)?;
        Ok(Self { file, size, space })
    }
}

impl Body for PrivateFile {
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        self.space.write_chunk(&mut self.file, chunk)
    }

    /// Read back from the disk, so this is the hash of what is really there.
    fn complete(&mut self) -> CoreResult<String> {
        self.file.sync_all()?;
        self.file.seek(SeekFrom::Start(0))?;
        let (hash, bytes) = hash_reader_bounded(&self.file, self.size)?;
        match bytes == self.size {
            true => Ok(hash),
            false => Err(DesktopError::ChangedDuringSync),
        }
    }
}

pub(super) struct FromDrive {
    guard: Arc<UnixRootGuard>,
    place: PathBuf,
    planned: DownloadPrecondition,
    area: OwnedStagingRoot,
    batch: PathBuf,
    body: PrivateFile,
    /// A replacement, with a copy of the old body.
    ready: Option<PreparedReplacement>,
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
    fn prepare(&mut self) -> CoreResult<()> {
        self.area.validate_for_publication(&self.batch)?;
        let DownloadPrecondition::ExactLocal {
            content_hash,
            size_bytes,
            is_directory,
        } = &self.planned
        else {
            return Ok(());
        };
        DownloadSpaceBudget::new(0, *size_bytes).check_path(&self.batch)?;
        let old = LocalEntry {
            relative_path: self.place.clone(),
            content_hash: content_hash.clone(),
            size_bytes: *size_bytes,
            is_directory: *is_directory,
            directory_identity: None,
        };
        let new = self.batch.join(PAYLOAD);
        let ready = self
            .guard
            .prepare_staged_file_replacement(&new, &self.place, &old)?;
        self.ready = Some(ready.ok_or(DesktopError::ChangedDuringSync)?);
        Ok(())
    }

    fn publish(mut self, check: impl FnOnce() -> CoreResult<()>) -> CoreResult<Option<PathBuf>> {
        let guard = &self.guard;
        let result = match (self.ready.take(), &self.planned) {
            (Some(ready), _) => ready.publish(guard, check),
            (None, DownloadPrecondition::Absent) => (|| {
                check()?;
                if !guard.local_entry_is_absent(&self.place)? {
                    return Err(DesktopError::ChangedDuringSync);
                }
                guard.publish_staged_file(&self.batch.join(PAYLOAD), &self.place, false)?;
                Ok(ReplacingPublication::Published)
            })(),
            (None, _) => Err(DesktopError::InvalidState(
                "a replacement was not prepared".to_string(),
            )),
        };
        // Only when the two were exchanged and something is wrong since. The bytes of
        // the person are in that folder then, and stay there.
        if let Ok(ReplacingPublication::NeedsReview {
            recovery_leaf: Some(_),
        }) = &result
        {
            self.area.retain_batch(&self.batch)?;
            return Ok(Some(self.batch));
        }
        self.give_up();
        match result? {
            ReplacingPublication::Published => Ok(None),
            ReplacingPublication::NeedsReview { .. } => Err(DesktopError::ChangedDuringSync),
        }
    }

    /// What cannot be removed now is removed when the next pass begins.
    fn give_up(self) {
        self.area.remove_batch(&self.batch).ok();
    }
}

/// An item that comes back, in `payload` of its private folder.
pub(super) struct Built {
    guard: Arc<UnixRootGuard>,
    area: OwnedStagingRoot,
    batch: PathBuf,
    inside: UnixRootGuard,
}

impl Built {
    /// Nobody else can have put something into it.
    fn require_untouched(&self) -> CoreResult<()> {
        self.area.validate_for_publication(&self.batch)?;
        ensure_tree_has_no_links(&self.batch)
    }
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
        self.inside.create_directory(&in_payload(path))
    }

    fn begin_file(&mut self, path: &Path, size: u64) -> CoreResult<PrivateFile> {
        let file = self.inside.create_private_staging_file(&in_payload(path))?;
        PrivateFile::begin(file, size, DownloadSpaceBudget::new(size, 0))
    }

    fn publish(
        self,
        place: &Path,
        is_folder: bool,
        check: impl FnOnce() -> CoreResult<()>,
    ) -> CoreResult<()> {
        let built = self.batch.join(PAYLOAD);
        let published = self.require_untouched().and_then(|()| {
            self.guard
                .publish_staged_entry_noreplace(&built, place, is_folder, || {
                    self.require_untouched()?;
                    check()
                })
        });
        self.give_up();
        published
    }

    fn give_up(self) {
        self.area.remove_batch(&self.batch).ok();
    }
}

#[cfg(test)]
mod tests;
