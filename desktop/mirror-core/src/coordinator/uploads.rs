//! What a pass does with uploads that an earlier one has begun.

use std::future::Future;

use chrono::{TimeDelta, Utc};

use crate::{
    http::Ending,
    open_uploads::{OpenUpload, OpenUploads, Stage, Upload},
    CurrentUpload, DesktopError, DriveHttpClient, LocalEntry, LocalTreeInspection, ReconcilePlan,
    RemoteEntry, RemoteEntryKind, RemoteFile, Result, SyncAction,
};

use super::SyncRun;

/// Drive ends a session a day after its last piece.
const LONGEST_HIDDEN: TimeDelta = TimeDelta::hours(25);

/// How often one pass may plan anew because of what it has found out about uploads.
const NEW_PLANS: usize = 3;

impl SyncRun {
    fn open_uploads(&self) -> Option<OpenUploads> {
        let (store, _) = self.progress.as_ref()?;
        Some(OpenUploads::beside(store, self.state.pair.as_ref()?))
    }

    /// An earlier pass has begun one and does not know yet what came of it. Also when
    /// that cannot be told.
    pub(crate) fn has_open_uploads(&self) -> bool {
        let Some(saved) = self.open_uploads() else {
            return false;
        };
        let open = saved.read();
        open.map_or(true, |open| open.iter().any(|open| !self.is_known(open)))
    }

    /// The upload of the action that `begin_item` has named.
    pub fn current_upload(&self) -> CurrentUpload<'_> {
        let planned = |action: &SyncAction| {
            let folder = self.target_folder(action.goes_to()).ok();
            Upload::planned(action, folder.and_then(|folder| folder.planned_id()))
        };
        CurrentUpload {
            run: Some(self),
            saved: self.open_uploads(),
            location: self.selected_pair_id().unwrap_or_default(),
            upload: self.current_item.as_ref().and_then(planned),
            look: None,
        }
    }

    /// The plan of a pass, after the uploads of earlier ones are settled.
    ///
    /// Drive may have completed one whose answer never came. The first plan did not
    /// know that, and its questions may be about nothing. Only then `list` is
    /// asked, and its listing takes the place of `remote`: a plan that knows the file
    /// has to find it there.
    pub async fn plan_and_settle<List>(
        &mut self,
        client: &DriveHttpClient,
        bearer_token: &str,
        remote: &mut Vec<RemoteEntry>,
        local: &LocalTreeInspection,
        list: impl Fn() -> List,
    ) -> Result<ReconcilePlan>
    where
        List: Future<Output = Result<Vec<RemoteEntry>>>,
    {
        // What the saved state holds needs no question any more. Asked before the plan:
        // that may find both sides equal, which is not saved yet. A list that cannot be
        // read now ends the pass, because without it an edit can look like a conflict.
        if let Some(saved) = self.open_uploads() {
            saved.keep(|open| !self.is_known(open))?;
        }
        let mut plan = self.plan(remote, local, Utc::now())?;
        for round in 0..NEW_PLANS {
            let settled = self.settle_uploads(client, bearer_token, &plan, remote, round > 0);
            match settled.await {
                Ok(()) => break,
                Err(DesktopError::ChangedDuringSync) => {}
                Err(error) => return Err(error),
            }
            *remote = list().await?;
            plan = self.plan(remote, local, Utc::now())?;
        }
        Ok(plan)
    }

    /// Cancel what this location, or one that is no longer configured, has begun
    /// to upload and `plan` does not need. Otherwise its size stays reserved
    /// in the workspace, and a large file may have no room for a second try. What
    /// only waits is kept.
    ///
    /// Called before the first action. One of them may turn out to be complete
    /// although its answer never came. Then both sides have shared that content,
    /// which the plan could not know: it is recorded, and the next pass plans
    /// from there. Without that a file edited since would look changed on both
    /// sides.
    async fn settle_uploads(
        &mut self,
        client: &DriveHttpClient,
        bearer_token: &str,
        plan: &ReconcilePlan,
        listing: &[RemoteEntry],
        listing_is_new: bool,
    ) -> Result<()> {
        let Some(saved) = self.open_uploads() else {
            return Ok(());
        };
        let mut open = saved.read()?;
        open.retain(|open| !self.is_known(open));
        if open.is_empty() {
            return Ok(());
        }
        let folder_of = |action: &SyncAction| match action.goes_to().parent() {
            Some(folder) if !folder.as_os_str().is_empty() => {
                plan.folders.get(folder).map(|id| Some(id.clone()))
            }
            _ => Some(self.selected_root()),
        };
        let needed = plan.actions.iter();
        let needed = needed.filter_map(|action| Upload::planned(action, folder_of(action)));
        let needed = needed.collect::<Vec<_>>();
        let here = self.selected_pair_id()?;
        let locations = self.configured_pair_ids()?;
        let pair = self.state.pair.as_ref();
        let root = pair.and_then(|pair| pair.remote_root_id.clone());
        let mut out_of_date = false;
        for open in open {
            let of_this = open.location == here;
            if !of_this && locations.contains(&open.location) {
                continue;
            }
            // One that is done holds no space, only its file may have to be recorded.
            if of_this && !open.is_done() {
                if !open.is_reachable_in(listing, root.as_deref()) {
                    keep_hidden(&saved, &open);
                    continue;
                }
                saved.mark(&open.session, Stage::Open);
                let is_needed = needed.iter().any(|upload| upload.is_same(&open.upload));
                if is_needed || self.waits_to_go_on(&open.upload, listing) {
                    continue;
                }
            }
            self.ensure_not_cancelled()?;
            let stop = self.current_upload();
            let ended = client
                .end_upload_patiently(bearer_token, &open.session, &stop)
                .await;
            let made = match ended {
                Ok(Ending::Completed(file)) if of_this => client
                    .file_made_by(bearer_token, &open)
                    .await
                    .map(|made| Some((file, made))),
                Ok(Ending::Over(over)) => {
                    let place = of_this.then(|| open.revision_of_place(listing));
                    saved.over(&open.session, &open.stage, over, place.flatten());
                    continue;
                }
                Ok(Ending::Completed(_)) => Ok(None),
                Err(error) => Err(error),
            };
            match made {
                Ok(None) => {}
                Ok(Some((_, Some(made)))) => {
                    saved.mark(&open.session, Stage::Done(made.id.clone()));
                    let mut rows = listing.iter();
                    out_of_date |= !listing_is_new
                        && !rows.any(|row| row.id == made.id && row.revision >= made.revision);
                    out_of_date |= self.record_made(&open.upload, made);
                    continue;
                }
                // Drive kept it beside another version, or shows it to nobody any more.
                Ok(Some((file, None))) => {
                    let mut rows = listing.iter();
                    out_of_date |=
                        !listing_is_new && !rows.any(|row| Some(&row.id) == file.as_ref());
                }
                // As everywhere, the pass ends when Drive or the line is in
                // trouble. This upload may be complete, and the plan would then
                // see a conflict that is none.
                Err(
                    error @ (DesktopError::Http(_)
                    | DesktopError::Server {
                        status: 401 | 408 | 429 | 500..=599,
                        ..
                    }
                    | DesktopError::SyncCancelledForDisconnect
                    | DesktopError::SyncCycleBudgetExceeded(_)),
                ) => return Err(error),
                // An answer in an unknown form: Drive ends it after a day.
                Err(_) => continue,
            }
            saved.forget(&open.session);
        }
        if out_of_date {
            return Err(DesktopError::ChangedDuringSync);
        }
        Ok(())
    }

    fn is_known(&self, open: &OpenUpload) -> bool {
        let base = open.upload.replaces.as_ref().map_or(0, |(_, base)| *base);
        let known = |file: &String| self.state.baseline.get(file);
        matches!(&open.stage, Stage::Done(file) if known(file).is_some_and(|row| row.revision > base))
    }

    /// Its item waits, for another program or for an answer, and in Drive nothing has
    /// happened that it does not fit. It goes on afterwards, unless Drive ends it, a day
    /// after its last piece.
    fn waits_to_go_on(&self, upload: &Upload, listing: &[RemoteEntry]) -> bool {
        let path = &upload.relative_path;
        let mut rows = listing.iter().filter(|row| !row.trashed);
        self.waits(path)
            && match &upload.replaces {
                Some((item, base)) => rows.any(|row| row.id == *item && row.revision == *base),
                None => !rows.any(|row| {
                    row.parent_id == upload.folder && path.file_name() == Some(row.name.as_ref())
                }),
            }
    }

    /// Returns whether that is news for the plan. When it cannot be noted yet, because its
    /// folder is not known either, this pass goes on, and the next one finds it here.
    fn record_made(&mut self, upload: &Upload, made: RemoteFile) -> bool {
        let known = self.state.baseline.get(&made.id);
        if known.is_some_and(|known| known.revision >= made.revision) {
            return false;
        }
        // Drive may have moved it since.
        let replaced = upload.replaces.as_ref();
        let replaced = replaced.and_then(|(item, _)| self.state.baseline.get(item));
        let parent_id = match replaced {
            Some(saved) => saved.parent_id.clone(),
            None => upload.folder.clone(),
        };
        let row = RemoteEntry {
            id: made.id,
            parent_id,
            name: made.name,
            kind: RemoteEntryKind::File,
            revision: made.revision,
            content_hash: made.content_hash,
            size_bytes: Some(upload.size_bytes),
            trashed: false,
        };
        // Both sides had that content at the place where the saved state has the folder.
        let saved = |id: &String| self.state.baseline.get(id);
        let name = upload.relative_path.file_name().unwrap_or_default();
        let place = match (&upload.replaces, &upload.folder) {
            (Some((item, _)), _) => saved(item).map(|saved| saved.relative_path.clone()),
            (None, Some(folder)) => saved(folder).map(|saved| saved.relative_path.join(name)),
            (None, None) => None,
        };
        let then = LocalEntry {
            relative_path: place.unwrap_or_else(|| upload.relative_path.clone()),
            content_hash: Some(upload.content_hash.clone()),
            size_bytes: upload.size_bytes,
            is_directory: false,
            directory_identity: None,
        };
        self.record_synced(&row, &then)
    }
}

/// Nothing is asked about it until its place is back, and then its space can be
/// freed. A clock that was changed does not keep it for ever.
fn keep_hidden(saved: &OpenUploads, open: &OpenUpload) {
    let now = Utc::now();
    let (since, place) = match open.stage {
        Stage::Hidden { since, place } => (since, place),
        _ => (now, None),
    };
    if (now - since).abs() > LONGEST_HIDDEN {
        saved.forget(&open.session);
    } else {
        saved.mark(&open.session, Stage::Hidden { since, place });
    }
}
