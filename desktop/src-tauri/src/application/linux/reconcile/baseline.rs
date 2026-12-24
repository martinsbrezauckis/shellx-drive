//! Baseline finalization and manifest-row decoding.

use super::*;

/// See `SyncRun::finish_pass`. Hashes the local side under the pair's marker.
pub(super) fn finish_baseline(
    run: &mut SyncRun,
    local_reads: &mut ReadBudget,
    pair: &SyncPair,
    guard: &UnixRootGuard,
    planned: &[RemoteEntry],
    current: &[RemoteEntry],
) -> CoreResult<()> {
    run.ensure_not_cancelled()?;
    require_pair_marker(guard, pair)?;
    let local = final_local_tree(run, local_reads, guard, pair)?;
    require_pair_marker(guard, pair)?;
    run.ensure_not_cancelled()?;
    if run.finish_pass(planned, current, &local, Utc::now())? {
        run.append_active_activity(shellx_drive_desktop_core::ActivityEntry {
            at: Utc::now(),
            direction: "Sync".to_string(),
            relative_path: PathBuf::new(),
            result: "Linux Drive reconciliation completed.".to_string(),
        });
    }
    Ok(())
}

pub(super) fn remote_entry(file: shellx_drive_desktop_core::RemoteFile) -> CoreResult<RemoteEntry> {
    Ok(RemoteEntry {
        id: file.id,
        parent_id: file.parent_id,
        name: file.name,
        kind: match file.kind {
            shellx_drive_desktop_core::RemoteFileKind::File => RemoteEntryKind::File,
            shellx_drive_desktop_core::RemoteFileKind::Folder => RemoteEntryKind::Folder,
        },
        revision: file.revision,
        content_hash: file.content_hash,
        size_bytes: file
            .size_bytes
            .map(u64::try_from)
            .transpose()
            .map_err(|_| {
                DesktopError::InvalidState("Drive returned a negative file size".to_string())
            })?,
        trashed: file.trashed,
    })
}
