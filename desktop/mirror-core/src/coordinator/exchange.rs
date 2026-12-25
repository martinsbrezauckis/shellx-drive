//! A file from Drive that takes the place of another item's file.
//!
//! When two files take each other's names in Drive, the body of one is written over
//! the other here. If the app is stopped before that is noted, the file looks like an
//! edit of the item that was there before, and would go up over it. So the step is
//! saved before it begins, and the next plan looks at the disk to find out what came
//! of it.
//!
//! When the first file of an exchange has arrived, its old body is still at the place
//! that it had, where another file belongs now. All steps of an exchange are saved
//! together, so the next plan knows that this body is nobody's work and goes on.
//!
//! Everything else that the app puts here is saved as well, all of a pass at once: a new
//! file or folder, a new version at the file's own place, and what is moved. If the app is
//! stopped, Drive can have changed the same item again by the next start. What lies here
//! is the work of the app all the same, and nobody else's.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use crate::{
    mirror::DownloadPrecondition, BaselineEntry, DirectoryIdentity, LocalEntry,
    LocalTreeInspection, RemoteEntry, RemoteEntryKind, SyncAction, UnfinishedExchange,
};

use super::{finish_pass::has_place_of, SyncRun};

/// What the disk says about such a step.
enum Outcome {
    /// The body from Drive is at this place.
    Arrived(PathBuf),
    /// This place has the body that was there before.
    NotDone(PathBuf),
    /// Something else is there, or nothing.
    Unclear,
    /// The place cannot be read now.
    Unknown,
}

impl SyncRun {
    /// What this plan puts here, as it is saved before it begins. A file that is written
    /// over can belong to another item by then, see `save_exchange`.
    pub(super) fn note_exchanges(&mut self, actions: &[SyncAction], listing: &[RemoteEntry]) {
        let location = self.selected_pair_id().unwrap_or_default();
        let rows = listing.iter().map(|row| (row.id.as_str(), row));
        let rows = rows.collect::<HashMap<_, _>>();
        let mut moved = HashSet::new();
        for action in actions {
            let row = action.remote_id().and_then(|id| rows.get(id));
            let Some(row) = row else { continue };
            let known = self.state.baseline.get(&row.id);
            let Some(exchange) = arrival(&location, action, row, known) else {
                continue;
            };
            let moves = exchange.from.is_some();
            let writes_over = !moves && exchange.replaced_hash.is_some();
            let own = moved.contains(&row.id)
                || known.is_some_and(|known| was_at(known, &exchange.arriving));
            if moves {
                moved.insert(row.id.clone());
            }
            if writes_over {
                let place = action.item().to_path_buf();
                self.items.exchanges.insert(place, exchange.clone());
            }
            if own || !writes_over {
                self.items.arrivals.push(UnfinishedExchange {
                    replaced_id: Some(row.id.clone()),
                    ..exchange
                });
            }
        }
    }

    /// Save what this pass puts at a free place here or at its own one, all at once and
    /// before the first step. Without that somebody may get a question too many, so no
    /// step needs to wait for it.
    pub(super) fn save_arrivals(&mut self) {
        let mut arrivals = std::mem::take(&mut self.items.arrivals);
        arrivals.retain(|arrival| {
            let has_a_body = arrival.from.is_none() && !arrival.makes_a_folder();
            let share = (arrival.arriving.relative_path.clone(), has_a_body);
            !self.items.left_out.contains(&share)
        });
        if arrivals.is_empty() {
            return;
        }
        for arrival in &mut arrivals {
            arrival.folder = self.folder_of(&arrival.arriving.relative_path);
        }
        let before = self.state.unfinished_exchanges.len();
        self.state.unfinished_exchanges.append(&mut arrivals);
        if !self.save_progress(true) {
            self.state.unfinished_exchanges.truncate(before);
        }
    }

    /// Before something goes into a folder that this pass has made, that folder is saved.
    /// So one with something in it is known by its identity, whatever happens to it.
    /// Returns false when that did not work: then nothing may go into it in this pass.
    pub(super) fn save_folder_around(&mut self, action: &SyncAction) -> bool {
        let is_folder = matches!(
            action,
            SyncAction::EnsureLocalDirectory { .. }
                | SyncAction::UploadNew {
                    is_directory: true,
                    ..
                }
        );
        let around = action.goes_to().parent();
        let is_new = around.is_some_and(|folder| self.items.made.contains(folder));
        if !is_new || is_folder {
            return true;
        }
        self.items.folders_wait = self.items.folders_wait || !self.save_progress(true);
        if !self.items.folders_wait {
            self.items.made.clear();
        }
        !self.items.folders_wait
    }

    fn folder_of(&self, place: &Path) -> Option<DirectoryIdentity> {
        let folder = self.items.folders.get(place.parent()?)?;
        folder.identity().cloned()
    }

    /// Save such a step before its first byte, and with it every other one of this pass
    /// that has yet to come. Returns false when that did not work: then the step must
    /// not begin.
    pub(super) fn save_exchange(&mut self, action: &SyncAction) -> bool {
        let Some(exchange) = self.items.exchanges.get(action.item()) else {
            return true;
        };
        let is_saved = |exchange: &UnfinishedExchange| {
            let mut saved = self.state.unfinished_exchanges.iter();
            saved.any(|saved| {
                saved.arriving == exchange.arriving && saved.location == exchange.location
            })
        };
        if is_saved(exchange) || self.holder_of(exchange).is_none() {
            return true;
        }
        let to_come = self.items.exchanges.values();
        let to_come = to_come.filter(|exchange| !is_saved(exchange));
        let to_come = to_come.filter_map(|exchange| {
            Some(UnfinishedExchange {
                folder: self.folder_of(&exchange.arriving.relative_path),
                replaced_id: Some(self.holder_of(exchange)?),
                ..exchange.clone()
            })
        });
        let to_come = to_come.collect::<Vec<_>>();
        let before = self.state.unfinished_exchanges.clone();
        for exchange in to_come {
            self.forget_exchange(&exchange.arriving.remote_id, i64::MAX);
            self.state.unfinished_exchanges.push(exchange);
        }
        let saved = self.save_progress(true);
        if !saved {
            self.state.unfinished_exchanges = before;
        }
        saved
    }

    /// The other item that is at the place of this step now.
    fn holder_of(&self, exchange: &UnfinishedExchange) -> Option<String> {
        let arriving = &exchange.arriving;
        let known = self.state.baseline.iter();
        let mut others = known.filter(|(id, _)| **id != arriving.remote_id);
        others
            .find(|(_, saved)| was_at(saved, arriving))
            .map(|(id, _)| id.clone())
    }

    /// The item is noted at its place, so the step has ended. A newer version of it that
    /// comes after a move is still on its way.
    pub(super) fn forget_exchange(&mut self, id: &str, revision: i64) {
        if self.state.unfinished_exchanges.is_empty() {
            return;
        }
        let location = self.selected_pair_id().unwrap_or_default();
        self.state.unfinished_exchanges.retain(|other| {
            let arriving = &other.arriving;
            other.location != location || arriving.remote_id != id || arriving.revision > revision
        });
    }

    /// Before a plan: note what came of the steps that nobody could note. They leave
    /// the saved state together with the change that they led to.
    pub(super) fn settle_exchanges(&mut self, local: &LocalTreeInspection) {
        let location = self.selected_pair_id().unwrap_or_default();
        let all = std::mem::take(&mut self.state.unfinished_exchanges);
        let (own, others) = all
            .into_iter()
            .partition::<Vec<_>, _>(|exchange| exchange.location == location);
        self.state.unfinished_exchanges = others;
        if own.is_empty() {
            return;
        }
        let here = local.entries.iter();
        let here = here.map(|entry| (entry.relative_path.as_path(), entry));
        let here = here.collect::<HashMap<_, _>>();
        let files = local.entries.iter().filter(|entry| !entry.is_directory);
        let files = files.map(|file| file.relative_path.as_path());
        // A file that is open in another program is in no list, and it is somebody's.
        let unread = local.issues.iter().map(|issue| issue.path.as_path());
        let filled = files
            .chain(unread)
            .flat_map(|file| file.ancestors().skip(1));
        let filled = filled.collect::<HashSet<_>>();
        // On the disk all records stay until every one of them is settled.
        let progress = self.progress.take();
        let mut not_done = Vec::new();
        for mut exchange in own {
            let id = &exchange.arriving.remote_id;
            if exchange.folder.is_none() {
                // It was new as well, and is known by now.
                let around = exchange.arriving.parent_id.as_ref();
                let around = around.and_then(|id| self.state.baseline.get(id));
                exchange.folder = around.and_then(|folder| folder.directory_identity.clone());
            }
            match outcome(&exchange, &here, local) {
                Outcome::NotDone(place) => not_done.push((place, exchange)),
                Outcome::Unknown => self.state.unfinished_exchanges.push(exchange),
                // The app has put nothing into it yet. A person may have made it before the
                // app could, and nobody has put it into the folder in Drive.
                Outcome::Arrived(place)
                    if exchange.makes_a_folder() && filled.contains(place.as_path()) => {}
                Outcome::Arrived(place) => {
                    let identity = here[place.as_path()].directory_identity.clone();
                    let entry = BaselineEntry {
                        directory_identity: exchange
                            .arriving
                            .directory_identity
                            .clone()
                            .or(identity),
                        relative_path: place,
                        ..exchange.arriving.clone()
                    };
                    if !exchange.is_of_two_items() && !self.fits(&entry, &here) {
                        continue;
                    }
                    let known = self.state.baseline.get(id);
                    // Something newer is known of it already.
                    if known.is_some_and(|known| {
                        known.relative_path == entry.relative_path
                            && known.revision >= entry.revision
                            && known.directory_identity == entry.directory_identity
                    }) {
                        continue;
                    }
                    if !self.record(entry) {
                        self.state.unfinished_exchanges.push(exchange);
                    }
                }
                // Nobody knows whose body this is, so it goes up over nobody's. The
                // item that was there comes again from Drive.
                Outcome::Unclear if !exchange.is_of_two_items() => {}
                Outcome::Unclear => {
                    if let Some(id) = &exchange.replaced_id {
                        let known = self.state.baseline.get(id);
                        if known.is_some_and(|known| was_at(known, &exchange.arriving)) {
                            self.state.baseline.remove(id);
                        }
                    }
                }
            }
        }
        // The item that was there has its new place. Drive has the body that it left
        // behind, so the file that belongs there now may replace it like an old version
        // of its own. That file may leave its place to the next one in the same way.
        while let Some(at) = not_done.iter().position(|(_, step)| self.has_left(step)) {
            let (place, exchange) = not_done.swap_remove(at);
            let entry = BaselineEntry {
                relative_path: place,
                content_hash: exchange.replaced_hash.clone(),
                revision: 0,
                ..exchange.arriving.clone()
            };
            if !self.record(entry) {
                self.state.unfinished_exchanges.push(exchange);
            }
        }
        self.progress = progress;
    }

    /// Somebody may have moved folders here since: the one around this item is still the
    /// right one, and this one is no other item.
    fn fits(&self, entry: &BaselineEntry, here: &HashMap<&Path, &LocalEntry>) -> bool {
        let known = &self.state.baseline;
        let folder_at = |place: &Path| here.get(place)?.directory_identity.as_ref();
        let is_it = |saved: &BaselineEntry, now: &DirectoryIdentity| {
            let saved = saved.directory_identity.as_ref();
            saved.map(|saved| saved.is_still(now))
        };
        let around = entry.parent_id.as_ref().and_then(|id| known.get(id));
        let place = entry.relative_path.parent().and_then(folder_at);
        let around = around.zip(place);
        if around.is_some_and(|(folder, now)| is_it(folder, now) == Some(false)) {
            return false;
        }
        // Only a folder can be told from the others.
        let Some(now) = folder_at(&entry.relative_path) else {
            return true;
        };
        let mut others = known.values();
        !others.any(|other| other.remote_id != entry.remote_id && is_it(other, now) == Some(true))
    }

    /// Whether the item that such a step takes the place of is known at another one.
    fn has_left(&self, exchange: &UnfinishedExchange) -> bool {
        let id = exchange.replaced_id.as_ref();
        let known = id.and_then(|id| self.state.baseline.get(id));
        exchange.is_of_two_items() && known.is_some_and(|known| !was_at(known, &exchange.arriving))
    }
}

/// What is known of the item when this step has put it here, if it is such a step.
fn arrival(
    location: &str,
    action: &SyncAction,
    row: &RemoteEntry,
    known: Option<&BaselineEntry>,
) -> Option<UnfinishedExchange> {
    let mut from = None;
    let mut before = &DownloadPrecondition::Absent;
    match action {
        SyncAction::EnsureLocalDirectory { .. } => {}
        SyncAction::Download { precondition, .. } => before = precondition,
        SyncAction::MoveLocal {
            from: leaves,
            precondition,
            ..
        } => (from, before) = (Some(leaves.clone()), precondition),
        _ => return None,
    }
    let (replaced_hash, size_before) = match before {
        DownloadPrecondition::Absent => (None, 0),
        DownloadPrecondition::ExactLocal {
            content_hash,
            size_bytes,
            ..
        } => (content_hash.clone(), *size_bytes),
    };
    let is_folder = row.kind == RemoteEntryKind::Folder;
    let arriving = BaselineEntry {
        remote_id: row.id.clone(),
        parent_id: row.parent_id.clone(),
        relative_path: action.item().to_path_buf(),
        kind: if is_folder { "folder" } else { "file" }.to_string(),
        content_hash: row.content_hash.clone(),
        revision: row.revision,
        directory_identity: None,
    };
    // A move brings no new version.
    let (arriving, size_bytes) = match &from {
        Some(_) => {
            let known = known?.clone();
            let moved = BaselineEntry {
                parent_id: arriving.parent_id,
                relative_path: arriving.relative_path,
                ..known
            };
            (moved, size_before)
        }
        None if is_folder => (arriving, 0),
        None => (arriving, row.size_bytes?),
    };
    Some(UnfinishedExchange {
        location: location.to_string(),
        arriving,
        size_bytes,
        folder: None,
        replaced_hash,
        replaced_id: None,
        from,
    })
}

fn was_at(saved: &BaselineEntry, arriving: &BaselineEntry) -> bool {
    saved.relative_path == arriving.relative_path || has_place_of(saved, arriving)
}

fn outcome(
    exchange: &UnfinishedExchange,
    here: &HashMap<&Path, &LocalEntry>,
    local: &LocalTreeInspection,
) -> Outcome {
    let saved = exchange.arriving.relative_path.as_path();
    let place = place_now(exchange, here);
    let mut unread = local.issues.iter();
    let around = |issue: &Path| place.starts_with(issue) || saved.starts_with(issue);
    if unread.any(|issue| around(&issue.path)) {
        return Outcome::Unknown;
    }
    let Some(file) = here.get(place.as_path()) else {
        return Outcome::Unclear;
    };
    if let Some(from) = &exchange.from {
        let is_it = |entry: &LocalEntry| match &exchange.arriving.directory_identity {
            Some(folder) => {
                let identity = entry.directory_identity.as_ref();
                identity.is_some_and(|identity| folder.is_still(identity))
            }
            None => {
                !entry.is_directory
                    && entry.content_hash == exchange.replaced_hash
                    && entry.size_bytes == exchange.size_bytes
            }
        };
        // With the same body at both places, nobody has moved it.
        let stayed = here.get(from.as_path()).is_some_and(|entry| is_it(entry));
        return match is_it(file) && !stayed {
            true => Outcome::Arrived(place),
            false => Outcome::Unclear,
        };
    }
    if file.is_directory != exchange.makes_a_folder() {
        Outcome::Unclear
    } else if file.is_directory {
        Outcome::Arrived(place)
    } else if file.content_hash.is_none() {
        Outcome::Unknown
    } else if file.content_hash == exchange.arriving.content_hash
        && file.size_bytes == exchange.size_bytes
    {
        Outcome::Arrived(place)
    } else if file.content_hash == exchange.replaced_hash {
        Outcome::NotDone(place)
    } else {
        Outcome::Unclear
    }
}

/// Its folder may have been renamed or moved since.
fn place_now(exchange: &UnfinishedExchange, here: &HashMap<&Path, &LocalEntry>) -> PathBuf {
    let saved = &exchange.arriving.relative_path;
    let (Some(folder), Some(name)) = (&exchange.folder, saved.file_name()) else {
        return saved.clone();
    };
    let is_it = |entry: &&&LocalEntry| {
        let identity = entry.directory_identity.as_ref();
        identity.is_some_and(|identity| folder.is_still(identity))
    };
    let same = saved.parent().and_then(|folder| here.get(folder));
    let folder = same.filter(is_it).or_else(|| here.values().find(is_it));
    folder.map_or_else(|| saved.clone(), |folder| folder.relative_path.join(name))
}
