//! Folders are settled before files, one step after another.
//!
//! Every step is planned on both sides as the steps before it leave them, and
//! the steps are carried out in this order. So a folder may be renamed while
//! its content changes as well: the folder moves as a whole, with everything in
//! it, and the rest is planned at the new place in the ordinary way.
//!
//! An item keeps its folder in Drive unless a person moved the item itself, so
//! nobody gets access to it through another folder. A known folder is therefore
//! never taken for another known one, also not when the two swapped names.

use std::collections::VecDeque;

use super::*;

pub(super) const NAME_TAKEN_HERE: &str = "Drive has another item with this name. Rename the one here, then choose Recheck review. The one from Drive then comes beside it.";

/// Both sides, and what is known of them, after the steps planned so far.
pub(super) struct Sides<'a> {
    rows: &'a BTreeMap<&'a str, &'a RemoteEntry>,
    pub here: BTreeMap<PathBuf, LocalEntry>,
    pub there: BTreeMap<String, PathBuf>,
    /// What both sides last shared. After the folders are settled, the paths
    /// tell where each item belongs on this disk now.
    pub known: BTreeMap<String, BaselineEntry>,
    /// Known items that are gone here and changed in Drive. They come again as
    /// new ones, which loses nothing on either side.
    pub forgotten: Vec<String>,
    /// Items that wait, with their folder, for a decision.
    pub held: HashSet<String>,
    /// Local paths of such items, and of new folders that are planned already.
    pub claimed: HashSet<PathBuf>,
    pub steps: Vec<SyncAction>,
    names_here: BTreeSet<Name>,
    names_there: BTreeMap<Name, String>,
    /// The known folder that each known item was in, and the other way round.
    above: HashMap<String, String>,
    inside: HashMap<String, Vec<String>>,
    inside_there: HashMap<String, BTreeSet<String>>,
    /// Where each folder is on this disk, and which one each local folder is.
    place: HashMap<String, PathBuf>,
    owner: HashMap<PathBuf, String>,
    /// Folders that have the same place on both sides.
    placed: HashSet<String>,
    /// Folders on this disk that were trashed in Drive and renamed or moved
    /// here. They are uploaded as new ones, and never taken for another one.
    left: HashSet<String>,
    /// Where the folders are that this plan moves, and where the other settled
    /// ones are that were saved with another path.
    moved: HashSet<PathBuf>,
    saved_elsewhere: HashSet<PathBuf>,
}

/// A path the way Windows and macOS compare it.
struct Name(PathBuf);

impl Ord for Name {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        crate::paths::windows_paths_compare_ignore_case(&self.0, &other.0)
    }
}
impl PartialOrd for Name {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Name {}

enum Settled {
    /// Nothing is left to plan for this folder.
    Done,
    /// Another folder has to go first. The question is for the case that this
    /// one waits for that one in turn.
    Waits(String, Option<String>),
    /// Only a person can go on.
    Asks(String),
}

impl<'a> Sides<'a> {
    pub fn new(
        rows: &'a BTreeMap<&'a str, &'a RemoteEntry>,
        there: BTreeMap<String, PathBuf>,
        known: BTreeMap<String, BaselineEntry>,
        local: &[LocalEntry],
    ) -> Self {
        let here = local
            .iter()
            .map(|entry| (entry.relative_path.clone(), entry.clone()));
        let names_there = there.iter().map(|(id, path)| (Name(path.clone()), id));
        let mut sides = Self {
            rows,
            here: here.collect(),
            names_here: local
                .iter()
                .map(|e| Name(e.relative_path.clone()))
                .collect(),
            names_there: names_there.map(|(name, id)| (name, id.clone())).collect(),
            there,
            known,
            forgotten: Vec::new(),
            held: HashSet::new(),
            claimed: HashSet::new(),
            steps: Vec::new(),
            above: HashMap::new(),
            inside: HashMap::new(),
            inside_there: HashMap::new(),
            place: HashMap::new(),
            owner: HashMap::new(),
            placed: HashSet::new(),
            left: HashSet::new(),
            moved: HashSet::new(),
            saved_elsewhere: HashSet::new(),
        };
        sides.connect();
        sides.find_here();
        sides
    }

    fn connect(&mut self) {
        let folders = self.known.iter().filter(|(_, entry)| is_folder(entry));
        let folders = folders.map(|(id, entry)| (entry.relative_path.as_path(), id));
        let folders = folders.collect::<HashMap<_, _>>();
        for (id, entry) in &self.known {
            let parent = match &entry.parent_id {
                Some(parent) => self.known.get_key_value(parent).map(|(id, _)| id),
                None => {
                    let parent = entry.relative_path.parent();
                    parent.and_then(|parent| folders.get(parent)).copied()
                }
            };
            if let Some(parent) = parent {
                self.above.insert(id.clone(), parent.clone());
                let inside = self.inside.entry(parent.clone()).or_default();
                inside.push(id.clone());
            }
        }
        for id in self.there.keys() {
            if let Some(parent) = self.parent_there(id) {
                let inside = self.inside_there.entry(parent.to_string()).or_default();
                inside.insert(id.clone());
            }
        }
    }

    /// The identity on the disk tells which local folder a known one is. One
    /// that was saved without a whole identity is looked for at its place only.
    fn find_here(&mut self) {
        let mut identities = BTreeMap::<_, Vec<_>>::new();
        for entry in self.here.values() {
            if let Some(identity) = &entry.directory_identity {
                let paths = identities.entry(identity.clone()).or_default();
                paths.push(entry.relative_path.clone());
            }
        }
        let folders = self.known.iter().filter(|(_, entry)| is_folder(entry));
        let mut folders = folders
            .map(|(id, entry)| (depth(&entry.relative_path), id.clone()))
            .collect::<Vec<_>>();
        folders.sort();
        for (_, id) in &folders {
            let identity = self.known[id].directory_identity.as_ref();
            if let Some([path]) = identity.and_then(|i| identities.get(i)).map(Vec::as_slice) {
                self.take(id, path.clone());
            }
        }
        for (_, id) in &folders {
            let path = self.free_folder_at_its_place(id);
            if let Some(path) = path.filter(|_| !self.place.contains_key(id)) {
                if same_baseline_and_local(&self.known[id], &self.here[&path]) {
                    self.take(id, path);
                }
            }
        }
    }

    /// This local folder is the known or new one from now on.
    fn take(&mut self, id: &str, path: PathBuf) {
        if let Some(saved) = self.known.get_mut(id) {
            saved.directory_identity = self.here[&path].directory_identity.clone();
        }
        self.owner.insert(path.clone(), id.to_string());
        self.place.insert(id.to_string(), path);
    }

    /// `witness` is what Drive must still show when a folder is moved here,
    /// with the paths that the earlier steps gave it.
    pub fn settle_folders(
        &mut self,
        witness: impl Fn(&str, &[String], &BTreeMap<String, PathBuf>) -> Option<FolderRemoteWitness>,
        reviews: &mut Vec<ReviewItem>,
    ) {
        let known = self.known.iter().filter(|(_, entry)| is_folder(entry));
        let known = known.map(|(id, entry)| (entry.relative_path.clone(), id.clone()));
        let new = self.rows.iter().filter(|(id, row)| {
            row.kind == RemoteEntryKind::Folder && !self.known.contains_key(**id)
        });
        let new = new.map(|(id, _)| (self.there[*id].clone(), id.to_string()));
        let mut order = known.chain(new).collect::<Vec<_>>();
        order.sort_by_cached_key(|(path, id)| (depth(path), path.clone(), id.clone()));
        let order = order.into_iter().map(|(_, id)| id).collect::<Vec<_>>();

        let mut open = BTreeMap::new();
        let mut waiting = HashMap::<String, Vec<String>>::new();
        let mut next = order.iter().cloned().collect::<VecDeque<_>>();
        let mut questions = Vec::new();
        while let Some(id) = next.pop_front() {
            if self.placed.contains(&id) || self.held.contains(&id) {
                continue;
            }
            let settled = self.settle(&id, &witness, &mut questions);
            open.remove(&id);
            match settled {
                Settled::Done => next.extend(waiting.remove(&id).unwrap_or_default()),
                settled => {
                    if let Settled::Waits(other, _) = &settled {
                        waiting.entry(other.clone()).or_default().push(id.clone());
                    }
                    open.insert(id, settled);
                }
            }
        }
        // A folder that waits is asked about first, and then what is gone in it.
        questions.retain(|(id, _)| {
            let mut above = std::iter::successors(self.above.get(id), |id| self.above.get(*id));
            !above.any(|id| open.contains_key(id))
        });
        self.ask(&order, &open, &mut questions);
        for id in open.keys() {
            self.hold(id);
        }
        self.settle_paths();
        let questions = questions.into_iter().filter(|(id, review)| {
            let known = self.known.get(id).map(|saved| &saved.relative_path);
            let mut above = known.unwrap_or(&self.there[id]).ancestors().skip(1);
            let has_button = review.kind == ReviewKind::LocalDeletion;
            !above.any(|path| {
                self.moved.contains(path) || has_button && self.saved_elsewhere.contains(path)
            })
        });
        reviews.extend(questions.map(|(_, review)| review));
    }

    fn settle(
        &mut self,
        id: &str,
        witness: &impl Fn(&str, &[String], &BTreeMap<String, PathBuf>) -> Option<FolderRemoteWitness>,
        questions: &mut Vec<(String, ReviewItem)>,
    ) -> Settled {
        let Some(row) = self.rows.get(id) else {
            self.settle_trashed(id);
            return Settled::Done;
        };
        if row.kind != RemoteEntryKind::Folder {
            return Settled::Asks("Drive now has a file in place of this folder. Rename the folder here, then choose Recheck review.".to_string());
        }
        if self.known.contains_key(id) && !self.place.contains_key(id) {
            // Gone here. Another one with its name is taken for the same folder,
            // and what is in it is compared.
            let again = self.free_folder_at_its_place(id);
            if self.moved_in_drive(id) {
                self.forget(id);
            } else if let Some(again) = again {
                self.take(id, again);
            } else if self.unchanged_in_drive(id) {
                let at = &self.known[id].relative_path;
                let review = local_deletion_review(at, self.all_inside(id).len(), true);
                questions.push((id.to_string(), review));
                self.hold(id);
                return Settled::Done;
            } else {
                self.forget(id);
            }
        }
        match self.place.get(id).cloned() {
            Some(here) if self.moved_here(id, &here) && !self.moved_in_drive(id) => {
                self.follow_in_drive(id, &here)
            }
            here => self.follow_here(id, here, witness),
        }
    }

    /// Trashed in Drive. One question covers the folder and all it holds. If the
    /// folder is not at its place any more, what is here now is new.
    fn settle_trashed(&mut self, id: &str) {
        let here = self.place.get(id);
        let above = self.above.get(id);
        let stays = above.is_none_or(|above| !self.left.contains(above));
        if stays && here.is_some_and(|here| !self.moved_here(id, here)) {
            self.hold(id);
            // `plan_items` asks about the folder itself.
            self.held.remove(id);
        } else {
            self.forget(id);
        }
    }

    /// The folder goes to the place that Drive has for it. When it was moved on
    /// both sides, nothing in it is lost by that.
    fn follow_here(
        &mut self,
        id: &str,
        here: Option<PathBuf>,
        witness: &impl Fn(&str, &[String], &BTreeMap<String, PathBuf>) -> Option<FolderRemoteWitness>,
    ) -> Settled {
        if let Some(parent) = self
            .parent_there(id)
            .filter(|id| !self.placed.contains(*id))
        {
            return Settled::Waits(parent.to_string(), None);
        }
        let to = self.there[id].clone();
        if here.as_ref() == Some(&to) {
            self.placed.insert(id.to_string());
            return Settled::Done;
        }
        let taken = self.names_here.get(&Name(to.clone()));
        let taken = taken
            .map(|name| name.0.clone())
            .filter(|at| Some(at) != here.as_ref());
        match (here, taken) {
            (None, Some(at)) if at == to && self.is_free_folder(&at) => self.take(id, at),
            (here, Some(at)) => {
                let question = match here {
                    Some(_) => name_is_taken(&to),
                    None => NAME_TAKEN_HERE.to_string(),
                };
                return self.wait_for(self.owner.get(&at).cloned(), question);
            }
            (None, None) => {
                self.steps.push(SyncAction::EnsureLocalDirectory {
                    remote_id: id.to_string(),
                    relative_path: to.clone(),
                });
                self.names_here.insert(Name(to.clone()));
                self.here.insert(to.clone(), new_directory(&to));
                self.take(id, to);
            }
            (Some(from), None) => {
                let mut ids = self.all_inside_there(id);
                ids.push(id.to_string());
                let identity = self.here[&from].directory_identity.clone();
                let (Some(identity), Some(witness)) = (identity, witness(id, &ids, &self.there))
                else {
                    return Settled::Asks(format!(
                        "Drive renamed or moved this folder to {}. Do the same here, then choose Recheck review.",
                        shown(&to)
                    ));
                };
                self.steps.push(SyncAction::MoveLocal {
                    remote_id: id.to_string(),
                    from: from.clone(),
                    to: to.clone(),
                    precondition: DownloadPrecondition::ExactLocal {
                        content_hash: None,
                        size_bytes: 0,
                        is_directory: true,
                    },
                    folder_precondition: Some(self.precondition(&from, identity, Some(witness))),
                });
                self.move_here(&from, &to);
                self.moved.insert(to);
            }
        }
        self.placed.insert(id.to_string());
        Settled::Done
    }

    /// The folder was renamed or moved here, so Drive follows. Its content may
    /// have changed as well; that is planned afterwards.
    fn follow_in_drive(&mut self, id: &str, to: &Path) -> Settled {
        let mut new_parents = Vec::new();
        for parent in to.ancestors().skip(1) {
            if parent.as_os_str().is_empty() || self.claimed.contains(parent) {
                break;
            }
            let owner = self.owner.get(parent).filter(|id| !self.left.contains(*id));
            let there = || self.names_there.get(&Name(parent.to_path_buf()));
            match owner.or_else(there) {
                Some(owner) if self.placed.contains(owner) => break,
                Some(owner) => return Settled::Waits(owner.clone(), None),
                None => new_parents.push(parent.to_path_buf()),
            }
        }
        let taken = self.names_there.get(&Name(to.to_path_buf()));
        if let Some(other) = taken.filter(|other| *other != id) {
            return self.wait_for(Some(other.clone()), format!(
                "This folder was renamed or moved here to {}, but Drive has another item there. Rename one of the two, then choose Recheck review.",
                shown(to)
            ));
        }
        for parent in new_parents.into_iter().rev() {
            self.claimed.insert(parent.clone());
            self.steps.push(SyncAction::UploadNew {
                relative_path: parent.clone(),
                is_directory: true,
                local: self.here[&parent].clone(),
            });
        }
        let identity = self.here[to].directory_identity.clone();
        let Some(identity) = identity else {
            return Settled::Asks("This folder was renamed or moved here. Do the same in Drive, then choose Recheck review.".to_string());
        };
        let from = self.there[id].clone();
        self.steps.push(SyncAction::MoveRemote {
            remote_id: id.to_string(),
            from: from.clone(),
            to: to.to_path_buf(),
            base_revision: self.rows[id].revision,
            folder_precondition: Some(self.precondition(to, identity, None)),
        });
        let mut ids = self.all_inside_there(id);
        ids.push(id.to_string());
        for id in &ids {
            let path = self.there.get_mut(id).expect("a live item");
            self.names_there.remove(&Name(path.clone()));
            rebase(path, &from, to);
        }
        for id in ids {
            self.names_there.insert(Name(self.there[&id].clone()), id);
        }
        let parent = self.parent_there(id).map(str::to_string);
        if let Some(inside) = parent.and_then(|parent| self.inside_there.get_mut(&parent)) {
            inside.remove(id);
        }
        self.placed.insert(id.to_string());
        self.moved.insert(to.to_path_buf());
        Settled::Done
    }

    /// The name is taken. When a folder has it that still has to move, or that
    /// asks something itself, this one waits.
    fn wait_for(&self, other: Option<String>, question: String) -> Settled {
        let other = other.filter(|id| {
            let row = self.rows.get(id.as_str());
            let folder = row.is_none_or(|row| row.kind == RemoteEntryKind::Folder);
            let waits = !self.placed.contains(id) && !self.left.contains(id);
            folder && waits && !self.held.contains(id)
        });
        match other {
            Some(other) => Settled::Waits(other, Some(question)),
            None => Settled::Asks(question),
        }
    }

    /// What no step could settle needs a person. Every folder waits for one
    /// other, so the way from folder to folder ends at one that asks, at one
    /// that is asked about already, or in a circle, which is asked about once.
    fn ask<'b>(
        &self,
        order: &'b [String],
        open: &'b BTreeMap<String, Settled>,
        questions: &mut Vec<(String, ReviewItem)>,
    ) {
        let mut covered = HashSet::new();
        for start in order {
            let mut way = Vec::<&'b String>::new();
            let mut steps = HashMap::new();
            let mut at = start;
            let asks = loop {
                if covered.contains(at) {
                    break None;
                }
                if let Some(first) = steps.insert(at, way.len()) {
                    let circle = &way[first..];
                    let question = circle.iter().find_map(|id| match &open[*id] {
                        Settled::Waits(_, question) => Some((*id, question.clone()?)),
                        _ => None,
                    });
                    break question.or_else(|| {
                        let moved = circle.iter().find(|id| self.was_moved_only_here(id));
                        moved.map(|id| (*id, self.move_it_out(id)))
                    });
                }
                way.push(at);
                match open.get(at) {
                    Some(Settled::Asks(question)) => break Some((at, question.clone())),
                    Some(Settled::Waits(other, _)) => at = other,
                    _ => break None,
                }
            };
            covered.extend(way);
            if let Some((id, question)) = asks {
                let there = &self.there[id];
                let at = self
                    .known
                    .get(id)
                    .map_or(there, |saved| &saved.relative_path);
                let mut item = path_conflict_review(at, question);
                item.is_directory = true;
                item.descendant_count = self.all_inside(id).len();
                questions.push((id.clone(), item));
            }
        }
    }

    fn was_moved_only_here(&self, id: &str) -> bool {
        let here = self.place.get(id);
        self.known.contains_key(id)
            && here.is_some_and(|here| self.moved_here(id, here))
            && !self.moved_in_drive(id)
    }

    fn move_it_out(&self, id: &str) -> String {
        format!(
            "This folder was moved here into a folder that Drive moved into this one. Move {} out of there, then choose Recheck review.",
            shown(&self.place[id])
        )
    }

    /// An item inside a folder that this plan moves, or that was saved with
    /// another path. The buttons of a review look for the saved path, so this
    /// pass saves the new one and the next pass asks.
    pub fn is_moving(&self, path: &Path) -> bool {
        path.ancestors()
            .any(|path| self.moved.contains(path) || self.saved_elsewhere.contains(path))
    }

    pub fn parent_placed(&self, id: &str) -> bool {
        let parent = self.parent_there(id);
        parent.is_none_or(|parent| self.placed.contains(parent))
    }

    pub fn is_placed(&self, id: &str) -> bool {
        self.placed.contains(id)
    }

    /// Nothing else has this name here, also not in another case.
    pub fn free_here(&self, path: &Path, own: &Path) -> bool {
        let taken = self.names_here.get(&Name(path.to_path_buf()));
        taken.is_none_or(|taken| taken.0 == own)
    }

    /// One file moves here, with what is known of it.
    pub fn move_file(&mut self, id: &str, from: &Path, to: &Path) {
        self.move_here(from, to);
        if let Some(saved) = self.known.get_mut(id) {
            saved.relative_path = to.to_path_buf();
        }
    }

    fn parent_there(&self, id: &str) -> Option<&'a str> {
        let parent = self.rows[id].parent_id.as_deref();
        parent.filter(|parent| self.rows.contains_key(parent))
    }

    /// Whether a person moved or renamed this folder in Drive. What happened to
    /// the folders above it is not its own change.
    fn moved_in_drive(&self, id: &str) -> bool {
        let (before, now) = (&self.known[id].relative_path, &self.there[id]);
        before.file_name() != now.file_name()
            || match self.above.get(id) {
                Some(above) => self.parent_there(id) != Some(above),
                None => before.parent() != now.parent(),
            }
    }

    /// The same for this computer.
    fn moved_here(&self, id: &str, now: &Path) -> bool {
        let before = &self.known[id].relative_path;
        before.file_name() != now.file_name()
            || match self.above.get(id) {
                Some(above) => now.parent().and_then(|at| self.owner.get(at)) != Some(above),
                None => before.parent() != now.parent(),
            }
    }

    /// Where a known item is when nobody moved it.
    fn its_place(&self, id: &str) -> Option<PathBuf> {
        let before = &self.known[id].relative_path;
        match self.above.get(id) {
            Some(above) => Some(self.place.get(above)?.join(before.file_name()?)),
            None => Some(before.clone()),
        }
    }

    /// Whether a new item in this local folder can go to Drive: the folder is the
    /// same one there, or it is new there as well.
    pub fn takes_new_items(&self, folder: &Path) -> bool {
        let owner = self.owner.get(folder).filter(|id| !self.left.contains(*id));
        match owner {
            _ if folder.as_os_str().is_empty() => true,
            Some(owner) => self.placed.contains(owner),
            None => {
                !self.names_there.contains_key(&Name(folder.to_path_buf()))
                    && folder
                        .parent()
                        .is_none_or(|above| self.takes_new_items(above))
            }
        }
    }

    fn free_folder_at_its_place(&self, id: &str) -> Option<PathBuf> {
        self.its_place(id).filter(|at| self.is_free_folder(at))
    }

    /// A local folder that is not a known one.
    fn is_free_folder(&self, at: &Path) -> bool {
        self.here.get(at).is_some_and(|here| here.is_directory) && !self.owner.contains_key(at)
    }

    fn all_inside(&self, id: &str) -> Vec<String> {
        let mut all = self.inside.get(id).cloned().unwrap_or_default();
        let mut next = 0;
        while next < all.len() {
            all.extend(self.inside.get(&all[next]).into_iter().flatten().cloned());
            next += 1;
        }
        all
    }

    fn all_inside_there(&self, id: &str) -> Vec<String> {
        let inside = |id: &str| self.inside_there.get(id).into_iter().flatten().cloned();
        let mut all = inside(id).collect::<Vec<_>>();
        let mut next = 0;
        while next < all.len() {
            let more = inside(&all[next]).collect::<Vec<_>>();
            all.extend(more);
            next += 1;
        }
        all
    }

    fn unchanged_in_drive(&self, id: &str) -> bool {
        let known = self.all_inside(id);
        let same = |id: &String| {
            let saved = &self.known[id];
            let row = self
                .rows
                .get(id.as_str())
                .filter(|_| !self.moved_in_drive(id));
            row.is_some_and(|row| {
                row.revision == saved.revision && row.content_hash == saved.content_hash
            })
        };
        known.len() == self.all_inside_there(id).len()
            && known.iter().all(same)
            && same(&id.to_string())
    }

    /// The folder and what was in it come again from Drive, if Drive has them. A
    /// folder that is still on this disk is not gone, also when the one it was
    /// in is.
    fn forget(&mut self, id: &str) {
        let mut gone = vec![id.to_string()];
        let mut next = 0;
        while next < gone.len() {
            let inside = self.inside.get(&gone[next]).into_iter().flatten();
            let inside = inside.filter(|id| !self.place.contains_key(*id));
            gone.extend(inside.cloned());
            next += 1;
        }
        for id in &gone {
            self.known.remove(id);
        }
        if self.place.contains_key(id) {
            gone.remove(0);
            self.left.insert(id.to_string());
        }
        self.forgotten.extend(gone);
    }

    /// A folder waits with everything in it, on both sides.
    fn hold(&mut self, id: &str) {
        let inside = self.all_inside(id).into_iter();
        let inside = inside.chain(self.all_inside_there(id));
        let inside = inside.filter(|id| !self.placed.contains(id));
        self.held.extend(inside.collect::<Vec<_>>());
        self.held.insert(id.to_string());
    }

    /// Every step is planned, so each known item gets the place where it belongs
    /// now. What waits keeps its place, on both sides.
    fn settle_paths(&mut self) {
        let ids = self.known.keys();
        let ids = ids.filter(|id| !self.above.contains_key(*id));
        let mut ids = ids.cloned().collect::<VecDeque<_>>();
        while let Some(id) = ids.pop_front() {
            ids.extend(self.inside.get(&id).into_iter().flatten().cloned());
            let above = self.above.get(&id).and_then(|above| {
                let known = self.known.get(above).map(|above| &above.relative_path);
                known.or_else(|| self.place.get(above)).cloned()
            });
            let place = self.place.get(&id).cloned();
            let Some(saved) = self.known.get_mut(&id) else {
                continue;
            };
            let name = saved.relative_path.file_name().unwrap_or_default();
            let now = place.or_else(|| Some(above?.join(name)));
            if let Some(now) = now.filter(|now| *now != saved.relative_path) {
                if self.placed.contains(&id) {
                    self.saved_elsewhere.insert(now.clone());
                }
                saved.relative_path = now;
            }
        }
        let held = self.known.iter().filter(|(id, _)| self.held.contains(*id));
        let mut claimed = held
            .map(|(_, entry)| entry.relative_path.clone())
            .collect::<Vec<_>>();
        let trashed = |id: &String| !self.rows.contains_key(id.as_str()) && !self.left.contains(id);
        let waits = self.place.iter();
        for (_, path) in waits.filter(|(id, _)| self.held.contains(*id) || trashed(id)) {
            claimed.extend(below(&self.here, path).map(|(path, _)| path.clone()));
        }
        self.claimed.extend(claimed);
    }

    fn precondition(
        &self,
        root: &Path,
        identity: crate::DirectoryIdentity,
        remote_witness: Option<FolderRemoteWitness>,
    ) -> FolderMovePrecondition {
        let entries = below(&self.here, root).map(|(_, entry)| entry.clone());
        let entries = entries.collect::<Vec<_>>();
        FolderMovePrecondition {
            identity,
            entries: folder_move_entries(root, &entries),
            remote_witness,
        }
    }

    fn move_here(&mut self, from: &Path, to: &Path) {
        let inside = below(&self.here, from).map(|(path, _)| path.clone());
        for path in inside.collect::<Vec<_>>() {
            let mut entry = self.here.remove(&path).expect("a listed path");
            rebase(&mut entry.relative_path, from, to);
            let now = entry.relative_path.clone();
            if let Some(id) = self.owner.remove(&path) {
                self.owner.insert(now.clone(), id.clone());
                self.place.insert(id, now.clone());
            }
            self.names_here.remove(&Name(path));
            self.names_here.insert(Name(now.clone()));
            self.here.insert(now, entry);
        }
    }
}

/// The item at `root` and everything in it. Paths are in the order of their
/// components, so these are neighbours.
fn below<'a>(
    items: &'a BTreeMap<PathBuf, LocalEntry>,
    root: &'a Path,
) -> impl Iterator<Item = (&'a PathBuf, &'a LocalEntry)> {
    items
        .range::<Path, _>((std::ops::Bound::Included(root), std::ops::Bound::Unbounded))
        .take_while(move |(path, _)| path.starts_with(root))
}

/// Put a path below `from` to the same place below `to`.
fn rebase(path: &mut PathBuf, from: &Path, to: &Path) {
    if let Ok(tail) = path.strip_prefix(from) {
        let same = tail.as_os_str().is_empty();
        *path = if same {
            to.to_path_buf()
        } else {
            to.join(tail)
        };
    }
}

fn depth(path: &Path) -> usize {
    path.components().count()
}

fn is_folder(entry: &BaselineEntry) -> bool {
    entry.kind.eq_ignore_ascii_case("folder")
}

fn new_directory(path: &Path) -> LocalEntry {
    LocalEntry {
        relative_path: path.to_path_buf(),
        content_hash: None,
        size_bytes: 0,
        is_directory: true,
        directory_identity: None,
    }
}
