//! Whole passes over a location with a few folders, and a small Drive that notes what
//! it was asked.

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
};

use serde_json::{json, Value};

use super::*;
use crate::{
    ActivityEntry, DesktopState, DirectoryIdentity, KnownFiles, LocalTreeInspection,
    MirrorCoordinator, ReadBudget, StateStore, SyncCycleBudget, SyncRootRole,
};

/// One of the folders in Drive.
#[derive(Clone)]
struct Folder {
    id: String,
    name: String,
    trashed: bool,
}

struct Says {
    folders: Vec<Folder>,
    root: SyncRoot,
    /// How far the list of changes is.
    cursor: i64,
    /// Instead of the list of changes.
    changes: Option<(u16, Value)>,
    asked: Vec<&'static str>,
    sent: usize,
}

#[derive(Clone)]
struct Drive {
    says: Arc<Mutex<Says>>,
    port: u16,
}

/// Everything of a request. None when nobody asked anything.
fn read_request(stream: &mut TcpStream) -> Option<(String, Value)> {
    let (mut bytes, mut buffer) = (Vec::new(), [0; 4096]);
    loop {
        let read = stream.read(&mut buffer).ok().filter(|read| *read > 0)?;
        bytes.extend_from_slice(&buffer[..read]);
        let Some(head) = bytes.windows(4).position(|part| part == b"\r\n\r\n") else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes[..head]).to_ascii_lowercase();
        let length = text
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"));
        let length = length.map_or(0, |length| length.trim().parse::<usize>().unwrap());
        if bytes.len() >= head + 4 + length {
            let first = text.lines().next()?.to_string();
            let body = serde_json::from_slice(&bytes[head + 4..]);
            return Some((first, body.unwrap_or_default()));
        }
    }
}

impl Drive {
    fn with(names: &[&str]) -> Self {
        let root = SyncRoot {
            id: "workspace:one".to_string(),
            kind: SyncRootKind::Workspace,
            workspace_id: "one".to_string(),
            root_file_id: None,
            grant_id: None,
            owner_label: "Owner".to_string(),
            role: SyncRootRole::Owner,
            access_generation: 5,
            expires_at: None,
            label: "One".to_string(),
        };
        let says = Says {
            folders: Vec::new(),
            root,
            cursor: 0,
            changes: None,
            asked: Vec::new(),
            sent: 0,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let drive = Self {
            says: Arc::new(Mutex::new(says)),
            port,
        };
        for name in names {
            drive.says.lock().unwrap().make(name);
        }
        let says = drive.says.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let Some((first, body)) = read_request(&mut stream) else {
                    continue;
                };
                let (status, answer) = says.lock().unwrap().answer(&first, &body);
                let answer = answer.to_string();
                says.lock().unwrap().sent += answer.len();
                let length = answer.len();
                let head = "Content-Type: application/json\r\nConnection: close";
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} Answer\r\n{head}\r\nContent-Length: {length}\r\n\r\n{answer}"
                );
            }
        });
        drive
    }

    fn says<T>(&self, change: impl FnOnce(&mut Says) -> T) -> T {
        change(&mut self.says.lock().unwrap())
    }
}

impl Says {
    /// With its line in the list of changes.
    fn make(&mut self, name: &str) -> Value {
        self.cursor += 1;
        self.folders.push(Folder {
            id: format!("01900000-0000-7000-8000-{:012x}", self.folders.len()),
            name: name.to_string(),
            trashed: false,
        });
        self.row(self.folders.last().unwrap())
    }

    fn row(&self, folder: &Folder) -> Value {
        json!({
            "id": folder.id, "workspace_id": self.root.workspace_id, "parent_id": null,
            "name": folder.name, "kind": "folder", "revision": 1, "trashed": folder.trashed,
            "content_hash": null, "size_bytes": null,
        })
    }

    /// Nobody tells the app about it.
    fn trash_in_secret(&mut self, name: &str) {
        let mut folders = self.folders.iter_mut();
        folders.find(|folder| folder.name == name).unwrap().trashed = true;
    }

    fn answer(&mut self, first: &str, body: &Value) -> (u16, Value) {
        if first.starts_with("post /files ") {
            self.asked.push("new folder");
            let name = body["name"].as_str().unwrap().to_string();
            return (201, json!({ "file": self.make(&name) }));
        }
        if let Some((_, cursor)) = first.split_once("/sync/workspaces/one/changes?cursor=") {
            self.asked.push("changes");
            if let Some(other) = &self.changes {
                return other.clone();
            }
            let cursor = cursor.split(' ').next().unwrap().parse::<i64>().unwrap();
            let new = (cursor + 1..=self.cursor).map(|id| json!({ "id": id }));
            let new = new.collect::<Vec<_>>();
            let next = self.cursor.max(cursor);
            return (
                200,
                json!({ "cursor": cursor, "next_cursor": next, "changes": new }),
            );
        }
        if first.starts_with("post /uploads/resumable/") {
            self.asked.push("upload");
            return (404, json!({ "error": "not_found", "message": "not found" }));
        }
        assert!(first.contains("/manifest?access_generation="), "{first}");
        self.asked.push("listing");
        let live = self.folders.iter().filter(|folder| !folder.trashed);
        let files = live.map(|folder| self.row(folder)).collect::<Vec<_>>();
        let scoped = self.root.kind == SyncRootKind::ItemGrant;
        let mode = if scoped { "scoped" } else { "full" };
        let answer = json!({
            "root": self.root, "mode": format!("{mode}_desktop_sync"),
            "next_cursor": self.cursor, "files": files,
        });
        (200, answer)
    }
}

/// The folders here, with the number that each has on the disk.
#[derive(Default)]
struct Here {
    folders: Mutex<BTreeMap<PathBuf, u8>>,
    /// Nobody can make a folder.
    is_full: bool,
    tried: Mutex<usize>,
    known: KnownFiles,
}

fn identity(number: u8) -> DirectoryIdentity {
    DirectoryIdentity::windows(1, [number; 16])
}

/// There are only folders in these tests.
enum Never {}

impl Body for Never {
    fn write(&mut self, _: &[u8]) -> std::io::Result<()> {
        match *self {}
    }

    fn complete(&mut self) -> Result<String> {
        match *self {}
    }
}

impl Arrival for Never {
    fn prepare(&mut self) -> Result<()> {
        match *self {}
    }

    fn publish(self, _: impl FnOnce() -> Result<()>) -> Result<Option<PathBuf>> {
        match self {}
    }

    fn give_up(self) {}
}

impl Build for Never {
    type Body = Never;

    fn make_folder(&mut self, _: &Path) -> Result<()> {
        match *self {}
    }

    fn begin_file(&mut self, _: &Path, _: u64) -> Result<Never> {
        match *self {}
    }

    fn publish(self, _: &Path, _: bool, _: impl FnOnce() -> Result<()>) -> Result<()> {
        match self {}
    }

    fn give_up(self) {}
}

impl LocalSide for Here {
    type Arrival = Never;
    type Build = Never;

    fn require_location(&self) -> Result<()> {
        Ok(())
    }

    fn known_files(&self) -> &KnownFiles {
        &self.known
    }

    fn everything(
        &self,
        _: &mut ReadBudget,
        _: impl FnMut() -> Result<()>,
    ) -> Result<LocalTreeInspection> {
        let folders = self.folders.lock().unwrap();
        let entries = folders.iter();
        let entries = entries.map(|(path, number)| LocalEntry::directory(path, identity(*number)));
        Ok(LocalTreeInspection {
            entries: entries.collect(),
            issues: Vec::new(),
        })
    }

    fn clean_up(&self) {}

    fn folder_identity(&self, folder: &Path) -> Result<DirectoryIdentity> {
        let folders = self.folders.lock().unwrap();
        // The folder of the location itself.
        Ok(identity(folders.get(folder).copied().unwrap_or(0)))
    }

    fn make_folder(&self, folder: &Path) -> Result<()> {
        *self.tried.lock().unwrap() += 1;
        if self.is_full {
            return Err(DesktopError::ChangedDuringSync);
        }
        let mut folders = self.folders.lock().unwrap();
        let number = folders.len() as u8 + 1;
        folders.insert(folder.to_path_buf(), number);
        Ok(())
    }

    fn file(&self, _: &Path) -> Result<LocalEntry> {
        unreachable!()
    }

    fn everything_in(&self, _: &Path, _: &mut ReadBudget) -> Result<LocalTreeInspection> {
        unreachable!()
    }

    fn name_in_the_way(&self, _: &Path, _: Option<&Path>) -> Result<Option<PathBuf>> {
        Ok(None)
    }

    fn free_room(&self) -> Result<u64> {
        Ok(u64::MAX)
    }

    fn copy_to_send(&self, _: &Path, _: &LocalEntry) -> Result<CopyToSend> {
        unreachable!()
    }

    fn move_item(&self, _: &Path, _: &Path, _: bool, _: impl FnOnce() -> Result<()>) -> Result<()> {
        unreachable!()
    }

    fn receive(&self, _: &Path, _: &DownloadPrecondition, _: u64) -> Result<Never> {
        unreachable!()
    }

    fn build(&self, _: u64) -> Result<Never> {
        Err(DesktopError::ChangedDuringSync)
    }

    fn move_to_recovery(&self, _: &ReviewItem, _: impl FnOnce() -> Result<()>) -> Result<()> {
        unreachable!()
    }
}

struct App {
    drive: Drive,
    here: Here,
    coordinator: MirrorCoordinator,
    pair: SyncPair,
    token: &'static str,
    /// Somebody has pressed "Check again".
    only_checks: bool,
    data: tempfile::TempDir,
}

const QUIET: [&str; 1] = ["changes"];

impl App {
    fn started(drive: Drive) -> Self {
        let pair = SyncPair {
            server_url: format!("https://this-computer.test:{}", drive.port),
            account_email: "owner@example.test".to_string(),
            workspace_id: "one".to_string(),
            workspace_name: "One".to_string(),
            remote_root_id: drive.says(|says| says.root.root_file_id.clone()),
            remote_root_name: None,
            local_root: PathBuf::from("/Drive"),
            local_root_identity: None,
        };
        let mut state = DesktopState::default();
        state.configure_pair(pair.clone()).unwrap();
        let root = drive.says(|says| says.root.clone());
        state.record_sync_root(&pair, root).unwrap();
        Self {
            drive,
            here: Here::default(),
            coordinator: MirrorCoordinator::new(state),
            pair,
            token: "first sign-in",
            only_checks: false,
            data: tempfile::tempdir().unwrap(),
        }
    }

    /// The app asks for the rights, then the pass runs. Returns what it asked.
    fn pass(&mut self) -> Vec<&'static str> {
        self.begins(async |run, app| {
            let mut reads = ReadBudget::new_cycle(u64::MAX);
            let mut budget = SyncCycleBudget::new(Default::default());
            let (server, token) = (&app.pair.server_url, app.token);
            let (here, check) = (&app.here, app.only_checks);
            let pass = sync_location(run, here, server, token, &mut budget, &mut reads, check);
            pass.await.unwrap();
        })
    }

    fn begins(&mut self, step: impl AsyncFnOnce(&mut SyncRun, &Self)) -> Vec<&'static str> {
        let rights = self.drive.says(|says| {
            says.asked.clear();
            says.sent = 0;
            says.root.clone()
        });
        let mut operation = self.coordinator.begin_lifecycle_operation().unwrap();
        let mut state = self.coordinator.snapshot();
        state.reconcile_sync_roots(&[rights], Utc::now()).unwrap();
        operation.finish_state(state);
        let mut run = self.coordinator.begin_run().unwrap();
        run.save_progress_in(&StateStore::new(self.data.path().join("state.json")));
        let executor = tokio::runtime::Builder::new_current_thread();
        let executor = { executor }.enable_all().build().unwrap();
        executor.block_on(step(&mut run, self));
        run.finish_state(run.state().clone());
        self.drive.says(|says| says.asked.clone())
    }

    fn names_here(&self) -> Vec<String> {
        let folders = self.here.folders.lock().unwrap();
        folders
            .keys()
            .map(|path| path.display().to_string())
            .collect()
    }

    fn remove_here(&self, name: &str) {
        self.here.folders.lock().unwrap().remove(Path::new(name));
    }
}

/// Measured before: two listings in every pass, of 370 bytes for each file in it.
#[test]
fn a_pass_with_nothing_new_fetches_no_listing() {
    let names = (0..200).map(|number| format!("folder {number}"));
    let names = names.collect::<Vec<_>>();
    let mut app = App::started(Drive::with(
        &names.iter().map(|name| &**name).collect::<Vec<_>>(),
    ));
    // One to plan from, and one at the end.
    assert_eq!(app.pass(), ["listing", "listing"]);
    assert_eq!(app.names_here().len(), 200);
    for _ in 0..3 {
        assert_eq!(app.pass(), QUIET);
        assert!(app.drive.says(|says| says.sent) < 100);
    }

    // After work here too, and as long as a question is open.
    app.here.make_folder(Path::new("new here")).unwrap();
    let asked = app.pass();
    assert_eq!(
        asked,
        ["changes", "listing", "listing", "new folder", "listing"]
    );
    assert_eq!(app.pass(), QUIET);
    app.remove_here("folder 7");
    assert_eq!(app.pass(), ["changes", "listing"]);
    assert_eq!(app.coordinator.snapshot().reviews.len(), 1);
    for _ in 0..3 {
        assert_eq!(app.pass(), QUIET);
        assert_eq!(app.coordinator.snapshot().reviews.len(), 1);
    }
}

#[test]
fn whatever_may_be_new_is_listed_once() {
    type Change = fn(&mut App);
    let refuses = |app: &mut App, status| {
        let refused = json!({ "error": "refused", "message": "refused" });
        app.drive
            .says(|says| says.changes = Some((status, refused)));
    };
    let mut app = App::started(Drive::with(&["one", "two"]));
    app.pass();
    assert_eq!(app.pass(), QUIET);

    // Drive itself says that something has changed.
    let told: [(&str, Change); 2] = [
        ("a line in the list of changes", |app| {
            app.drive.says(|says| says.cursor += 1);
        }),
        ("more than one page of them", |app| {
            app.drive.says(|says| says.cursor += 700);
        }),
    ];
    for (what, change) in told {
        change(&mut app);
        assert_eq!(app.pass(), ["changes", "listing"], "{what}");
        assert_eq!(app.pass(), QUIET, "{what}");
    }
    // The list does not reach back so far, no right to read it, no such workspace, a
    // server that is not well.
    for status in [409, 403, 404, 500] {
        refuses(&mut app, status);
        assert_eq!(app.pass(), ["changes", "listing"], "{status}");
        app.drive.says(|says| says.changes = None);
        assert_eq!(app.pass(), QUIET, "{status}");
    }
    // Something else answers.
    app.drive
        .says(|says| says.changes = Some((200, json!({ "hello": 1 }))));
    assert_eq!(app.pass(), ["changes", "listing"]);
    app.drive.says(|says| says.changes = None);

    // These are known before anything is asked.
    let known: [(&str, Change); 6] = [
        ("the number of the rights", |app| {
            app.drive.says(|says| says.root.access_generation += 1);
        }),
        ("the role", |app| {
            app.drive.says(|says| says.root.role = SyncRootRole::Viewer);
        }),
        ("a new sign-in", |app| app.token = "second sign-in"),
        ("a server that did not answer", |app| {
            app.coordinator.set_offline(true);
        }),
        ("somebody presses Sync now", |app| {
            app.coordinator.forget_listings();
        }),
        ("the app was killed", |app| {
            app.coordinator = MirrorCoordinator::new(app.coordinator.snapshot());
        }),
    ];
    for (what, change) in known {
        change(&mut app);
        assert_eq!(app.pass(), ["listing"], "{what}");
        assert_eq!(app.pass(), QUIET, "{what}");
    }

    // And without any of them after a while.
    let kept = app.coordinator.begin_run().unwrap().kept_listing();
    let mut last = kept.0.lock().unwrap();
    let old = last.take().unwrap();
    *last = Some(Arc::new(Kept {
        session: old.session.clone(),
        listing: old.listing.clone(),
        until: Instant::now(),
    }));
    drop(last);
    assert_eq!(app.pass(), ["listing"]);
    let kept = app.coordinator.begin_run().unwrap().kept_listing();
    let until = kept.0.lock().unwrap().as_ref().unwrap().until;
    let left = until - Instant::now();
    assert!(left > Duration::from_secs(29 * 60) && left <= Duration::from_secs(30 * 60));
}

/// The same workspace at another address, or after its folder here has changed.
#[test]
fn a_changed_location_begins_with_a_listing() {
    let mut app = App::started(Drive::with(&["one"]));
    app.pass();
    assert_eq!(app.pass(), QUIET);
    let mut operation = app.coordinator.begin_lifecycle_operation().unwrap();
    app.pair.server_url = app
        .pair
        .server_url
        .replace("this-computer", "also.this-computer");
    let mut state = DesktopState::default();
    state.configure_pair(app.pair.clone()).unwrap();
    let root = app.drive.says(|says| says.root.clone());
    state.record_sync_root(&app.pair, root).unwrap();
    operation.finish_state(state);
    drop(operation);
    assert_eq!(app.pass()[0], "listing");
    assert_eq!(app.pass(), QUIET);
}

/// Drive has a new number for the rights before the pass that follows, and what somebody
/// did between two questions is seen at the latest then.
#[test]
fn a_change_between_the_questions_is_not_lost() {
    let mut app = App::started(Drive::with(&["one", "two"]));
    app.pass();
    assert_eq!(app.pass(), QUIET);
    // The rights are asked, and then somebody ticks an item and presses Trash. Only the
    // rights tell that.
    let rights = app.drive.says(|says| {
        let before = says.root.clone();
        says.trash_in_secret("two");
        says.root.access_generation += 1;
        std::mem::replace(&mut says.root, before)
    });
    assert_eq!(app.pass(), QUIET);
    app.drive.says(|says| says.root = rights);
    assert_eq!(app.pass(), ["listing"]);
    assert_eq!(app.coordinator.snapshot().reviews.len(), 1);
}

/// An invited person may not read the list of changes, so nothing is kept.
#[test]
fn somebody_who_is_invited_to_a_folder_lists_it_once_in_a_pass() {
    let drive = Drive::with(&["shared"]);
    drive.says(|says| {
        says.root.kind = SyncRootKind::ItemGrant;
        says.root.id = "item-grant:01900000-0000-7000-8000-00000000abcd".to_string();
        says.root.grant_id = Some("01900000-0000-7000-8000-00000000abcd".to_string());
        says.root.root_file_id = Some(says.folders[0].id.clone());
        says.root.role = SyncRootRole::Editor;
    });
    let mut app = App::started(drive);
    app.pass();
    for _ in 0..3 {
        assert_eq!(app.pass(), ["listing"]);
    }
}

/// What comes of an upload is judged with what Drive lists now: whether its file is still
/// to be sent, or was renamed or trashed there meanwhile.
#[test]
fn as_long_as_an_upload_is_open_a_pass_begins_with_a_listing() {
    let mut app = App::started(Drive::with(&["one"]));
    app.pass();
    assert_eq!(app.pass(), QUIET);
    let location = crate::sync_pair_id(&app.pair);
    let saved = |stage: Value| {
        json!({
            "version": 1, "server_url": app.pair.server_url,
            "account_email": app.pair.account_email,
            "uploads": [{
                "session": "01900000-0000-7000-8000-0000000000aa", "location": location,
                "relative_path": "one", "replaces": null, "folder": null,
                "content_hash": "00", "size_bytes": 1, "stage": stage,
            }],
        })
    };
    let [open, done] = [
        json!("open"),
        json!({ "done": app.drive.says(|says| says.folders[0].id.clone()) }),
    ]
    .map(|stage| saved(stage).to_string());
    let file = app.data.path().join("uploads.json");
    std::fs::write(&file, open).unwrap();
    // That it is over is believed the second time.
    assert_eq!(app.pass(), ["listing", "upload"]);
    assert_eq!(app.pass(), ["listing", "upload"]);
    assert_eq!(app.pass(), QUIET);
    // The app knows already what came of this one.
    std::fs::write(&file, done).unwrap();
    assert_eq!(app.pass(), QUIET);
}

/// Somebody has pressed something, and it may be about removing an item.
#[test]
fn an_answer_and_a_check_begin_with_a_listing() {
    let mut app = App::started(Drive::with(&["one", "two"]));
    app.pass();
    app.remove_here("two");
    app.pass();
    assert_eq!(app.pass(), QUIET);
    let question = app.coordinator.snapshot().reviews.remove(0);
    app.only_checks = true;
    assert_eq!(app.pass(), ["listing"]);

    let asked = app.begins(async |run, app| {
        let decision = crate::resolve_review_decision(&question, question.actions[0]);
        let (server, token) = (&app.pair.server_url, app.token);
        let answer = answer_question(run, &app.here, server, token, &question, decision.unwrap());
        // Nothing can be made again here.
        answer.await.unwrap_err();
    });
    assert_eq!(asked[0], "listing");
}

/// Drive changes something and gives no sign of it, as no server does that is known.
#[test]
fn a_kept_listing_alone_changes_nothing_and_asks_nothing() {
    // A folder that could not be made here is in the trash by now.
    let mut app = App::started(Drive::with(&["one"]));
    app.here.is_full = true;
    app.pass();
    assert_eq!(*app.here.tried.lock().unwrap(), 1);
    app.drive.says(|says| says.trash_in_secret("one"));
    assert_eq!(app.pass(), ["changes", "listing"]);
    assert_eq!(*app.here.tried.lock().unwrap(), 1, "from an old listing");

    // Somebody removes a folder on both sides.
    let mut app = App::started(Drive::with(&["one", "two"]));
    app.pass();
    app.drive.says(|says| says.trash_in_secret("two"));
    app.remove_here("two");
    assert_eq!(app.pass(), ["changes", "listing"]);
    let state = app.coordinator.snapshot();
    assert_eq!((state.reviews, state.last_error), (Vec::new(), None));
    assert_eq!(state.baseline.len(), 1);
    assert_eq!(app.pass(), QUIET);
}

/// The history keeps 200 lines. With one for every pass it forgot everything in an hour.
#[test]
fn the_history_has_a_line_for_each_sync_that_did_something() {
    let mut app = App::started(Drive::with(&["one", "two"]));
    let lines = |app: &App| {
        let state = app.coordinator.snapshot();
        state
            .activity
            .iter()
            .map(|line| line.result.clone())
            .collect::<Vec<_>>()
    };
    app.pass();
    assert_eq!(lines(&app), ["Mirror completed safely."]);
    for _ in 0..3 {
        app.pass();
    }
    assert_eq!(lines(&app).len(), 1);
    app.here.make_folder(Path::new("new here")).unwrap();
    app.pass();
    app.pass();
    assert_eq!(lines(&app).len(), 2);
    // A question is no work, and it stays open.
    app.remove_here("one");
    app.pass();
    app.pass();
    assert_eq!(lines(&app).len(), 2);

    let offline = |result: &str| ActivityEntry {
        at: Utc::now(),
        direction: "Drive".to_string(),
        relative_path: PathBuf::new(),
        result: result.to_string(),
    };
    for result in ["Offline", "Offline", "Offline", "Refused", "Offline"] {
        app.coordinator.append_activity(offline(result));
    }
    assert_eq!(lines(&app)[2..], ["Offline", "Refused", "Offline"]);
}
