//! What the app itself put here is never taken for somebody else's, also when it was
//! killed before it could save that. See `coordinator/exchange.rs`.

use super::{items::Location, *};
use crate::{ReviewKind, SyncAction};

/// A pass that is killed after so many steps, when the next one has begun. The app saves
/// only now and then, so nothing is left but what had to be saved before a step.
fn killed_after(location: &mut Location, steps: usize) {
    let coordinator = location.coordinator.clone();
    let mut run = coordinator.begin_run().unwrap();
    let there = location.there.clone();
    let plan = run.plan(&there, &location.scan(), Utc::now()).unwrap();
    run.begin_actions(&plan);
    let mut budget = crate::SyncCycleBudget::new(location.room);
    run.keep_to_budget(&plan, &there, &mut budget).unwrap();
    assert!(plan.actions.len() >= steps, "{:?}", plan.actions);
    for action in &plan.actions[..steps] {
        assert!(run.begin_item(action).unwrap());
        location.carry_out(&mut run, &there, action);
        run.end_item(Ok(None), &there).unwrap();
    }
    if let Some(next) = plan.actions.get(steps) {
        run.begin_item(next).unwrap();
    }
    let saved = run.saved_at_once.clone();
    let saved = saved.unwrap_or_else(|| location.state());
    location.coordinator = MirrorCoordinator::new(saved);
}

/// Every pass until nothing is left to do. Nobody is asked at any time.
fn settles_without_a_question(location: &mut Location) {
    for _ in 0..5 {
        let done = location.all();
        assert_eq!(location.state().reviews, []);
        if done {
            assert_eq!(location.state().unfinished_exchanges, []);
            return;
        }
    }
    panic!("never settles");
}

/// A folder with two files, new in Drive.
fn new_in_drive() -> Location {
    let mut location = Location::new();
    location.in_drive("in", None);
    location.in_drive("in/a", Some("first"));
    location.in_drive("in/b", Some("first of b"));
    location
}

fn rename_folder_here(location: &mut Location, from: &str, to: &str) {
    for entry in &mut location.here {
        if let Ok(tail) = entry.relative_path.strip_prefix(from) {
            entry.relative_path = match tail.as_os_str().is_empty() {
                true => to.into(),
                false => std::path::Path::new(to).join(tail),
            };
        }
    }
}

/// The finding: new files came, the app was killed, and by the next start Drive had a newer
/// version of one. The app asked whose file that is. The same when Drive or a person has
/// renamed the new folder by then.
#[test]
fn a_new_file_that_changed_in_drive_after_a_kill_is_no_stranger() {
    for renames in ["nobody", "Drive", "a person"] {
        for steps in 0..=3 {
            let mut location = new_in_drive();
            killed_after(&mut location, steps);
            location.edit_in_drive("in/a", "second");
            match renames {
                "Drive" => {
                    let row = location.row("in");
                    (row.name, row.revision) = ("other".to_string(), 2);
                }
                // An empty folder is any folder, and Drive has one of the old name.
                "a person" if steps > 1 => rename_folder_here(&mut location, "in", "other"),
                _ => {}
            }
            settles_without_a_question(&mut location);
            let folder = match renames {
                "nobody" => "in",
                "a person" if steps < 2 => "in",
                _ => "other",
            };
            let body = |name: &str| location.body(&format!("{folder}/{name}")).unwrap();
            let bodies = [body("a"), body("b")];
            assert_eq!(bodies, ["second", "first of b"], "{renames} {steps}");
            assert_eq!((location.here.len(), location.there.len()), (3, 3));
        }
    }
}

/// Somebody has edited the file that came. That is a conflict as always, and the edit stays.
#[test]
fn an_edit_of_a_new_file_after_a_kill_is_asked_about() {
    let mut location = new_in_drive();
    killed_after(&mut location, 3);
    location.edit_in_drive("in/a", "second");
    location.on_disk("in/a", Some("mine"));
    assert!(location.all());
    assert_eq!(location.review().kind, ReviewKind::PathConflict);
    assert_eq!(location.body("in/a").as_deref(), Some("mine"));
    assert_eq!(location.row("in/a").content_hash.as_deref(), Some("second"));
}

/// The app followed a new name in Drive, and was killed. Then somebody deletes the item in
/// Drive. A person who had renamed it here would want to keep it, the app does not.
#[test]
fn what_the_app_moved_before_a_kill_does_not_come_back_to_drive() {
    for (id, folder) in [("in/a", false), ("in", true)] {
        let mut location = new_in_drive();
        assert!(location.all());
        let row = location.row(id);
        (row.name, row.revision) = ("other".to_string(), 2);
        killed_after(&mut location, 1);
        location
            .there
            .retain(|row| !(row.id == id || folder && row.id.starts_with("in/")));
        let left = location.there.len();
        assert!(location.all());
        assert_eq!(location.review().kind, ReviewKind::RemoteDeletion);
        assert_eq!(location.there.len(), left, "{id} went up again");
    }
}

/// A new name and a new version are two steps, and the second one is still on its way when
/// the first is noted.
#[test]
fn a_new_name_and_a_new_version_are_both_the_work_of_the_app() {
    for steps in 0..=2 {
        let mut location = new_in_drive();
        assert!(location.all());
        location.row("in/a").name = "c".to_string();
        location.edit_in_drive("in/a", "second");
        killed_after(&mut location, steps);
        location.edit_in_drive("in/a", "third");
        settles_without_a_question(&mut location);
        assert_eq!(location.body("in/c").as_deref(), Some("third"), "{steps}");
        assert_eq!((location.here.len(), location.there.len()), (3, 3));
    }
}

/// A person has moved a file to the place of another one, which has left it, and Drive has
/// a new version of the first. There the names count, so nothing is fetched to that place,
/// and a kill at any step changes nothing.
#[test]
fn a_new_version_never_goes_to_the_place_of_another_file() {
    for steps in 0..=2 {
        let mut location = new_in_drive();
        assert!(location.all());
        location.rename("in/b", "in/away");
        location.rename("in/a", "in/b");
        location.edit_in_drive("in/a", "second");
        killed_after(&mut location, steps);
        settles_without_a_question(&mut location);
        for (name, expected) in [("a", "second"), ("b", "first"), ("away", "first of b")] {
            let here = location.body(&format!("in/{name}"));
            assert_eq!(here.as_deref(), Some(expected), "{name} {steps}");
            let there = location.there.iter().find(|row| row.name == name);
            let there = there.and_then(|row| row.content_hash.as_deref());
            assert_eq!(there, Some(expected), "{name} {steps}");
        }
        assert_eq!((location.here.len(), location.there.len()), (4, 4));
    }
}

/// The app was killed before it had made the folder, and a person made one of that name.
/// When the one in Drive has another name by then, nobody has put these files into it. Also
/// when Word has the file open, so that nobody can say what is in the folder.
#[test]
fn a_folder_that_a_person_made_first_is_not_the_one_in_drive() {
    for is_open in [false, true] {
        let mut location = new_in_drive();
        killed_after(&mut location, 0);
        location.on_disk("in", None);
        match is_open {
            true => location.cannot_read("in/private", crate::LocalIssueKind::Open),
            false => location.on_disk("in/private", Some("mine")),
        }
        let row = location.row("in");
        (row.name, row.revision) = ("for everybody".to_string(), 2);
        let coordinator = location.coordinator.clone();
        let mut run = coordinator.begin_run().unwrap();
        let plan = run.plan(&location.there, &location.scan(), Utc::now());
        let steps = plan.unwrap().actions.into_iter();
        let steps = steps.map(|action| match action {
            SyncAction::EnsureLocalDirectory { relative_path, .. }
            | SyncAction::Download { relative_path, .. } => format!("bring {relative_path:?}"),
            SyncAction::UploadNew { relative_path, .. } => format!("send {relative_path:?}"),
            other => panic!("{other:?}"),
        });
        let steps = steps.collect::<Vec<_>>();
        assert!(steps.contains(&"bring \"for everybody\"".to_string()));
        assert!(steps.contains(&"send \"in\"".to_string()), "{steps:?}");
        assert_eq!(run.state().baseline.len(), 0, "{is_open}");
    }
}

/// A backup program holds the state of the app for a moment, so a new folder cannot be
/// saved. Were a file put into it all the same, nobody would know after a kill whose it is.
#[test]
fn nothing_goes_into_a_new_folder_that_could_not_be_saved() {
    let mut location = new_in_drive();
    location.in_drive("other.txt", Some("other"));
    let data = tempfile::tempdir().unwrap();
    let state = data.path().join("state.json");
    // Nothing can be written where a folder has the name of the state.
    std::fs::create_dir_all(state.join("in the way")).unwrap();
    location.store = Some(StateStore::new(state.clone()));
    assert!(!location.all());
    let here = ["in", "in/a", "in/b", "other.txt"].map(|path| location.has(path));
    assert_eq!(here, [true, false, false, true]);
    assert_eq!(location.state().last_error, None, "once is no alarm");

    std::fs::remove_dir_all(state).unwrap();
    assert!(location.all());
    assert_eq!(location.body("in/b").as_deref(), Some("first of b"));
    assert_eq!(location.state().last_error, None);
}

/// Only what this pass has room for is about to come. And a version that does not know
/// these records may open the state: it would only ask too much.
#[test]
fn only_what_fits_into_the_pass_is_saved_before_it() {
    let mut location = new_in_drive();
    location.room.max_downloads = 1;
    killed_after(&mut location, 0);
    let saved = location.state().unfinished_exchanges.into_iter();
    let saved = saved.map(|saved| saved.arriving.remote_id);
    assert_eq!(saved.collect::<Vec<_>>(), ["in", "in/a"]);

    let folder = tempfile::tempdir().unwrap();
    let store = StateStore::new(folder.path().join("state.json"));
    store.save(&location.state()).unwrap();
    let text = std::fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("\"schema_version\": 7"));
    assert_eq!(store.load().unwrap(), location.state());
}

/// While the records of the last start are looked through, each of them is still on the
/// disk: the app can be killed again.
#[test]
fn a_second_kill_finds_the_same_records() {
    let mut location = new_in_drive();
    killed_after(&mut location, 3);
    let folder = tempfile::tempdir().unwrap();
    let store = StateStore::new(folder.path().join("state.json"));
    let state = location.state();
    assert!(!state.unfinished_exchanges.is_empty());
    store.save(&state).unwrap();
    let coordinator = MirrorCoordinator::new(state);
    let mut run = coordinator.begin_run().unwrap();
    run.save_progress_in(&store);
    let plan = run.plan(&location.there, &location.scan(), Utc::now());
    assert_eq!(plan.unwrap().actions, Vec::<SyncAction>::new());
    let known = run.state().baseline.len();
    assert_eq!(known, 3);
    drop(run);
    location.coordinator = MirrorCoordinator::new(store.load().unwrap());
    location.edit_in_drive("in/b", "second");
    settles_without_a_question(&mut location);
}
