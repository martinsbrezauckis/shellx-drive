//! Two files that take each other's names in Drive, and an app that is stopped while
//! one of them is written over the other one. See `coordinator/exchange.rs`.

use std::path::Path;

use chrono::Utc;

use super::{items::Location, *};
use crate::{DirectoryIdentity, LocalIssueKind, ReviewKind, SyncAction, UnfinishedExchange};

/// "a" and "b" in one folder were synced and then took each other's names. The first
/// of the two downloads has begun, and its body has or has not arrived.
struct Stopped {
    location: Location,
    _folder: tempfile::TempDir,
    store: StateStore,
    /// The place that is written over, and whose body goes there.
    place: String,
    arriving: String,
    replaced: String,
}

fn stopped(arrived: bool) -> Stopped {
    let mut location = Location::new();
    location.on_both("in", None);
    location.on_both("in/a", Some("body of a"));
    location.on_both("in/b", Some("body of b"));
    let folder = tempfile::tempdir().unwrap();
    let store = StateStore::new(folder.path().join("state.json"));
    location.store = Some(StateStore::new(store.path()));
    assert!(location.all());
    for (id, name) in [("in/a", "b"), ("in/b", "a")] {
        let row = location.row(id);
        (row.name, row.revision) = (name.to_string(), 2);
    }

    let coordinator = location.coordinator.clone();
    let mut run = coordinator.begin_run().unwrap();
    run.save_progress_in(&store);
    let plan = run
        .plan(&location.there, &location.scan(), Utc::now())
        .unwrap();
    run.begin_actions(&plan);
    let [first, _] = &plan.actions[..] else {
        panic!("{:?}", plan.actions)
    };
    let SyncAction::Download { remote_id, .. } = first else {
        panic!("{first:?}")
    };
    assert!(run.begin_item(first).unwrap());
    // Both are saved already, and not one byte of a file is written.
    let mut saved = store.load().unwrap().unfinished_exchanges;
    assert_eq!(saved.len(), 2);
    saved.retain(|saved| saved.arriving.remote_id == *remote_id);
    // The names of the items here, also where a path has another separator.
    let place = first.item().to_string_lossy().replace('\\', "/");
    let replaced = saved[0].replaced_id.clone().unwrap();
    assert_eq!(
        (replaced.as_str(), &saved[0].arriving.relative_path),
        (place.as_str(), &first.item().to_path_buf())
    );
    let arriving = remote_id.clone();
    drop(run);
    if arrived {
        let body = location.row(&arriving).content_hash.clone();
        location.on_disk(&place, body.as_deref());
    }
    // The app starts again.
    location.coordinator = MirrorCoordinator::new(store.load().unwrap());
    Stopped {
        location,
        _folder: folder,
        store,
        place,
        arriving,
        replaced,
    }
}

impl Stopped {
    fn left(&self) -> Vec<UnfinishedExchange> {
        self.location.state().unfinished_exchanges
    }

    /// What the next pass would do. Nothing is carried out.
    fn next_plan(&self) -> (crate::ReconcilePlan, DesktopState) {
        let coordinator = MirrorCoordinator::new(self.location.state());
        let mut run = coordinator.begin_run().unwrap();
        let (there, here) = (&self.location.there, self.location.scan());
        let plan = run.plan(there, &here, Utc::now()).unwrap();
        (plan, run.state().clone())
    }

    /// The item that lost its place is renamed in Drive, and the other one edited.
    fn drive_goes_on(&mut self) {
        let (replaced, arriving) = (self.replaced.clone(), self.arriving.clone());
        let row = self.location.row(&replaced);
        (row.name, row.revision) = ("c".to_string(), 3);
        self.location.edit_in_drive(&arriving, "a newer body");
    }

    fn body_there(&mut self, id: &str) -> Option<String> {
        self.location.row(id).content_hash.clone()
    }
}

#[test]
fn a_body_that_arrived_is_no_edit_of_the_file_that_was_there() {
    let mut it = stopped(true);
    it.drive_goes_on();
    let replaced = it.replaced.clone();
    let before = it.body_there(&replaced);
    assert!(it.location.all());
    assert_eq!(it.body_there(&replaced), before);
    assert_eq!(it.location.body("in/c"), before);
    let place = it.place.clone();
    assert_eq!(it.location.body(&place).as_deref(), Some("a newer body"));
    // The old place of the file that arrived went along with the one that belonged there
    // by then, so nothing goes up.
    assert_eq!(it.location.there.len(), 3);
    assert_eq!(it.location.here.len(), 3);
    // The record went together with the state that has the result.
    assert_eq!(it.left(), []);
    assert_eq!(it.store.load().unwrap().unfinished_exchanges, []);
}

/// Files that took each other's names in Drive, and a pass that did only `steps` of
/// the downloads. When it was `killed`, the last of them could not be noted.
fn cut_off(files: usize, steps: usize, killed: bool) -> (Location, tempfile::TempDir) {
    let names = &["a", "b", "c"][..files];
    let mut location = Location::new();
    location.on_both("in", None);
    for name in names {
        location.on_both(&format!("in/{name}"), Some(&format!("body of {name}")));
    }
    let folder = tempfile::tempdir().unwrap();
    location.store = Some(StateStore::new(folder.path().join("state.json")));
    assert!(location.all());
    for (at, name) in names.iter().enumerate() {
        let row = location.row(&format!("in/{name}"));
        (row.name, row.revision) = (names[(at + 1) % files].to_string(), 2);
    }
    let store = StateStore::new(folder.path().join("state.json"));
    let coordinator = location.coordinator.clone();
    let mut run = coordinator.begin_run().unwrap();
    run.save_progress_in(&store);
    let there = location.there.clone();
    let plan = run.plan(&there, &location.scan(), Utc::now()).unwrap();
    run.begin_actions(&plan);
    assert_eq!(plan.actions.len(), files);
    for (at, action) in plan.actions.iter().enumerate().take(steps) {
        assert!(run.begin_item(action).unwrap());
        if killed && at + 1 == steps {
            let mut rows = there.iter();
            let row = rows.find(|row| Some(row.id.as_str()) == action.remote_id());
            let body = row.unwrap().content_hash.as_deref();
            location.on_disk(&action.item().to_string_lossy(), body);
        } else {
            location.carry_out(&mut run, &there, action);
            run.end_item(Ok(None), &there).unwrap();
        }
    }
    drop(run);
    location.coordinator = MirrorCoordinator::new(store.load().unwrap());
    (location, folder)
}

/// The old place of a file that has arrived still has its body. Drive has that one, so
/// the file that belongs there takes the place without a question, also when Drive has
/// given it yet another name by then.
#[test]
fn the_next_pass_goes_on_with_the_exchange() {
    for files in [2, 3] {
        for steps in 0..=files {
            for killed in [false, true] {
                for renamed in [false, true] {
                    let case = format!("{files} {steps} {killed} {renamed}");
                    let (mut location, _folder) = cut_off(files, steps, killed);
                    if renamed {
                        // It belongs to "in/a", which the first step has left.
                        let last = ["in/b", "in/c"][files - 2];
                        let row = location.row(last);
                        assert_eq!(row.name, "a");
                        (row.name, row.revision) = ("z".to_string(), 3);
                    }
                    let there = location.there.clone();
                    for _ in 0..3 {
                        assert!(location.all(), "{case}");
                        assert_eq!(location.state().reviews, [], "{case}");
                    }
                    assert_eq!(location.there, there, "{case}: nothing goes up");
                    assert_eq!(location.here.len(), files + 1, "{case}");
                    for row in there.iter().filter(|row| row.parent_id.is_some()) {
                        let place = format!("in/{}", row.name);
                        assert_eq!(location.body(&place), row.content_hash, "{case}: {place}");
                    }
                    assert_eq!(location.state().unfinished_exchanges, [], "{case}");
                }
            }
        }
    }
}

/// On Windows a file that is open keeps its place. The other one has arrived by then.
#[test]
fn an_open_file_only_delays_the_exchange() {
    let (mut location, _folder) = cut_off(2, 0, false);
    let is_open = |action: &SyncAction| match action.item() == Path::new("in/a") {
        true => Err(DesktopError::InUse("in/a".into())),
        false => Ok(()),
    };
    let there = location.there.clone();
    assert!(location.pass(is_open).unwrap());
    let body = location.body("in/a").unwrap();
    location.cannot_read("in/a", LocalIssueKind::Open);
    for _ in 0..2 {
        assert!(location.all());
        assert_eq!(location.state().reviews, []);
        let open = location.coordinator.view_snapshot().open_files;
        assert_eq!(open.into_values().next().unwrap(), [Path::new("in/a")]);
    }
    location.issues.clear();
    location.on_disk("in/a", Some(&body));
    assert!(location.all());
    assert_eq!(location.state().reviews, []);
    let bodies = ["in/a", "in/b"].map(|path| location.body(path).unwrap());
    assert_eq!(bodies, ["body of b", "body of a"]);
    assert_eq!(location.there, there);
    assert_eq!(location.state().unfinished_exchanges, []);
}

/// The old body is no version of the file that belongs at its place. When a person takes
/// it somewhere else, that file does not go along.
#[test]
fn what_an_exchange_left_behind_is_a_file_like_any_other_when_it_moves() {
    let (mut location, _folder) = cut_off(2, 1, false);
    let there = location.there.clone();
    let is_open = |_: &SyncAction| Err(DesktopError::InUse("in/a".into()));
    assert!(location.pass(is_open).unwrap());
    location.rename("in/a", "in/mine");
    for _ in 0..3 {
        assert!(location.all());
        assert_eq!(location.state().reviews, []);
    }
    let bodies = ["in/a", "in/b", "in/mine"].map(|path| location.body(path).unwrap());
    assert_eq!(bodies, ["body of b", "body of a", "body of a"]);
    let [before @ .., new] = &location.there[..] else {
        panic!("{:?}", location.there)
    };
    assert_eq!(before, there);
    assert_eq!(new.name, "mine");
}

#[test]
fn a_step_that_was_not_done_leaves_no_trace() {
    let it = stopped(false);
    let (plan, state) = it.next_plan();
    assert_eq!(state.unfinished_exchanges, []);
    assert_eq!(state.baseline, it.location.state().baseline);
    assert_eq!(plan.actions.len(), 2);
}

/// Somebody has edited the file since. Nobody knows which of the two bodies that was.
#[test]
fn an_edit_of_unknown_origin_goes_up_over_no_item() {
    for arrived in [true, false] {
        let mut it = stopped(arrived);
        let place = it.place.clone();
        it.location.on_disk(&place, Some("edited since"));
        it.drive_goes_on();
        let (plan, _) = it.next_plan();
        for action in &plan.actions {
            let over = matches!(action, SyncAction::UploadExisting { .. });
            assert!(!over, "{action:?}");
        }
        let ids = [it.arriving.clone(), it.replaced.clone()];
        let bodies = ids.each_ref().map(|id| it.body_there(id));
        for _ in 0..3 {
            it.location.all();
        }
        assert_eq!(ids.each_ref().map(|id| it.body_there(id)), bodies);
        assert_eq!(it.location.body(&place).as_deref(), Some("edited since"));
        assert_eq!(it.left(), []);
    }
}

/// Only the place and its folder tell. The same body elsewhere may be a copy.
#[test]
fn the_folder_is_followed_and_a_copy_elsewhere_proves_nothing() {
    let mut it = stopped(true);
    for entry in &mut it.location.here {
        let tail = entry
            .relative_path
            .strip_prefix("in")
            .unwrap()
            .to_path_buf();
        entry.relative_path = match tail.as_os_str().is_empty() {
            true => "renamed".into(),
            false => Path::new("renamed").join(tail),
        };
    }
    let (_, state) = it.next_plan();
    // The folder keeps its old name in the state until Drive has the new one.
    let known = &state.baseline[&it.arriving];
    assert_eq!(known.relative_path, Path::new(&it.place));
    assert_eq!(state.unfinished_exchanges, []);

    let mut it = stopped(true);
    let body = it.location.body(&it.place).unwrap();
    let place = it.place.clone();
    it.location.delete(&place);
    it.location.on_disk("copy", Some(&body));
    let (_, state) = it.next_plan();
    assert!(!state.baseline.contains_key(&it.replaced));
    let known = &state.baseline[&it.arriving];
    assert_eq!(known.relative_path, Path::new(&it.arriving));
}

#[test]
fn while_the_place_cannot_be_read_the_record_stays() {
    let mut it = stopped(true);
    let place = it.place.clone();
    it.location.cannot_read(&place, LocalIssueKind::Open);
    for _ in 0..2 {
        it.location.all();
        assert_eq!(it.left().len(), 1);
    }
    let body = it.body_there(&it.arriving.clone());
    it.location.issues.clear();
    it.location.on_disk(&place, body.as_deref());
    it.drive_goes_on();
    assert!(it.location.all());
    assert_eq!(it.left(), []);
    let replaced = it.replaced.clone();
    assert_eq!(it.location.body("in/c"), it.body_there(&replaced));
}

/// Without the record the step does not begin, and the rest of the pass goes on.
#[test]
fn a_step_that_cannot_be_saved_does_not_begin() {
    let mut it = stopped(false);
    let nowhere = it.store.path().join("a file is no folder/state.json");
    it.location.store = Some(StateStore::new(nowhere));
    it.location.on_disk("new", Some("new"));
    for pass in 1..=2 {
        assert!(!it.location.all());
        assert_eq!(
            it.location.body(&it.place).as_deref(),
            Some(format!("body of {}", &it.place[3..]).as_str())
        );
        assert!(it.location.there.iter().any(|row| row.name == "new"));
        let error = it.location.state().last_error;
        assert_eq!(error.is_some(), pass == 2, "{error:?}");
        if let Some(error) = error {
            assert!(
                error.starts_with("The app cannot write to its own"),
                "{error}"
            );
        }
    }
    it.location.store = Some(StateStore::new(it.store.path()));
    assert!(it.location.all());
    assert_eq!(it.location.state().last_error, None);
}

/// Up to 0.1.17 nobody knows this record, and such a version would leave it out when
/// it saves. It opens the numbers 1 to 7 and leaves a file with another one alone. Any
/// state without a record it can open.
#[test]
fn an_older_version_does_not_open_a_state_with_a_record() {
    let it = stopped(true);
    let number = || {
        let saved = std::fs::read(it.store.path()).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        let has_record = saved.get("unfinished_exchanges").is_some();
        (saved["schema_version"].as_u64().unwrap(), has_record)
    };
    assert_eq!(number(), (8, true));
    let mut state = it.store.load().unwrap();
    assert_eq!(state.schema_version, 7, "the number is only for the file");
    it.store.save(&state).unwrap();
    assert_eq!(number(), (8, true));
    state.unfinished_exchanges.clear();
    it.store.save(&state).unwrap();
    assert_eq!(number(), (7, false));
    // Nothing writes it, and it would open.
    let saved = std::fs::read_to_string(it.store.path()).unwrap();
    let new = saved.replace("\"schema_version\": 7", "\"schema_version\": 8");
    assert_ne!(new, saved);
    std::fs::write(it.store.path(), new).unwrap();
    assert_eq!(it.store.load().unwrap(), state);
    it.store.save(&state).unwrap();
    assert_eq!(number(), (7, false));
}

/// The file that is still to come is noted with the old body of the other one, and only
/// this version knows what that means. An older one would take the body for a version of
/// that file when somebody moves it. So the number stays until the file has arrived,
/// also while the app shows another location.
#[test]
fn an_older_version_does_not_open_a_state_with_half_an_exchange() {
    let (mut location, folder) = cut_off(2, 1, false);
    let store = StateStore::new(folder.path().join("state.json"));
    let number = || {
        let saved = std::fs::read(store.path()).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        saved["schema_version"].as_u64().unwrap()
    };
    let is_open = |_: &SyncAction| Err(DesktopError::InUse("in/a".into()));
    assert!(location.pass(is_open).unwrap());
    let state = store.load().unwrap();
    assert_eq!(state.unfinished_exchanges, []);
    assert!(state.baseline.values().any(|known| known.revision == 0));
    assert_eq!(number(), 8);

    let mut elsewhere = state.clone();
    let mut other = state.pair.clone().unwrap();
    other.workspace_id = "another one".to_string();
    other.local_root = folder.path().join("another one");
    elsewhere.configure_pair(other).unwrap();
    assert!(elsewhere.baseline.is_empty());
    store.save(&elsewhere).unwrap();
    assert_eq!(number(), 8);
    assert_eq!(store.load().unwrap(), elsewhere);

    // Now the file arrives.
    assert!(location.all());
    let state = store.load().unwrap();
    assert!(state.baseline.values().all(|known| known.revision > 0));
    assert_eq!(number(), 7);
}

/// Whatever is known of the item by now is newer than the record.
#[test]
fn a_newer_state_of_the_item_ends_the_record() {
    let it = stopped(true);
    let mut state = it.location.state();
    let place = std::path::PathBuf::from(&it.place);
    let mut known = state.baseline[&it.arriving].clone();
    (known.relative_path, known.revision) = (place.clone(), 7);
    state.baseline.remove(&it.replaced);
    state.baseline.insert(it.arriving.clone(), known);
    let coordinator = MirrorCoordinator::new(state);
    let mut run = coordinator.begin_run().unwrap();
    let here = it.location.scan();
    run.plan(&it.location.there, &here, Utc::now()).unwrap();
    assert_eq!(run.state().unfinished_exchanges, []);
}

/// A location that is removed takes its records along.
#[test]
fn a_removed_location_leaves_no_record() {
    let it = stopped(true);
    let mut state = it.location.state();
    let other = UnfinishedExchange {
        location: "another one".to_string(),
        folder: Some(DirectoryIdentity::unix(1, 1)),
        ..state.unfinished_exchanges[0].clone()
    };
    state.unfinished_exchanges.push(other.clone());
    let id = crate::sync_pair_id(state.pair.as_ref().unwrap());
    state.remove_pair(&id).unwrap();
    assert_eq!(state.unfinished_exchanges, [other]);
}

/// A new version of one file arrived, and the app was stopped before it was noted. By
/// then Drive has yet another version. Nobody has changed anything here, so nobody is
/// asked. The same when a folder around it is renamed here meanwhile.
#[test]
fn a_new_version_that_arrived_is_no_edit() {
    for (arrived, renamed) in [(true, false), (true, true), (false, false)] {
        let mut location = Location::new();
        location.on_both("in", None);
        for name in ["in/a", "in/b", "in/c"] {
            location.on_both(name, Some("first"));
        }
        let folder = tempfile::tempdir().unwrap();
        let store = StateStore::new(folder.path().join("state.json"));
        location.store = Some(StateStore::new(store.path()));
        assert!(location.all());
        for name in ["in/a", "in/b"] {
            location.edit_in_drive(name, "second");
        }

        let coordinator = location.coordinator.clone();
        let mut run = coordinator.begin_run().unwrap();
        run.save_progress_in(&store);
        let plan = run
            .plan(&location.there, &location.scan(), Utc::now())
            .unwrap();
        run.begin_actions(&plan);
        assert!(run.begin_item(&plan.actions[0]).unwrap());
        // One save for both, before the first of them.
        assert_eq!(store.load().unwrap().unfinished_exchanges.len(), 2);
        drop(run);
        // An older version may open this state: it would only ask too much.
        let saved = std::fs::read_to_string(store.path()).unwrap();
        assert!(saved.contains("\"schema_version\": 7"));
        if arrived {
            location.on_disk("in/a", Some("second"));
        }
        if renamed {
            for entry in &mut location.here {
                let tail = entry.relative_path.strip_prefix("in").unwrap();
                entry.relative_path = match tail.as_os_str().is_empty() {
                    true => "renamed".into(),
                    false => Path::new("renamed").join(tail),
                };
            }
        }
        location.edit_in_drive("in/a", "third");
        location.coordinator = MirrorCoordinator::new(store.load().unwrap());
        for _ in 0..3 {
            location.all();
            assert_eq!(location.state().reviews, [], "{arrived} {renamed}");
        }
        assert!(location.all());
        let folder = if renamed { "renamed" } else { "in" };
        let body = |name: &str| location.body(&format!("{folder}/{name}")).unwrap();
        assert_eq!(
            [body("a"), body("b"), body("c")],
            ["third", "second", "first"]
        );
        assert_eq!(location.here.len(), 4);
        assert_eq!(location.state().unfinished_exchanges, []);
        assert_eq!(store.load().unwrap().unfinished_exchanges, []);
    }
}

/// An edit of the new version, or of the old one, is an edit as always.
#[test]
fn an_edit_after_a_stopped_replacement_is_asked_about() {
    let mut location = Location::new();
    location.on_both("a", Some("first"));
    let folder = tempfile::tempdir().unwrap();
    let store = StateStore::new(folder.path().join("state.json"));
    location.store = Some(StateStore::new(store.path()));
    assert!(location.all());
    location.edit_in_drive("a", "second");
    let coordinator = location.coordinator.clone();
    let mut run = coordinator.begin_run().unwrap();
    run.save_progress_in(&store);
    let plan = run
        .plan(&location.there, &location.scan(), Utc::now())
        .unwrap();
    run.begin_actions(&plan);
    assert!(run.begin_item(&plan.actions[0]).unwrap());
    drop(run);
    location.on_disk("a", Some("mine"));
    location.coordinator = MirrorCoordinator::new(store.load().unwrap());
    assert!(location.all());
    assert_eq!(location.review().kind, ReviewKind::ContentConflict);
    assert_eq!(location.body("a").as_deref(), Some("mine"));
}
