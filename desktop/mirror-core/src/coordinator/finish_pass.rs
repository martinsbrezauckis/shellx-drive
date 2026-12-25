//! What a pass leaves behind when it ends.
//!
//! Files change on both sides while a pass runs. That is no failure: what is
//! equal on both sides is recorded, and the next pass plans the rest. Only a
//! difference that a whole pass could not settle is shown to the person.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    ops::Bound,
    path::{Path, PathBuf},
    time::Instant,
};

use chrono::{DateTime, Utc};

use crate::{
    inspect_remote_paths, mirror::is_still_folder, reviewed_items, ActivityEntry, BaselineEntry,
    DesktopError, DirectoryIdentity, LocalEntry, LocalPathIssue, LocalTreeInspection, RemoteEntry,
    RemoteEntryKind, Result, ReviewItem, StateStore, SyncAction,
};

use super::{
    items::{is_stopped, FailedItems, Items},
    SyncRun,
};

/// Why a location is not up to date, kept until it completes a pass. What is
/// seen here a second time is no coincidence and becomes the location's error.
#[derive(Default)]
pub(super) struct Unfinished {
    /// Items Drive refused or changed, with the revision they were planned from.
    refused: BTreeSet<(PathBuf, Option<i64>)>,
    pub(super) failed: FailedItems,
    /// How many passes in a row could not read the location because somebody works in it.
    disturbed: usize,
    /// Items that differed at the end for no known reason, with both states.
    different: BTreeSet<(PathBuf, String)>,
    /// What the last pass had no room for.
    pub(super) left_out: BTreeSet<(PathBuf, bool)>,
}

impl SyncRun {
    /// An item of the location before this one says nothing about it.
    pub(super) fn begin_location(&mut self) {
        self.cut_short = false;
        self.current_item = None;
        self.items = Items::default();
    }

    /// Drive listed this location, then refused one item or had changed it.
    /// Only the listing decides about access to the location, so the item was
    /// trashed, moved, edited or withheld in between. The pass ends here and
    /// the next one plans from a current listing. The same item refused again
    /// before a pass completes is not such a race: it becomes this location's
    /// error. Returns false for any other failure.
    pub fn record_refused_item(
        &mut self,
        error: &DesktopError,
        planned: &[RemoteEntry],
        now: DateTime<Utc>,
    ) -> bool {
        let answer = match error {
            DesktopError::WentAway(item) if self.local_root_is_there() => {
                self.note_disturbed_reading(item, now);
                return true;
            }
            DesktopError::Server {
                status: status @ (403 | 404 | 410 | 412),
                ..
            } => Some(*status),
            // The list of uploads, before there is a plan. Another program lets go of
            // it in a moment, as a rule.
            DesktopError::ChangedDuringSync | DesktopError::AppDataNotSaved(_) => None,
            // Somebody moved or renamed it here, or a folder it is in. Without the
            // folder of the location it is no race, and keeps its error.
            DesktopError::Io(error) if error.kind() == ErrorKind::NotFound => {
                if !self.local_root_is_there() {
                    return false;
                }
                None
            }
            _ => return false,
        };
        self.cut_short = true;
        self.state.work_left = true;
        let action = self.current_item.take();
        let (item, refused_before) = {
            let location = self.selected_pair_id().unwrap_or_default();
            let mut inner = self
                .coordinator
                .inner
                .lock()
                .expect("mirror coordinator lock");
            let item = action
                .as_ref()
                .map(|action| action.item().to_path_buf())
                .unwrap_or_default();
            // A file that is edited all the time has a new revision each time.
            let revision = action
                .filter(|_| answer.is_none())
                .and_then(|action| action.planned_revision(planned));
            let unfinished = inner.unfinished.entry(location).or_default();
            let first = unfinished.refused.insert((item.clone(), revision));
            (item, !first)
        };
        let not_saved = matches!(error, DesktopError::AppDataNotSaved(_));
        let result = if refused_before {
            let message = match answer {
                _ if not_saved => format!("{error} Until then this location does not sync."),
                Some(answer) => format!(
                    "Drive keeps refusing {} (answer {answer}). Check it in Drive on the web, or ask its owner for access. Other changes in this location wait until then.",
                    shown(&item)
                ),
                None => format!(
                    "Two syncs in a row could not bring {} up to date. Close it in other programs, check it in Drive on the web, then choose Sync now.",
                    shown(&item)
                ),
            };
            self.state.last_error = Some(message.clone());
            message
        } else if not_saved {
            return true;
        } else {
            CHANGED.to_string()
        };
        self.note(item, result, now);
        true
    }

    /// Nobody knows what the location holds while items in it move. That is no fault of
    /// one item, so it is quiet until it lasts.
    fn note_disturbed_reading(&mut self, item: &Path, now: DateTime<Utc>) {
        self.cut_short = true;
        self.state.work_left = true;
        let times = {
            let location = self.selected_pair_id().unwrap_or_default();
            let inner = self.coordinator.inner.lock();
            let mut inner = inner.expect("mirror coordinator lock");
            let unfinished = inner.unfinished.entry(location).or_default();
            unfinished.disturbed += 1;
            unfinished.disturbed
        };
        if times < DISTURBED_PASSES {
            return;
        }
        let message = format!(
            "Something here keeps moving, renaming or deleting items while ShellX Drive reads this location. The last one was {}. Syncing goes on as soon as that stops for a moment.",
            shown(item)
        );
        if times == DISTURBED_PASSES {
            self.note(item.to_path_buf(), message.clone(), now);
        }
        self.state.last_error = Some(message);
    }

    /// An action of this pass brought `row` and `here` to the same state. It is
    /// recorded at once, so it counts whatever ends the pass and whatever Drive
    /// does to the item a moment later. Returns false when it can only be noted later,
    /// see `record`.
    pub fn record_synced(&mut self, row: &RemoteEntry, here: &LocalEntry) -> bool {
        self.note_made_folder(row, here);
        let entry = shared_state(&self.state.baseline, row, here);
        entry.is_some_and(|entry| self.record(entry))
    }

    /// The current item was moved here, as Drive has it. Until that is recorded,
    /// it looks like something a person has moved. Its new content in Drive, if
    /// there is one, still has to come.
    pub fn record_moved(&mut self, planned: &[RemoteEntry]) {
        let Some(SyncAction::MoveLocal { remote_id, to, .. }) = &self.current_item else {
            return;
        };
        let row = planned.iter().find(|row| row.id == *remote_id);
        if let (Some(row), Some(known)) = (row, self.state.baseline.get(remote_id)) {
            let mut moved = known.clone();
            moved.relative_path = to.clone();
            moved.parent_id = row.parent_id.clone();
            self.record(moved);
        }
    }

    /// The app made this item again here, as it was saved. Its folders are other ones
    /// on the disk now, and they are the known ones.
    pub fn record_restored(
        &mut self,
        item: &ReviewItem,
        identity: impl Fn(&Path) -> Option<DirectoryIdentity>,
    ) {
        let restored = reviewed_items(item, &self.state.baseline).into_iter();
        let ids = restored.map(|entry| entry.remote_id.clone());
        let ids = ids.collect::<BTreeSet<_>>();
        for entry in self.state.baseline.values_mut() {
            if entry.kind == "folder" && ids.contains(&entry.remote_id) {
                if let Some(identity) = identity(&entry.relative_path) {
                    entry.directory_identity = Some(identity);
                }
            }
        }
    }

    /// Returns whether it could be noted now.
    pub(super) fn record(&mut self, entry: BaselineEntry) -> bool {
        let item = entry.remote_id.clone();
        // A folder on the disk belongs to one item, and a name does too. While
        // another folder, or an item in it, has yet to leave this place, the
        // next plan finds this one by itself.
        let baseline = &mut self.state.baseline;
        let folder = entry.directory_identity.as_ref();
        baseline.retain(|id, other| {
            let same_folder = folder.is_some() && other.directory_identity.as_ref() == folder;
            *id == item || !same_folder
        });
        // When two files take each other's names, this one is now where the other
        // one was, whatever path that folder was saved with. The other one still
        // has to come, and must not look like a file that was edited here.
        let known = baseline.len();
        baseline.retain(|id, other| *id == item || !has_place_of(other, &entry));
        let replaced = baseline.len() < known;
        let waits = baseline.iter().any(|(id, other)| {
            let other_folder = other.kind == "folder" || other.parent_id != entry.parent_id;
            *id != item && other.relative_path == entry.relative_path && other_folder
        });
        // Its folder may be one that waits like this. Alone, this item would look as
        // if somebody had moved it out of its folder.
        let folder = entry.relative_path.parent().unwrap_or(Path::new(""));
        let parent = entry.parent_id.as_ref();
        let folder_waits = !folder.as_os_str().is_empty()
            && !parent.is_some_and(|parent| baseline.contains_key(parent));
        let noted = !waits && !folder_waits;
        if noted {
            let revision = entry.revision;
            baseline.retain(|_, other| other.relative_path != entry.relative_path);
            baseline.insert(item.clone(), entry);
            self.forget_exchange(&item, revision);
        }
        self.save_progress(replaced);
        noted
    }

    /// Save finished work during a long pass, so that it survives a crash.
    pub fn save_progress_in(&mut self, store: &StateStore) {
        self.progress = Some((StateStore::new(store.path()), None));
    }

    /// Every save holds what this cycle recorded in all its locations. It is
    /// published too, because the remote agent writes the published state to
    /// the same file during a pass. A failed save is no failure of the pass,
    /// whose end saves again.
    ///
    /// Saving takes at most a twentieth of the time. With 5,000 files on an SSD
    /// one save takes 8 ms, so the next can follow after 0.2 seconds. What
    /// remains: a file finished within twenty times the duration of the last
    /// save is not saved before the next file is finished or the cycle ends. A
    /// crash until then forgets it. What must not be forgotten is saved `at_once`.
    /// Returns false when a save failed. The next one may succeed, so only a step
    /// that must not be taken without it has to look.
    pub(super) fn save_progress(&mut self, at_once: bool) -> bool {
        let last = self.progress.as_ref().map(|(_, last)| *last);
        let too_soon =
            last.is_none_or(|last| last.is_some_and(|(ended, took)| ended.elapsed() < took * 20));
        if !at_once && too_soon {
            return true;
        }
        let started = Instant::now();
        let saved = self.save_state();
        if let Some((_, last)) = &mut self.progress {
            *last = Some((Instant::now(), started.elapsed()));
        }
        saved
    }

    pub(super) fn selected_root(&self) -> Option<String> {
        let pair = self.state.pair.as_ref()?;
        pair.remote_root_id.clone()
    }

    /// End a pass whose actions ran, or that a refused item cut short. Returns
    /// true when both sides are equal, apart from what waits for a person or for
    /// another program: that completes the location.
    ///
    /// `planned` is the listing the pass worked from and `current` the one read
    /// at its end.
    pub fn finish_pass(
        &mut self,
        planned: &[RemoteEntry],
        current: &[RemoteEntry],
        local: &LocalTreeInspection,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        if is_stopped(&self.items.waiting) {
            self.record_reviews(self.state.reviews.clone());
            return Ok(false);
        }
        // A step that failed can have done its work all the same.
        self.settle_exchanges(local);
        let root = self.selected_root();
        let mut outcome = compare(
            &self.state.baseline,
            root.as_deref(),
            Some(planned),
            current,
            local,
        )?;
        self.note_unread_items(local);
        // Nothing waits without a reason that the person can see.
        if self.has_reason_to_wait() {
            outcome.different.retain(|(path, _)| !self.waits(path));
        }
        // A question that was put off can be asked when something has changed. Until
        // then the open one that it depends on is enough, or the open file.
        let changed = self.items.done || self.state.baseline != outcome.baseline;
        self.items.retry |= self.items.asks_next && changed && !self.items.found_open;
        self.questions_follow(&outcome.baseline);
        self.state.baseline = outcome.baseline;
        let failed = self.remember_failed_items();
        self.publish_open_files();
        self.cut.goes_on |= self.items.done && !self.items.left_out.is_empty();
        let first = outcome.different.first().map(|(item, _)| item.clone());
        if first.is_none() && !self.items.retry {
            self.complete(now);
            return Ok(true);
        }
        self.state.work_left = true;
        let (lasting, went_through) = {
            let location = self.selected_pair_id().unwrap_or_default();
            let mut inner = self
                .coordinator
                .inner
                .lock()
                .expect("mirror coordinator lock");
            let unfinished = inner.unfinished.entry(location).or_default();
            if self.cut_short {
                // Its other actions still wait, so what differs proves nothing.
                unfinished.different.clear();
                return Ok(false);
            }
            let earlier = std::mem::replace(&mut unfinished.different, outcome.different);
            unfinished.refused.clear();
            unfinished.disturbed = 0;
            let mut both = unfinished.different.intersection(&earlier);
            let lasting = both.next().map(|(item, _)| item.clone());
            let stopped = unfinished.failed.hold_others_back(&self.items);
            (lasting, first.is_none() && !stopped)
        };
        // One item that waits, for whatever it is, does not make the rest older.
        if went_through {
            self.state.last_successful_sync = Some(now);
        }
        let different = lasting.as_ref().map(|item| {
            format!(
                "{} is still different here and in Drive after two syncs. Compare both versions, rename or move the one you do not need, then choose Sync now.",
                shown(item)
            )
        });
        let before = std::mem::replace(&mut self.state.last_error, failed.or(different));
        match &self.state.last_error {
            // History tells it once, however long it lasts.
            Some(error) if before.as_ref() != Some(error) => {
                self.note(lasting.unwrap_or_default(), error.clone(), now);
            }
            Some(_) => {}
            None => {
                if let Some(first) = first {
                    self.note(first, CHANGED.to_string(), now);
                }
            }
        }
        Ok(false)
    }

    fn publish_open_files(&self) {
        let location = self.selected_pair_id().unwrap_or_default();
        let inner = self.coordinator.inner.lock();
        let mut inner = inner.expect("mirror coordinator lock");
        let open = self.items.open.iter().cloned().collect();
        inner.open_files.insert(location, open);
    }

    pub(super) fn forget_unfinished(&self) {
        let location = self.selected_pair_id().unwrap_or_default();
        self.coordinator
            .inner
            .lock()
            .expect("mirror coordinator lock")
            .unfinished
            .remove(&location);
    }

    fn note(&mut self, item: PathBuf, result: String, now: DateTime<Utc>) {
        self.append_active_activity(ActivityEntry {
            at: now,
            direction: "Drive".to_string(),
            relative_path: item,
            result,
        });
    }
}

/// A person who moves files around needs no message. A program that never rests does.
const DISTURBED_PASSES: usize = 5;

const CHANGED: &str =
    "Files changed during this sync; the next check continues with the current files.";

pub(super) fn shown(item: &Path) -> String {
    if item.as_os_str().is_empty() {
        "this location".to_string()
    } else {
        format!("\u{201c}{}\u{201d}", item.display())
    }
}

/// The baseline with everything that both sides share now.
pub(crate) fn already_shared(
    prior: &BTreeMap<String, BaselineEntry>,
    selected_root: Option<&str>,
    listing: &[RemoteEntry],
    local: &LocalTreeInspection,
) -> Result<BTreeMap<String, BaselineEntry>> {
    Ok(compare(prior, selected_root, None, listing, local)?.baseline)
}

struct Outcome {
    baseline: BTreeMap<String, BaselineEntry>,
    different: BTreeSet<(PathBuf, String)>,
}

/// The baseline entry of an item that is the same on both sides, or nothing.
/// `prior` tells whether a folder is the one that was synced or another one
/// that was put in its place under the same name.
fn shared_state(
    prior: &BTreeMap<String, BaselineEntry>,
    row: &RemoteEntry,
    here: &LocalEntry,
) -> Option<BaselineEntry> {
    let same = if row.kind == RemoteEntryKind::Folder {
        let saved = prior
            .get(&row.id)
            .and_then(|entry| entry.directory_identity.as_ref());
        here.is_directory && is_still_folder(saved, here)
    } else {
        // The hash of the file can be a remembered one (`KnownFiles`). It still was the content
        // on both sides, so what is in the file by now is an edit that was made from it.
        !here.is_directory
            && row.content_hash.is_some()
            && row.content_hash == here.content_hash
            && row.size_bytes.is_none_or(|size| size == here.size_bytes)
    };
    same.then(|| BaselineEntry {
        remote_id: row.id.clone(),
        parent_id: row.parent_id.clone(),
        relative_path: here.relative_path.clone(),
        kind: match row.kind {
            RemoteEntryKind::Folder => "folder".to_string(),
            RemoteEntryKind::File => "file".to_string(),
        },
        content_hash: row.content_hash.clone(),
        revision: row.revision,
        directory_identity: here.directory_identity.clone(),
    })
}

/// The baseline is the last state both sides are known to have shared, so an
/// entry enters it only after it was compared equal:
///
/// - with the current listing, or else
/// - with the planned one: Drive had this state and the local side has it now,
///   so what Drive changed since is a change of Drive.
///
/// An item is equal only in the same folder on both sides: another folder may
/// have the name there.
///
/// Every other item keeps its earlier entry. Dropping it would let the next
/// pass take a file deleted on one side for a new one on the other. An item
/// that is gone on both sides has no entry: a listing is complete or an error,
/// and what the scan could not read is not gone. An item that is not here, and
/// whose name another one has on both sides now, has none either and comes again
/// as a new one. But a folder that is still on this disk must stay known, so
/// until it is settled, no other item is recorded under its name. When every
/// item is equal, the current listing alone is the new baseline.
fn compare(
    prior: &BTreeMap<String, BaselineEntry>,
    selected_root: Option<&str>,
    planned: Option<&[RemoteEntry]>,
    current: &[RemoteEntry],
    local: &LocalTreeInspection,
) -> Result<Outcome> {
    let local_by_path = local
        .entries
        .iter()
        .map(|entry| (entry.relative_path.as_path(), entry))
        .collect::<BTreeMap<_, _>>();
    let mapping = inspect_remote_paths(current, selected_root)?;
    // A folder on the disk that is another known one, also one that was trashed
    // in Drive, is not the folder that has its name there now.
    let owners = prior
        .iter()
        .filter_map(|(id, saved)| Some((saved.directory_identity.as_ref()?, id)))
        .collect::<BTreeMap<_, _>>();
    let equal = |row: &RemoteEntry, path: &Path| {
        let here = local_by_path.get(path)?;
        let owner = here.directory_identity.as_ref();
        let owner = owner.and_then(|identity| owners.get(identity));
        if owner.is_some_and(|owner| **owner != row.id) {
            return None;
        }
        shared_state(prior, row, here)
    };

    let mut baseline = BTreeMap::new();
    let mut recorded = BTreeSet::new();
    let mut different = BTreeSet::new();
    let same_folder = |baseline: &BTreeMap<String, BaselineEntry>, row: &RemoteEntry, at: &Path| {
        at.parent().is_none_or(|at| at.as_os_str().is_empty()) || {
            let parent = row.parent_id.as_ref().and_then(|id| baseline.get(id));
            parent.is_some_and(|parent| Some(parent.relative_path.as_path()) == at.parent())
        }
    };
    for (row, path) in rows(current, &mapping.paths) {
        let entry = equal(row, path).filter(|_| same_folder(&baseline, row, path));
        if let Some(entry) = entry {
            recorded.insert(path.clone());
            baseline.insert(row.id.clone(), entry);
        } else {
            let here = local_by_path.get(path.as_path()).copied();
            different.insert((path.clone(), both_states(Some(row), here, prior)));
        }
    }
    let in_drive = mapping.paths.values().collect::<BTreeSet<_>>();
    for entry in &local.entries {
        if !in_drive.contains(&entry.relative_path) {
            let state = both_states(None, Some(entry), prior);
            different.insert((entry.relative_path.clone(), state));
        }
    }
    let remote_issues = mapping
        .issues
        .into_iter()
        .map(|issue| (issue.path, issue.reason));
    let local_issues = local.issues.iter().cloned();
    different.extend(remote_issues);
    different.extend(local_issues.map(|issue| (issue.path, issue.reason)));
    if different.is_empty() {
        return Ok(Outcome {
            baseline,
            different,
        });
    }

    let planned = planned.unwrap_or_default();
    let planned_paths = match planned {
        [] => BTreeMap::new(),
        planned => inspect_remote_paths(planned, selected_root)?.paths,
    };
    for (row, path) in rows(planned, &planned_paths) {
        if baseline.contains_key(&row.id) || recorded.contains(path) {
            continue;
        }
        let entry = equal(row, path).filter(|_| same_folder(&baseline, row, path));
        if let Some(entry) = entry {
            recorded.insert(path.clone());
            baseline.insert(row.id.clone(), entry);
        }
    }
    let mut on_disk = BTreeMap::new();
    for entry in &local.entries {
        if let Some(identity) = &entry.directory_identity {
            let first = Some(entry.relative_path.as_path());
            let at = on_disk.entry(identity).and_modify(|at| *at = None);
            at.or_insert(first);
        }
    }
    let on_disk = |entry: &BaselineEntry| {
        let identity = entry.directory_identity.as_ref();
        identity.and_then(|identity| *on_disk.get(identity)?)
    };
    // A folder that the scan could not list may be a known one under another
    // name.
    let unread_folder = local.issues.iter().any(LocalPathIssue::may_be_a_folder);
    let may_be_here =
        |entry: &BaselineEntry| on_disk(entry).is_some() || unread_folder && entry.kind == "folder";
    let mut names = baseline
        .iter()
        .map(|(id, entry)| (entry.relative_path.clone(), id.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut unsettled = prior
        .iter()
        .filter(|(id, entry)| !baseline.contains_key(*id) && may_be_here(entry))
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    while let Some(id) = unsettled.pop() {
        let at = &prior[&id].relative_path;
        let from = (Bound::Included(at.as_path()), Bound::Unbounded);
        let inside = names.range::<Path, _>(from);
        let inside = inside.take_while(|(path, _)| path.starts_with(at));
        for path in inside.map(|(path, _)| path.clone()).collect::<Vec<_>>() {
            let id = names.remove(&path).expect("a listed name");
            recorded.remove(&path);
            baseline.remove(&id);
            if prior.get(&id).is_some_and(may_be_here) {
                unsettled.push(id);
            }
        }
    }
    let live = current.iter().filter(|row| !row.trashed);
    let live = live.map(|row| row.id.as_str()).collect::<BTreeSet<_>>();
    let parent = |id: &str| {
        let parent = prior.get(id)?.parent_id.as_deref();
        parent.filter(|parent| prior.contains_key(*parent))
    };
    let mut kept = prior
        .iter()
        .filter(|(id, _)| !baseline.contains_key(*id))
        .map(|(id, entry)| {
            let above = std::iter::successors(parent(id), |id| parent(id));
            (above.take(prior.len()).count(), id, entry)
        })
        .collect::<Vec<_>>();
    kept.sort_by_key(|(level, id, _)| (*level, *id));
    // Where they are here. A folder that was renamed here has another path than
    // the saved one, and so has everything in it.
    let mut places = BTreeMap::<&str, PathBuf>::new();
    // What is missing together with its folder may be in the one that could not be
    // listed.
    let mut missing = BTreeSet::<&str>::new();
    // Those that are not here as they were saved.
    let mut not_found = BTreeSet::new();
    for (_, id, entry) in kept {
        let its_folder = parent(id).is_some_and(|parent| missing.contains(parent));
        if its_folder || unread_folder && entry.kind == "folder" && on_disk(entry).is_none() {
            missing.insert(id);
        }
        // Another folder may have the name of the one that it was in. It is not in
        // that one, and an answer about that one must not reach it.
        let saved_in = entry.relative_path.parent();
        let other = saved_in.and_then(|at| names.get(at));
        let own = entry.parent_id.as_ref();
        let in_another = other.is_some_and(|other| own.is_some_and(|own| own != other));
        // What is known in a folder went along when the folder moved.
        let folder = match parent(id) {
            Some(parent) => baseline.get(parent).map(|now| now.relative_path.as_path()),
            None => saved_in.filter(|_| !in_another),
        };
        let name = entry.relative_path.file_name().unwrap_or_default();
        let here = on_disk(entry);
        let mut parent_id = own.cloned();
        let mut path = match (folder, here) {
            (Some(folder), _) => folder.join(name),
            (None, Some(_)) => entry.relative_path.clone(),
            (None, None) => continue,
        };
        // A folder that is still on this disk stays known. When another item has its
        // name, it belongs where it is now.
        let astray = folder.is_none() && in_another || names.contains_key(&path);
        if let Some(here) = here.filter(|here| astray && *here != path) {
            if !names.contains_key(here) {
                (path, parent_id) = (here.to_path_buf(), None);
            }
        }
        let above = parent(id).and_then(|parent| places.get(parent));
        let place = match (here, above) {
            (Some(here), _) => here.to_path_buf(),
            (None, Some(above)) => above.join(name),
            (None, None) => path.clone(),
        };
        let gone = !live.contains(id.as_str())
            && !its_folder
            && !local_by_path.contains_key(place.as_path())
            && !local
                .issues
                .iter()
                .any(|issue| place.starts_with(&issue.path));
        let found = here.is_some() || {
            let here = local_by_path.get(place.as_path());
            here.is_some_and(|here| {
                here.content_hash.is_some() && here.content_hash == entry.content_hash
            })
        };
        places.insert(id, place);
        // One name, one item: the one that is really here. A pass that ended in an
        // exchange of names left two of them, and it is a guess when neither is
        // here as it was. Then both come from Drive again.
        if let Some(other) = names.get(&path) {
            if not_found.contains(other) {
                baseline.remove(other);
            }
            if !found || baseline.contains_key(other) {
                continue;
            }
        }
        if !gone {
            let relative_path = path;
            let entry = entry.clone();
            names.insert(relative_path.clone(), id.clone());
            if !found {
                not_found.insert(id.clone());
            }
            baseline.insert(
                id.clone(),
                BaselineEntry {
                    relative_path,
                    parent_id,
                    ..entry
                },
            );
        }
    }
    Ok(Outcome {
        baseline,
        different,
    })
}

/// This file has the place of `entry`: the same name in the same folder. Its path can
/// be an old one, when the folder has moved.
pub(super) fn has_place_of(file: &BaselineEntry, entry: &BaselineEntry) -> bool {
    file.kind != "folder"
        && entry.parent_id.is_some()
        && file.parent_id == entry.parent_id
        && file.relative_path.file_name() == entry.relative_path.file_name()
}

/// The live items, each folder before what is in it.
fn rows<'a>(
    listing: &'a [RemoteEntry],
    paths: &'a BTreeMap<String, PathBuf>,
) -> Vec<(&'a RemoteEntry, &'a PathBuf)> {
    let live = listing.iter().filter(|row| !row.trashed);
    let mut rows = live
        .filter_map(|row| Some((row, paths.get(&row.id)?)))
        .collect::<Vec<_>>();
    rows.sort_by_key(|(_, path)| path.components().count());
    rows
}

/// Both sides of an item, and what was last known of it. An item that a pass
/// brought to the same state and that differs again afterwards is another
/// difference, even when it looks like an earlier one.
fn both_states(
    remote: Option<&RemoteEntry>,
    local: Option<&LocalEntry>,
    prior: &BTreeMap<String, BaselineEntry>,
) -> String {
    let known = remote.and_then(|row| prior.get(&row.id));
    format!(
        "{:?} {:?} {:?}",
        remote.map(|row| (&row.id, row.revision, &row.content_hash)),
        local.map(|entry| (entry.is_directory, &entry.content_hash)),
        known.map(|saved| (&saved.relative_path, saved.revision, &saved.content_hash)),
    )
}
