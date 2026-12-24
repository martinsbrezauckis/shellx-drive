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
    inspect_remote_paths, mirror::is_still_folder, sync_pair_id, ActivityEntry, BaselineEntry,
    DesktopError, LocalEntry, LocalTreeInspection, RemoteEntry, RemoteEntryKind, Result,
    StateStore, SyncAction,
};

use super::{sync_run::keep_fields_of_others, SyncRun};

/// Why a location is not up to date, kept until it completes a pass. What is
/// seen here a second time is no coincidence and becomes the location's error.
#[derive(Default)]
pub(super) struct Unfinished {
    /// Items Drive refused or changed, with the revision they were planned from.
    refused: BTreeSet<(PathBuf, Option<i64>)>,
    /// Items that differed at the end, with both states.
    different: BTreeSet<(PathBuf, String)>,
}

impl SyncRun {
    /// Begin one action of the plan at a safe boundary. When Drive refuses its
    /// item, `record_refused_item` can name it.
    pub fn begin_item(&mut self, action: &SyncAction) -> Result<()> {
        self.ensure_not_cancelled()?;
        self.state.work_left = true;
        self.current_item = Some(action.clone());
        Ok(())
    }

    /// An item of the location before this one says nothing about it.
    pub(super) fn begin_location(&mut self) {
        self.cut_short = false;
        self.current_item = None;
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
            DesktopError::Server {
                status: status @ (403 | 404 | 410),
                ..
            } => Some(*status),
            DesktopError::ChangedDuringSync => None,
            // Somebody moved or renamed it here, or a folder it is in. Without the
            // folder of the location it is no race, and keeps its error.
            DesktopError::Io(error) if error.kind() == ErrorKind::NotFound => {
                let pair = self.state.pair.as_ref();
                if !pair.is_some_and(|pair| pair.local_root.is_dir()) {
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
        let result = if refused_before {
            let message = match answer {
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
        } else {
            CHANGED.to_string()
        };
        self.note(item, result, now);
        true
    }

    /// An action of this pass brought `row` and `here` to the same state. It is
    /// recorded at once, so it counts whatever ends the pass and whatever Drive
    /// does to the item a moment later.
    pub fn record_synced(&mut self, row: &RemoteEntry, here: &LocalEntry) {
        if let Some(entry) = shared_state(&self.state.baseline, row, here) {
            self.record(entry);
        }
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

    fn record(&mut self, entry: BaselineEntry) {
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
        let waits = baseline.iter().any(|(id, other)| {
            let other_folder = other.kind == "folder" || other.parent_id != entry.parent_id;
            *id != item && other.relative_path == entry.relative_path && other_folder
        });
        if waits {
            return;
        }
        baseline.retain(|_, other| other.relative_path != entry.relative_path);
        self.state.baseline.insert(item, entry);
        self.save_progress();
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
    /// crash until then forgets it.
    fn save_progress(&mut self) {
        let Some((store, last)) = &mut self.progress else {
            return;
        };
        if last.is_some_and(|(ended, took)| ended.elapsed() < took * 20) {
            return;
        }
        let started = Instant::now();
        let mut inner = self
            .coordinator
            .inner
            .lock()
            .expect("mirror coordinator lock");
        let mut state = self.state.clone();
        let displayed = inner.state.pair.as_ref().map(sync_pair_id);
        if displayed.is_some_and(|id| state.activate_pair(&id).is_ok()) {
            keep_fields_of_others(&mut state, &inner.state);
            if store.save(&state).is_ok() {
                inner.state = state;
            }
        }
        *last = Some((Instant::now(), started.elapsed()));
    }

    fn selected_root(&self) -> Option<String> {
        let pair = self.state.pair.as_ref()?;
        pair.remote_root_id.clone()
    }

    /// End a pass whose actions ran, or that a refused item cut short. Returns
    /// true when both sides are equal, which completes the location.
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
        let root = self.selected_root();
        let outcome = compare(
            &self.state.baseline,
            root.as_deref(),
            Some(planned),
            current,
            local,
        )?;
        let Some((first, _)) = outcome.different.first().cloned() else {
            self.record_success(outcome.baseline, now);
            return Ok(true);
        };
        self.state.baseline = outcome.baseline;
        self.state.work_left = true;
        let lasting = {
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
            let mut both = unfinished.different.intersection(&earlier);
            both.next().map(|(item, _)| item.clone())
        };
        self.state.last_error = lasting.as_ref().map(|item| {
            format!(
                "{} is still different here and in Drive after two syncs. Compare both versions, rename or move the one you do not need, then choose Sync now.",
                shown(item)
            )
        });
        let result = self.state.last_error.clone();
        let result = result.unwrap_or_else(|| CHANGED.to_string());
        self.note(lasting.unwrap_or(first), result, now);
        Ok(false)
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

const CHANGED: &str =
    "Files changed during this sync; the next check continues with the current files.";

fn shown(item: &Path) -> String {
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
    let mut names = baseline
        .iter()
        .map(|(id, entry)| (entry.relative_path.clone(), id.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut unsettled = prior
        .iter()
        .filter(|(id, entry)| !baseline.contains_key(*id) && on_disk(entry).is_some())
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
            if prior.get(&id).and_then(on_disk).is_some() {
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
    for (_, id, entry) in kept {
        // What is known in a folder went along when the folder moved.
        let folder = match parent(id) {
            Some(parent) => baseline.get(parent).map(|now| now.relative_path.as_path()),
            None => entry.relative_path.parent(),
        };
        let name = entry.relative_path.file_name().unwrap_or_default();
        let here = on_disk(entry);
        let path = match folder {
            Some(folder) => folder.join(name),
            None if here.is_some() => entry.relative_path.clone(),
            None => continue,
        };
        let above = parent(id).and_then(|parent| places.get(parent));
        let place = match (here, above) {
            (Some(here), _) => here.to_path_buf(),
            (None, Some(above)) => above.join(name),
            (None, None) => path.clone(),
        };
        let gone = !live.contains(id.as_str())
            && !local_by_path.contains_key(place.as_path())
            && !local
                .issues
                .iter()
                .any(|issue| place.starts_with(&issue.path));
        places.insert(id, place);
        if !gone && !recorded.contains(&path) {
            let relative_path = path;
            let entry = entry.clone();
            baseline.insert(
                id.clone(),
                BaselineEntry {
                    relative_path,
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
