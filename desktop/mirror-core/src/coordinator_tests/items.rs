//! One item that cannot go on never stops the others.

use std::{
    io::{Error as IoError, ErrorKind},
    path::{Path, PathBuf},
};

use super::*;
use crate::{
    review_confirmation_fingerprint, DirectoryIdentity, LocalEntry, LocalIssueKind, LocalPathIssue,
    LocalTreeInspection, ReconcilePlan, RemoteEntry, RemoteEntryKind, ReviewItem, ReviewKind,
    SyncAction, SyncCycleBudget, SyncPair, SyncPassLimits, SyncRoot, SyncRootKind, SyncRootRole,
    SyncStatus, TargetFolder,
};

/// One location with files, and folders at the top. Bodies are their hashes.
pub(super) struct Location {
    pub(super) coordinator: MirrorCoordinator,
    root: tempfile::TempDir,
    pub(super) there: Vec<RemoteEntry>,
    pub(super) here: Vec<LocalEntry>,
    pub(super) issues: Vec<LocalPathIssue>,
    /// Every action that was begun in the last pass.
    pub(super) tried: Vec<PathBuf>,
    /// What one pass may do.
    pub(super) room: SyncPassLimits,
    /// Where progress is saved.
    pub(super) store: Option<StateStore>,
}

pub(super) fn entry(path: &str, body: Option<&str>) -> LocalEntry {
    let folder = body.is_none();
    LocalEntry {
        relative_path: path.into(),
        content_hash: body.map(str::to_string),
        size_bytes: body.map_or(0, |body| body.len() as u64),
        is_directory: folder,
        directory_identity: folder.then(|| DirectoryIdentity::unix(1, path.len() as u64).born(7)),
    }
}

fn refused(status: u16) -> DesktopError {
    DesktopError::Server {
        status,
        message: "refused".to_string(),
    }
}

impl Location {
    pub(super) fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let coordinator = MirrorCoordinator::new(DesktopState {
            pair: Some(SyncPair {
                server_url: "https://drive.example".into(),
                account_email: "owner@example.test".into(),
                workspace_id: "workspace".into(),
                workspace_name: "Workspace".into(),
                remote_root_id: None,
                remote_root_name: None,
                local_root: root.path().to_path_buf(),
                local_root_identity: None,
            }),
            ..DesktopState::default()
        });
        Self {
            coordinator,
            root,
            there: Vec::new(),
            here: Vec::new(),
            issues: Vec::new(),
            tried: Vec::new(),
            room: SyncPassLimits::default(),
            store: None,
        }
    }

    fn give_role(&mut self, role: SyncRootRole) {
        let mut state = self.state();
        let pair = state.pair.clone().unwrap();
        let root = SyncRoot {
            id: "workspace:shared".to_string(),
            kind: SyncRootKind::Workspace,
            workspace_id: pair.workspace_id.clone(),
            root_file_id: None,
            grant_id: None,
            owner_label: "Owner".to_string(),
            role,
            access_generation: 1,
            expires_at: None,
            label: "Shared".to_string(),
        };
        state.record_sync_root(&pair, root).unwrap();
        self.coordinator = MirrorCoordinator::new(state);
    }

    pub(super) fn in_drive(&mut self, path: &str, body: Option<&str>) {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let mut id = path.to_string();
        while self.there.iter().any(|row| row.id == id) {
            id.push('+');
        }
        self.there.push(RemoteEntry {
            id,
            parent_id: (!folder.is_empty()).then(|| folder.to_string()),
            name: name.to_string(),
            kind: match body {
                Some(_) => RemoteEntryKind::File,
                None => RemoteEntryKind::Folder,
            },
            revision: 1,
            content_hash: body.map(str::to_string),
            size_bytes: body.map(|body| body.len() as u64),
            trashed: false,
        });
    }

    pub(super) fn on_disk(&mut self, path: &str, body: Option<&str>) {
        self.here
            .retain(|entry| entry.relative_path != Path::new(path));
        self.here.push(entry(path, body));
        self.here
            .sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    }

    pub(super) fn on_both(&mut self, path: &str, body: Option<&str>) {
        self.in_drive(path, body);
        self.on_disk(path, body);
    }

    pub(super) fn row(&mut self, id: &str) -> &mut RemoteEntry {
        self.there.iter_mut().find(|row| row.id == id).unwrap()
    }

    pub(super) fn edit_in_drive(&mut self, id: &str, body: &str) {
        let row = self.row(id);
        row.revision += 1;
        row.content_hash = Some(body.to_string());
        row.size_bytes = Some(body.len() as u64);
    }

    pub(super) fn cannot_read(&mut self, path: &str, kind: LocalIssueKind) {
        self.here
            .retain(|entry| entry.relative_path != Path::new(path));
        self.issues.push(LocalPathIssue {
            path: path.into(),
            reason: "it cannot be read".to_string(),
            kind,
            is_file: true,
            size_bytes: None,
            content_hash: None,
        });
    }

    pub(super) fn scan(&self) -> LocalTreeInspection {
        LocalTreeInspection {
            entries: self.here.clone(),
            issues: self.issues.clone(),
        }
    }

    /// One pass. `answer` tells whether an action succeeds. Returns whether the
    /// location was completed, or the error that ended the pass.
    pub(super) fn pass(&mut self, answer: impl Fn(&SyncAction) -> Result<()>) -> Result<bool> {
        let coordinator = self.coordinator.clone();
        let mut run = coordinator.begin_run().unwrap();
        if let Some(store) = &self.store {
            run.save_progress_in(store);
        }
        let planned = self.there.clone();
        let plan = run.plan(&planned, &self.scan(), Utc::now()).unwrap();
        self.tried.clear();
        run.begin_actions(&plan);
        let mut budget = SyncCycleBudget::new(self.room);
        run.keep_to_budget(&plan, &planned, &mut budget).unwrap();
        let result = self
            .act(&mut run, &planned, &plan, answer)
            .and_then(|()| run.finish_pass(&planned, &self.there, &self.scan(), Utc::now()));
        if let Err(error) = &result {
            run.record_active_error(error.to_string());
        }
        let shown = run.selected_pair_id().unwrap();
        let state = run.finalize_all_roots_state(&shown).unwrap();
        if let Some(store) = &self.store {
            store.save(&state).ok();
        }
        run.finish_state(state);
        result
    }

    fn act(
        &mut self,
        run: &mut SyncRun,
        planned: &[RemoteEntry],
        plan: &ReconcilePlan,
        answer: impl Fn(&SyncAction) -> Result<()>,
    ) -> Result<()> {
        for action in &plan.actions {
            if run.begin_item(action)? {
                self.tried.push(action.item().to_path_buf());
                let result = answer(action).map(|()| {
                    self.carry_out(run, planned, action);
                    None
                });
                run.end_item(result, planned)?;
            }
        }
        Ok(())
    }

    pub(super) fn carry_out(
        &mut self,
        run: &mut SyncRun,
        planned: &[RemoteEntry],
        action: &SyncAction,
    ) {
        let path = action.item().to_string_lossy().into_owned();
        match action {
            SyncAction::Download { remote_id, .. } => {
                let row = planned.iter().find(|row| row.id == *remote_id).unwrap();
                self.on_disk(&path, row.content_hash.as_deref());
                run.record_synced(row, &entry(&path, row.content_hash.as_deref()));
            }
            SyncAction::EnsureLocalDirectory { remote_id, .. } => {
                let row = planned.iter().find(|row| row.id == *remote_id).unwrap();
                self.on_disk(&path, None);
                run.record_synced(row, &entry(&path, None));
            }
            SyncAction::UploadNew { local, .. } => {
                self.in_drive(&path, local.content_hash.as_deref());
                run.record_synced(self.there.last().unwrap(), local);
            }
            SyncAction::UploadExisting {
                remote_id, local, ..
            } => {
                self.edit_in_drive(remote_id, local.content_hash.as_deref().unwrap());
                let row = self.row(remote_id).clone();
                run.record_synced(&row, local);
            }
            SyncAction::WriteRemoteConflictCopy {
                remote_id,
                conflict_path,
                ..
            } => {
                let row = planned.iter().find(|row| row.id == *remote_id).unwrap();
                let copy = conflict_path.to_string_lossy();
                self.on_disk(&copy, row.content_hash.as_deref());
            }
            SyncAction::MoveLocal { from, to, .. } => {
                for entry in &mut self.here {
                    if let Ok(tail) = entry.relative_path.strip_prefix(from) {
                        entry.relative_path = if tail.as_os_str().is_empty() {
                            to.clone()
                        } else {
                            to.join(tail)
                        };
                    }
                }
                run.record_moved(planned);
            }
            SyncAction::MoveRemote { remote_id, to, .. } => {
                let folder = to.parent().unwrap().to_string_lossy().into_owned();
                let row = self.row(remote_id);
                row.name = to.file_name().unwrap().to_string_lossy().into_owned();
                row.parent_id = (!folder.is_empty()).then_some(folder);
                row.revision += 1;
            }
        }
    }

    pub(super) fn all(&mut self) -> bool {
        self.pass(|_| Ok(())).unwrap()
    }

    pub(super) fn state(&self) -> DesktopState {
        self.coordinator.snapshot()
    }

    pub(super) fn review(&self) -> ReviewItem {
        let [review] = &self.state().reviews[..] else {
            panic!("{:?}", self.state().reviews)
        };
        review.clone()
    }

    pub(super) fn delete(&mut self, path: &str) {
        self.here
            .retain(|entry| entry.relative_path != Path::new(path));
    }

    pub(super) fn rename(&mut self, from: &str, to: &str) {
        let body = self.body(from).unwrap();
        self.delete(from);
        self.on_disk(to, Some(&body));
    }

    pub(super) fn body(&self, path: &str) -> Option<String> {
        let mut here = self.here.iter();
        let entry = here.find(|entry| entry.relative_path == Path::new(path))?;
        entry.content_hash.clone()
    }

    pub(super) fn has(&self, path: &str) -> bool {
        let mut here = self.here.iter();
        here.any(|entry| entry.relative_path == Path::new(path))
    }

    /// How often history tells of an error or a question.
    pub(super) fn told(&self) -> usize {
        self.state().activity.len()
    }
}

/// Problem 1: whatever the answer will be, the rest is up to date.
#[test]
fn a_question_that_nobody_answers_leaves_the_rest_up_to_date() {
    let mut location = Location::new();
    location.on_both("deleted.txt", Some("body"));
    assert!(location.all());

    location.there.clear();
    location.in_drive("new.txt", Some("theirs"));
    location.on_disk("mine.txt", Some("mine"));
    assert!(location.all(), "nothing else is left to do");
    assert!(location.has("new.txt"));
    assert_eq!(location.there.len(), 2);
    assert_eq!(location.review().kind, ReviewKind::RemoteDeletion);
    assert_eq!(location.coordinator.status(true), SyncStatus::NeedsReview);
    assert!(location.coordinator.should_notify(true));

    // Days later it is still the same question, and nobody is told again.
    let asked = location.review();
    let synced = location.state().last_successful_sync;
    let told = location.told();
    for body in ["1", "2", "3"] {
        location.edit_in_drive("new.txt", body);
        assert!(location.all());
        assert_eq!(location.review(), asked);
        assert!(!location.coordinator.should_notify(true));
    }
    assert!(location.state().last_successful_sync > synced);
    assert!(!location.state().work_left);
    assert_eq!(location.told(), told);
    assert!(location.has("deleted.txt"), "nobody said that it may go");
}

/// Problem 2: a document that is open all day is ordinary work.
#[test]
fn an_open_file_waits_quietly_and_the_rest_goes_on() {
    let mut location = Location::new();
    location.on_both("report.docx", Some("old"));
    assert!(location.all());

    // The scan can read it, and the download cannot replace it.
    location.edit_in_drive("report.docx", "new");
    location.in_drive("other.txt", Some("other"));
    let open = |action: &SyncAction| match action.item() == Path::new("report.docx") {
        true => Err(DesktopError::InUse("report.docx".into())),
        false => Ok(()),
    };
    for _ in 0..3 {
        assert!(location.pass(open).unwrap());
        let view = location.coordinator.view_snapshot();
        let names = view.open_files.into_values().collect::<Vec<_>>();
        assert_eq!(names, [vec![PathBuf::from("report.docx")]]);
        assert_eq!(location.state().last_error, None);
        assert_eq!(location.coordinator.status(true), SyncStatus::Synced);
        assert!(!location.coordinator.should_notify(true));
        assert!(location.state().reviews.is_empty());
        assert_eq!(location.told(), 0);
    }
    assert!(location.has("other.txt"));
    // The same when a system gives only its number.
    #[cfg(windows)]
    assert!(location
        .pass(|_| Err(IoError::from_raw_os_error(32).into()))
        .unwrap());

    // The scan cannot read it either.
    location.cannot_read("report.docx", LocalIssueKind::Open);
    location.on_disk("mine.txt", Some("mine"));
    assert!(location.all());
    assert!(location.there.iter().any(|row| row.name == "mine.txt"));
    assert!(location.state().reviews.is_empty());

    location.issues.clear();
    location.on_disk("report.docx", Some("old"));
    assert!(location.all());
    let view = location.coordinator.view_snapshot();
    assert!(view.open_files.values().all(Vec::is_empty));
    let mut here = location.here.iter();
    assert!(here.any(|entry| entry.content_hash.as_deref() == Some("new")));
}

/// Drive gave the name of an open document to another file. The document leaves the
/// name as soon as it is closed, so there is nothing to ask.
#[test]
fn a_name_that_an_open_file_will_leave_is_no_question() {
    for readable in [true, false] {
        let mut location = Location::new();
        location.on_both("doc", Some("open"));
        location.on_both("other", Some("other"));
        assert!(location.all());
        location.row("doc").name = "renamed".to_string();
        location.row("other").name = "doc".to_string();
        for id in ["doc", "other"] {
            location.row(id).revision += 1;
        }
        if !readable {
            location.cannot_read("doc", LocalIssueKind::Open);
        }
        for _ in 0..5 {
            let is_there = |action: &SyncAction| match action.item() == Path::new("renamed") {
                true => Err(DesktopError::InUse("doc".into())),
                false => Err(IoError::from(ErrorKind::AlreadyExists).into()),
            };
            assert!(location.pass(is_there).unwrap());
            assert_eq!(location.state().reviews, []);
            assert_eq!(location.state().last_error, None);
            assert!(!location.coordinator.should_notify(true));
        }
        location.issues.clear();
        location.on_disk("doc", Some("open"));
        assert!(location.all());
        assert_eq!(location.body("renamed").as_deref(), Some("open"));
        assert_eq!(location.body("doc").as_deref(), Some("other"));
    }
}

#[test]
fn a_file_that_is_being_written_is_tried_again_without_a_word() {
    let mut location = Location::new();
    location.cannot_read("video.mp4", LocalIssueKind::Changing);
    for _ in 0..3 {
        assert!(!location.all(), "the next pass looks again soon");
        assert!(location.state().work_left);
        assert_eq!(location.state().last_error, None);
        assert_eq!(location.told(), 0);
        assert!(!location.coordinator.should_notify(true));
    }
}

/// Problem 3.
#[test]
fn an_item_that_drive_keeps_refusing_stops_only_itself() {
    refuses_only_one_item(403, "Drive keeps refusing");
    // The server cannot read this one file any more, and the others are all right.
    refuses_only_one_item(500, "The server has an error of its own with");
}

fn refuses_only_one_item(status: u16, text: &str) {
    let mut location = Location::new();
    location.on_disk("a.txt", Some("a"));
    location.on_disk("secret.txt", Some("s"));
    location.on_disk("z.txt", Some("z"));
    let answer = |action: &SyncAction| match action.item() == Path::new("secret.txt") {
        true => Err(refused(status)),
        false => Ok(()),
    };
    assert!(!location.pass(answer).unwrap());
    assert_eq!(location.there.len(), 2, "both others are in Drive");
    assert_eq!(location.state().last_error, None, "once is no alarm");
    assert!(!location.coordinator.should_notify(true));

    assert!(!location.pass(answer).unwrap());
    let shown = location.state().last_error.expect("a message");
    assert!(shown.starts_with(text), "{shown}");
    assert!(shown.contains("secret.txt"), "{shown}");
    assert!(shown.contains("Everything else keeps syncing"), "{shown}");
    assert!(location.coordinator.should_notify(true));
    let told = location.told();
    for body in ["1", "2", "3"] {
        location.on_disk("a.txt", Some(body));
        assert!(!location.pass(answer).unwrap());
        assert_eq!(location.row("a.txt").content_hash.as_deref(), Some(body));
        assert_eq!(location.state().last_error.as_ref(), Some(&shown));
        assert!(!location.coordinator.should_notify(true));
    }
    assert_eq!(location.told(), told, "history tells it once");

    assert!(location.all());
    assert_eq!(location.state().last_error, None);
    assert_eq!(location.there.len(), 3);
}

/// "Last sync" tells when the app last went through everything. One item that waits, for
/// a day or for ever, does not make it older. Without room in Drive or in the cycle, and
/// when the app cannot save its own data, more was left than such items.
#[test]
fn a_pass_that_left_only_items_with_their_own_reason_counts_as_a_sync() {
    let not_saved = || DesktopError::AppDataNotSaved(ErrorKind::Other.into());
    let counts = |error: &dyn Fn() -> DesktopError, files: usize, room: SyncPassLimits| {
        let mut location = Location::new();
        location.on_disk("a.txt", Some("a"));
        (0..files).for_each(|file| location.on_disk(&format!("waits-{file:02}"), Some("w")));
        location.room = room;
        let answer = |action: &SyncAction| match action.item() == Path::new("a.txt") {
            true => Ok(()),
            false => Err(error()),
        };
        let counts = [1, 2, 3].map(|_| {
            let begun = Utc::now();
            assert!(!location.pass(answer).unwrap());
            assert!(location.state().work_left);
            assert!(location.state().last_successful_sync <= Some(Utc::now()));
            location.state().last_successful_sync >= Some(begun)
        });
        assert!(location.there.len() <= 1, "nothing else is in Drive");
        counts
    };
    let room = SyncPassLimits::default;
    let went_away = || DesktopError::WentAway("waits-00".into());
    let no_room = || DesktopError::StorageLimitReached;
    assert_eq!(counts(&|| refused(400), 1, room()), [true; 3]);
    assert_eq!(counts(&went_away, 1, room()), [true; 3]);
    assert_eq!(counts(&|| refused(400), 11, room()), [false, true, true]);
    assert_eq!(counts(&no_room, 3, room()), [false; 3]);
    assert_eq!(counts(&not_saved, 1, room()), [false; 3]);
    let mut one = room();
    one.max_actions = 1;
    assert_eq!(counts(&|| refused(400), 3, one), [false; 3]);
}

/// Problem 4: a file that was simply deleted in a folder that moves is asked
/// about, and is no difference that two syncs could not settle.
#[test]
fn a_deletion_in_a_folder_that_moves_is_only_a_question() {
    let mut location = Location::new();
    location.on_both("folder", None);
    location.on_both("folder/kept.txt", Some("kept"));
    location.on_both("folder/gone.txt", Some("gone"));
    assert!(location.all());

    location
        .here
        .retain(|entry| !entry.relative_path.ends_with("gone.txt"));
    let row = location.row("folder");
    (row.name, row.revision) = ("renamed".to_string(), 2);
    assert!(!location.all(), "the next pass asks at the new place");
    assert!(location.all());
    let review = location.review();
    assert_eq!(review.kind, ReviewKind::LocalDeletion);
    assert_eq!(review.relative_path, Path::new("renamed/gone.txt"));
    for _ in 0..3 {
        assert!(location.all());
    }
    let activity = location.state().activity;
    let told = activity
        .iter()
        .any(|told| told.result.contains("different"));
    assert!(!told, "{activity:?}");
    assert_eq!(location.state().last_error, None);
}

#[test]
fn a_full_workspace_holds_the_uploads_and_not_the_downloads() {
    let mut location = Location::new();
    for number in 0..30 {
        location.on_disk(&format!("mine-{number:02}"), Some("mine"));
    }
    for number in 0..5 {
        location.in_drive(&format!("theirs-{number}"), Some("theirs"));
    }
    let is_download = |action: &SyncAction| matches!(action, SyncAction::Download { .. });
    let full = |action: &SyncAction| match is_download(action) {
        true => Ok(()),
        false => Err(DesktopError::StorageLimitReached),
    };
    let mut tried = Vec::new();
    for pass in 0..4 {
        location.edit_in_drive("theirs-0", &pass.to_string());
        assert!(!location.pass(full).unwrap());
        let uploads = location.tried.iter();
        let uploads = uploads.filter(|item| item.to_string_lossy().starts_with("mine"));
        tried.extend(uploads.cloned());
        assert_eq!(tried.len(), pass + 1, "one upload finds it out");
        assert!((0..5).all(|number| location.has(&format!("theirs-{number}"))));
        let shown = location.state().last_error.expect("told at once");
        assert!(shown.contains("storage limit"), "{shown}");
        assert!(!shown.contains("mine-"), "no random file: {shown}");
        assert_eq!(location.coordinator.should_notify(true), pass == 0);
        assert_eq!(location.told(), 1);
    }
    tried.dedup();
    assert_eq!(tried.len(), 4, "each pass tries another one");

    // Somebody makes room.
    while !location.all() {
        assert!(!location.tried.is_empty());
    }
    assert_eq!(location.there.len(), 35);
    assert_eq!(location.state().last_error, None);
}

/// A small file fits where a big one does not.
#[test]
fn a_file_that_does_not_fit_keeps_no_smaller_one_from_its_turn() {
    let mut location = Location::new();
    location.on_disk("a-big", Some("big"));
    for number in 0..20 {
        location.on_disk(&format!("small-{number:02}"), Some("small"));
    }
    let fits = |action: &SyncAction| match action.item() == Path::new("a-big") {
        true => Err(DesktopError::StorageLimitReached),
        false => Ok(()),
    };
    for _ in 0..3 {
        assert!(!location.pass(fits).unwrap());
        assert!(location.state().last_error.is_some(), "it still waits");
    }
    assert_eq!(location.there.len(), 20);
}

#[test]
fn refusals_in_one_pass_are_bounded_and_starve_nobody() {
    let mut location = Location::new();
    for number in 0..60 {
        location.on_disk(&format!("mine-{number:02}"), Some("mine"));
    }
    location.on_disk("z-good", Some("good"));
    for number in 0..15 {
        location.in_drive(&format!("theirs-{number:02}"), Some("theirs"));
    }
    let answer = |action: &SyncAction| match action {
        SyncAction::UploadNew { relative_path, .. } if relative_path.starts_with("z-good") => {
            Ok(())
        }
        SyncAction::UploadNew { .. } => Err(refused(422)),
        _ => Ok(()),
    };
    let mut passes = 0;
    while !location.there.iter().any(|row| row.name == "z-good") {
        assert!(!location.pass(answer).unwrap());
        let uploads = location.tried.iter();
        let uploads = uploads.filter(|item| !item.to_string_lossy().starts_with("theirs"));
        assert!(uploads.count() <= 11, "{:?}", location.tried);
        assert!(location.has("theirs-14"), "downloads are another direction");
        passes += 1;
        assert!(passes < 20, "the good one never has its turn");
    }
    let shown = location.state().last_error.unwrap();
    assert!(shown.contains("more items wait as well"), "{shown}");
}

/// The role changed to Viewer. What was changed here waits, and what others change
/// in Drive still comes.
#[test]
fn a_viewer_keeps_getting_what_changes_in_drive() {
    let mut location = Location::new();
    location.on_both("a.txt", Some("a"));
    location.on_both("b.txt", Some("b"));
    location.give_role(SyncRootRole::Editor);
    assert!(location.all());

    location.give_role(SyncRootRole::Viewer);
    location.on_disk("a.txt", Some("mine"));
    location.on_disk("folder", None);
    location.on_disk("folder/one.txt", Some("1"));
    location.on_disk("folder/two.txt", Some("2"));
    let before = location.there.clone();
    for body in ["1", "2", "3"] {
        location.edit_in_drive("b.txt", body);
        assert!(location.all());
        assert_eq!(location.tried, [Path::new("b.txt")]);
        let questions = location.state().reviews;
        let questions = questions
            .iter()
            .map(|review| (&review.kind, &review.relative_path));
        assert_eq!(
            questions.collect::<Vec<_>>(),
            [
                (&ReviewKind::ReadOnlyLocalChange, &PathBuf::from("a.txt")),
                (&ReviewKind::ReadOnlyLocalChange, &PathBuf::from("folder")),
            ],
            "one question for the whole folder"
        );
    }
    assert_eq!(location.there.len(), before.len());

    location.give_role(SyncRootRole::Editor);
    assert!(location.all());
    assert!(location.state().reviews.is_empty());
    assert_eq!(location.there.len(), before.len() + 3);
}

/// More of them than there may be failures in one pass. Each waits for itself.
#[test]
fn files_without_room_for_their_copy_hold_nothing_else_back() {
    let mut location = Location::new();
    for number in 0..12 {
        location.on_disk(&format!("film {number}"), Some("large"));
    }
    location.on_disk("small", Some("small"));
    let no_room = |action: &SyncAction| match action.item() == Path::new("small") {
        true => Ok(()),
        false => Err(DesktopError::NoRoomForCopy {
            file: action.item().to_path_buf(),
            disk: "/drive".into(),
            missing: 3 * 1024 * 1024 * 1024 / 2,
        }),
    };
    location.pass(no_room).unwrap();
    assert_eq!(location.there.len(), 1);
    assert_eq!(location.state().last_error, None, "once it is not told");
    location.pass(no_room).unwrap();
    let text = location.state().last_error.unwrap();
    assert!(
        text.starts_with("\u{201c}film 0\u{201d} is not sent yet."),
        "{text}"
    );
    assert!(text.contains("has 1.5 GB too little free space"), "{text}");
    assert!(location.all());
    assert_eq!(location.there.len(), 13);
    assert_eq!(location.state().last_error, None);
}

/// Such an error says nothing about one item. The pass ends, as before.
#[test]
fn an_error_of_the_account_or_the_network_ends_the_pass() {
    let errors: [fn() -> DesktopError; 5] = [
        || refused(401),
        || refused(429),
        || refused(503),
        || IoError::from(ErrorKind::StorageFull).into(),
        || DesktopError::InvalidState("the folder was replaced".to_string()),
    ];
    for error in errors {
        let mut location = Location::new();
        location.on_disk("a.txt", Some("a"));
        location.on_disk("b.txt", Some("b"));
        location.pass(|_| Err(error())).unwrap_err();
        assert_eq!(location.tried.len(), 1);
        assert!(location.state().last_error.is_some());
    }
    // Without the folder of the location a missing file is no race.
    let mut location = Location::new();
    location.on_disk("a.txt", Some("a"));
    location.on_disk("b.txt", Some("b"));
    let missing = |_: &SyncAction| Err(IoError::from(ErrorKind::NotFound).into());
    assert!(!location.pass(missing).unwrap());
    assert_eq!(location.tried.len(), 2);
    std::fs::remove_dir(location.root.path()).unwrap();
    location.pass(missing).unwrap_err();
}

/// The record of the uploads belongs to the app. Whatever Windows says about that
/// file is no error of the person's file, and never "open in another program".
#[test]
fn a_record_of_the_app_that_cannot_be_saved_ends_the_uploads_of_the_pass() {
    // No access, and held by another program.
    for code in [5, 32] {
        let mut location = Location::new();
        location.on_disk("a.txt", Some("a"));
        location.on_disk("b.txt", Some("b"));
        location.in_drive("new.txt", Some("new"));
        let not_saved = |action: &SyncAction| match action {
            SyncAction::UploadNew { .. } => Err(DesktopError::AppDataNotSaved(
                IoError::from_raw_os_error(code),
            )),
            _ => Ok(()),
        };
        for pass in 1..=3 {
            // Something new does not take the message back.
            location.on_disk(&format!("a{pass}.txt"), Some("more"));
            assert!(!location.pass(not_saved).unwrap());
            let uploads = location
                .tried
                .iter()
                .filter(|path| *path != Path::new("new.txt"));
            assert_eq!(uploads.count(), 1, "{:?}", location.tried);
            assert!(location.has("new.txt"));
            let files = location.coordinator.view_snapshot().open_files;
            assert!(files.into_values().all(|files| files.is_empty()));
            assert_ne!(location.coordinator.status(true), SyncStatus::Synced);
            let error = location.state().last_error;
            assert_eq!(error.is_some(), pass > 1, "{pass}: {error:?}");
            if let Some(error) = error {
                assert!(
                    error.starts_with("The app cannot write to its own"),
                    "{error}"
                );
                assert!(!error.contains(".txt"), "{error}");
            }
        }
        assert!(location.all());
        assert_eq!(location.there.len(), 6);
        assert_eq!(location.state().last_error, None);
    }
}

/// Another program can hold a folder as well. Nothing in it is taken for deleted, and
/// nobody has to do anything.
#[test]
fn a_folder_that_another_program_holds_waits_quietly_with_all_that_is_in_it() {
    let mut location = Location::new();
    location.on_both("held", None);
    location.on_both("held/a.txt", Some("a"));
    location.on_both("deleted", None);
    assert!(location.all());
    location.delete("held/a.txt");
    location.delete("deleted");
    location.cannot_read("held", LocalIssueKind::Open);
    location.issues[0].is_file = false;
    location.in_drive("held/new.txt", Some("new"));
    location.in_drive("other.txt", Some("other"));
    for _ in 0..2 {
        // The other folder may have been moved into it, so it waits too.
        assert!(location.all());
        assert_eq!(location.state().reviews, []);
        assert_eq!(location.coordinator.status(true), SyncStatus::Synced);
        assert!(location.has("other.txt") && !location.has("held/new.txt"));
    }
    location.issues.clear();
    location.on_disk("held", None);
    location.on_disk("held/a.txt", Some("a"));
    assert!(location.all());
    assert!(location.has("held/new.txt"));
    assert_eq!(location.review().relative_path, Path::new("deleted"));
}

/// A folder that is gone here may be in one that nobody may read. That is one
/// question, however much is in it. One that the app made again itself is no riddle.
#[test]
fn a_folder_that_may_be_in_an_unread_one_is_asked_about_once() {
    let mut location = Location::new();
    for path in ["gone", "gone/a", "gone/a/b", "gone/other"] {
        location.on_both(path, None);
    }
    assert!(location.all());
    for path in ["gone/other", "gone/a/b", "gone/a", "gone"] {
        location.delete(path);
    }
    assert!(location.all());
    let deleted = location.review();
    assert_eq!(deleted.kind, ReviewKind::LocalDeletion);
    location.cannot_read("closed", LocalIssueKind::NoAccess);
    location.issues[0].is_file = false;
    assert!(location.all());
    let asked = location.state().reviews.into_iter().map(|review| review.id);
    let asked = asked.collect::<Vec<_>>();
    assert_eq!(asked, ["PathConflict:gone", "local-path:closed"]);

    // Somebody chose "Restore local copy". The folders are new ones on the disk.
    let new = |path: &Path| DirectoryIdentity::unix(1, 1_000 + path.as_os_str().len() as u64);
    for path in ["gone", "gone/a", "gone/a/b", "gone/other"] {
        location.on_disk(path, None);
        let at = Path::new(path);
        let mut here = location.here.iter_mut();
        let here = here.find(|entry| entry.relative_path == at).unwrap();
        here.directory_identity = Some(new(at));
    }
    let mut run = location.coordinator.begin_run().unwrap();
    run.record_restored(&deleted, |path| Some(new(path)));
    let state = run.state().clone();
    run.finish_state(state);
    assert!(location.all());
    assert_eq!(location.review().id, "local-path:closed");
}

/// A new folder cannot have its name in Drive while a file that was moved away here
/// still has it there. When that file waits for this folder, only a person can go on.
#[test]
fn a_file_in_a_new_folder_with_its_own_old_name_is_asked_about() {
    // Where each file is now. The last one ends by itself: c is free in Drive.
    let one: &[_] = &[("report", "report/new name")];
    let capitals: &[_] = &[("Report", "report/new name")];
    let circle: &[_] = &[("A", "b/one"), ("B", "a/two")];
    let chain: &[_] = &[("A", "b/one"), ("B", "c/two")];
    for (moved, asks) in [
        (one, true),
        (capitals, true),
        (circle, true),
        (chain, false),
    ] {
        let mut location = Location::new();
        for (file, _) in moved {
            location.on_both(file, Some(file));
        }
        assert!(location.all());
        for (file, _) in moved {
            location.delete(file);
        }
        for (file, to) in moved {
            let (folder, _) = to.split_once('/').unwrap();
            location.on_disk(folder, None);
            let mut here = location.here.iter_mut();
            let here = here.find(|entry| entry.relative_path == Path::new(folder));
            // The names are equally long, and these are two folders.
            here.unwrap().directory_identity =
                Some(DirectoryIdentity::unix(1, folder.as_bytes()[0] as u64));
            location.on_disk(to, Some(file));
        }
        for _ in 0..3 {
            location.all();
        }
        let asked = location.state().reviews;
        if asks {
            let folder = asked.first().expect("a question").clone();
            assert_eq!(folder.kind, ReviewKind::PathConflict);
            assert!(
                folder.summary.contains("Rename the folder"),
                "{}",
                folder.summary
            );
            // Somebody does it.
            let named = folder.summary.split(['\u{201c}', '\u{201d}']).nth(1);
            let named = named.map_or(folder.relative_path.clone(), PathBuf::from);
            for entry in &mut location.here {
                if let Ok(inside) = entry.relative_path.strip_prefix(&named) {
                    let to = Path::new("renamed");
                    entry.relative_path = match inside.as_os_str().is_empty() {
                        true => to.to_path_buf(),
                        false => to.join(inside),
                    };
                }
            }
            for _ in 0..3 {
                location.all();
            }
        }
        assert_eq!(location.state().reviews, [], "{moved:?}");
        assert!(!location.state().work_left, "{moved:?}");
    }
}

/// While a pass runs, another folder can take the path of the one that a step goes
/// into. It may be shared with other people, so nothing goes in there.
#[test]
fn a_step_goes_into_the_folder_of_the_plan_and_not_into_its_path() {
    let mut location = Location::new();
    for folder in ["private", "the shared one"] {
        location.on_both(folder, None);
    }
    assert!(location.all());
    location.on_disk("private/new", Some("new"));
    let new = Path::new("private/new");
    let here = |path: &str| {
        let identity = entry(path, None).directory_identity.unwrap();
        move |_: &Path| Ok(identity)
    };
    let mut run = location.coordinator.begin_run().unwrap();
    let plan = run
        .plan(&location.there, &location.scan(), Utc::now())
        .unwrap();
    run.begin_actions(&plan);
    let target = run.target_folder(new).unwrap();
    let id = target.id_in_drive(new, None, &location.there).unwrap();
    assert_eq!(id.as_deref(), Some("private"));
    target.require_here(new, here("private")).unwrap();
    // Another one has the path now, there and here.
    let swapped = target.require_here(new, here("the shared one"));
    assert!(matches!(swapped, Err(DesktopError::ChangedDuringSync)));
    location.row("private").name = "was private".to_string();
    let gone = target.id_in_drive(new, None, &location.there);
    assert!(matches!(gone, Err(DesktopError::ChangedDuringSync)));
    location.row("the shared one").name = "private".to_string();
    let swapped = target.id_in_drive(new, None, &location.there);
    assert!(matches!(swapped, Err(DesktopError::ChangedDuringSync)));

    // The same for an answer, also when an old version saved no folder for the item.
    let mut known = run.state().baseline.clone();
    let mut file = known["private"].clone();
    (file.remote_id, file.relative_path) = ("file".to_string(), new.to_path_buf());
    for folder in [Some("private".to_string()), None] {
        file.parent_id = folder;
        known.insert("file".to_string(), file.clone());
        let mut item = crate::mirror::folder_may_be_another(new, new);
        item.relative_path = new.to_path_buf();
        let target = TargetFolder::of_reviewed(&item, &known).unwrap();
        target.require_here(new, here("private")).unwrap();
        assert!(target.require_here(new, here("the shared one")).is_err());
    }

    // A folder that this pass has made is known by the ID that Drive gave it.
    location.in_drive("made here", None);
    let made = Path::new("made here/new");
    assert!(run.target_folder(made).is_err());
    let row = location.row("made here").clone();
    run.record_synced(&row, &entry("made here", None));
    let target = run.target_folder(made).unwrap();
    let id = target.id_in_drive(made, None, &location.there).unwrap();
    assert_eq!(id.as_deref(), Some("made here"));
    let top = run.target_folder(Path::new("top")).unwrap();
    assert_eq!(top.id_in_drive(Path::new("top"), None, &[]).unwrap(), None);
}

/// A plan names a reason for everything that waits. If one ever did not, nobody may
/// read "Synced": what differs is told like any other difference.
#[test]
fn what_waits_without_a_reason_is_not_called_synced() {
    let mut location = Location::new();
    location.on_disk("a.txt", Some("a"));
    for pass in 1..=2 {
        let mut run = location.coordinator.begin_run().unwrap();
        let mut plan = run.plan(&[], &location.scan(), Utc::now()).unwrap();
        plan.actions.clear();
        run.items.waiting.add("a.txt".into());
        run.begin_actions(&plan);
        let ended = run.finish_pass(&[], &[], &location.scan(), Utc::now());
        assert!(!ended.unwrap());
        let state = run.state().clone();
        run.finish_state(state);
        assert_ne!(location.coordinator.status(true), SyncStatus::Synced);
        assert_eq!(location.state().last_error.is_some(), pass == 2);
    }
}

/// A folder on another disk, a file that has a second name now: everything else
/// goes on, and after two passes the person reads why this one does not.
#[test]
fn what_is_wrong_with_one_item_here_stops_only_that_item() {
    let mut location = Location::new();
    location.on_disk("a.txt", Some("a"));
    location.on_disk("b.txt", Some("b"));
    let other_disk = |action: &SyncAction| match action.item() == Path::new("a.txt") {
        true => Err(DesktopError::UnsafePath(
            "recovery and selected Drive folders are on different filesystems".to_string(),
        )),
        false => Ok(()),
    };
    assert!(!location.pass(other_disk).unwrap());
    assert_eq!(location.there.len(), 1);
    assert_eq!(location.state().last_error, None);
    assert!(!location.pass(other_disk).unwrap());
    let error = location.state().last_error.unwrap();
    assert!(error.starts_with("“a.txt” is not up to date. "), "{error}");
    assert!(error.contains("is on another disk"), "{error}");
    assert!(location.all());
    assert_eq!(location.state().last_error, None);
}

/// Drive has a new emoji in a name, and this macOS does not know it yet.
#[cfg(unix)]
#[test]
fn a_name_that_this_disk_does_not_take_stops_only_that_item() {
    for code in [libc::EILSEQ, libc::ENAMETOOLONG] {
        let mut location = Location::new();
        location.in_drive("new 🫩.txt", Some("a"));
        location.in_drive("other.txt", Some("b"));
        let refused = |action: &SyncAction| match action.item() == Path::new("other.txt") {
            true => Ok(()),
            false => Err(IoError::from_raw_os_error(code).into()),
        };
        for _ in 0..2 {
            assert!(!location.pass(refused).unwrap());
            assert!(location.has("other.txt"));
        }
        let error = location.state().last_error.unwrap();
        assert_eq!(
            error,
            "“new 🫩.txt” is not up to date. This computer does not accept its name. Rename it in Drive on the web. Everything else keeps syncing."
        );
    }
}

/// A file from Drive that the virus scanner does not let in. The disk is well.
#[cfg(windows)]
#[test]
fn a_file_that_windows_blocks_stops_only_that_file() {
    let mut location = Location::new();
    location.in_drive("a.com", Some("a"));
    location.in_drive("b.txt", Some("b"));
    let blocked = |action: &SyncAction| match action.item() == Path::new("a.com") {
        true => Err(IoError::from_raw_os_error(225).into()),
        false => Ok(()),
    };
    for _ in 0..2 {
        assert!(!location.pass(blocked).unwrap());
        assert!(location.has("b.txt"));
    }
    let error = location.state().last_error.unwrap();
    assert!(error.contains("Windows blocks it as dangerous"), "{error}");
}

/// The copy of a conflict without its question would look like a new file, and
/// go to Drive.
#[test]
fn the_question_is_saved_before_the_copy_is_written() {
    let mut location = Location::new();
    location.on_both("a.txt", Some("old"));
    assert!(location.all());
    location.edit_in_drive("a.txt", "theirs");
    location.on_disk("a.txt", Some("mine"));

    let folder = tempfile::tempdir().unwrap();
    let store = StateStore::new(folder.path().join("state.json"));
    let mut run = location.coordinator.begin_run().unwrap();
    run.save_progress_in(&store);
    let plan = run.plan(&location.there, &location.scan(), Utc::now());
    let plan = plan.unwrap();
    run.begin_actions(&plan);
    let [copy @ SyncAction::WriteRemoteConflictCopy { conflict_path, .. }] = &plan.actions[..]
    else {
        panic!("{:?}", plan.actions)
    };
    assert_eq!(store.load().unwrap().reviews, plan.reviews);

    // A copy that could not be written leaves no question that names it.
    assert!(run.begin_item(copy).unwrap());
    let error = IoError::from(ErrorKind::PermissionDenied);
    run.end_item(Err(error.into()), &location.there).unwrap();
    assert!(run.state().reviews.is_empty());

    // The app was killed after the copy: the next start has one question, and
    // the copy is no new file.
    let copy = conflict_path.to_string_lossy().into_owned();
    location.coordinator = MirrorCoordinator::new(store.load().unwrap());
    location.on_disk(&copy, Some("theirs"));
    assert!(location.all());
    assert!(location.tried.is_empty(), "{:?}", location.tried);
    assert_eq!(location.review().relative_path, *conflict_path);
}

/// Without that save the copy is not written, and the conflict waits.
#[test]
fn a_copy_whose_question_cannot_be_saved_is_not_written() {
    let mut location = Location::new();
    location.on_both("a.txt", Some("old"));
    assert!(location.all());
    location.edit_in_drive("a.txt", "theirs");
    location.on_disk("a.txt", Some("mine"));
    location.in_drive("other.txt", Some("other"));

    // Nothing can be written where a folder has the name of the state.
    let folder = tempfile::tempdir().unwrap();
    let store = StateStore::new(folder.path().join("state.json"));
    std::fs::create_dir_all(store.path().join("in the way")).unwrap();
    location.store = Some(store);
    for pass in 1..=3 {
        assert!(!location.all(), "the conflict is still to be done");
        assert_eq!(location.here.len(), 2, "{:?}", location.here);
        assert!(location.has("other.txt"));
        let state = location.state();
        assert_eq!(state.reviews, [], "it would name a copy that is not here");
        assert_eq!(state.last_error.is_some(), pass > 1, "{pass}");
    }
    let error = location.state().last_error.unwrap();
    assert!(error.contains("“a.txt”"), "{error}");

    std::fs::remove_dir(location.store.as_ref().unwrap().path().join("in the way")).unwrap();
    std::fs::remove_dir(location.store.as_ref().unwrap().path()).unwrap();
    assert!(location.all());
    assert_eq!(location.review().kind, ReviewKind::ContentConflict);
    assert_eq!(location.state().last_error, None);
}

/// Renamed, edited and then unreadable: nobody knows that it is the missing one.
#[test]
fn a_missing_file_may_be_one_that_cannot_be_read() {
    let synced = || {
        let mut location = Location::new();
        location.on_both("a.txt", Some("1"));
        location.on_both("open.docx", Some("text"));
        assert!(location.all());
        location.delete("a.txt");
        location
    };
    // Somebody has to give access, so the question about the other one names it.
    let mut location = synced();
    location.cannot_read("b.txt", LocalIssueKind::NoAccess);
    for _ in 0..2 {
        assert!(location.all());
        let reviews = location.state().reviews;
        let kinds = reviews.iter().map(|review| review.kind.clone());
        let kinds = kinds.collect::<Vec<_>>();
        assert_eq!(kinds, [ReviewKind::PathConflict, ReviewKind::UnsafePath]);
        assert_eq!(reviews[0].relative_path, Path::new("a.txt"));
        assert!(reviews[0].summary.contains("“b.txt”"), "{reviews:?}");
    }
    // Read again, it is another file, and the old one is gone.
    location.issues.clear();
    location.on_disk("b.txt", Some("2222"));
    assert!(location.all());
    assert_eq!(location.review().kind, ReviewKind::LocalDeletion);

    // A file that is only open needs nobody.
    use LocalIssueKind::{Changing, NotRead, Open};
    for kind in [Open, Changing, NotRead] {
        let mut location = synced();
        location.cannot_read("b.txt", kind);
        assert_eq!(location.all(), kind == LocalIssueKind::Open);
        assert_eq!(location.state().reviews, []);
        location.issues.clear();
        location.all();
        assert_eq!(location.review().kind, ReviewKind::LocalDeletion);
        // It was asked before, so another open file does not take it back.
        location.cannot_read("new.docx", kind);
        location.all();
        assert_eq!(location.review().kind, ReviewKind::LocalDeletion);
    }

    // One with another size is not the missing one. A document can be open all day, and
    // the deletion does not wait for it.
    for (kind, size) in [(Open, 9), (NotRead, 9), (Open, 1), (Changing, 9)] {
        let mut location = synced();
        location.cannot_read("new.docx", kind);
        location.issues[0].size_bytes = Some(size);
        location.all();
        let is_asked = !location.state().reviews.is_empty();
        assert_eq!(is_asked, size == 9 && kind != Changing, "{kind:?} {size}");
    }

    // A known one at its own name is no other one, open all day or not.
    for kind in [LocalIssueKind::Open, LocalIssueKind::NoAccess] {
        let mut location = synced();
        location.cannot_read("open.docx", kind);
        assert!(location.all());
        let mut reviews = location.state().reviews.into_iter();
        assert!(reviews.any(|review| review.kind == ReviewKind::LocalDeletion));
    }
}

/// It is about the item, whatever its folders are called.
#[test]
fn a_name_that_cannot_be_here_is_one_question_also_when_its_folder_is_renamed() {
    let mut location = Location::new();
    location.on_both("F", None);
    location.in_drive("F/CON", Some("1"));
    assert!(location.all());
    assert!(location.coordinator.should_notify(true));
    let asked = location.review();
    for name in ["G", "H"] {
        let row = location.row("F");
        (row.name, row.revision) = (name.to_string(), row.revision + 1);
        while !location.all() {}
        let now = location.review();
        assert_eq!(now.relative_path, Path::new(name).join("CON"));
        assert!(now.summary.contains(&format!("“{name}")), "{now:?}");
        assert_eq!(now.id, asked.id);
        assert!(!location.coordinator.should_notify(true), "asked already");
    }
}

/// Condition of an open confirm window: it is about the item at the place that
/// it shows.
#[test]
fn a_question_goes_along_with_its_folder_and_an_old_window_does_not() {
    let mut location = Location::new();
    location.on_both("folder", None);
    location.on_both("folder/a.txt", Some("a"));
    location.on_both("other.txt", Some("other"));
    assert!(location.all());
    location.there.retain(|row| row.id != "folder/a.txt");
    assert!(location.all());
    assert!(location.coordinator.should_notify(true));
    let asked = location.review();
    let window = review_confirmation_fingerprint(&location.state(), &asked).unwrap();

    // What happens elsewhere does not touch it.
    location.edit_in_drive("other.txt", "new");
    assert!(location.all());
    let now = review_confirmation_fingerprint(&location.state(), &asked).unwrap();
    assert_eq!(now, window);

    let row = location.row("folder");
    (row.name, row.revision) = ("renamed".to_string(), 2);
    while !location.all() {
        assert!(!location.coordinator.should_notify(true));
    }
    let moved = location.review();
    assert_eq!(moved.relative_path, Path::new("renamed/a.txt"));
    let place = Path::new("renamed").join("a.txt");
    assert_eq!(moved.id, format!("RemoteDeletion:{}", place.display()));
    assert!(!location.coordinator.should_notify(true), "asked already");
    review_confirmation_fingerprint(&location.state(), &asked).unwrap_err();
    let now = review_confirmation_fingerprint(&location.state(), &moved).unwrap();
    assert_ne!(now, window);
}

/// Nobody has decided yet, so the copy stays the one of the question. Alone, it would
/// go up as a new file.
#[test]
fn a_conflict_stays_open_while_its_file_cannot_be_read() {
    for kind in [LocalIssueKind::NoAccess, LocalIssueKind::Open] {
        let mut location = Location::new();
        location.on_both("a.txt", Some("old"));
        assert!(location.all());
        location.edit_in_drive("a.txt", "theirs");
        location.on_disk("a.txt", Some("mine"));
        assert!(location.all());
        let asked = location.review();
        location.cannot_read("a.txt", kind);
        for _ in 0..3 {
            location.all();
            assert!(location.state().reviews.contains(&asked), "{kind:?}");
            assert_eq!(
                location.there.len(),
                1,
                "{kind:?}: the copy is not uploaded"
            );
        }
        location.issues.clear();
        location.on_disk("a.txt", Some("mine"));
        assert!(location.all());
        assert_eq!(location.review(), asked);
        assert_eq!(location.here.len(), 2, "{kind:?}: there is one copy");
    }
}

/// Every way that the question names, and whatever became of the copy meanwhile.
/// Nobody's version is lost, and the question ends.
#[test]
fn a_conflict_ends_the_way_its_question_says() {
    type Person = fn(&mut Location, copy: &str);
    let copy: [(&str, Person); 5] = [
        ("left alone", |_, _| {}),
        ("deleted", |location, copy| location.delete(copy)),
        ("renamed", |location, copy| {
            location.rename(copy, "read.txt")
        }),
        ("edited", |location, copy| {
            location.on_disk(copy, Some("theirs, edited"))
        }),
        ("moved", |location, copy| {
            location.rename(copy, "other/copy.txt")
        }),
    ];
    let end: [(&str, &str, Person, &[&str]); 3] = [
        (
            "keep both",
            "rename “a.txt”",
            |location, _| location.rename("a.txt", "a mine.txt"),
            &["mine", "theirs"],
        ),
        (
            "keep the one from Drive",
            "delete “a.txt”",
            |location, _| location.delete("a.txt"),
            &["theirs"],
        ),
        (
            "keep mine",
            "copy yours over it",
            |location, _| {
                location.delete("a.txt");
                while !location.all() {}
                assert_eq!(location.body("a.txt").as_deref(), Some("theirs"));
                location.on_disk("a.txt", Some("mine"));
            },
            &["mine"],
        ),
    ];
    for (became, change_copy) in copy {
        for (way, says, person, kept) in end {
            let mut location = Location::new();
            location.on_both("a.txt", Some("old"));
            location.on_both("other", None);
            assert!(location.all());
            location.edit_in_drive("a.txt", "theirs");
            location.on_disk("a.txt", Some("mine"));
            assert!(location.all());
            let asked = location.review();
            let copy = asked.relative_path.to_string_lossy().into_owned();
            assert!(asked.summary.contains(says), "{}", asked.summary);
            assert!(asked.summary.contains(&copy), "{}", asked.summary);
            assert_eq!(location.body(&copy).as_deref(), Some("theirs"));

            // The copy is not the question, so nothing is taken for an answer.
            change_copy(&mut location, &copy);
            for _ in 0..3 {
                location.all();
            }
            assert_eq!(location.review(), asked, "{became}");
            assert_eq!(
                location.row("a.txt").content_hash.as_deref(),
                Some("theirs")
            );
            assert_eq!(location.body("a.txt").as_deref(), Some("mine"));

            person(&mut location, &copy);
            for _ in 0..3 {
                location.all();
            }
            let context = format!("{way}, copy {became}: {:?}", location.here);
            assert_eq!(location.state().reviews, [], "{context}");
            assert_eq!(location.state().last_error, None, "{context}");
            for body in kept {
                let mut there = location.there.iter();
                let there = there.any(|row| row.content_hash.as_deref() == Some(*body));
                let mut here = location.here.iter();
                let here = here.any(|entry| entry.content_hash.as_deref() == Some(*body));
                assert!(there && here, "{body}: {context}");
            }
        }
    }
}

#[test]
fn an_open_conflict_in_a_folder_that_moves_keeps_its_one_copy() {
    let mut location = Location::new();
    location.on_both("folder", None);
    location.on_both("folder/a.txt", Some("old"));
    assert!(location.all());
    location.edit_in_drive("folder/a.txt", "theirs");
    location.on_disk("folder/a.txt", Some("mine"));
    assert!(location.all());
    assert!(location.coordinator.should_notify(true));
    let copy = location.review().relative_path;
    let copy = Path::new("renamed").join(copy.file_name().unwrap());

    let row = location.row("folder");
    (row.name, row.revision) = ("renamed".to_string(), 2);
    for _ in 0..4 {
        location.all();
        assert!(!location.coordinator.should_notify(true));
    }
    let asked = location.review();
    let place = Path::new("renamed").join("a.txt");
    assert_eq!(asked.id, format!("ContentConflict:{}", place.display()));
    assert_eq!(asked.relative_path, copy);
    assert_eq!(location.there.len(), 2, "the copy is not uploaded");
    assert_eq!(location.here.len(), 3, "{:?}", location.here);
}
