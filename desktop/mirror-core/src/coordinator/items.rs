//! The actions of a pass, one after the other.
//!
//! An action that cannot be done concerns its own item and what counts on it. The
//! rest of the location goes on in the same pass, and the next pass tries again.
//! It becomes a message only when it lasts. An error that says something about
//! the location, the account or the network still ends the pass.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    path::{Path, PathBuf},
};

use crate::{
    conflicts::{item_of, moved_review},
    is_open_elsewhere,
    local_scan::blocked_by_windows,
    BaselineEntry, DesktopError, LocalIssueKind, LocalTreeInspection, ReconcilePlan, RemoteEntry,
    Result, ReviewItem, ReviewKind, SyncAction, UnfinishedExchange, Waiting,
};

use super::{finish_pass::shown, SyncRun, TargetFolder};

/// After so many failures in one direction, the rest of that direction waits for
/// the next pass: more often than not they all have the same cause.
const MAX_FAILURES: usize = 10;
/// How many of the items that failed before are tried again in one pass. The
/// others take turns, so that they never keep a new item from its turn.
const MAX_RETRIES: usize = 5;

/// What this pass knows about its items.
#[derive(Default)]
pub(super) struct Items {
    /// What the plan leaves as it is. Its actions are chosen by that already.
    pub waiting: Waiting,
    /// What the actions that failed have left as it was.
    undone: Waiting,
    /// The folders that new and moved items of this pass go into, by their place.
    pub folders: BTreeMap<PathBuf, TargetFolder>,
    /// What this cycle has no room for. See `share.rs`.
    pub left_out: BTreeSet<(PathBuf, bool)>,
    /// The downloads that write over a file, by their place.
    pub exchanges: BTreeMap<PathBuf, UnfinishedExchange>,
    /// What this pass puts at a free place here or at its own one, until it is saved.
    pub arrivals: Vec<UnfinishedExchange>,
    /// The folders that this pass has made, until they are saved.
    pub made: BTreeSet<PathBuf>,
    /// They could not be saved, so they stay empty in this pass.
    pub folders_wait: bool,
    /// Files that another program has open.
    pub open: BTreeSet<PathBuf>,
    /// Something was left for the next pass that needs nobody.
    pub retry: bool,
    /// Open questions that this plan could not ask because their folder moves.
    asked_later: BTreeSet<String>,
    /// The next plan has a question that this one could not ask.
    pub asks_next: bool,
    /// An action found its item open in another program.
    pub found_open: bool,
    /// The first action has begun.
    begun: bool,
    /// An action did what was planned.
    pub done: bool,
    /// No copy of a conflict may be written in this pass.
    copies_wait: bool,
    /// The app cannot keep a record of its uploads in this pass.
    no_upload_record: bool,
    failed: BTreeMap<PathBuf, Failure>,
    /// Items that failed before and are not tried in this pass.
    pub set_aside: BTreeSet<PathBuf>,
    failures_to_drive: usize,
    failures_from_drive: usize,
    storage_is_full: bool,
    asked_before: BTreeSet<String>,
}

#[derive(Debug)]
enum Obstacle {
    /// Drive has a newer state, or somebody moved or changed it here.
    Changed,
    Refused(u16),
    /// The workspace has no room for anything more.
    StorageLimit,
    /// The rights on this computer.
    NoAccess,
    /// The app could not save what it has to know first: the question about a
    /// conflict before its copy, the record of an upload before its first byte, or
    /// that a file takes the place of another one.
    NotSaved,
    /// This disk has no room for the copy that is sent, in words for the person.
    NoRoom(String),
    /// Anything else about this item on this computer, in words for the person.
    Here(String),
}

struct Failure {
    why: Obstacle,
    /// A file that is edited all the time has a new revision each time.
    revision: Option<i64>,
}

/// An item that failed in the last passes that tried it.
pub(super) struct FailedBefore {
    failure: Failure,
    times: usize,
    last_tried: u64,
}

/// What the passes of one location remember of such items.
#[derive(Default)]
pub(super) struct FailedItems {
    items: BTreeMap<PathBuf, FailedBefore>,
    passes: u64,
    storage_was_full: bool,
    /// How many passes in a row had no record of their uploads.
    without_record: usize,
}

impl SyncRun {
    /// Put the questions of this plan into the state before its first action, so
    /// that a pass that ends early still has them. A question about a conflict is
    /// even saved before its copy is written: a copy without its question would
    /// look like a new file of the person.
    pub fn begin_actions(&mut self, plan: &ReconcilePlan) {
        let before = self.state.reviews.iter().map(|review| review.id.clone());
        self.items.asked_before = before.collect();
        self.state.reviews = plan.reviews.clone();
        self.note_folders(plan);
        self.set_failed_items_aside(plan);
        if plan.actions.iter().any(writes_copy) {
            self.items.copies_wait = !self.save_progress(true);
        }
    }

    /// Ask what no plan can find out again. Returns whether the question is saved. One
    /// about the same item that names another place has to be answered first.
    pub(crate) fn ask_at_once(&mut self, review: ReviewItem) -> bool {
        match self.state.reviews.iter().find(|it| it.id == review.id) {
            Some(asked) if *asked != review => return false,
            Some(_) => {}
            None => self.state.reviews.push(review),
        }
        self.save_progress(true)
    }

    /// Begin one action of the plan at a safe boundary. Returns false when it
    /// waits, because an earlier one that it counts on was not done.
    pub fn begin_item(&mut self, action: &SyncAction) -> Result<bool> {
        self.ensure_not_cancelled()?;
        let items = &mut self.items;
        if items.undone.leaves_out(action, &self.state.baseline) {
            return Ok(false);
        }
        let failures = if goes_to_drive(action) {
            items.failures_to_drive
        } else {
            items.failures_from_drive
        };
        if failures >= MAX_FAILURES
            || (items.storage_is_full || items.no_upload_record) && needs_storage(action)
            || items.set_aside.contains(action.item())
        {
            items.undone.leave_out(action, &self.state.baseline);
            items.retry = true;
            return Ok(false);
        }
        if self.has_no_room(action) {
            self.leave_undone(action);
            return Ok(false);
        }
        self.save_arrivals();
        let folder_waits = !self.save_folder_around(action);
        let copy_waits = self.items.copies_wait && writes_copy(action);
        if folder_waits || copy_waits || !self.save_exchange(action) {
            let failure = Failure {
                why: Obstacle::NotSaved,
                revision: None,
            };
            self.items
                .failed
                .insert(action.item().to_path_buf(), failure);
            self.leave_undone(action);
            return Ok(false);
        }
        self.state.work_left = true;
        if !std::mem::replace(&mut self.items.begun, true) {
            // This step can be an upload of hours. The page and the schedule know from
            // here on that work is left, also when somebody stops the cycle, and that
            // the locations before this one are complete.
            self.save_state();
        }
        self.current_item = Some(action.clone());
        Ok(true)
    }

    fn leave_undone(&mut self, action: &SyncAction) {
        self.items.undone.leave_out(action, &self.state.baseline);
        if let SyncAction::WriteRemoteConflictCopy { conflict_path, .. } = action {
            // There is no copy that a new question could name.
            let before = &self.items.asked_before;
            self.state.reviews.retain(|review| {
                review.relative_path != *conflict_path || before.contains(&review.id)
            });
        }
    }

    /// What came of the action that `begin_item` began: nothing to tell, a
    /// question that only the native side can ask, or an error. Returns the error
    /// when it is not about this item alone.
    pub fn end_item(
        &mut self,
        result: Result<Option<ReviewItem>>,
        planned: &[RemoteEntry],
    ) -> Result<()> {
        let action = self.current_item.take();
        let known = &self.state.baseline;
        let (action, error) = match (action, result) {
            (_, Ok(None)) => {
                self.items.done = true;
                return Ok(());
            }
            (Some(action), Ok(Some(review))) => {
                self.items.undone.leave_out(&action, known);
                self.state.reviews.retain(|other| other.id != review.id);
                self.state.reviews.push(review);
                return Ok(());
            }
            (Some(action), Err(error)) => (action, error),
            (None, result) => return result.map(|_| ()),
        };
        let item = action.item().to_path_buf();
        let why = match &error {
            // 500 is about this one request, such as a file that the server cannot read
            // any more. When the server itself is away, it is 502, 503 or 504.
            DesktopError::Server {
                status: status @ (400 | 403 | 404 | 409 | 410 | 412 | 413 | 422 | 423 | 500),
                ..
            } => Some(Obstacle::Refused(*status)),
            DesktopError::StorageLimitReached => Some(Obstacle::StorageLimit),
            // Whatever is in it is about the file of the app, not about this one.
            DesktopError::AppDataNotSaved(_) => {
                self.items.no_upload_record = true;
                Some(Obstacle::NotSaved)
            }
            DesktopError::NoRoomForCopy { .. } => Some(Obstacle::NoRoom(error.to_string())),
            DesktopError::ChangedDuringSync | DesktopError::WentAway(_) => Some(Obstacle::Changed),
            DesktopError::InUse(path) => {
                self.items.open.insert(path.clone());
                self.items.found_open = true;
                None
            }
            DesktopError::Io(error) if is_open_elsewhere(error) => {
                self.items.open.insert(item.clone());
                self.items.found_open = true;
                None
            }
            // When it is the folder of the location, the end of the pass finds out.
            DesktopError::UnsafePath(_) | DesktopError::UnsafeLink(_) => {
                Some(Obstacle::Here(error.for_person()))
            }
            // Without the folder of the location it is no matter of one item.
            DesktopError::Io(io) if self.local_root_is_there() => match io.kind() {
                ErrorKind::NotFound | ErrorKind::AlreadyExists | ErrorKind::NotADirectory => {
                    Some(Obstacle::Changed)
                }
                ErrorKind::PermissionDenied => Some(Obstacle::NoAccess),
                _ if crate::paths::is_refused_name(io) => Some(Obstacle::Here(
                    "This computer does not accept its name. Rename it in Drive on the web."
                        .to_string(),
                )),
                _ => match blocked_by_windows(io) {
                    Some(reason) => Some(Obstacle::Here(format!("On this computer {reason}."))),
                    None => return Err(error),
                },
            },
            _ => return Err(error),
        };
        self.leave_undone(&action);
        let Some(why) = why else {
            return Ok(());
        };
        if matches!(why, Obstacle::NoRoom(_)) {
            // It says nothing about the next one, and nobody was asked for it.
        } else if goes_to_drive(&action) {
            self.items.failures_to_drive += 1;
        } else {
            self.items.failures_from_drive += 1;
        }
        self.items.storage_is_full |= matches!(why, Obstacle::StorageLimit);
        let revision = matches!(why, Obstacle::Changed)
            .then(|| action.planned_revision(planned))
            .flatten();
        self.items.failed.insert(item, Failure { why, revision });
        Ok(())
    }

    pub(super) fn has_reason_to_wait(&self) -> bool {
        let items = &self.items;
        let quiet = items.open.is_empty() && items.failed.is_empty() && !items.asks_next;
        !quiet || items.retry || !self.state.reviews.is_empty()
    }

    /// Whether this place is as it is for a known reason.
    pub(super) fn waits(&self, path: &Path) -> bool {
        self.items.waiting.holds(path) || self.items.undone.holds(path)
    }

    pub(super) fn local_root_is_there(&self) -> bool {
        let pair = self.state.pair.as_ref();
        pair.is_some_and(|pair| pair.local_root.is_dir())
    }

    /// What the scan could not list and needs nobody waits quietly.
    pub(super) fn note_unread_items(&mut self, local: &LocalTreeInspection) {
        for issue in local.issues.iter().filter(|issue| !issue.needs_a_person()) {
            self.items.waiting.add(issue.path.clone());
            if issue.kind == LocalIssueKind::Open {
                self.items.open.insert(issue.path.clone());
            } else {
                self.items.retry = true;
            }
        }
    }

    /// Every plan asks its own questions again. These it cannot ask, although
    /// nobody has answered them. Returns those that it puts off because a folder
    /// moves first: they still name the old places, where nothing waits.
    pub(super) fn keep_questions(
        &mut self,
        plan: &mut ReconcilePlan,
        remote: &[RemoteEntry],
        local: &LocalTreeInspection,
    ) -> Vec<ReviewItem> {
        let mut put_off = Vec::new();
        let known = &self.state.baseline;
        let later = plan.asked_later.iter().filter_map(|(id, kind)| {
            let place = &known.get(id)?.relative_path;
            Some(format!("{kind:?}:{}", place.display()))
        });
        self.items.asked_later = later.collect();
        let ids = known.iter();
        let ids = ids.map(|(id, saved)| (saved.relative_path.as_path(), id.as_str()));
        let ids = ids.collect::<BTreeMap<_, _>>();
        let live = remote.iter().filter(|row| !row.trashed);
        let live = live.map(|row| row.id.as_str()).collect::<BTreeSet<_>>();
        for review in &self.state.reviews {
            // Its folder may have been moved here since it was asked.
            let item = item_of(review);
            let id = ids.get(item.as_path()).copied();
            let here = id.and_then(|id| plan.places.get(id)).unwrap_or(&item);
            let mut issues = local.issues.iter();
            let unread = issues.find(|issue| here.starts_with(&issue.path));
            // Whether the item is there can be seen without reading it.
            let still = match review.kind {
                ReviewKind::RemoteDeletion => id.is_some_and(|id| !live.contains(id)),
                ReviewKind::LocalDeletion => {
                    id.is_some() && unread.is_none_or(|issue| issue.path != *here)
                }
                // The scan itself tells what cannot be listed now.
                ReviewKind::UnsafePath => false,
                _ => !review.id.starts_with(crate::mirror::MISSING),
            };
            // A conflict has its copy already. Asked again later, it would get a
            // second one, and the first would look like a new file. Without the copy
            // beside it, what waits at this place now is another item.
            let is_conflict = review.kind == ReviewKind::ContentConflict;
            let has_copy = || {
                let copy = moved_review(review, here).relative_path;
                let listed = local.entries.iter().map(|entry| &entry.relative_path);
                let unread = local.issues.iter().map(|issue| &issue.path);
                listed.chain(unread).any(|path| *path == copy)
            };
            let waits = is_conflict && (unread.is_some() || plan.waiting.holds(here));
            let undecided = waits && has_copy();
            let kept = tells_where_bytes_are(review)
                || undecided
                || still && unread.is_some_and(|issue| !issue.needs_a_person());
            let later = self.items.asked_later.contains(&review.id);
            if !kept && !later || plan.reviews.iter().any(|new| new.id == review.id) {
                continue;
            }
            if is_conflict {
                plan.waiting.add(moved_review(review, here).relative_path);
            }
            if kept {
                plan.reviews.push(review.clone());
            } else {
                put_off.push(review.clone());
            }
        }
        put_off
    }

    /// A question goes along with an item whose folder has moved, from its place in
    /// the baseline to the one in `now`. It is the same question, so nobody is told
    /// a second time, and an open conflict keeps its copy. A question about a name
    /// may be about another item at that place, unless this pass has put it off.
    pub(super) fn questions_follow(&mut self, now: &BTreeMap<String, BaselineEntry>) {
        if self.state.reviews.is_empty() {
            return;
        }
        let before = self.state.baseline.iter();
        let before = before.map(|(id, saved)| (saved.relative_path.as_path(), id));
        let before = before.collect::<BTreeMap<_, _>>();
        let location = self.selected_pair_id().unwrap_or_default();
        let inner = self.coordinator.inner.lock();
        let mut inner = inner.expect("mirror coordinator lock");
        // A deletion is settled when nothing is known of the item any more.
        self.state.reviews.retain(|review| {
            let deletion = [ReviewKind::LocalDeletion, ReviewKind::RemoteDeletion];
            let id = before.get(review.relative_path.as_path());
            !deletion.contains(&review.kind) || id.is_none_or(|id| now.contains_key(*id))
        });
        for review in &mut self.state.reviews {
            let about_known = match review.kind {
                ReviewKind::LocalDeletion
                | ReviewKind::RemoteDeletion
                | ReviewKind::ContentConflict => true,
                _ => self.items.asked_later.contains(&review.id),
            };
            let from = item_of(review);
            let now = before.get(from.as_path()).and_then(|id| now.get(*id));
            let Some(now) = now.filter(|now| about_known && now.relative_path != from) else {
                continue;
            };
            let moved = moved_review(review, &now.relative_path);
            let told = (location.clone(), Some(review.id.clone()));
            if inner.notified.remove(&told).is_some() {
                let told = (location.clone(), Some(moved.id.clone()));
                inner.notified.insert(told, now.relative_path.clone());
            }
            *review = moved;
        }
    }

    fn set_failed_items_aside(&mut self, plan: &ReconcilePlan) {
        let location = self.selected_pair_id().unwrap_or_default();
        let inner = self.coordinator.inner.lock();
        let inner = inner.expect("mirror coordinator lock");
        let Some(before) = inner.unfinished.get(&location).map(|found| &found.failed) else {
            return;
        };
        let full = |failed: &FailedBefore| matches!(failed.failure.why, Obstacle::StorageLimit);
        let (mut unfit, mut others, mut untried) = (Vec::new(), Vec::new(), false);
        for action in &plan.actions {
            match before.items.get(action.item()) {
                Some(failed) if full(failed) => unfit.push((failed.last_tried, action.item())),
                // Nobody has to be asked whether there is room on this disk.
                Some(failed) if matches!(failed.failure.why, Obstacle::NoRoom(_)) => {}
                Some(failed) => others.push((failed.last_tried, action.item())),
                None => untried |= needs_storage(action),
            }
        }
        // While there is no room, one upload in each pass finds out whether there
        // is again. A smaller file may fit where another one did not.
        let tries = match (before.storage_was_full, untried) {
            (false, _) => usize::MAX,
            (true, true) => 0,
            (true, false) => 1,
        };
        for (items, tries) in [(&mut unfit, tries), (&mut others, MAX_RETRIES)] {
            items.sort();
            let aside = items.iter().skip(tries);
            let aside = aside.map(|(_, item)| item.to_path_buf());
            self.items.set_aside.extend(aside);
        }
    }

    /// End the pass for the items that failed in it. Returns what the person has
    /// to know about them.
    pub(super) fn remember_failed_items(&mut self) -> Option<String> {
        let location = self.selected_pair_id().unwrap_or_default();
        let inner = self.coordinator.inner.lock();
        let mut inner = inner.expect("mirror coordinator lock");
        let before = &mut inner.unfinished.entry(location).or_default().failed;
        before.passes += 1;
        before.storage_was_full = self.items.storage_is_full;
        before.without_record = match self.items.no_upload_record {
            true => before.without_record + 1,
            false => 0,
        };
        let failed = std::mem::take(&mut self.items.failed);
        let set_aside = &self.items.set_aside;
        before
            .items
            .retain(|item, _| failed.contains_key(item) || set_aside.contains(item));
        for (item, failure) in failed {
            let earlier = before.items.remove(&item);
            let earlier = earlier.filter(|earlier| earlier.failure.revision == failure.revision);
            let now = FailedBefore {
                failure,
                times: earlier.map_or(0, |earlier| earlier.times) + 1,
                last_tried: before.passes,
            };
            before.items.insert(item, now);
        }
        self.items.retry |= !before.items.is_empty();
        before.message()
    }
}

impl FailedItems {
    /// More was left than items with a reason of their own: some had no turn, Drive has
    /// no room, or the app could not save its own data.
    pub(super) fn hold_others_back(&self, pass: &Items) -> bool {
        let failures = pass.failures_to_drive.max(pass.failures_from_drive);
        let about_all = |why: &Obstacle| matches!(why, Obstacle::StorageLimit | Obstacle::NotSaved);
        let mut failed = self.items.values();
        let about_all = failed.any(|failed| about_all(&failed.failure.why));
        about_all || failures >= MAX_FAILURES || !pass.left_out.is_empty()
    }

    fn message(&self) -> Option<String> {
        let full = |failed: &&FailedBefore| matches!(failed.failure.why, Obstacle::StorageLimit);
        if self.items.values().any(|failed| full(&failed)) {
            let limit = DesktopError::StorageLimitReached;
            return Some(format!("{limit} Changes from Drive keep coming."));
        }
        let not_saved = DesktopError::AppDataNotSaved(ErrorKind::Other.into());
        if self.without_record > 1 {
            return Some(format!(
                "{not_saved} Until then nothing is uploaded. Changes from Drive keep coming."
            ));
        }
        // Once is an ordinary race.
        let mut lasting = self.items.iter().filter(|(_, failed)| failed.times > 1);
        let (item, failed) = lasting.next()?;
        let item = shown(item);
        let mut text = match &failed.failure.why {
            Obstacle::NoRoom(sentence) => sentence.clone(),
            Obstacle::Here(reason) => format!("{item} is not up to date. {reason}"),
            Obstacle::Refused(500) => format!("The server has an error of its own with {item} (answer 500). Tell the person who runs it."),
            Obstacle::Refused(answer) => format!("Drive keeps refusing {item} (answer {answer}). Check it in Drive on the web, or ask its owner for access."),
            Obstacle::NotSaved => format!("{not_saved} Until then {item} does not sync."),
            Obstacle::NoAccess => format!("{item} cannot be changed here: your account on this computer has no permission. Give it access to this item."),
            _ => format!("Two syncs in a row could not bring {item} up to date. Check it in Drive on the web, then choose Sync now."),
        };
        match lasting.count() {
            0 => {}
            1 => text.push_str(" One more item waits as well."),
            more => text.push_str(&format!(" {more} more items wait as well.")),
        }
        text.push_str(" Everything else keeps syncing.");
        Some(text)
    }
}

fn writes_copy(action: &SyncAction) -> bool {
    matches!(action, SyncAction::WriteRemoteConflictCopy { .. })
}

fn goes_to_drive(action: &SyncAction) -> bool {
    needs_storage(action) || matches!(action, SyncAction::MoveRemote { .. })
}

fn needs_storage(action: &SyncAction) -> bool {
    matches!(
        action,
        SyncAction::UploadNew { .. } | SyncAction::UploadExisting { .. }
    )
}

/// A download could not finish and put the person's own bytes elsewhere. No plan
/// finds that again, so this question stays until the person chooses Recheck.
pub(super) fn tells_where_bytes_are(review: &ReviewItem) -> bool {
    review.kind == ReviewKind::ContentConflict && review.id.contains("inbound-replacement")
}

/// All of it waits for one answer.
pub(super) fn is_stopped(waiting: &Waiting) -> bool {
    waiting.holds(Path::new(""))
}
