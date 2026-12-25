//! Renames and moves of files and folders, on either side.
//!
//! When something is not as it was planned any more, nothing is moved, and the
//! next pass plans from what is there then.

use super::*;
use crate::ReadBudget;

/// Rename or move here what Drive renamed or moved.
#[allow(clippy::too_many_arguments)]
pub(super) async fn move_here<L: LocalSide>(
    pass: &Pass<'_, L>,
    remote_id: &str,
    from: &Path,
    folder: &TargetFolder,
    to: &Path,
    precondition: &DownloadPrecondition,
    inside: Option<&FolderMovePrecondition>,
) -> Result<()> {
    let planned = pass.row(remote_id)?;
    let is_directory = planned.kind == RemoteEntryKind::Folder;
    if is_directory != inside.is_some() {
        return Err(DesktopError::ChangedDuringSync);
    }
    let root = pass.pair.remote_root_id.as_deref();
    let look = |listing: &Listing| {
        let there = match inside {
            Some(inside) => folder_remote_witness_matches(inside, root, &listing.rows),
            None => remote_file_matches(&listing.rows, root, planned, to),
        };
        there.then_some(()).ok_or(DesktopError::ChangedDuringSync)
    };
    pass.ask_drive(look).await?;
    let here = pass.here;
    here.move_item(from, to, is_directory, || {
        pass.require_marker()?;
        pass.require_folder_here(folder, to)?;
        let as_planned = local_move_matches(here, from, precondition, inside)?
            && here.name_in_the_way(to, Some(from))?.is_none();
        as_planned
            .then_some(())
            .ok_or(DesktopError::ChangedDuringSync)
    })
}

/// Rename or move in Drive what somebody renamed or moved here.
#[allow(clippy::too_many_arguments)]
pub(super) async fn move_in_drive<L: LocalSide>(
    pass: &Pass<'_, L>,
    remote_id: &str,
    from: &Path,
    folder: &TargetFolder,
    to: &Path,
    base_revision: i64,
    inside: Option<&FolderMovePrecondition>,
) -> Result<()> {
    pass.require_marker()?;
    let root = pass.pair.remote_root_id.as_deref();
    let look = to_write(|current| {
        let mapping = inspect_remote_paths(current, root)?;
        let source = current.iter().find(|row| {
            let is_folder = row.kind == RemoteEntryKind::Folder;
            row.id == remote_id
                && !row.trashed
                && row.revision == base_revision
                && is_folder == inside.is_some()
        });
        let source = source.ok_or(DesktopError::ChangedDuringSync)?;
        let is_there = mapping.paths.get(remote_id).map(PathBuf::as_path) == Some(from);
        if !is_there || mapping.is_taken(to, Some(remote_id)) {
            return Err(DesktopError::ChangedDuringSync);
        }
        Ok((source.clone(), pass.folder_in_drive(folder, to, current)?))
    });
    let (source, parent) = pass.ask_drive(look).await?;
    if !outbound_local_move_matches(pass.here, to, &source, inside)? {
        return Err(DesktopError::ChangedDuringSync);
    }
    let name = leaf(to)?;
    pass.require_marker()?;
    let moved = pass
        .client
        .move_remote_file(
            pass.token,
            remote_id,
            base_revision,
            parent.as_deref(),
            name,
        )
        .await?;
    match moved {
        RemoteMoveTransfer::Moved(moved)
            if remote_move_response_matches(
                &moved,
                remote_id,
                &pass.pair.workspace_id,
                base_revision,
                parent.as_deref(),
                name,
            ) =>
        {
            pass.last_listing.note(&remote_entry(moved)?);
            Ok(())
        }
        _ => Err(DesktopError::ChangedDuringSync),
    }
}

/// This file has the planned body in Drive, and its name there is this place here.
/// Another item without a usable name does not matter.
fn remote_file_matches(
    current: &[RemoteEntry],
    root: Option<&str>,
    planned: &RemoteEntry,
    place: &Path,
) -> bool {
    let row = current.iter().find(|row| row.id == planned.id);
    let same = row.is_some_and(|row| {
        !row.trashed
            && row.kind == planned.kind
            && row.revision == planned.revision
            && row.content_hash == planned.content_hash
            && row.size_bytes == planned.size_bytes
    });
    let mapping = inspect_remote_paths(current, root);
    same && mapping
        .is_ok_and(|mapping| mapping.paths.get(&planned.id).map(PathBuf::as_path) == Some(place))
}

/// The item is here as it was planned. For a folder that means everything in it.
fn local_move_matches(
    here: &impl LocalSide,
    source: &Path,
    precondition: &DownloadPrecondition,
    folder: Option<&FolderMovePrecondition>,
) -> Result<bool> {
    match folder {
        Some(folder) => local_folder_matches(here, source, folder),
        None => {
            let current = here.file(source)?;
            Ok(download_precondition_matches(precondition, Some(&current)))
        }
    }
}

/// The same for an item that was moved here and goes to the same place in Drive.
fn outbound_local_move_matches(
    here: &impl LocalSide,
    destination: &Path,
    remote: &RemoteEntry,
    folder: Option<&FolderMovePrecondition>,
) -> Result<bool> {
    match folder {
        Some(folder) => local_folder_matches(here, destination, folder),
        None => {
            let local = here.file(destination)?;
            Ok(local.content_hash == remote.content_hash
                && Some(local.size_bytes) == remote.size_bytes)
        }
    }
}

fn local_folder_matches(
    here: &impl LocalSide,
    folder: &Path,
    planned: &FolderMovePrecondition,
) -> Result<bool> {
    if here.folder_identity(folder)? != planned.identity {
        return Ok(false);
    }
    let mut reads = ReadBudget::for_a_move(here.known_files());
    let local = here.everything_in(folder, &mut reads)?;
    let mut issues = local.issues.iter();
    if let Some(open) = issues.find(|issue| issue.kind == LocalIssueKind::Open) {
        return Err(DesktopError::InUse(open.path.clone()));
    }
    // Nobody knows what would go along with an item that cannot be listed.
    Ok(local.issues.is_empty()
        && folder_subtree_matches_precondition(planned, folder, &local.entries))
}
