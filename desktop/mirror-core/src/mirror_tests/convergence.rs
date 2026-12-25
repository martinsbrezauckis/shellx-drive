//! Plans carried out on a model of both sides until nothing is left to do.
//!
//! The model checks what the native executors check: a step whose input is not
//! as planned fails. So a wrong order, a wrong path or a lost file fails here.
//! And no item may get into another folder of Drive unless somebody moved that
//! very item, because the people of that folder could then open it.

use std::collections::BTreeSet;

use super::*;
use crate::{inspect_remote_paths, is_same_place, LocalTreeInspection, SyncRun};

#[path = "known_files.rs"]
mod known_files;
#[path = "open_questions.rs"]
mod open_questions;

/// One version of a file, or a folder by its identity on the disk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Node {
    Folder(u8),
    File(u32),
}

impl Node {
    fn body(&self) -> Option<u32> {
        match self {
            Self::File(body) => Some(*body),
            Self::Folder(_) => None,
        }
    }
}

/// Files of different content can have one size.
fn size_of(body: u32) -> u64 {
    u64::from(body % 4)
}

#[derive(Clone, Debug)]
struct Row {
    parent: Option<String>,
    name: String,
    file: Option<u32>,
    revision: i64,
    /// The item that was put into the trash, together with all it held.
    trash: Option<String>,
}

impl Row {
    fn live(&self) -> bool {
        self.trash.is_none()
    }
}

/// The folders behave as on Linux: a new one gets the number of a deleted one,
/// and only its birth time tells the two apart.
struct World {
    run: MirrorCoordinator,
    drive: BTreeMap<String, Row>,
    here: BTreeMap<PathBuf, Node>,
    next: u32,
    numbers: BTreeMap<u8, u64>,
    free_numbers: Vec<u64>,
    /// Every body somebody wrote, and those a person replaced or put away.
    written: BTreeSet<u32>,
    put_away: BTreeSet<u32>,
    /// The folder each item is in, as far as people decided it, and those that
    /// were moved here: Drive may have moved them as well.
    homes: BTreeMap<String, Option<String>>,
    moved: BTreeSet<String>,
    /// Somebody changes something now, and not the app.
    changing: bool,
    transfers: usize,
    /// How often a person had to decide something.
    asked: usize,
    /// The person takes every folder that may be a synced one for another one.
    denies: bool,
    /// The next pass ends after this many steps, and this happens just then.
    ends_after: Option<(usize, End)>,
    /// Every action of this item fails.
    refused: Option<(&'static str, Refusal)>,
    /// Files and folders that the scan cannot list, by body and by folder.
    unread: BTreeMap<u32, LocalIssueKind>,
    shut: BTreeMap<u8, LocalIssueKind>,
    /// Folders that the app may not know any more: they could not be listed at some
    /// time, or it was killed when it had just uploaded them as new ones.
    unknown: BTreeSet<u8>,
    /// Files that it had just downloaded then.
    unnoted: BTreeSet<u32>,
    /// How many bytes one pass may bring down, and up.
    room: Option<u64>,
    /// Items that were trashed in Drive at some time.
    was_trashed: BTreeSet<String>,
    meanwhile: Vec<fn(&mut World)>,
    /// What the app knows of the files here, when it does not read them in each pass.
    remembered: Option<known_files::Remembered>,
    /// The item that a body was written over here.
    edited: BTreeMap<u32, String>,
    /// The item of each body and of each folder on the disk.
    bodies: BTreeMap<u32, String>,
    folders: BTreeMap<u8, String>,
    /// What people changed in Drive and this computer did not get yet, what they
    /// renamed or moved here, and what they deleted here together with which
    /// others. Only then may something come back unasked.
    changed_there: BTreeSet<String>,
    renamed_here: BTreeMap<String, BTreeSet<String>>,
    deleted_here: BTreeMap<String, BTreeSet<String>>,
    trace: Vec<String>,
}

type Change = (&'static str, fn(&mut World));

/// How a pass ends before all its steps are done.
#[derive(Clone, Copy, Debug)]
enum End {
    /// The app is killed. What was recorded so far is saved.
    Killed,
    /// The pass fails, for example because the server is gone.
    Failed,
    /// A folder or file is not where it was when the pass began.
    Vanished,
    /// The app is killed in the middle of a step: it is done, on the disk or in
    /// Drive, and nobody has noted it.
    Torn,
    /// The app is killed after these steps. It saves only now and then, so all of them
    /// are forgotten, apart from what had to be saved before a step could begin.
    Unsaved,
}

#[derive(Clone, Copy, Debug)]
enum Refusal {
    Open,
    Drive,
}

impl World {
    /// `a` holds two files and a folder with one file; `b` and `top` are beside it.
    fn synced() -> Self {
        let mut world = Self::listed();
        world.settle();
        world.changed_there.clear();
        world.transfers = 0;
        world.trace.clear();
        world
    }

    /// The same in Drive, and nothing here yet.
    fn listed() -> Self {
        let mut world = Self {
            drive: BTreeMap::new(),
            here: BTreeMap::new(),
            run: MirrorCoordinator::new(DesktopState {
                pair: Some(SyncPair {
                    server_url: "https://drive.example".into(),
                    account_email: "owner@example.test".into(),
                    workspace_id: "workspace".into(),
                    workspace_name: "Workspace".into(),
                    remote_root_id: None,
                    remote_root_name: None,
                    local_root: std::env::temp_dir(),
                    local_root_identity: None,
                }),
                ..DesktopState::default()
            }),
            next: 0,
            numbers: BTreeMap::new(),
            free_numbers: Vec::new(),
            written: BTreeSet::new(),
            put_away: BTreeSet::new(),
            homes: BTreeMap::new(),
            moved: BTreeSet::new(),
            changing: true,
            transfers: 0,
            asked: 0,
            denies: false,
            ends_after: None,
            refused: None,
            unread: BTreeMap::new(),
            shut: BTreeMap::new(),
            unknown: BTreeSet::new(),
            unnoted: BTreeSet::new(),
            room: None,
            was_trashed: BTreeSet::new(),
            meanwhile: Vec::new(),
            remembered: None,
            edited: BTreeMap::new(),
            bodies: BTreeMap::new(),
            folders: BTreeMap::new(),
            changed_there: BTreeSet::new(),
            renamed_here: BTreeMap::new(),
            deleted_here: BTreeMap::new(),
            trace: Vec::new(),
        };
        for (id, parent, name) in [("A", None, "a"), ("B", None, "b"), ("S", Some("A"), "sub")] {
            world.add_row(id, parent, name, false);
        }
        for (id, parent, name) in [
            ("x", Some("A"), "x"),
            ("y", Some("A"), "y"),
            ("z", Some("S"), "z"),
            ("w", Some("B"), "x"),
            ("t", None, "top"),
        ] {
            world.add_row(id, parent, name, true);
        }
        world.changing = false;
        world
    }

    fn copy(&self) -> Self {
        Self {
            run: MirrorCoordinator::new(self.run.snapshot()),
            drive: self.drive.clone(),
            here: self.here.clone(),
            numbers: self.numbers.clone(),
            free_numbers: self.free_numbers.clone(),
            written: self.written.clone(),
            put_away: self.put_away.clone(),
            homes: self.homes.clone(),
            moved: self.moved.clone(),
            meanwhile: self.meanwhile.clone(),
            remembered: self.remembered.as_ref().map(|files| files.after_a_start()),
            unread: self.unread.clone(),
            shut: self.shut.clone(),
            unknown: self.unknown.clone(),
            unnoted: self.unnoted.clone(),
            was_trashed: self.was_trashed.clone(),
            edited: self.edited.clone(),
            bodies: self.bodies.clone(),
            folders: self.folders.clone(),
            changed_there: self.changed_there.clone(),
            renamed_here: self.renamed_here.clone(),
            deleted_here: self.deleted_here.clone(),
            trace: self.trace.clone(),
            ..*self
        }
    }

    fn body(&mut self) -> u32 {
        self.next += 1;
        self.written.insert(self.next);
        self.next
    }

    fn add_row(&mut self, id: &str, parent: Option<&str>, name: &str, file: bool) {
        if self.drive.contains_key(id) || !self.has_room(id, parent, name) {
            return;
        }
        let file = file.then(|| self.body());
        let row = Row {
            parent: parent.map(str::to_string),
            name: name.to_string(),
            file,
            revision: 1,
            trash: None,
        };
        if self.changing {
            self.homes.insert(id.to_string(), row.parent.clone());
            self.bodies
                .extend(row.file.map(|body| (body, id.to_string())));
        }
        self.drive.insert(id.to_string(), row);
        if self.changing {
            self.changes(id);
        }
    }

    /// This item and the folders in Drive that it is in.
    fn around(&self, id: &str) -> Vec<String> {
        let around = self.drive.keys().filter(|above| self.is_below(id, above));
        around.cloned().collect()
    }

    /// Drive changed this item, and so the folders that it is in now.
    fn changes(&mut self, id: &str) {
        self.changed_there.extend(self.around(id));
    }

    // Changes in Drive. One that Drive would refuse does nothing.
    fn move_row(&mut self, id: &str, parent: Option<&str>, name: &str) {
        let inside_itself = parent.is_some_and(|parent| self.is_below(parent, id));
        let room = self.has_room(id, parent, name);
        let left = self.around(id);
        let row = self.drive.get_mut(id).unwrap();
        if room && !inside_itself && row.live() {
            row.parent = parent.map(str::to_string);
            row.name = name.to_string();
            row.revision += 1;
            if self.changing {
                self.homes
                    .insert(id.to_string(), parent.map(str::to_string));
                self.changed_there.extend(left);
                self.changes(id);
            }
        }
    }

    fn has_room(&self, id: &str, parent: Option<&str>, name: &str) -> bool {
        let live = |id: &str| self.drive.get(id).is_some_and(|row| row.live());
        let mut others = self
            .drive
            .iter()
            .filter(|(other, row)| *other != id && row.live());
        parent.is_none_or(live)
            && !others.any(|(_, row)| {
                row.parent.as_deref() == parent
                    && is_same_place(Path::new(&row.name), Path::new(name))
            })
    }

    /// `id` is `above` or somewhere in it.
    fn is_below(&self, id: &str, above: &str) -> bool {
        let parent = self.drive.get(id).and_then(|row| row.parent.as_deref());
        id == above || parent.is_some_and(|parent| self.is_below(parent, above))
    }

    fn edit_row(&mut self, id: &str) {
        let body = self.body();
        self.bodies.insert(body, id.to_string());
        self.changes(id);
        let row = self.drive.get_mut(id).unwrap();
        let before = row.file.replace(body);
        row.revision += 1;
        self.put_away.extend(before);
    }

    fn trash_row(&mut self, id: &str) {
        self.changes(id);
        let ids = self.drive.keys().filter(|below| self.is_below(below, id));
        for below in ids.cloned().collect::<Vec<_>>() {
            let row = self.drive.get_mut(&below).unwrap();
            if row.live() {
                self.was_trashed.insert(below.clone());
                self.changed_there.insert(below);
                (row.trash, row.revision) = (Some(id.to_string()), row.revision + 1);
            }
        }
    }

    /// Drive refuses this while another item has the name.
    fn restore_row(&mut self, id: &str) -> bool {
        let root = self.drive[id].clone();
        let room = self.has_room(id, root.parent.as_deref(), &root.name);
        let ids = self.drive.keys().filter(|below| self.is_below(below, id));
        for below in ids.filter(|_| room).cloned().collect::<Vec<_>>() {
            let row = self.drive.get_mut(&below).unwrap();
            if row.trash == root.trash {
                self.changed_there.insert(below);
                (row.trash, row.revision) = (None, row.revision + 1);
            }
        }
        room
    }

    // Changes on this computer. One that is not possible does nothing.
    /// The item in Drive that this one came from.
    fn item(&self, node: Node) -> Option<String> {
        match node {
            // Or the one that the app took it for.
            Node::Folder(folder) => self.folders.get(&folder).cloned().or_else(|| {
                let identity = Some(self.identity(folder));
                let baseline = self.run.snapshot().baseline;
                let mut known = baseline.into_iter();
                known
                    .find(|(_, saved)| saved.directory_identity == identity)
                    .map(|(id, _)| id)
            }),
            Node::File(body) => self.bodies.get(&body).cloned(),
        }
    }

    /// A trashed file is a new one again only when somebody renamed or moved it
    /// here, or a folder around it that is trashed as well.
    fn may_come_back_there(&self, body: u32) -> bool {
        let id = self.bodies.get(&body);
        let Some(id) = id.filter(|id| !self.drive[*id].live()) else {
            return true;
        };
        if self.unnoted.contains(&body) {
            return true;
        }
        let mut renamed = self.renamed_here.iter();
        renamed.any(|(renamed, inside)| {
            let trashed = !self.drive[renamed].live() || self.was_trashed.contains(renamed);
            trashed && (inside.contains(id) || self.is_below(id, renamed))
        })
    }

    /// A deleted item comes back unasked only when Drive changed it, or an item
    /// that was deleted together with it.
    fn may_come_back_here(&self, id: &str) -> bool {
        self.deleted_here.get(id).is_none_or(|together| {
            let mut changed = self.changed_there.iter();
            changed.any(|changed| {
                let mut deleted = together.iter();
                deleted.any(|deleted| self.is_below(changed, deleted))
            })
        })
    }

    /// Its folder is there, and no other item has the name in another case.
    fn has_room_here(&self, path: &Path) -> bool {
        let parent = path.parent().unwrap();
        let mut others = self.here.keys().filter(|other| *other != path);
        !others.any(|other| is_same_place(other, path))
            && (parent.as_os_str().is_empty()
                || matches!(self.here.get(parent), Some(Node::Folder(_))))
    }

    /// A person finds an item by its name in any case.
    fn shown_here(&self, name: &str) -> Option<String> {
        let mut all = self.here.keys();
        let shown = all.find(|path| is_same_place(path, Path::new(name)))?;
        Some(shown.to_string_lossy().into_owned())
    }

    /// A person picks a name that nothing has.
    fn put_aside(&mut self, path: &str, name: &str) {
        let taken = |name: &String| self.shown_here(name).is_some();
        let mut names = (1..).map(|count| format!("{name}{}", "+".repeat(count - 1)));
        let free = names.find(|name| !taken(name)).unwrap();
        self.rename_here(path, &free);
    }

    fn rename_here(&mut self, from: &str, to: &str) {
        let (from, to) = (Path::new(from), Path::new(to));
        let only_case = is_same_place(from, to);
        let room = only_case || self.has_room_here(to);
        if !self.here.contains_key(from) || self.here.contains_key(to) || !room {
            return;
        }
        if let Some(id) = self.item(self.here[from]).filter(|_| self.changing) {
            if from.parent() != to.parent() {
                self.moved.insert(id.clone());
            }
            let inside = self.items_in(from);
            self.renamed_here.entry(id).or_default().extend(inside);
        }
        // A folder that the app made or took over just before it was killed is a new
        // one to it, and what is in it goes along into that new one.
        let known = self.item(self.here[from]);
        let known = known.is_some_and(|id| self.run.snapshot().baseline.contains_key(&id));
        if self.changing && !known {
            self.moved.extend(self.items_in(from));
        }
        for (path, node) in self.subtree(from) {
            self.here.remove(&path);
            let tail = path.strip_prefix(from).unwrap();
            let path = if tail.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(tail)
            };
            self.here.insert(path, node);
        }
    }

    fn write_here(&mut self, path: &str) {
        let folder = matches!(self.here.get(Path::new(path)), Some(Node::Folder(_)));
        if !folder && self.has_room_here(Path::new(path)) {
            let body = self.body();
            if let Some(Node::File(before)) = self.here.insert(path.into(), Node::File(body)) {
                self.put_away.insert(before);
                let item = self.bodies.get(&before).or(self.edited.get(&before));
                self.edited.extend(item.cloned().map(|item| (body, item)));
            }
        }
    }

    fn make_here(&mut self, path: &str) {
        let path = Path::new(path);
        if self.has_room_here(path) && !self.here.contains_key(path) {
            let new = self.new_folder();
            self.here.insert(path.into(), new);
        }
    }

    fn new_folder(&mut self) -> Node {
        self.next += 1;
        let folder = self.next as u8;
        if let Some(number) = self.free_numbers.pop() {
            self.numbers.insert(folder, number);
        }
        Node::Folder(folder)
    }

    fn identity(&self, folder: u8) -> DirectoryIdentity {
        let number = self.numbers.get(&folder).copied();
        // The clock was changed now and then, so births before and after the
        // last sync say nothing.
        let hours = chrono::Duration::hours(i64::from(folder) * 37 % 48 - 24);
        let born = (timestamp() + hours).timestamp_nanos_opt().unwrap() as u64;
        DirectoryIdentity::unix(1, number.unwrap_or(folder.into())).born(born + u64::from(folder))
    }

    fn delete_here(&mut self, path: &str) {
        let inside = self.subtree(Path::new(path)).into_iter();
        let gone = inside.filter_map(|(_, node)| self.item(node));
        let mut gone = gone.collect::<BTreeSet<_>>();
        let before = self.deleted_here.keys();
        let before = before.filter(|id| gone.iter().any(|folder| self.is_below(id, folder)));
        gone.extend(before.cloned().collect::<Vec<_>>());
        // What was deleted before and was just coming back still belongs to that
        // deletion. So does what its folder in Drive was deleted with.
        let around = gone.iter().flat_map(|id| self.around(id));
        let around = around.collect::<BTreeSet<_>>();
        let before = around.iter().filter_map(|id| self.deleted_here.get(id));
        let mut together = before.flatten().cloned().collect::<BTreeSet<_>>();
        together.extend(gone.iter().cloned());
        for id in gone.into_iter().filter(|_| self.changing) {
            self.deleted_here.insert(id, together.clone());
        }
        for (path, node) in self.subtree(Path::new(path)) {
            self.here.remove(&path);
            if let Node::Folder(folder) = node {
                let number = self.numbers.get(&folder).copied();
                self.free_numbers.push(number.unwrap_or(folder.into()));
            }
            // Nobody can expect a sync to bring back what only was here.
            if let Node::File(body) = node {
                self.put_away.insert(body);
            }
        }
    }

    fn items_in(&self, root: &Path) -> Vec<String> {
        let inside = self.subtree(root).into_iter();
        inside.filter_map(|(_, node)| self.item(node)).collect()
    }

    fn subtree(&self, root: &Path) -> Vec<(PathBuf, Node)> {
        let inside = self.here.iter().filter(|(path, _)| path.starts_with(root));
        inside.map(|(path, node)| (path.clone(), *node)).collect()
    }

    fn listing(&self) -> Vec<RemoteEntry> {
        let live = self.drive.iter().filter(|(_, row)| row.live());
        live.map(|(id, row)| RemoteEntry {
            id: id.clone(),
            parent_id: row.parent.clone(),
            name: row.name.clone(),
            kind: if row.file.is_some() {
                RemoteEntryKind::File
            } else {
                RemoteEntryKind::Folder
            },
            revision: row.revision,
            content_hash: row.file.map(|body| body.to_string()),
            size_bytes: row.file.map(size_of),
            trashed: false,
        })
        .collect()
    }

    fn scan(&self) -> LocalTreeInspection {
        let mut scan = LocalTreeInspection::default();
        for (path, node) in &self.here {
            let kind = match node {
                Node::Folder(folder) => self.shut.get(folder).copied(),
                Node::File(body) => self.unread.get(body).copied(),
            };
            let mut issues = scan.issues.iter();
            if issues.any(|issue: &LocalPathIssue| path.starts_with(&issue.path)) {
                continue;
            }
            match (kind, node) {
                (Some(kind), _) => scan.issues.push(LocalPathIssue {
                    path: path.clone(),
                    reason: "it cannot be listed".to_string(),
                    kind,
                    is_file: matches!(node, Node::File(_)) && kind != LocalIssueKind::NotAFile,
                    size_bytes: node.body().map(size_of),
                    content_hash: node
                        .body()
                        .filter(|_| kind == LocalIssueKind::Name)
                        .map(|body| body.to_string()),
                }),
                (None, Node::Folder(folder)) => {
                    let entry = LocalEntry::directory(path, self.identity(*folder));
                    scan.entries.push(entry);
                }
                (None, Node::File(body)) => scan.entries.push(local_at(
                    &path.to_string_lossy(),
                    &body.to_string(),
                    size_of(*body),
                )),
            }
        }
        scan
    }

    fn something_is_open(&self) -> bool {
        let held = self.shut.values().any(|kind| *kind == LocalIssueKind::Open);
        !self.unread.is_empty() || held
    }

    /// Whether the scan lists everything that is here.
    fn is_listed(&self, root: &Path) -> bool {
        let issues = self.scan().issues;
        !issues.iter().any(|issue| issue.path.starts_with(root))
    }

    fn paths_there(&self) -> BTreeMap<String, PathBuf> {
        inspect_remote_paths(&self.listing(), None).unwrap().paths
    }

    fn drive_id(&self, path: &Path) -> Option<String> {
        self.paths_there()
            .into_iter()
            .find(|(_, at)| at == path)
            .map(|(id, _)| id)
    }

    fn step(&mut self, run: &mut SyncRun, listing: &[RemoteEntry], action: &SyncAction) {
        let row = |id: &str| {
            listing
                .iter()
                .find(|row| row.id == *id)
                .expect("a planned row")
        };
        let parent = action.item().parent().unwrap().to_path_buf();
        let top = parent.as_os_str().is_empty();
        if let SyncAction::EnsureLocalDirectory { .. }
        | SyncAction::Download { .. }
        | SyncAction::MoveLocal { .. }
        | SyncAction::WriteRemoteConflictCopy { .. } = action
        {
            // The folder here is the one that the plan meant.
            let target = run.target_folder(action.item()).unwrap();
            let here = |folder: &Path| match self.here[folder] {
                Node::Folder(folder) => Ok(self.identity(folder)),
                Node::File(_) => panic!("a file is around {action:?}"),
            };
            target.require_here(action.item(), here).unwrap();
        }
        match action {
            SyncAction::EnsureLocalDirectory {
                remote_id,
                relative_path,
            } => {
                assert!(
                    top || self.here.contains_key(&parent),
                    "no parent for {action:?}"
                );
                let there = self.here.get(relative_path).copied();
                let node = there.unwrap_or_else(|| self.new_folder());
                self.here.insert(relative_path.clone(), node);
                let Node::Folder(folder) = node else {
                    panic!("a file is in the way of {action:?}")
                };
                self.folders.insert(folder, remote_id.clone());
                let entry = LocalEntry::directory(relative_path, self.identity(folder));
                run.record_synced(row(remote_id), &entry);
            }
            SyncAction::Download {
                remote_id,
                relative_path,
                precondition,
                ..
            } => {
                assert!(
                    top || self.here.contains_key(&parent),
                    "no parent for {action:?}"
                );
                let current = self
                    .scan()
                    .entries
                    .into_iter()
                    .find(|entry| &entry.relative_path == relative_path);
                assert!(
                    download_precondition_matches(precondition, current.as_ref()),
                    "{action:?}"
                );
                let there = self.here.contains_key(relative_path);
                assert_eq!(there, current.is_some(), "unseen: {action:?}");
                assert!(self.may_come_back_here(remote_id), "unasked: {action:?}");
                self.deleted_here.remove(remote_id);
                let row = row(remote_id);
                let body = row.content_hash.as_ref().unwrap().parse().unwrap();
                self.here.insert(relative_path.clone(), Node::File(body));
                self.transfers += 1;
                run.record_synced(row, &LocalEntry::downloaded(row, relative_path));
            }
            SyncAction::MoveLocal {
                from,
                to,
                folder_precondition,
                precondition,
                ..
            } => {
                let scan = self.scan().entries;
                let source = scan.iter().find(|entry| &entry.relative_path == from);
                assert!(
                    download_precondition_matches(precondition, source),
                    "{action:?}"
                );
                assert!(!self.here.contains_key(to), "occupied: {action:?}");
                assert!(self.is_listed(from), "unseen: {action:?}");
                assert!(
                    top || self.here.contains_key(&parent),
                    "no parent for {action:?}"
                );
                if let Some(folder) = folder_precondition {
                    let scan = self.known_scan().entries;
                    assert!(
                        folder_subtree_matches_precondition(folder, from, &scan),
                        "{action:?}"
                    );
                    assert!(
                        folder_remote_witness_matches(folder, None, &self.listing()),
                        "{action:?}"
                    );
                }
                self.rename_here(&from.to_string_lossy(), &to.to_string_lossy());
                run.record_moved(listing);
            }
            SyncAction::MoveRemote {
                remote_id,
                from,
                to,
                base_revision,
                folder_precondition,
            } => {
                assert_eq!(self.drive_id(from).as_ref(), Some(remote_id), "{action:?}");
                assert_eq!(self.drive_id(to), None, "occupied: {action:?}");
                if let Some(folder) = folder_precondition {
                    let scan = self.known_scan().entries;
                    assert!(
                        folder_subtree_matches_precondition(folder, to, &scan),
                        "{action:?}"
                    );
                }
                assert_eq!(self.drive[remote_id].revision, *base_revision);
                let parent = self.parent_id(run, &parent, action);
                let name = to.file_name().unwrap().to_string_lossy().into_owned();
                self.move_row(remote_id, parent.as_deref(), &name);
            }
            SyncAction::UploadNew {
                relative_path,
                is_directory,
                local,
            } => {
                assert_eq!(&local.relative_path, relative_path);
                assert!(self.here.contains_key(relative_path), "{action:?}");
                assert_eq!(self.drive_id(relative_path), None, "occupied: {action:?}");
                let parent = self.parent_id(run, &parent, action);
                self.next += 1;
                let id = format!("new{}", self.next);
                let name = relative_path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                self.add_row(&id, parent.as_deref(), &name, false);
                if !is_directory {
                    let body = self.body_at(relative_path);
                    // The copy of a conflict is an ordinary file when the conflict
                    // has ended.
                    let copy = name.contains(" (Drive conflict ");
                    let mut asked = run.state().reviews.iter();
                    let named = |review: &ReviewItem| {
                        review.kind == ReviewKind::ContentConflict
                            && review.relative_path.file_name() == relative_path.file_name()
                    };
                    assert!(!asked.any(named), "the conflict is open: {action:?}");
                    assert!(
                        copy || self.may_come_back_there(body.unwrap()),
                        "unasked: {action:?}"
                    );
                    self.drive.get_mut(&id).unwrap().file = body;
                    self.transfers += 1;
                }
                let created = self.listing().into_iter().find(|row| row.id == id).unwrap();
                run.record_synced(&created, local);
            }
            SyncAction::UploadExisting {
                remote_id,
                relative_path,
                base_revision,
                local,
            } => {
                assert_eq!(&local.relative_path, relative_path);
                let body = self.body_at(relative_path);
                assert_eq!(
                    body.map(|body| body.to_string()),
                    local.content_hash,
                    "{action:?}"
                );
                let row = self.drive.get_mut(remote_id).unwrap();
                assert_eq!(row.revision, *base_revision, "{action:?}");
                (row.file, row.revision) = (body, row.revision + 1);
                self.transfers += 1;
                let id = remote_id.clone();
                self.bodies.entry(body.unwrap()).or_insert(id);
                let updated = self
                    .listing()
                    .into_iter()
                    .find(|row| row.id == *remote_id)
                    .unwrap();
                run.record_synced(&updated, local);
            }
            SyncAction::WriteRemoteConflictCopy {
                remote_id,
                conflict_path,
                ..
            } => {
                let body = row(remote_id)
                    .content_hash
                    .as_ref()
                    .unwrap()
                    .parse()
                    .unwrap();
                assert!(top || self.here.contains_key(conflict_path.parent().unwrap()));
                let before = self.here.insert(conflict_path.clone(), Node::File(body));
                // The clock stands still, so a second copy would get the same name.
                assert_eq!(before, None, "{action:?}");
            }
        }
    }

    fn body_at(&self, path: &Path) -> Option<u32> {
        match self.here.get(path) {
            Some(Node::File(body)) => Some(*body),
            _ => None,
        }
    }

    /// The folder in Drive that an item goes into. It has to be the one that the
    /// local folder is, and not only one with the same name.
    fn parent_id(&self, run: &SyncRun, parent: &Path, action: &SyncAction) -> Option<String> {
        if parent.as_os_str().is_empty() {
            return None;
        }
        let there = self.drive_id(parent);
        let there = there.unwrap_or_else(|| panic!("Drive has no parent for {action:?}"));
        let scan = self.scan().entries.into_iter();
        let mut here = scan.filter(|entry| entry.relative_path == parent);
        let here = here.next().expect("a local parent").directory_identity;
        for (id, saved) in &run.state().baseline {
            let same = saved.kind == "folder" && saved.directory_identity == here;
            assert_eq!(same, *id == there, "another folder for {action:?}: {id}");
        }
        let target = run.target_folder(action.item()).unwrap();
        let id = target.id_in_drive(action.item(), None, &self.listing());
        assert_eq!(id.unwrap().as_ref(), Some(&there), "{action:?}");
        Some(there)
    }

    /// One pass the way every desktop does it: every action of the plan runs
    /// beside the open questions. Returns whether everything was found equal that
    /// waits for nobody.
    fn pass(&mut self) -> bool {
        let coordinator = self.run.clone();
        let mut run = coordinator.begin_run().unwrap();
        let (listing, local) = (self.listing(), self.first_look());
        // A minute later than the last pass.
        let now = timestamp() + chrono::Duration::minutes(self.trace.len() as i64);
        let plan = run.plan(&listing, &local, now).unwrap();
        self.trace.push(format!("{plan:#?}"));
        run.begin_actions(&plan);
        let mut limits = crate::SyncPassLimits::default();
        if let Some(room) = self.room {
            (limits.max_download_bytes, limits.max_upload_bytes) = (room, room);
        }
        let mut budget = crate::SyncCycleBudget::new(limits);
        run.keep_to_budget(&plan, &listing, &mut budget).unwrap();
        let ends = self.ends_after.take();
        let steps = ends.map_or(usize::MAX, |(steps, _)| steps);
        for action in plan.actions.iter().take(steps) {
            self.act(&mut run, &listing, action);
        }
        let mut torn = None;
        if let (Some((_, End::Torn)), Some(action)) = (ends, plan.actions.get(steps)) {
            if run.begin_item(action).unwrap() && self.why_not(&run, action).is_none() {
                torn = Some(run.state().clone());
                let before = self.listing();
                if let SyncAction::UploadExisting { remote_id, .. } = action {
                    // The next plan cannot know whose edit this was. The version
                    // before it may be only in the history of Drive then.
                    self.put_away.extend(self.drive[remote_id].file);
                }
                self.step(&mut run, &listing, action);
                // What went up looks like a change of somebody else in Drive.
                let after = self.listing().into_iter();
                for row in after.filter(|row| !before.contains(row)) {
                    self.changes(&row.id);
                }
            }
        }
        if let Some((_, End::Unsaved)) = ends {
            let saved = run.saved_at_once.clone();
            torn = Some(saved.unwrap_or_else(|| self.run.snapshot()));
        }
        if ends.is_some() {
            self.note_unknown_folders(&plan, torn.as_ref().unwrap_or(run.state()));
            self.changing = true;
            for change in std::mem::take(&mut self.meanwhile) {
                change(self);
            }
            self.changing = false;
        }
        let ends = ends.map(|(_, end)| end);
        if let Some(End::Vanished) = ends {
            let mut later = plan.actions.iter().skip(steps);
            if later.any(|action| run.begin_item(action).unwrap()) {
                let error = std::io::Error::from(std::io::ErrorKind::NotFound);
                let error = DesktopError::Io(error);
                assert!(run.record_refused_item(&error, &listing, timestamp()));
            }
        }
        // Otherwise what was recorded so far was saved, and nothing else.
        let complete = !matches!(
            ends,
            Some(End::Killed | End::Failed | End::Torn | End::Unsaved)
        ) && {
            let (current, local) = (self.listing(), self.last_look());
            run.finish_pass(&listing, &current, &local, timestamp())
                .unwrap()
        };
        if matches!(ends, Some(End::Killed | End::Torn | End::Unsaved)) {
            // The app starts again and knows nothing of the files.
            self.remembered = self.remembered.take().map(|files| files.after_a_start());
        }
        let state = torn.unwrap_or_else(|| run.state().clone());
        self.note_unknown_folders(&plan, &state);
        self.check_deletions(&state);
        // What the app moved or made in Drive and could not note, because it was killed
        // or because the old name of another folder is in the way, looks like the work
        // of somebody else to the next pass. What it did here never does.
        for action in &plan.actions {
            if let SyncAction::UploadExisting { remote_id, .. } = action {
                // And for an edit that it uploaded.
                let noted = state.baseline.get(remote_id);
                if noted.is_none_or(|saved| saved.revision != self.drive[remote_id].revision) {
                    self.changed_there.insert(remote_id.clone());
                    self.unnoted.extend(self.body_at(action.item()));
                }
            }
            let SyncAction::MoveRemote {
                remote_id: id, to, ..
            } = action
            else {
                continue;
            };
            let noted = state.baseline.get(id);
            if noted.is_some_and(|saved| saved.relative_path == *to) {
                continue;
            }
            // Only planned: the pass ended before, or it waited.
            if self.drive_id(to).as_ref() == Some(id) {
                let left = noted.and_then(|saved| saved.parent_id.clone());
                let left = left.map(|folder| self.around(&folder));
                self.changed_there.extend(left.unwrap_or_default());
                self.changed_there.insert(id.clone());
            }
        }
        run.finish_state(state);
        complete
    }

    /// New folders that the app could not note, because it was killed or because the old
    /// name of another folder is in the way.
    fn note_unknown_folders(&mut self, plan: &ReconcilePlan, state: &DesktopState) {
        for action in &plan.actions {
            let (SyncAction::UploadNew { .. } | SyncAction::EnsureLocalDirectory { .. }) = action
            else {
                continue;
            };
            let Some(Node::Folder(folder)) = self.here.get(action.item()).copied() else {
                continue;
            };
            let identity = Some(self.identity(folder));
            let mut noted = state.baseline.values();
            if !noted.any(|saved| saved.directory_identity == identity) {
                self.unknown.insert(folder);
                // One that came from Drive is still empty, so it is any new folder.
                if action.remote_id().is_some() {
                    self.folders.remove(&folder);
                }
            }
        }
    }

    /// One action, unless it waits or fails.
    fn act(&mut self, run: &mut SyncRun, listing: &[RemoteEntry], action: &SyncAction) {
        if !run.begin_item(action).unwrap() {
            return;
        }
        let result = match self.why_not(run, action) {
            Some(error) => Err(error),
            None => {
                self.step(run, listing, action);
                Ok(None)
            }
        };
        run.end_item(result, listing).unwrap();
    }

    /// Why this action is not done, if there is a reason.
    fn why_not(&mut self, run: &SyncRun, action: &SyncAction) -> Option<DesktopError> {
        let obstacle = self.obstacle(run, action);
        obstacle.or_else(|| {
            let is_as_planned = self.reads_what_it_needs(action);
            (!is_as_planned).then_some(DesktopError::ChangedDuringSync)
        })
    }

    /// Why Drive or another program refuses this action, if one does.
    fn obstacle(&self, run: &SyncRun, action: &SyncAction) -> Option<DesktopError> {
        let (id, why) = self.refused?;
        let known = run.state().baseline.get(id);
        let own = action.remote_id() == Some(id)
            || known.is_some_and(|saved| saved.relative_path == action.item());
        own.then(|| match why {
            Refusal::Open => DesktopError::InUse(action.item().to_path_buf()),
            Refusal::Drive => DesktopError::Server {
                status: 403,
                message: "refused".to_string(),
            },
        })
    }

    /// Nobody is asked whether a file was deleted that is here under another name and
    /// cannot sync. One that took the name of another known one is taken for that one.
    /// One that was edited as well cannot be told from a new one. What another program has
    /// open cannot be read, but its size is known.
    fn check_deletions(&self, state: &DesktopState) {
        fn known<'a>(state: &'a DesktopState, path: &Path) -> Option<&'a String> {
            let mut known = state.baseline.iter();
            let found = known.find(|(_, saved)| saved.relative_path == path);
            found.map(|(id, _)| id)
        }
        // Without those that were settled while the pass ran.
        let asked = |state: &DesktopState| {
            let reviews = state.reviews.iter();
            let reviews = reviews.filter(|review| review.kind == ReviewKind::LocalDeletion);
            let ids = reviews.filter_map(|review| known(state, &review.relative_path));
            ids.cloned().collect::<BTreeSet<_>>()
        };
        for id in asked(state).difference(&asked(&self.run.snapshot())) {
            let mut here = self.here.iter();
            let hidden = here.find(|(path, node)| {
                let Node::File(body) = node else {
                    return false;
                };
                let item = self.edited.get(body).or(self.bodies.get(body));
                let unread = self.unread.get(body).is_some_and(|kind| match kind {
                    LocalIssueKind::NotAFile => false,
                    LocalIssueKind::Open => {
                        let saved = state.baseline[id].content_hash.as_ref();
                        saved.is_some_and(|it| size_of(it.parse().unwrap()) == size_of(*body))
                    }
                    _ => state.baseline[id].content_hash == Some(body.to_string()),
                });
                (unread || self.is_left(*body)) && item == Some(id) && known(state, path).is_none()
            });
            assert_eq!(hidden, None, "asked about the deletion of {id}");
        }
    }

    /// Passes until both sides are equal. A person answers what is asked.
    fn settle(&mut self) -> usize {
        for passes in 1..40 {
            let complete = self.pass();
            let state = self.run.snapshot();
            assert_eq!(state.last_error, None, "a false alarm");
            if !state.reviews.is_empty() {
                self.asked += 1;
                // What a person does to answer is a change like any other.
                self.changing = true;
                self.answer(&state.reviews);
                self.changing = false;
            } else if complete {
                return passes;
            }
        }
        panic!("never settles");
    }

    /// Do what the review offers or says, for its first item.
    fn answer(&mut self, reviews: &[ReviewItem]) {
        let item = &reviews[0];
        let path = item.relative_path.to_string_lossy().into_owned();
        let state = self.run.snapshot();
        let saved = state
            .baseline
            .values()
            .find(|entry| entry.relative_path == item.relative_path);
        match item.kind {
            ReviewKind::RemoteDeletion => {
                let saved = saved.expect("a saved item for the buttons");
                assert!(!self.drive[&saved.remote_id].live());
                self.reads_all_in(&item.relative_path);
                let intact = reviewed_local_subtree_matches_baseline(
                    item,
                    &state.baseline,
                    &self.scan().entries,
                );
                if intact.is_ok() {
                    self.delete_here(&path);
                } else {
                    // An edited folder stays: Restore to Drive, or keep it as
                    // a new one when Drive has another one there.
                    let id = saved.remote_id.clone();
                    if !self.restore_row(&id) {
                        self.put_aside(&path, &format!("{path}-away"));
                    }
                }
            }
            ReviewKind::LocalDeletion => {
                let saved = saved.expect("a saved item for the buttons").clone();
                let checked = reviewed_remote_subtree_matches_baseline(
                    item,
                    &state.baseline,
                    None,
                    &self.listing(),
                );
                // While a file that is open keeps a folder from moving, a question in
                // the other one that takes its name still has the old place. Its
                // answer is refused, and nothing is done. The same when this pass has
                // just moved its folder: the next one asks again.
                if checked.is_err() && (self.something_is_open() || state.work_left) {
                    return;
                }
                checked.unwrap();
                // Nothing is restored over an item that has the name now.
                if item.is_directory && self.shown_here(&path).is_none() {
                    let below = state
                        .baseline
                        .values()
                        .filter(|entry| entry.relative_path.starts_with(&item.relative_path));
                    let below = below.cloned().collect::<Vec<_>>();
                    for entry in below {
                        let node = match self.drive[&entry.remote_id].file {
                            Some(body) => Node::File(body),
                            None => self.new_folder(),
                        };
                        // One that was moved out before is still the synced one, and
                        // this is a copy of it.
                        let is_here = self.here.values().any(|here| {
                            matches!(here, Node::Folder(_))
                                && self.item(*here).as_ref() == Some(&entry.remote_id)
                        });
                        if let (Node::Folder(folder), false) = (node, is_here) {
                            self.folders.insert(folder, entry.remote_id.clone());
                        }
                        self.deleted_here.remove(&entry.remote_id);
                        self.here.insert(entry.relative_path, node);
                    }
                    self.settle_review(item);
                    return;
                }
                self.trash_row(&saved.remote_id);
                let below = state
                    .baseline
                    .values()
                    .filter(|entry| entry.relative_path.starts_with(&item.relative_path));
                let bodies = below.filter_map(|entry| self.drive[&entry.remote_id].file);
                self.put_away.extend(bodies.collect::<Vec<_>>());
            }
            ReviewKind::ContentConflict => {
                // Keep both: mine under a new name.
                let mine = item
                    .id
                    .strip_prefix("ContentConflict:")
                    .unwrap()
                    .to_string();
                self.put_aside(&mine, &format!("{mine}-mine"));
            }
            ReviewKind::PathConflict => {
                let text = &item.summary;
                assert!(
                    ["ename", "out of there", "account access"]
                        .iter()
                        .any(|word| text.contains(word))
                        && text.ends_with(['.'])
                        && !text.contains("NTFS"),
                    "{text}"
                );
                let mut names = text.split(['\u{201c}', '\u{201d}']).skip(1).step_by(2);
                let (named, second) = (names.next(), names.next());
                if text.contains("cannot be synced") || text.contains("cannot move with") {
                    // Somebody makes it an ordinary item again.
                    let item = if text.contains("cannot move with") {
                        second
                    } else {
                        named
                    };
                    let known = match self.here.get(Path::new(item.unwrap())) {
                        Some(Node::Folder(folder)) => self.shut.remove(folder).is_some(),
                        Some(Node::File(body)) => self.unread.remove(body).is_some(),
                        None => false,
                    };
                    // Or its folder has just moved. The next pass names the new
                    // place.
                    assert!(known || state.work_left, "{text}");
                    return;
                }
                if text.contains("may be this folder") {
                    let named = named.unwrap();
                    let folder = self.here[Path::new(named)];
                    let known = saved.expect("a synced folder");
                    let same = self.item(folder).as_ref() == Some(&known.remote_id);
                    if same && !self.denies {
                        self.rename_here(named, "aside");
                        if let Some(other) = self.shown_here(&path) {
                            self.put_aside(&other, &format!("{path}-old"));
                        }
                        let above = item.relative_path.parent().unwrap();
                        if !self.has_room_here(&item.relative_path) {
                            let above = above.to_string_lossy();
                            self.put_aside(&above, &format!("{above}-old"));
                            self.make_here(&above);
                        }
                        self.rename_here("aside", &path);
                    } else {
                        // The new folder is made while the old one is there, and
                        // the person moves every item into it.
                        let new = format!("{named}-new");
                        self.make_here(&new);
                        for (path, _) in self.subtree(Path::new(named)) {
                            if path.parent() == Some(Path::new(named)) {
                                let name = path.file_name().unwrap().to_string_lossy();
                                let to = format!("{new}/{name}");
                                self.rename_here(&path.to_string_lossy(), &to);
                            }
                        }
                        self.delete_here(named);
                    }
                    return;
                }
                if text.contains("out of there") {
                    self.put_aside(named.unwrap(), "moved out");
                    return;
                }
                let by_name = [
                    "Rename that item",
                    "one of the two",
                    "deleted in Drive, and here",
                ];
                let by_name = by_name.iter().any(|words| text.contains(words));
                let told = text.split("Rename \u{201c}").nth(1);
                let told = told.and_then(|text| text.split('\u{201d}').next());
                let rename = told.or(named.filter(|_| by_name)).unwrap_or(&path);
                let rename = rename.to_string();
                match self.shown_here(&rename) {
                    Some(shown) => self.put_aside(&shown, &format!("{rename}-away")),
                    // An open file keeps its folder from moving in Drive, and the
                    // question in it still has the old place.
                    None => assert!(state.work_left || self.something_is_open(), "{text}"),
                }
            }
            ReviewKind::UnsafePath => {
                let mut parts = item.id.splitn(3, ':');
                if parts.next() == Some("remote-path") {
                    let id = parts.next().unwrap().to_string();
                    let parent = self.drive[&id].parent.clone();
                    let mut name = format!("usable {id}");
                    while !self.has_room(&id, parent.as_deref(), &name) {
                        name.push('+');
                    }
                    self.move_row(&id, parent.as_deref(), &name);
                    return;
                }
                // Somebody makes it an ordinary item again.
                match self.here[&item.relative_path] {
                    Node::Folder(folder) => self.shut.remove(&folder).is_some(),
                    Node::File(body) => self.unread.remove(&body).is_some(),
                };
            }
            _ => panic!("unexpected review {item:?}"),
        }
    }

    fn settle_review(&mut self, item: &ReviewItem) {
        let mut operation = self.run.begin_lifecycle_operation().unwrap();
        let mut state = self.run.snapshot();
        state.reviews.retain(|review| review.id != item.id);
        operation.finish_state(state);
        drop(operation);
        // Every desktop looks at once at what the answer brought, so that a
        // restored folder is known before anybody renames it.
        let mut run = self.run.begin_run().unwrap();
        let (listing, local) = (self.listing(), self.scan());
        let plan = run.plan(&listing, &local, timestamp()).unwrap();
        run.record_recheck_plan(plan, timestamp());
        let state = run.state().clone();
        run.finish_state(state);
    }

    /// Every body is here or in Drive, unless somebody put it away.
    fn check_bodies(&self) {
        let there = self.drive.values().filter_map(|row| row.file);
        let here = self.here.values().filter_map(|node| match node {
            Node::File(body) => Some(*body),
            Node::Folder(_) => None,
        });
        let kept = there.chain(here).collect::<BTreeSet<_>>();
        for body in self.written.difference(&kept) {
            assert!(self.put_away.contains(body), "body {body} is lost");
        }
    }

    /// Both sides are equal, and no body is lost that nobody put away.
    fn check(&self) {
        let paths = self.paths_there();
        let there = paths
            .iter()
            .map(|(id, path)| (path.clone(), self.drive[id].file));
        let here = self.here.iter().map(|(path, node)| {
            (
                path.clone(),
                if let Node::File(body) = node {
                    Some(*body)
                } else {
                    None
                },
            )
        });
        assert_eq!(
            there.collect::<BTreeMap<_, _>>(),
            here.collect::<BTreeMap<_, _>>()
        );
        self.check_bodies();
        let homes = self.homes.iter();
        for (id, home) in homes.filter(|(id, _)| !self.moved.contains(*id)) {
            // A folder that was trashed and then moved here is a new one, and may
            // have what is in it already when somebody restores the old one.
            let again = |home: &String| {
                let moved = self.moved.contains(home) || self.renamed_here.contains_key(home);
                self.was_trashed.contains(home) && moved
            };
            if home.as_ref().is_some_and(again) {
                continue;
            }
            assert_eq!(&self.drive[id].parent, home, "{id} is in another folder");
        }
        for (path, node) in &self.here {
            if let Some(id) = self.item(*node).filter(|_| matches!(node, Node::Folder(_))) {
                let now = self.drive_id(path).expect("a folder on both sides");
                let known = self.homes.contains_key(&now) && !now.starts_with("new");
                // One that was trashed in Drive meanwhile is a new one then.
                let Node::Folder(folder) = node else { continue };
                let trashed = self.was_trashed.contains(&id) || !self.drive[&id].live();
                // And when the folder with this name was deleted here, another one is
                // taken for it.
                let own = |node: &Node| {
                    matches!(node, Node::Folder(_)) && self.item(*node).as_ref() == Some(&now)
                };
                let replaced = !self.here.values().any(own);
                let forgotten = trashed && (self.unknown.contains(folder) || replaced);
                assert!(now == id || !known || forgotten, "{id} became {now}");
            }
        }
    }
}

const IN_DRIVE: &[Change] = &[
    ("nothing in Drive", |_| {}),
    ("a renamed", |w| w.move_row("A", None, "a2")),
    ("a in capital letters", |w| w.move_row("A", None, "A")),
    ("a moved into b", |w| w.move_row("A", Some("B"), "a")),
    ("b moved into a", |w| w.move_row("B", Some("A"), "b")),
    ("b renamed to c", |w| w.move_row("B", None, "c")),
    ("a takes the old name of b", |w| {
        w.move_row("B", None, "c");
        w.move_row("A", None, "b");
    }),
    ("a and b swapped", |w| {
        w.move_row("A", None, "swap");
        w.move_row("B", None, "a");
        w.move_row("A", None, "b");
    }),
    ("a wrapped in a new a", |w| {
        w.move_row("A", None, "old");
        w.add_row("N", None, "a", false);
        w.move_row("A", Some("N"), "a");
    }),
    ("sub moved into a new folder", |w| {
        w.add_row("M", None, "mine", false);
        w.move_row("S", Some("M"), "sub");
    }),
    ("sub renamed", |w| w.move_row("S", Some("A"), "sub2")),
    ("sub moved out", |w| w.move_row("S", None, "sub")),
    ("x moved out", |w| w.move_row("x", None, "x")),
    ("x renamed", |w| w.move_row("x", Some("A"), "x2")),
    ("x and y swapped", |w| {
        w.move_row("x", Some("A"), "swap");
        w.move_row("y", Some("A"), "x");
        w.move_row("x", Some("A"), "y");
    }),
    ("y takes the old name of x", |w| {
        w.move_row("x", Some("A"), "x-old");
        w.move_row("y", Some("A"), "x");
    }),
    ("x replaced by a new x", |w| {
        w.trash_row("x");
        w.add_row("x9", Some("A"), "x", true);
    }),
    ("x edited", |w| w.edit_row("x")),
    ("x renamed and edited", |w| {
        w.move_row("x", Some("A"), "x2");
        w.edit_row("x");
    }),
    ("x trashed", |w| w.trash_row("x")),
    ("sub trashed", |w| w.trash_row("S")),
    ("a trashed", |w| w.trash_row("A")),
    ("a trashed and restored", |w| {
        w.trash_row("A");
        w.restore_row("A");
    }),
    ("new file in a", |w| w.add_row("n", Some("A"), "n", true)),
    ("new folder in a", |w| {
        w.add_row("F", Some("A"), "f", false);
        w.add_row("g", Some("F"), "g", true);
    }),
    ("top moved into sub", |w| w.move_row("t", Some("S"), "top")),
    ("a file in Drive where a goes here", |w| {
        w.add_row("m", None, "mine", true)
    }),
];

const HERE: &[Change] = &[
    ("nothing here", |_| {}),
    ("a renamed here", |w| w.rename_here("a", "mine")),
    ("a renamed here like in Drive", |w| w.rename_here("a", "a2")),
    // Only the synced folder. Another folder under its name in another case, and
    // files with such names, are not covered here.
    ("a in capital letters here", |w| {
        let node = w.here.get(Path::new("a")).copied();
        if node.and_then(|node| w.item(node)).as_deref() == Some("A") {
            w.rename_here("a", "A");
        }
    }),
    ("a moved here into b", |w| w.rename_here("a", "b/a")),
    ("a moved here into a new folder", |w| {
        w.make_here("fresh");
        w.rename_here("a", "fresh/a");
    }),
    ("sub renamed here", |w| w.rename_here("a/sub", "a/mine")),
    ("sub moved out here", |w| w.rename_here("a/sub", "sub3")),
    ("x renamed here", |w| w.rename_here("a/x", "a/mine")),
    ("x moved out here", |w| w.rename_here("a/x", "mine")),
    ("x edited here", |w| w.write_here("a/x")),
    ("z edited here", |w| w.write_here("a/sub/z")),
    ("x deleted here", |w| w.delete_here("a/x")),
    ("sub deleted here", |w| w.delete_here("a/sub")),
    ("a deleted here", |w| w.delete_here("a")),
    ("a replaced here", |w| {
        w.delete_here("a");
        w.make_here("a");
        w.write_here("a/x");
    }),
    ("a deleted here for another folder", |w| {
        w.delete_here("a");
        w.make_here("private");
        w.write_here("private/new");
    }),
    ("a renamed here and a new a", |w| {
        w.rename_here("a", "mine");
        w.make_here("a");
        w.write_here("a/new");
    }),
    ("a deleted here and b moved to its place", |w| {
        w.delete_here("a");
        w.rename_here("b", "a");
    }),
    ("a deleted here and a file in its place", |w| {
        w.delete_here("a");
        w.write_here("a");
    }),
    ("new file in a here", |w| w.write_here("a/new")),
    ("new folder in a here", |w| {
        w.make_here("a/new");
        w.write_here("a/new/file");
    }),
    ("a and b swapped here", |w| {
        w.rename_here("a", "swap");
        w.rename_here("b", "a");
        w.rename_here("swap", "b");
    }),
    ("sub and b swapped here", |w| {
        w.rename_here("a/sub", "swap");
        w.rename_here("b", "a/sub");
        w.rename_here("swap", "b");
    }),
    ("a file here where Drive moves a", |w| w.write_here("a2")),
    ("a folder here where Drive moves a", |w| {
        w.make_here("a2");
        w.write_here("a2/file");
    }),
    ("x moved here to where Drive moves a", |w| {
        w.make_here("a2");
        w.rename_here("a/x", "a2/x");
    }),
    ("x moved here to where Drive moves sub", |w| {
        w.make_here("a/sub2");
        w.rename_here("a/x", "a/sub2/x");
    }),
    ("all of b away", |w| w.delete_here("b")),
];

/// `first_pass` is a pass between the first change and the others, or one that
/// ends after so many steps, just when the others happen.
fn check(start: &World, changes: &[&Change], first_pass: Option<Option<(usize, End)>>) -> World {
    let mut world = start.copy();
    let (first, others) = changes.split_first().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        world.changing = true;
        (first.1)(&mut world);
        world.changing = false;
        world.meanwhile = others.iter().map(|(_, change)| *change).collect();
        if let Some(ends_after) = first_pass {
            world.ends_after = ends_after;
            let _ = world.pass();
        }
        world.changing = true;
        for change in std::mem::take(&mut world.meanwhile) {
            change(&mut world);
        }
        world.changing = false;
        world.settle();
        world.check();
    }));
    if result.is_err() {
        let names = changes.iter().map(|(name, _)| *name).collect::<Vec<_>>();
        panic!(
            "{names:?} {first_pass:?}\nhere {:?}\nthere {:#?}\n{}",
            world.here,
            world.listing(),
            world.trace.join("\n")
        );
    }
    world
}

/// Any two changes in Drive together with any one here.
#[test]
fn every_combination_of_changes_settles_without_losing_a_file() {
    let start = World::synced();
    for first in IN_DRIVE {
        for second in IN_DRIVE {
            for here in HERE {
                check(&start, &[first, second, here], None);
            }
        }
    }
}

/// Any two changes here together with any one in Drive.
#[test]
fn every_combination_of_changes_here_settles_without_losing_a_file() {
    let start = World::synced();
    for first in HERE {
        for second in HERE {
            for drive in IN_DRIVE {
                check(&start, &[first, second, drive], None);
            }
        }
    }
}

/// The first sync brought the folders and one file when the changes came.
#[test]
fn a_folder_with_content_still_to_come_settles_like_any_other() {
    let mut start = World::synced();
    let mut state = start.run.snapshot();
    for (id, path) in [("y", "a/y"), ("z", "a/sub/z"), ("t", "top")] {
        start.changed_there.insert(id.to_string());
        state.baseline.remove(id);
        start.here.remove(Path::new(path));
    }
    start.run = MirrorCoordinator::new(state);
    for first in IN_DRIVE {
        for second in IN_DRIVE {
            for here in HERE {
                check(&start, &[first, second, here], None);
            }
        }
    }
}

/// A change, a pass that ends normally, and another change.
#[test]
fn a_change_after_a_pass_settles_like_any_other() {
    let start = World::synced();
    for (one, two) in [(IN_DRIVE, HERE), (HERE, IN_DRIVE), (IN_DRIVE, IN_DRIVE)] {
        for first in one {
            for second in two {
                check(&start, &[first, second], Some(None));
            }
        }
    }
}

/// The pass that brings a change ends at any step, by a kill or by an error,
/// just when something else happens. What it has finished is not forgotten.
#[test]
fn a_pass_that_ends_anywhere_loses_nothing() {
    let start = World::synced();
    for end in [
        End::Killed,
        End::Failed,
        End::Vanished,
        End::Torn,
        End::Unsaved,
    ] {
        for steps in 0..5 {
            for (one, two) in [(IN_DRIVE, HERE), (HERE, IN_DRIVE), (IN_DRIVE, IN_DRIVE)] {
                for first in one {
                    for second in two {
                        check(&start, &[first, second], Some(Some((steps, end))));
                    }
                }
            }
        }
    }
}

/// The same for the first pass of a location, which downloads everything.
#[test]
fn a_first_sync_that_ends_anywhere_loses_nothing() {
    let start = World::listed();
    let nothing = &IN_DRIVE[0];
    for end in [
        End::Killed,
        End::Failed,
        End::Vanished,
        End::Torn,
        End::Unsaved,
    ] {
        // After its eight steps there is nothing left that could vanish.
        let steps = if matches!(end, End::Vanished) { 8 } else { 9 };
        for steps in 0..steps {
            for drive in IN_DRIVE {
                for here in HERE {
                    check(&start, &[nothing, drive, here], Some(Some((steps, end))));
                }
            }
        }
    }
}

/// Whatever the app did before it was killed, it did itself. When nobody touches
/// anything here, every change in Drive is followed as if there had been no kill:
/// nothing is asked that would not be asked anyway, and nothing changes in Drive.
#[test]
fn what_the_app_did_before_a_kill_is_nobodys_work() {
    let revisions = |world: &World| {
        let rows = world.drive.iter();
        let rows = rows.map(|(id, row)| (id.clone(), row.revision));
        rows.collect::<BTreeMap<_, _>>()
    };
    let nothing = &IN_DRIVE[..1];
    let passes = [
        (World::listed(), nothing, 9),
        (World::synced(), IN_DRIVE, 4),
    ];
    let mut wrong = Vec::new();
    for (start, before, most) in passes {
        for first in before {
            for second in IN_DRIVE {
                let names = (first.0, second.0);
                let mut people = start.copy();
                people.changing = true;
                (first.1)(&mut people);
                (second.1)(&mut people);
                // Without a kill: with a whole pass between the two changes, and without.
                let calm = [None, Some(None)].map(|pass| check(&start, &[first, second], pass));
                let asks = calm.iter().map(|world| world.asked).max().unwrap();
                let writes = |world: &World| revisions(world) != revisions(&people);
                let may_write = calm.iter().any(writes);
                for end in [End::Torn, End::Unsaved] {
                    for steps in 0..most {
                        let world = check(&start, &[first, second], Some(Some((steps, end))));
                        if world.asked > asks || writes(&world) && !may_write {
                            wrong.push(format!("{names:?} {end:?} {steps} {}", world.asked));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The first pass after the update from 0.1.15, whose Linux folders were saved
/// without their birth time. A person tells which folder is which, or takes
/// every one for a new folder.
#[test]
fn the_first_pass_after_the_update_takes_no_folder_for_another_one() {
    let mut start = World::synced();
    let mut state = start.run.snapshot();
    for entry in state.baseline.values_mut() {
        let whole = entry.directory_identity.take();
        entry.directory_identity = whole.map(|identity| identity.number());
    }
    start.run = MirrorCoordinator::new(state);
    for denies in [true, false] {
        start.denies = denies;
        for first in HERE {
            for drive in IN_DRIVE {
                check(&start, &[first, drive], None);
                for second in HERE.iter().filter(|_| !denies) {
                    check(&start, &[first, second, drive], None);
                }
            }
        }
    }
    // One question brings a renamed folder back, and nothing is transferred.
    for name in [
        "a renamed here",
        "a moved here into b",
        "sub moved out here",
    ] {
        let change = HERE.iter().find(|(at, _)| *at == name).unwrap();
        let world = check(&start, &[change], None);
        assert_eq!((world.asked, world.transfers), (1, 0), "{name}");
    }
}

/// Changes on one side only are followed. Nobody is asked, except about what
/// was deleted and about folders that go around in a circle, and nothing that only moved is transferred. A file that is
/// edited and renamed here before a sync has nothing left to know it by, so it
/// is a deleted file and a new one.
#[test]
fn changes_on_one_side_ask_only_about_deletions() {
    let start = World::synced();
    let removes = |name: &str| {
        ["trashed", "deleted", "replaced", "away"]
            .iter()
            .any(|word| name.contains(word))
    };
    let circles = |name: &str| {
        ["a and b swapped", "sub and b swapped", "wrapped"]
            .iter()
            .any(|word| name.contains(word))
    };
    let writes = |name: &str| {
        ["new", "edited", "swapped", "file", "folder here"]
            .iter()
            .any(|word| name.contains(word))
    };
    for side in [IN_DRIVE, HERE] {
        let quiet = |(name, _): &&Change| !removes(name) && !circles(name);
        for first in side.iter().filter(quiet) {
            for second in side.iter().filter(quiet) {
                let names = (first.0, second.0);
                // `b` goes into `a`, which goes to the name of `b`.
                if names == ("a takes the old name of b", "b moved into a") {
                    continue;
                }
                let both = [names.0, names.1];
                let moves_x =
                    |name: &&str| name.starts_with("x renamed") || name.starts_with("x moved");
                if both.contains(&"x edited here") && both.iter().any(moves_x) {
                    continue;
                }
                let world = check(&start, &[first, second], None);
                assert_eq!(world.asked, 0, "{names:?}\n{}", world.trace.join("\n"));
                if !writes(first.0) && !writes(second.0) {
                    assert_eq!(world.transfers, 0, "{names:?}");
                }
            }
        }
    }
}
