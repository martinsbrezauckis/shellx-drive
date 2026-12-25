//! What the app knows of the files of a location belongs to that location in that
//! folder, and goes with it.

use std::path::{Path, PathBuf};

use super::{items::Location, *};
use crate::{
    inspect_local_tree_with_budget,
    known_files::{FileStamp, KnownFiles},
    LocalIssueKind, ReadBudget, SyncPair, SyncStatus,
};

fn pair(workspace: &str, folder: &str) -> SyncPair {
    SyncPair {
        server_url: "https://drive.example".into(),
        account_email: "owner@example.test".into(),
        workspace_id: workspace.into(),
        workspace_name: workspace.into(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: PathBuf::from(folder),
        local_root_identity: None,
    }
}

fn state(pairs: &[SyncPair]) -> DesktopState {
    let mut state = DesktopState::default();
    for pair in pairs {
        state.configure_pair(pair.clone()).unwrap();
    }
    state
}

fn see_a_file(known: &KnownFiles) {
    known.begin(FileStamp {
        id: (1, [1; 16]),
        size: 1,
        written: 1,
        changed: 1,
        journal: 0,
    });
}

fn known(coordinator: &MirrorCoordinator, pair: &SyncPair) -> KnownFiles {
    let mut run = coordinator.begin_run().unwrap();
    run.activate_configured_pair(&sync_pair_id(pair)).unwrap();
    run.known_files()
}

#[test]
fn each_location_has_its_own_and_keeps_it_from_pass_to_pass() {
    let (one, two) = (pair("one", "/Drive"), pair("two", "/Work"));
    let coordinator = MirrorCoordinator::new(state(&[one.clone(), two.clone()]));
    see_a_file(&known(&coordinator, &one));
    assert_eq!(known(&coordinator, &one).len(), 1);
    assert_eq!(known(&coordinator, &two).len(), 0);
}

#[test]
fn it_goes_with_a_location_that_is_removed_or_gets_another_folder() {
    let (one, two) = (pair("one", "/Drive"), pair("two", "/Work"));
    let moved = pair("one", "/Other");
    for (after, expected) in [
        (vec![one.clone(), two.clone()], 1),
        (vec![two.clone()], 0),
        (vec![moved, two.clone()], 0),
        (vec![], 0),
    ] {
        let coordinator = MirrorCoordinator::new(state(&[one.clone(), two.clone()]));
        see_a_file(&known(&coordinator, &one));
        let mut operation = coordinator.begin_lifecycle_operation().unwrap();
        operation.finish_state(state(&after));
        // Whatever comes back is another location.
        if after.iter().all(|pair| pair.workspace_id != "one") {
            let mut operation = coordinator.begin_lifecycle_operation().unwrap();
            operation.finish_state(state(&[one.clone(), two.clone()]));
        }
        let now = after.iter().find(|pair| pair.workspace_id == "one");
        let known = known(&coordinator, now.unwrap_or(&one));
        assert_eq!(known.len(), expected, "{after:?}");
    }
    let only = [one.clone()];
    let coordinator = MirrorCoordinator::new(state(&only));
    let before = known(&coordinator, &one);
    see_a_file(&before);
    coordinator.disconnect().unwrap();
    let mut operation = coordinator.begin_lifecycle_operation().unwrap();
    operation.finish_state(state(&only));
    drop(operation);
    assert_eq!(known(&coordinator, &one).len(), 0);
}

/// The first reading of a big location: some files are known, the others wait for their
/// turn. Nobody is asked or told, and what is known already syncs.
#[test]
fn a_location_that_is_not_read_to_the_end_syncs_what_it_knows() {
    let mut location = Location::new();
    location.on_both("known", Some("1"));
    location.on_both("later", Some("1"));
    location.on_both("renamed", Some("1"));
    assert!(location.all());
    location.rename("renamed", "new name");
    for file in ["later", "new name"] {
        location.cannot_read(file, LocalIssueKind::NotRead);
    }
    location.edit_in_drive("known", "22");
    location.edit_in_drive("later", "22");
    location.on_disk("mine", Some("333"));
    for _ in 0..3 {
        assert!(!location.all());
        assert_eq!(location.body("known").as_deref(), Some("22"));
        assert!(location.there.iter().any(|row| row.name == "mine"));
        let left = location.tried.iter();
        let mut left =
            left.filter(|path| **path != Path::new("known") && **path != Path::new("mine"));
        assert_eq!(left.next(), None);
        assert_eq!(location.state().reviews, [], "nobody asks where it is");
        assert_eq!(location.state().last_error, None);
        assert_eq!(location.coordinator.status(true), SyncStatus::Syncing);
        assert_eq!(location.told(), 0);
        assert!(!location.coordinator.should_notify(true));
    }
    location.issues.clear();
    for file in ["later", "new name"] {
        location.on_disk(file, Some("1"));
    }
    assert!(location.all());
    assert_eq!(location.body("later").as_deref(), Some("22"));
    assert!(location.there.iter().any(|row| row.name == "new name"));
    assert_eq!(location.coordinator.status(true), SyncStatus::Synced);
}

/// The first three locations have a file that changes all the time, and read all that a
/// cycle may read. The last one has a quiet file, and nothing is left for it.
#[test]
fn a_location_without_room_to_read_begins_the_next_cycle() {
    let folders = [0; 4].map(|_| tempfile::tempdir().unwrap());
    let pairs = [0, 1, 2, 3].map(|number| {
        let folder = folders[number].path().to_string_lossy();
        pair(&format!("workspace {number}"), &folder)
    });
    let coordinator = MirrorCoordinator::new(state(&pairs));
    let mut first_order = Vec::new();
    let mut cycle = || {
        let mut run = coordinator.begin_run().unwrap();
        let shown = run.selected_pair_id().unwrap();
        let order = run.cycle_pair_ids().unwrap();
        if first_order.is_empty() {
            first_order = order.clone();
        }
        let mut reads = ReadBudget::new(12);
        let mut quiet_was_read = false;
        for id in &order {
            run.activate_configured_pair(id).unwrap();
            let folder = run.state().pair.as_ref().unwrap().local_root.clone();
            let is_quiet = *id == first_order[3];
            if !is_quiet || !folder.join("file").exists() {
                std::fs::write(folder.join("file"), "12").unwrap();
            }
            reads.begin_pass(&run.known_files());
            inspect_local_tree_with_budget(&folder, &mut reads).unwrap();
            reads.begin_last_look();
            let found = inspect_local_tree_with_budget(&folder, &mut reads).unwrap();
            run.note_unread(&reads).unwrap();
            quiet_was_read |= is_quiet && found.issues.is_empty();
        }
        let state = run.finalize_all_roots_state(&shown).unwrap();
        run.finish_state(state);
        (order, quiet_was_read)
    };
    let (order, quiet_was_read) = cycle();
    assert!(!quiet_was_read, "the others have used up everything");
    let (next, quiet_was_read) = cycle();
    assert!(quiet_was_read, "{next:?}");
    assert_eq!(next[0], order[3]);
}

/// Noted twice, the location at the front would stay there.
#[test]
fn two_locations_without_room_to_read_take_turns() {
    let folders = [0; 2].map(|_| tempfile::tempdir().unwrap());
    let pairs = [0, 1].map(|number| {
        std::fs::write(folders[number].path().join("file"), "12").unwrap();
        let folder = folders[number].path().to_string_lossy();
        pair(&format!("workspace {number}"), &folder)
    });
    let coordinator = MirrorCoordinator::new(state(&pairs));
    let mut first = Vec::new();
    for _ in 0..4 {
        let mut run = coordinator.begin_run().unwrap();
        let shown = run.selected_pair_id().unwrap();
        let order = run.cycle_pair_ids().unwrap();
        for id in &order {
            run.activate_configured_pair(id).unwrap();
            let folder = run.state().pair.as_ref().unwrap().local_root.clone();
            let mut reads = ReadBudget::new(1);
            reads.begin_pass(&run.known_files());
            inspect_local_tree_with_budget(&folder, &mut reads).unwrap();
            run.note_unread(&reads).unwrap();
            run.note_unread(&reads).unwrap();
        }
        first.push(order[0].clone());
        let state = run.finalize_all_roots_state(&shown).unwrap();
        run.finish_state(state);
    }
    assert_ne!(first[0], first[1]);
    assert_eq!(first[..2], first[2..]);
}
