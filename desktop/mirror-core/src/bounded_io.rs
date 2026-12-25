use std::{
    fs,
    future::Future,
    io::{Read, Write},
    path::Path,
    sync::{Arc, Mutex},
};

use sha2::{Digest, Sha256};

use crate::{
    hex_digest,
    known_files::{FileStamp, Looks, Next, ReadPerPass, Reading},
    measure_local_tree_usage, DesktopError, KnownFiles, LocalScanLimits, Result,
};

pub(crate) const BUFFER_BYTES: usize = 128 * 1024;

/// Preserve the established room for admission, terminal and move rechecks,
/// but share it across every configured root in one cycle.
pub fn sync_cycle_local_read_limit() -> u64 {
    LocalScanLimits::default()
        .max_total_file_bytes
        .saturating_mul(6)
}

tokio::task_local! {
    static CYCLE_READ_BUDGET: Arc<Mutex<ReadBudget>>;
}

/// Cover all local hashing and upload snapshot reads in one async sync cycle,
/// including terminal rechecks reached through platform-specific helpers.
pub async fn with_cycle_read_budget<F: Future>(max_bytes: u64, future: F) -> F::Output {
    CYCLE_READ_BUDGET
        .scope(
            Arc::new(Mutex::new(ReadBudget::new_cycle(max_bytes))),
            future,
        )
        .await
}

/// The same for the answer to a question about one item. It may have to read everything in
/// the item at once, so however much that is comes on top of the room of a cycle.
pub async fn with_read_budget_for_answer<F: Future>(
    location: &Path,
    item: &Path,
    answered: F,
) -> F::Output {
    let room = room_for_answer(sync_cycle_local_read_limit(), location, item);
    with_cycle_read_budget(room, answered).await
}

fn room_for_answer(cycle: u64, location: &Path, item: &Path) -> u64 {
    // One file always fits into a cycle, and what cannot be looked into is refused later.
    let folder = measure_local_tree_usage(&location.join(item));
    cycle.saturating_add(folder.map_or(0, |folder| folder.logical_bytes))
}

fn charge_cycle_read(bytes: u64) -> Result<()> {
    CYCLE_READ_BUDGET
        .try_with(|budget| {
            budget
                .lock()
                .map_err(|_| {
                    DesktopError::InvalidState("sync cycle read budget lock failed".to_string())
                })?
                .charge(bytes)
        })
        .unwrap_or(Ok(()))
}

#[derive(Debug)]
pub struct ReadBudget {
    remaining_bytes: u64,
    cycle: bool,
    looks: Option<Looks>,
}

impl ReadBudget {
    pub fn new(max_bytes: u64) -> Self {
        Self {
            remaining_bytes: max_bytes,
            cycle: false,
            looks: None,
        }
    }

    pub fn new_cycle(max_bytes: u64) -> Self {
        Self {
            remaining_bytes: max_bytes,
            cycle: true,
            looks: None,
        }
    }

    /// A pass over the location of these files begins. A file that is as it was is not
    /// read. The others are, up to what a location could hold before; a file that does
    /// not fit in any more is left for the next pass.
    pub fn begin_pass(&mut self, known: &KnownFiles) {
        let limits = LocalScanLimits::default();
        let per_pass = ReadPerPass {
            new: limits.max_total_file_bytes.min(self.remaining_bytes),
            again: limits.max_file_bytes.min(self.remaining_bytes),
        };
        self.looks = Some(Looks::new(known, per_pass));
    }

    /// The look at the end of that pass comes.
    pub fn begin_last_look(&mut self) {
        if let Some(looks) = &mut self.looks {
            looks.begin_last();
        }
    }

    /// Files are left, and a pass that begins at once gets further with them.
    pub fn goes_on(&self) -> bool {
        self.looks.as_ref().is_some_and(Looks::goes_on)
    }

    /// For a folder that is about to be renamed or moved. That changes no content.
    pub fn for_a_move(known: &KnownFiles) -> Self {
        Self {
            looks: Some(Looks::for_a_step(known, false)),
            ..Self::new(u64::MAX)
        }
    }

    /// For a folder that a person has decided about: read everything in it.
    pub fn for_everything(known: &KnownFiles) -> Self {
        Self {
            looks: Some(Looks::for_a_step(known, true)),
            ..Self::new(u64::MAX)
        }
    }

    /// What to do with an opened file. Nothing is known about one without a stamp, or
    /// when this is no look at a location.
    pub(crate) fn next(&mut self, file: &fs::File) -> Option<Next> {
        let looks = self.looks.as_mut()?;
        let next = looks.next(FileStamp::of(file)?, self.remaining_bytes);
        if let Next::Read(reading) = &next {
            let size = reading.stamp().size;
            self.remaining_bytes = self.remaining_bytes.saturating_sub(size);
        }
        Some(next)
    }

    /// The reading has failed after so many bytes.
    pub(crate) fn failed(&mut self, reading: &Reading, read: u64) {
        let unread = reading.stamp().size.saturating_sub(read);
        self.remaining_bytes = self.remaining_bytes.saturating_add(unread);
        if let Some(looks) = &mut self.looks {
            looks.failed(reading, unread);
        }
    }

    /// See `Looks::leave`.
    pub(crate) fn leave(&mut self, reading: &Reading) -> bool {
        self.looks
            .as_mut()
            .is_some_and(|looks| looks.leave(reading))
    }

    pub(crate) fn end_reading(&mut self, reading: Reading, hash: &str, bytes: u64) {
        if let Some(looks) = &mut self.looks {
            looks.end_reading(reading, hash, bytes);
        }
    }

    /// The look at the whole location is over.
    pub(crate) fn end_look(&self, saw_everything: bool) {
        if let Some(looks) = &self.looks {
            looks.end(saw_everything);
        }
    }

    #[cfg(test)]
    pub(crate) fn with_looks(looks: Looks) -> Self {
        Self {
            looks: Some(looks),
            ..Self::new(u64::MAX)
        }
    }

    #[cfg(test)]
    pub(crate) fn remaining(&self) -> u64 {
        self.remaining_bytes
    }

    pub fn charge(&mut self, bytes: u64) -> Result<()> {
        self.remaining_bytes = self.remaining_bytes.checked_sub(bytes).ok_or_else(|| {
            let message = "local reads exceeded their byte budget".to_string();
            if self.cycle {
                DesktopError::SyncCycleBudgetExceeded(message)
            } else {
                DesktopError::InvalidState(message)
            }
        })?;
        Ok(())
    }
}

pub fn hash_reader_bounded(mut reader: impl Read, max_bytes: u64) -> Result<(String, u64)> {
    hash_and_copy_reader_bounded(
        &mut reader,
        Option::<&mut std::io::Sink>::None,
        max_bytes,
        &mut || Ok(()),
    )
}

pub fn hash_reader_bounded_with_cancellation(
    mut reader: impl Read,
    max_bytes: u64,
    mut check: impl FnMut() -> Result<()>,
) -> Result<(String, u64)> {
    hash_and_copy_reader_bounded(
        &mut reader,
        Option::<&mut std::io::Sink>::None,
        max_bytes,
        &mut check,
    )
}

pub fn copy_and_hash_reader_bounded(
    mut reader: impl Read,
    mut destination: impl Write,
    max_bytes: u64,
) -> Result<(String, u64)> {
    hash_and_copy_reader_bounded(&mut reader, Some(&mut destination), max_bytes, &mut || {
        Ok(())
    })
}

fn hash_and_copy_reader_bounded<R: Read, W: Write>(
    reader: &mut R,
    mut destination: Option<&mut W>,
    max_bytes: u64,
    check: &mut impl FnMut() -> Result<()>,
) -> Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; BUFFER_BYTES];
    let mut total = 0_u64;
    loop {
        check()?;
        let remaining_plus_boundary = max_bytes
            .saturating_sub(total)
            .saturating_add(1)
            .min(buffer.len() as u64) as usize;
        let read = reader.read(&mut buffer[..remaining_plus_boundary])?;
        if read == 0 {
            break;
        }
        total = total.checked_add(read as u64).ok_or_else(|| {
            DesktopError::InvalidState("local read byte count overflowed".to_string())
        })?;
        if total > max_bytes {
            // It is being written.
            return Err(DesktopError::ChangedDuringSync);
        }
        charge_cycle_read(read as u64)?;
        if let Some(destination) = destination.as_deref_mut() {
            destination.write_all(&buffer[..read])?;
        }
        hasher.update(&buffer[..read]);
    }
    Ok((hex_digest(hasher.finalize().as_slice()), total))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::Cursor;

    #[tokio::test]
    async fn cycle_counts_reads_across_independent_hash_calls() {
        with_cycle_read_budget(5, async {
            assert!(hash_reader_bounded(Cursor::new([1_u8; 3]), 3).is_ok());
            assert!(hash_reader_bounded(Cursor::new([2_u8; 2]), 2).is_ok());
            assert!(matches!(
                hash_reader_bounded(Cursor::new([3_u8; 1]), 1),
                Err(DesktopError::SyncCycleBudgetExceeded(_))
            ));
        })
        .await;
    }

    use super::*;

    /// A folder can hold more than a cycle may read. A person who has decided about it
    /// must not be refused each time.
    #[tokio::test]
    async fn an_answer_has_room_for_everything_in_its_item() {
        let location = tempfile::tempdir().unwrap();
        let folder = Path::new("folder");
        fs::create_dir_all(location.path().join("folder/in it")).unwrap();
        fs::write(location.path().join("folder/one"), "123").unwrap();
        fs::write(location.path().join("folder/in it/two"), "4567").unwrap();
        fs::write(location.path().join("beside"), "8").unwrap();
        for (item, room) in [
            (folder, 8),
            (Path::new("beside"), 1),
            (Path::new("gone"), 1),
        ] {
            assert_eq!(room_for_answer(1, location.path(), item), room, "{item:?}");
        }
        with_cycle_read_budget(room_for_answer(1, location.path(), folder), async {
            let mut reads = ReadBudget::for_everything(&KnownFiles::default());
            let found = crate::inspect_local_subtree(location.path(), folder, &mut reads);
            assert_eq!(found.unwrap().entries.len(), 4);
        })
        .await;
    }

    #[test]
    fn bounded_copy_hashes_exact_bytes_and_rejects_the_boundary_byte() {
        let mut copied = Vec::new();
        let (hash, bytes) =
            copy_and_hash_reader_bounded(Cursor::new(b"safe"), &mut copied, 4).unwrap();
        assert_eq!(bytes, 4);
        assert_eq!(copied, b"safe");
        assert_eq!(
            hash,
            hash_reader_bounded(Cursor::new(b"safe"), 4).unwrap().0
        );

        let mut oversized_copy = Vec::new();
        assert!(
            copy_and_hash_reader_bounded(Cursor::new(b"unsafe"), &mut oversized_copy, 4,).is_err()
        );
        assert!(oversized_copy.len() <= 4);
    }

    #[test]
    fn read_budget_is_aggregate_and_fails_closed() {
        let mut budget = ReadBudget::new(4);
        budget.charge(1).unwrap();
        budget.charge(3).unwrap();
        assert!(budget.charge(1).is_err());
    }

    #[test]
    fn hashing_observes_cancellation_between_bounded_chunks() {
        let checks = Cell::new(0_u8);
        let payload = vec![b'x'; BUFFER_BYTES * 3];
        let result = hash_reader_bounded_with_cancellation(
            Cursor::new(payload),
            (BUFFER_BYTES * 3) as u64,
            || {
                let next = checks.get() + 1;
                checks.set(next);
                if next >= 2 {
                    return Err(DesktopError::SyncCancelledForDisconnect);
                }
                Ok(())
            },
        );
        assert!(matches!(
            result,
            Err(DesktopError::SyncCancelledForDisconnect)
        ));
        assert_eq!(checks.get(), 2);
    }
}
