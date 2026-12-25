//! The actions of a plan, one after the other, and the answers to a question.
//!
//! A step looks once more at exactly its item, on both sides, and then changes it.
//! What it needs from the disk is in `LocalSide`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use chrono::Utc;

use crate::{
    created_remote_response_matches, download_is_current, download_precondition_matches,
    folder_remote_witness_matches, folder_subtree_matches_precondition, inspect_remote_paths,
    is_same_place, remote_move_response_matches, updated_remote_response_matches, CurrentUpload,
    DesktopError, DownloadPrecondition, DriveHttpClient, ExistingFileTransfer,
    FolderMovePrecondition, LocalEntry, LocalIssueKind, RemoteEntry, RemoteEntryKind, RemoteFile,
    RemoteFileKind, RemoteMoveTransfer, Result, ReviewAction, ReviewItem, ReviewKind, SyncAction,
    SyncPair, SyncRoot, SyncRun, TargetFolder,
};

mod answers;
mod download;
mod kept_listing;
mod listing;
mod local_side;
mod location;
mod moves;
mod uploads;

use answers::execute_answer;
use download::{download_file, kept_review, receive_body, size_of};
pub use kept_listing::KeptListing;
pub use listing::remote_entry;
use listing::{fresh_listing, may_write, to_write, LastListing, Listing};
pub use local_side::{Arrival, Body, Build, CopyToSend, LocalSide};
pub use location::{answer_question, sync_location};
use moves::{move_here, move_in_drive};
use uploads::{leaf, upload_existing, upload_new};

/// What every action of one pass works with.
struct Pass<'a, L> {
    client: &'a DriveHttpClient,
    token: &'a str,
    pair: &'a SyncPair,
    here: &'a L,
    sync_root: &'a SyncRoot,
    /// The listing that the plan was made from.
    remote: &'a [RemoteEntry],
    last_listing: LastListing,
}

/// What an action has done, before it is noted.
enum Done {
    /// The item is the same on both sides now.
    Same(RemoteEntry, LocalEntry),
    /// It is at the place here that the listing has for it.
    Moved,
    /// The end of the pass compares both sides.
    Nothing,
    /// Only a person can go on.
    Asks(ReviewItem),
}

impl<L: LocalSide> Pass<'_, L> {
    fn row(&self, id: &str) -> Result<&RemoteEntry> {
        let row = self.remote.iter().find(|row| row.id == id && !row.trashed);
        row.ok_or_else(|| {
            DesktopError::InvalidState("a planned item is not in the listing".to_string())
        })
    }

    /// See `TargetFolder`.
    fn folder_in_drive(
        &self,
        folder: &TargetFolder,
        item: &Path,
        current: &[RemoteEntry],
    ) -> Result<Option<String>> {
        folder.id_in_drive(item, self.pair.remote_root_id.as_deref(), current)
    }

    fn require_folder_here(&self, folder: &TargetFolder, item: &Path) -> Result<()> {
        folder.require_here(item, |folder| self.here.folder_identity(folder))
    }

    fn require_marker(&self) -> Result<()> {
        self.here.require_location()
    }
}

/// An action that cannot be done stops only what counts on it. See `end_item`.
async fn execute_actions<L: LocalSide>(
    run: &mut SyncRun,
    pass: &Pass<'_, L>,
    actions: &[SyncAction],
) -> Result<()> {
    for action in actions {
        if !run.begin_item(action)? {
            continue;
        }
        pass.here.between_steps();
        let done = match run.target_folder(action.goes_to()) {
            Ok(folder) => execute(run, pass, &folder, action).await,
            Err(error) => Err(error),
        };
        pass.here.between_steps();
        if let Err(error) = &done {
            pass.here.step_failed(action.item(), error);
            // Perhaps Drive is not any more what the last listing says.
            pass.last_listing.forget();
        }
        let question = done.map(|done| match done {
            Done::Same(row, here) => {
                run.record_synced(&row, &here);
                None
            }
            Done::Moved => {
                run.record_moved(pass.remote);
                None
            }
            Done::Nothing => None,
            Done::Asks(review) => Some(review),
        });
        run.end_item(question, pass.remote)?;
        pass.here.between_steps();
        run.ensure_not_cancelled()?;
    }
    Ok(())
}

async fn execute<L: LocalSide>(
    run: &SyncRun,
    pass: &Pass<'_, L>,
    folder: &TargetFolder,
    action: &SyncAction,
) -> Result<Done> {
    match action {
        SyncAction::EnsureLocalDirectory {
            remote_id,
            relative_path,
        } => {
            pass.require_folder_here(folder, relative_path)?;
            pass.here.make_folder(relative_path)?;
            let identity = pass.here.folder_identity(relative_path)?;
            let here = LocalEntry::directory(relative_path, identity);
            Ok(Done::Same(pass.row(remote_id)?.clone(), here))
        }
        SyncAction::Download {
            remote_id,
            relative_path,
            precondition,
            ..
        } => {
            let file = pass.row(remote_id)?;
            let question = download_file(
                run,
                pass,
                file,
                relative_path,
                folder,
                relative_path,
                precondition,
            )
            .await?;
            Ok(match question {
                Some(review) => Done::Asks(review),
                None => Done::Same(file.clone(), LocalEntry::downloaded(file, relative_path)),
            })
        }
        SyncAction::WriteRemoteConflictCopy {
            remote_id,
            local_path,
            conflict_path,
        } => {
            let file = pass.row(remote_id)?;
            let place_is_free = DownloadPrecondition::Absent;
            let question = download_file(
                run,
                pass,
                file,
                local_path,
                folder,
                conflict_path,
                &place_is_free,
            )
            .await?;
            Ok(question.map_or(Done::Nothing, Done::Asks))
        }
        SyncAction::UploadNew {
            relative_path,
            local,
            ..
        } => {
            let upload = run.current_upload();
            upload_new(pass, folder, relative_path, local, upload).await
        }
        SyncAction::UploadExisting {
            remote_id,
            relative_path,
            base_revision,
            local,
        } => {
            let (revision, upload) = (*base_revision, run.current_upload());
            upload_existing(pass, remote_id, relative_path, revision, local, upload).await
        }
        SyncAction::MoveLocal {
            remote_id,
            from,
            to,
            precondition,
            folder_precondition,
        } => {
            let inside = folder_precondition.as_ref();
            move_here(pass, remote_id, from, folder, to, precondition, inside).await?;
            Ok(Done::Moved)
        }
        SyncAction::MoveRemote {
            remote_id,
            from,
            to,
            base_revision,
            folder_precondition,
        } => {
            let inside = folder_precondition.as_ref();
            move_in_drive(pass, remote_id, from, folder, to, *base_revision, inside).await?;
            Ok(Done::Nothing)
        }
    }
}
