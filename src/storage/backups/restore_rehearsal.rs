//! Validation runs a restore's own import and checks against a new, throwaway
//! database. It therefore cannot approve a backup that restore would reject.
//! The live database is neither read nor locked.

use std::path::Path;

use crate::{
    backup_v2::{V2ExtractedSnapshot, V2Limits},
    error::ApiResult,
    model::BackupTable,
    storage::Storage,
};

use super::restore_v2;

impl Storage {
    /// `scratch_dir` must exist and be private; the caller removes it.
    pub(crate) fn rehearse_backup_v2_restore(
        scratch_dir: &Path,
        snapshot: &V2ExtractedSnapshot,
        limits: V2Limits,
    ) -> ApiResult<()> {
        let scratch = open_scratch(scratch_dir)?;
        let mut conn = scratch.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let live_access_generation = restore_v2::clear_tables_in_tx(&tx)?;
        restore_v2::import_tables_in_tx(&tx, snapshot, limits, live_access_generation)
    }

    /// `scratch_dir` must exist and be private; the caller removes it.
    pub(crate) fn rehearse_legacy_restore(
        scratch_dir: &Path,
        tables: &[BackupTable],
        verified_blobs: &[(String, u64)],
    ) -> ApiResult<()> {
        open_scratch(scratch_dir)?.restore_backup_tables_inner(tables, verified_blobs, None)
    }
}

fn open_scratch(scratch_dir: &Path) -> ApiResult<Storage> {
    let scratch = Storage::open(scratch_dir.join("rehearsal.db"))?;
    // Nothing here outlives the check, so it need not reach the disk.
    scratch
        .conn
        .lock()
        .unwrap()
        .execute_batch("PRAGMA synchronous = OFF;")?;
    scratch.migrate()?;
    Ok(scratch)
}
