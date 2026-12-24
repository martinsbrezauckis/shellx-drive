//! Rename or move here what Drive renamed or moved. When either side is not as
//! planned any more, the next pass plans from what is there then.

use std::path::Path;

use shellx_drive_desktop_core::{
    folder_remote_witness_matches, DesktopError, DownloadPrecondition, DriveHttpClient,
    FolderMovePrecondition, RemoteEntry, RemoteEntryKind, Result as CoreResult, SyncPair, SyncRoot,
    SyncRun,
};

use super::{local, remote};

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute(
    run: &mut SyncRun,
    guard: &crate::platform::unix::filesystem::UnixRootGuard,
    client: &DriveHttpClient,
    token: &str,
    pair: &SyncPair,
    root: &SyncRoot,
    entries: &[RemoteEntry],
    remote_file: &RemoteEntry,
    from: &Path,
    to: &Path,
    precondition: &DownloadPrecondition,
    folder: Option<&FolderMovePrecondition>,
) -> CoreResult<()> {
    let is_directory = remote_file.kind == RemoteEntryKind::Folder;
    let as_planned = || -> CoreResult<bool> {
        Ok(is_directory == folder.is_some()
            && local::inbound_move_matches(guard, pair, from, precondition, folder)?
            && guard.move_destination_is_free(from, to)?)
    };
    if !as_planned().unwrap_or(false)
        || !remote_matches(client, token, pair, root, remote_file, to, folder).await?
    {
        return Err(DesktopError::ChangedDuringSync);
    }
    remote::require_pair_marker(guard, pair)?;
    let moved = guard.move_entry_noreplace(from, to, is_directory, || {
        remote::require_pair_marker(guard, pair)?;
        if as_planned()? {
            Ok(())
        } else {
            Err(DesktopError::ChangedDuringSync)
        }
    });
    if moved.is_err() {
        return Err(DesktopError::ChangedDuringSync);
    }
    // Whatever the next request answers.
    run.record_moved(entries);
    if !remote_matches(client, token, pair, root, remote_file, to, folder).await? {
        return Err(DesktopError::ChangedDuringSync);
    }
    Ok(())
}

async fn remote_matches(
    client: &DriveHttpClient,
    token: &str,
    pair: &SyncPair,
    root: &SyncRoot,
    remote_file: &RemoteEntry,
    path: &Path,
    folder: Option<&FolderMovePrecondition>,
) -> CoreResult<bool> {
    if let Some(folder) = folder {
        let current = remote::fresh_entries(client, token, root).await?;
        Ok(folder_remote_witness_matches(
            folder,
            pair.remote_root_id.as_deref(),
            &current,
        ))
    } else {
        remote::fresh_file_matches(client, token, pair, root, remote_file, path).await
    }
}
