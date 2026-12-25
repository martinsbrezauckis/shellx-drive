//! Random stories with the real code of this app: a folder on the disk, the
//! repository's own server program, and a process of its own for every pass. So
//! each pass reads the saved state from the disk, and it can be killed for real,
//! also between a change on the disk and the moment when that is saved.
//!
//! People change files here and in Drive, also while a pass runs, take rights
//! away, put links in the way and answer questions now and then. At the end both
//! sides are equal, and every version that anybody ever wrote is still there: here,
//! in Drive, in its versions, or in its trash, from where a person gets it back.
//!
//! They need a server, so they run only when asked for:
//!
//! ```text
//! DRIVE_STORY_SERVER=https://127.0.0.1:5769 DRIVE_STORY_TOKEN_FILE=token
//! SSL_CERT_FILE=ca.pem FROM=1 TO=100
//! cargo test --features desktop-shell random_stories -- --ignored --nocapture
//! ```
//!
//! The token belongs to an administrator of that server. Every story has an account
//! and a workspace of its own.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use shellx_drive_desktop_core::{
    composed, resolve_review_decision, CredentialStore, DesktopState, DriveHttpClient,
    ExistingFileTransfer, FakeCredentialStore, PairMarker, RemoteFile, RemoteFileKind,
    ReviewAction, StateStore, SyncPair, SyncPassLimits, SyncRoot,
};

use super::*;
use crate::application::runtime::tests::TestPlatform;

// With their paths, because Windows takes this file from another place.
#[path = "story_tests/answers.rs"]
mod answers;
#[path = "story_tests/folders.rs"]
mod folders;
#[path = "story_tests/kills.rs"]
mod kills;
#[cfg(target_os = "linux")]
#[path = "story_tests/known_files.rs"]
pub(super) mod known_files;
#[path = "story_tests/limits.rs"]
mod limits;
#[path = "story_tests/names.rs"]
mod names;
#[cfg(windows)]
#[path = "story_tests/open_files.rs"]
mod open_files;
#[path = "story_tests/person.rs"]
mod person;
#[path = "story_tests/running_app.rs"]
mod running_app;
#[cfg_attr(unix, path = "story_tests/system.rs")]
#[cfg_attr(windows, path = "story_tests/system_windows.rs")]
pub(in crate::application) mod system;
#[path = "story_tests/turns.rs"]
mod turns;
#[path = "story_tests/uploads.rs"]
mod uploads;

fn setting(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// How much room the disk has in this story, when the story says so.
pub(crate) fn free_room() -> Option<u64> {
    let folder = PathBuf::from(setting("DRIVE_STORY_FOLDER")?);
    let free = fs::read_to_string(folder.join("free room")).ok()?;
    free.trim().parse().ok()
}

/// Why an item could not be done in this pass, for the log of a story.
pub(crate) fn waits(item: &Path, error: &DesktopError) {
    println!("WAITS {item:?}: {error}");
}

/// How many bytes one pass may bring down, and up.
pub(super) fn limits() -> SyncPassLimits {
    let all = SyncPassLimits::default();
    let room = setting("DRIVE_STORY_ROOM").and_then(|room| room.parse().ok());
    let Some(room) = room else { return all };
    SyncPassLimits {
        max_download_bytes: room,
        max_upload_bytes: room,
        ..all
    }
}

/// How many bytes the looks of one cycle may read.
pub(super) fn reads() -> u64 {
    let reads = setting("DRIVE_STORY_READS").and_then(|reads| reads.parse().ok());
    reads.unwrap_or_else(shellx_drive_desktop_core::sync_cycle_local_read_limit)
}

/// How many of them this step has passed.
static KILL_POINTS: AtomicUsize = AtomicUsize::new(0);

/// Called before and after each step of a pass and once more when it was noted.
/// The process kills itself at the one that the story has chosen.
pub(crate) fn kill_point() {
    static PAUSED: AtomicUsize = AtomicUsize::new(0);
    // Once: the listing is read, and the first step has not begun.
    if let Some(at) = setting("DRIVE_STORY_PAUSE").map(PathBuf::from) {
        if PAUSED.fetch_add(1, Ordering::Relaxed) == 0 {
            fs::write(at.with_extension("waits"), "").unwrap();
            while !at.with_extension("ends").exists() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    let Some(at) = setting("DRIVE_STORY_KILL_AT").and_then(|at| at.parse::<usize>().ok()) else {
        return;
    };
    if KILL_POINTS.fetch_add(1, Ordering::Relaxed) == at {
        system::kill_myself();
    }
}

/// The app after a start, with what is saved in this folder.
fn started_in(folder: &Path) -> Runtime {
    let store = StateStore::new(folder.join("state.json"));
    let state = store.load().expect("a readable state");
    let pair = state.pair.clone().unwrap();
    let token = fs::read_to_string(folder.join("token")).unwrap();
    let credentials = FakeCredentialStore::default();
    let key = Runtime::credential_key(&pair.server_url, &pair.account_email);
    credentials.set(&key, token.trim()).unwrap();
    Runtime::from_loaded_state(Box::new(TestPlatform(credentials)), store, state)
}

/// One pass, or one answer to a question, as the app does it after a start.
#[test]
#[ignore = "one step of a story, in a process of its own"]
fn one_step_in_its_own_process() {
    let Some(folder) = setting("DRIVE_STORY_FOLDER").map(PathBuf::from) else {
        return;
    };
    let runtime = started_in(&folder);
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let passes = setting("DRIVE_STORY_PASSES").map_or(1, |count| count.parse().unwrap());
    for _ in 0..passes {
        step_and_tell(&runtime, &executor);
    }
}

fn step_and_tell(runtime: &Runtime, executor: &tokio::runtime::Runtime) {
    if let Err(error) = one_step(runtime, executor) {
        println!("REFUSED {}", error.for_person());
        println!("BECAUSE {error}");
    }
    // A pass can end early without an error, and only the history says why.
    let state = runtime.coordinator.snapshot();
    if let Some(last) = state.activity.last().filter(|_| state.work_left) {
        println!("ENDED {:?} {}", last.relative_path, last.result);
    }
    let open = runtime.coordinator.view_snapshot().open_files;
    let open = open.values().flatten().map(|path| path.to_str().unwrap());
    let open = open.collect::<Vec<_>>().join("|");
    println!("OPEN {} {open}", runtime.coordinator.should_notify(true));
}

fn one_step(runtime: &Runtime, executor: &tokio::runtime::Runtime) -> CoreResult<()> {
    executor.block_on(system::begin(runtime))?;
    let mut run = runtime.coordinator.begin_run()?;
    let shown = run.selected_pair_id()?;
    for location in run.configured_pair_ids()? {
        run.activate_configured_pair(&location)?;
        run.known_files().count_without_rest();
    }
    run.activate_configured_pair(&shown)?;
    let answer = setting("DRIVE_STORY_ANSWER");
    let Some((action, review)) = answer.as_deref().and_then(|answer| answer.split_once('|')) else {
        let recheck = answer.is_some();
        return executor.block_on(reconcile_all_roots(runtime, &mut run, recheck));
    };
    let action: ReviewAction = serde_json::from_str(action).unwrap();
    let reviews = run.state().reviews.clone();
    let item = reviews.iter().find(|item| item.id == review).unwrap();
    let decision = resolve_review_decision(item, action).unwrap();
    let result = executor.block_on(execute_review(runtime, &mut run, item, decision));
    runtime.save().unwrap();
    result.map(|_| ())
}

/// How a step of a story ends.
#[derive(Clone, Copy, Debug)]
enum Kill {
    Never,
    At(usize),
    After(Duration),
}

struct Story {
    folder: tempfile::TempDir,
    pair: SyncPair,
    root: SyncRoot,
    client: DriveHttpClient,
    token: String,
    executor: tokio::runtime::Runtime,
    random: u64,
    log: Vec<String>,
    names: Vec<&'static str>,
    /// Whether the disk finds a file by both forms of its name, as macOS does.
    finds_both_forms: bool,
    /// Every version has its own number and its own size.
    versions: u64,
    written: BTreeSet<u64>,
    written_in_drive: BTreeSet<u64>,
    /// Drive did not confirm these. An answer can get lost after the work is done.
    perhaps_in_drive: BTreeSet<u64>,
    /// A person here wrote over these or deleted them.
    given_up_here: BTreeSet<u64>,
    /// What this computer has had at any time, so whoever writes over it knows it.
    seen_here: BTreeSet<u64>,
    /// Items that people put into the trash of Drive, here or there.
    trashed: BTreeSet<String>,
    in_drive: BTreeMap<String, RemoteFile>,
    /// The item in Drive that people there wrote each of their versions into.
    came_with: BTreeMap<u64, String>,
    kept_aside: usize,
    /// What other programs have open, see `open_files`.
    held: Vec<fs::File>,
    /// See `limits`.
    room: u64,
    /// See `turns`.
    reads: Option<u64>,
    /// Otherwise it starts for every step.
    app_keeps_running: bool,
    app: Option<running_app::RunningApp>,
}

fn size_of(version: u64) -> usize {
    100 + version as usize
}

fn version_of(size: u64) -> u64 {
    size - 100
}

/// The form that every name has in the app. Drive keeps the one that it got.
fn in_one_form(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(path) => PathBuf::from(&*composed(path)),
        None => path.to_path_buf(),
    }
}

/// Every second version is no text, so it goes up in pieces, as a photo does.
fn text(version: u64) -> Vec<u8> {
    let mut text = format!("version {version} ").into_bytes();
    let rest = if version.is_multiple_of(2) {
        b'.'
    } else {
        0xff
    };
    text.resize(size_of(version), rest);
    text
}

impl Story {
    fn new(seed: u64) -> Self {
        let server = setting("DRIVE_STORY_SERVER").expect("DRIVE_STORY_SERVER");
        let admin = setting("DRIVE_STORY_TOKEN_FILE").expect("DRIVE_STORY_TOKEN_FILE");
        let admin = fs::read_to_string(admin).unwrap().trim().to_string();
        let folder = tempfile::tempdir().unwrap();
        let account = format!("{}@example.test", uuid::Uuid::new_v4().simple());
        let mut login = serde_json::json!({
            "email": account, "password": "only-for-this-test-2026", "is_admin": false
        });
        let ask_again = |path: &str, body: String| ask_patiently(&server, &admin, path, &body);
        ask_again("/admin/auth/users", login.to_string());
        login.as_object_mut().unwrap().remove("is_admin");
        let session = ask_again("/auth/login", login.to_string());
        let token = session["token"].as_str().unwrap().to_string();
        fs::write(folder.path().join("token"), &token).unwrap();
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = DriveHttpClient::new(&server).unwrap();
        let body = format!(r#"{{"name":"story {seed}","owner_email":"{account}"}}"#);
        let made = ask(&server, &admin, "POST", "/workspaces", Some(&body)).unwrap();
        let workspace_id = made["workspace"]["id"].as_str().unwrap().to_string();
        let roots = executor.block_on(client.discover_sync_roots(&token));
        let mut roots = roots.unwrap().into_iter();
        let root = roots.find(|root| root.workspace_id == workspace_id);
        let local_root = folder.path().join("Drive");
        fs::create_dir(&local_root).unwrap();
        let identity = system::identity_of(&local_root);
        let pair = SyncPair {
            server_url: client.normalized_url().to_string(),
            account_email: account,
            workspace_id,
            workspace_name: format!("story {seed}"),
            remote_root_id: None,
            remote_root_name: None,
            local_root,
            local_root_identity: Some(identity),
        };
        system::mark(&pair.local_root, &PairMarker::from(&pair));
        let root = root.expect("the new workspace");
        let mut state = DesktopState::default();
        state.configure_pair(pair.clone()).unwrap();
        state.record_sync_root(&pair, root.clone()).unwrap();
        let outside = folder.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(folder.path().join("g\u{327}"), "").unwrap();
        let finds_both_forms = folder.path().join("ģ").exists();
        fs::write(outside.join("secret"), "nobody may read or change this").unwrap();
        let story = Self {
            folder,
            pair,
            root,
            client,
            token,
            executor,
            random: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
            log: Vec::new(),
            names: person::names_of(seed),
            finds_both_forms,
            versions: 0,
            written: BTreeSet::new(),
            written_in_drive: BTreeSet::new(),
            perhaps_in_drive: BTreeSet::new(),
            given_up_here: BTreeSet::new(),
            seen_here: BTreeSet::new(),
            trashed: BTreeSet::new(),
            in_drive: BTreeMap::new(),
            came_with: BTreeMap::new(),
            kept_aside: 0,
            held: Vec::new(),
            room: SyncPassLimits::default().max_download_bytes,
            reads: None,
            app_keeps_running: false,
            app: None,
        };
        story.store().save(&state).unwrap();
        story
    }

    fn next(&mut self, below: usize) -> usize {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        (self.random % below as u64) as usize
    }

    fn store(&self) -> StateStore {
        StateStore::new(self.folder.path().join("state.json"))
    }

    fn state(&self) -> DesktopState {
        self.store().load().expect("a readable state")
    }

    fn ask(&self, method: &str, path: &str, body: Option<&str>) -> Answer<serde_json::Value> {
        ask(&self.pair.server_url, &self.token, method, path, body)
    }

    fn request(&self, method: &str, path: &str, body: Option<&str>) -> Answer<Vec<u8>> {
        request(&self.pair.server_url, &self.token, method, path, body)
    }

    /// What Drive has now.
    fn listing(&mut self) -> Vec<RemoteFile> {
        // A new account or workspace of another story changes what all may open.
        let mut answers = (0..20).map(|_| {
            let manifest = self.client.sync_root_manifest(&self.token, &self.root);
            self.executor.block_on(manifest)
        });
        let manifest = answers.find_map(|answer| answer.ok()).expect("a listing");
        self.root = manifest.root;
        let files = manifest.files;
        for file in &files {
            self.in_drive.insert(file.id.clone(), file.clone());
        }
        files
    }

    /// A pass in which something happens between the listing and the first step.
    fn pass_with(&mut self, change: impl FnOnce(&mut Self)) -> Option<String> {
        let pause = self.folder.path().join("pause");
        let begin = |story: &mut Self| {
            let mut child = story.command(None, Kill::Never);
            child.env("DRIVE_STORY_PAUSE", &pause).spawn().unwrap()
        };
        let mut child = begin(self);
        while !pause.with_extension("waits").exists() {
            // A new account of another test can cut off the listing. Then the pass
            // ends before its first step.
            if child.try_wait().unwrap().is_some() {
                self.end(child, Kill::Never);
                child = begin(self);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        change(self);
        fs::write(pause.with_extension("ends"), "").unwrap();
        let refused = self.end(child, Kill::Never);
        for file in ["waits", "ends"] {
            fs::remove_file(pause.with_extension(file)).unwrap();
        }
        refused
    }

    fn begin(&mut self, answer: Option<String>, kill: Kill) -> Child {
        self.command(answer, kill).spawn().unwrap()
    }

    fn command(&mut self, answer: Option<String>, kill: Kill) -> Command {
        let mut command = Command::new(env::current_exe().unwrap());
        // Without the name of the program.
        let (_, module) = module_path!().split_once("::").unwrap();
        command
            .args(["--ignored", "--exact", "--nocapture"])
            .arg(format!("{module}::one_step_in_its_own_process"))
            .env("DRIVE_STORY_FOLDER", self.folder.path())
            .env("DRIVE_STORY_ANSWER", answer.unwrap_or_default())
            .env("DRIVE_STORY_KILL_AT", "")
            .env("DRIVE_STORY_ROOM", self.room.to_string())
            .env(
                "DRIVE_STORY_READS",
                self.reads.map_or(String::new(), |reads| reads.to_string()),
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Kill::At(at) = kill {
            command.env("DRIVE_STORY_KILL_AT", at.to_string());
        }
        command
    }

    /// Returns what the app would tell when it did not work.
    fn end(&mut self, mut child: Child, kill: Kill) -> Option<String> {
        if let Kill::After(time) = kill {
            std::thread::sleep(time);
            child.kill().ok();
        }
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let killed = system::was_killed(output.status) && !matches!(kill, Kill::Never);
        assert!(
            output.status.success() || killed,
            "{text}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        self.told(&text, killed, kill)
    }

    /// Returns what the app would tell when it did not work.
    fn told(&mut self, text: &str, killed: bool, kill: Kill) -> Option<String> {
        let refused = text.lines().find_map(|line| line.split_once("REFUSED "));
        let refused = refused.map(|(_, text)| text.to_string());
        let because = text.lines().filter(|line| {
            ["BECAUSE ", "WAITS ", "ENDED "]
                .iter()
                .any(|word| line.starts_with(word))
        });
        self.log.extend(because.map(|text| format!("  {text}")));
        self.see();
        let state = self.state();
        let questions = state.reviews.iter().map(|review| review.id.as_str());
        let killed = if killed { "killed" } else { "" };
        self.log.push(format!(
            "  {kill:?} {killed} {refused:?} error {:?} left {} questions {:?}",
            state.last_error,
            state.work_left,
            questions.collect::<Vec<_>>()
        ));
        if let Some(asked) = self.needless_question() {
            panic!(
                "the app brought this itself: {asked}\n{}",
                self.log.join("\n")
            );
        }
        refused
    }

    fn pass(&mut self, kill: Kill) -> Option<String> {
        self.log.push("pass".to_string());
        self.step(None, kill, |_| ())
    }

    /// Note every version that is here now.
    fn see(&mut self) {
        let here = self.here();
        self.seen_here
            .extend(here.values().flatten().map(|size| version_of(*size)));
    }

    /// Everything here that Drive could have, with the size of a file.
    fn here(&self) -> BTreeMap<PathBuf, Option<u64>> {
        let root = &self.pair.local_root;
        let mut all = BTreeMap::new();
        let mut folders = vec![root.clone()];
        while let Some(folder) = folders.pop() {
            let Ok(entries) = fs::read_dir(folder) else {
                continue;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                let Ok(metadata) = fs::symlink_metadata(&path) else {
                    continue;
                };
                let mut name = path.strip_prefix(root).unwrap().to_path_buf();
                if self.finds_both_forms {
                    name = in_one_form(&name);
                }
                if metadata.is_symlink() || name == Path::new(".shellx-drive-pair.json") {
                    continue;
                }
                if metadata.is_dir() {
                    folders.push(path);
                }
                all.insert(name, metadata.is_file().then_some(metadata.len()));
            }
        }
        all
    }

    fn there(&mut self) -> BTreeMap<PathBuf, Option<u64>> {
        let files = self.listing();
        let rows = files.iter().map(|file| (file.id.as_str(), file));
        let rows = rows.collect::<BTreeMap<_, _>>();
        let path = |file: &RemoteFile| {
            let mut names = vec![file.name.as_str()];
            let mut at = file;
            while let Some(parent) = at.parent_id.as_deref() {
                at = rows[parent];
                names.push(&at.name);
            }
            names.iter().rev().collect::<PathBuf>()
        };
        files
            .iter()
            .map(|file| {
                let size = file.size_bytes.map(|size| size as u64);
                (in_one_form(&path(file)), size)
            })
            .collect()
    }

    /// People answer every question and put everything right, until the app has
    /// nothing left to do.
    fn settle(&mut self) {
        self.open_everything();
        let mut quiet = 0;
        for _ in 0..80 {
            let refused = self.pass(Kill::Never);
            let state = self.state();
            let done = refused.is_none()
                && state.reviews.is_empty()
                && !state.work_left
                && state.last_error.is_none()
                && state.last_successful_sync.is_some();
            quiet = if done { quiet + 1 } else { 0 };
            if quiet == 2 {
                return;
            }
            if let Some(item) = state.reviews.first() {
                self.answer(item);
            }
        }
        panic!("it never comes to rest");
    }

    /// Both sides are equal, and every version is somewhere.
    fn check(&mut self) {
        let here = self.here();
        assert_eq!(here, self.there(), "here and in Drive");
        for (path, size) in here {
            if let Some(size) = size {
                let body = fs::read(self.at(&path)).unwrap();
                assert!(body == text(version_of(size)), "{path:?} has another body");
            }
        }
        let secret = fs::read_to_string(self.folder.path().join("outside/secret")).unwrap();
        assert_eq!(secret, "nobody may read or change this");
        let uploads = fs::read_to_string(self.folder.path().join("uploads.json"));
        let uploads = uploads.unwrap_or_default();
        assert!(!uploads.contains("\"open\""), "{uploads}");
        let live = self.listing().into_iter().map(|file| file.id);
        let live = live.collect::<BTreeSet<_>>();
        let gone = self.in_drive.keys().filter(|id| !live.contains(*id));
        let gone = gone.cloned().collect::<Vec<_>>();
        for id in &gone {
            let around =
                std::iter::successors(Some(id), |id| self.in_drive.get(*id)?.parent_id.as_ref());
            let deleted = around.clone().any(|id| self.trashed.contains(id));
            assert!(deleted, "nobody has deleted {id}");
        }
        self.take_out_of_the_trash(gone);

        let mut found = BTreeMap::<u64, Vec<String>>::new();
        for file in self.in_drive.clone().into_values() {
            if file.kind != RemoteFileKind::File {
                continue;
            }
            let path = format!("/files/{}/revisions", file.id);
            let answer = self.ask("GET", &path, None).expect("its versions");
            let mut sizes = BTreeMap::new();
            for revision in answer["revisions"].as_array().unwrap() {
                if revision["has_content"] == true {
                    let version = version_of(revision["content_bytes"].as_u64().unwrap());
                    let number = revision["revision"].as_i64().unwrap();
                    let ready = self.ask("POST", &format!("{path}/{number}/download"), None);
                    let ready = ready.expect("a version to read");
                    let body = self.request("GET", ready["download_url"].as_str().unwrap(), None);
                    assert!(
                        body == Ok(text(version)),
                        "{} {number}: another body",
                        file.name
                    );
                    sizes.insert(number, version);
                }
            }
            let mut before = None;
            for version in sizes.into_values() {
                found.entry(version).or_default().push(file.id.clone());
                // Whoever writes over a version here has had it here.
                if let Some(before) = before.filter(|before| *before != version) {
                    assert!(
                        self.written_in_drive.contains(&version)
                            || self.perhaps_in_drive.contains(&version)
                            || self.seen_here.contains(&before),
                        "{version} went over {before}, which nobody here has seen"
                    );
                }
                before = Some(version);
            }
        }
        let recovery = self.folder.path().join(".shellx-drive-recovery");
        let in_recovery = everything_in(&recovery);
        for version in self.written.clone() {
            let there = found.contains_key(&version) || in_recovery.contains(&version);
            let by_person = self.given_up_here.contains(&version);
            let may_be_gone = by_person && !self.written_in_drive.contains(&version);
            assert!(there || may_be_gone, "version {version} is lost");
        }
        for version in found.keys() {
            let known = [&self.written, &self.perhaps_in_drive];
            let known = known.iter().any(|versions| versions.contains(version));
            assert!(known, "nobody wrote version {version}");
        }
    }
}

fn everything_in(folder: &Path) -> BTreeSet<u64> {
    let mut all = BTreeSet::new();
    for entry in fs::read_dir(folder).into_iter().flatten() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(everything_in(&path));
        } else if let Some(body) = fs::read(&path)
            .ok()
            .filter(|body| body.starts_with(b"version "))
        {
            let version = version_of(body.len() as u64);
            assert!(body == text(version), "{path:?} has another body");
            all.insert(version);
        }
    }
    all
}

/// Or what came instead: the status, and what the server says.
type Answer<T> = Result<T, String>;

/// Requests that the desktop itself never makes.
fn ask(
    server: &str,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Answer<serde_json::Value> {
    let answer = request(server, token, method, path, body)?;
    if answer.is_empty() {
        return Ok(serde_json::Value::Null);
    }
    let text = String::from_utf8_lossy(&answer);
    serde_json::from_slice(&answer).map_err(|error| format!("{method} {path}: {error}: {text}"))
}

/// The server makes only a few accounts and sessions at once.
fn ask_patiently(server: &str, token: &str, path: &str, body: &str) -> serde_json::Value {
    let mut said = String::new();
    for _ in 0..900 {
        std::thread::sleep(Duration::from_millis(100));
        match ask(server, token, "POST", path, Some(body)) {
            Ok(answer) => return answer,
            Err(refused) => said = refused,
        }
    }
    panic!("{said}");
}

fn request(
    server: &str,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Answer<Vec<u8>> {
    let mut command = Command::new("curl");
    command.args(["--silent", "--show-error", "--fail-with-body"]);
    command.args(["--request", method]);
    command.args(system::CURL);
    if let Some(ca) = setting("SSL_CERT_FILE") {
        command.args(["--cacert", &ca]);
    }
    command.args(["--header", &format!("Authorization: Bearer {token}")]);
    if let Some(body) = body {
        command.args(["--header", "Content-Type: application/json", "--data", body]);
    }
    let server = server.trim_end_matches('/');
    let output = command.arg(format!("{server}{path}")).output().unwrap();
    if output.status.success() {
        return Ok(output.stdout);
    }
    let [said, body] = [output.stderr, output.stdout].map(|text| {
        let text = String::from_utf8_lossy(&text).into_owned();
        text.trim().chars().take(300).collect::<String>()
    });
    Err(format!("{method} {path}: {said} {body}"))
}

#[test]
#[ignore = "needs a server, see the top of this file"]
fn random_stories_end_with_every_version_in_its_place() {
    let number = |name: &str, other| setting(name).map_or(other, |value| value.parse().unwrap());
    let from = number("FROM", 1);
    for seed in from..=number("TO", from) {
        let mut story = Story::new(seed);
        // Every second app runs from pass to pass, until it is killed.
        story.app_keeps_running = seed.is_multiple_of(2) || setting("DRIVE_STORY_RUNS").is_some();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            story.happen();
            story.settle();
            story.check();
        }));
        story.open_everything();
        if result.is_err() {
            let state = story.state();
            panic!(
                "seed {seed}\n{}\nhere {:#?}\nthere {:#?}\nerror {:?}\nquestions {:#?}",
                story.log.join("\n"),
                story.here(),
                story.there(),
                state.last_error,
                state.reviews
            );
        }
        println!("story {seed}: {} steps", story.log.len());
        if setting("DRIVE_STORY_TELL").is_some() {
            println!("{}", story.log.join("\n"));
        }
    }
}
