//! Terminal actions that publish remote bytes into the local mirror.

use shellx_drive_desktop_core::{
    DesktopError, DownloadPrecondition, DriveHttpClient, LocalEntry, RemoteEntry, RemoteEntryKind,
    Result as CoreResult, SyncAction, SyncPair, SyncRoot, SyncRun,
};

use super::operations::ActionOutcome;
use super::{inbound_move, transfer};

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute(
    run: &mut SyncRun,
    guard: &crate::platform::unix::filesystem::UnixRootGuard,
    client: &DriveHttpClient,
    token: &str,
    pair: &SyncPair,
    root: &SyncRoot,
    entries: &[RemoteEntry],
    action: &SyncAction,
) -> CoreResult<ActionOutcome> {
    match action {
        SyncAction::EnsureLocalDirectory {
            remote_id,
            relative_path,
        } => {
            guard.create_directory(relative_path)?;
            let identity = guard.local_directory_identity(relative_path)?;
            Ok(ActionOutcome::Synced(
                file(entries, remote_id, "folder")?.clone(),
                LocalEntry::directory(relative_path, identity),
            ))
        }
        SyncAction::Download {
            remote_id,
            relative_path,
            revision,
            precondition,
        } => {
            let file = file(entries, remote_id, "download")?;
            if file.kind != RemoteEntryKind::File || file.revision != *revision {
                return Err(DesktopError::InvalidState(
                    "Drive download target changed before transfer".to_string(),
                ));
            }
            Ok(transfer::download(
                guard,
                client,
                token,
                pair,
                root,
                file,
                relative_path,
                relative_path,
                precondition,
            )
            .await?
            .map_or_else(
                || {
                    let here = LocalEntry::downloaded(file, relative_path);
                    ActionOutcome::Synced(file.clone(), here)
                },
                ActionOutcome::Stop,
            ))
        }
        SyncAction::WriteRemoteConflictCopy {
            remote_id,
            local_path,
            conflict_path,
        } => {
            let file = file(entries, remote_id, "conflict")?;
            if file.kind != RemoteEntryKind::File {
                return Err(DesktopError::InvalidState(
                    "Drive conflict source is not a regular file".to_string(),
                ));
            }
            Ok(transfer::download(
                guard,
                client,
                token,
                pair,
                root,
                file,
                local_path,
                conflict_path,
                &DownloadPrecondition::Absent,
            )
            .await?
            .map_or(ActionOutcome::Continue, ActionOutcome::Stop))
        }
        SyncAction::MoveLocal {
            remote_id,
            from,
            to,
            precondition,
            folder_precondition,
        } => inbound_move::execute(
            run,
            guard,
            client,
            token,
            pair,
            root,
            entries,
            file(entries, remote_id, "local move")?,
            from,
            to,
            precondition,
            folder_precondition.as_ref(),
        )
        .await
        .map(|()| ActionOutcome::Continue),
        _ => Err(DesktopError::InvalidState(
            "macOS inbound executor received an outbound action".to_string(),
        )),
    }
}

fn file<'a>(entries: &'a [RemoteEntry], id: &str, operation: &str) -> CoreResult<&'a RemoteEntry> {
    entries
        .iter()
        .find(|entry| entry.id == id && !entry.trashed)
        .ok_or_else(|| {
            DesktopError::InvalidState(format!(
                "Drive {operation} source disappeared before terminal mutation"
            ))
        })
}
