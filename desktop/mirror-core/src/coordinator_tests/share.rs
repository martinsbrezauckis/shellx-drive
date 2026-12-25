//! A plan with more than one cycle may transfer is done in parts, and nobody has to
//! do anything for that. See `coordinator/share.rs`.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use chrono::Utc;

use super::{
    items::{entry, Location},
    *,
};
use crate::{
    LocalEntry, LocalTreeInspection, RemoteEntry, ReviewKind, SyncAction, SyncCycleBudget,
    SyncPair, SyncPassLimits, SyncStatus,
};

fn bytes(limit: u64) -> SyncPassLimits {
    SyncPassLimits {
        max_download_bytes: limit,
        max_upload_bytes: limit,
        ..SyncPassLimits::default()
    }
}

/// Passes until everything is done, and what each of them did.
fn passes(location: &mut Location) -> Vec<Vec<String>> {
    let mut all = Vec::new();
    loop {
        let complete = location.all();
        let tried = location.tried.iter();
        let tried = tried.map(|path| path.to_string_lossy().into_owned());
        all.push(tried.collect());
        let state = location.state();
        assert_eq!(state.last_error, None, "it is no error");
        assert_eq!(state.reviews, [], "and nobody is asked");
        assert_eq!(location.coordinator.goes_on_at_once(), !complete);
        if complete {
            assert_eq!(location.coordinator.status(true), SyncStatus::Synced);
            return all;
        }
        assert_eq!(location.coordinator.status(true), SyncStatus::Syncing);
        assert!(all.len() < 20, "{all:?}");
    }
}

#[test]
fn what_does_not_fit_is_done_in_the_next_passes() {
    let mut location = Location::new();
    location.room = bytes(8);
    for name in ["d1", "d2", "d3", "d4", "d5"] {
        location.in_drive(name, Some("body"));
    }
    for name in ["u1", "u2", "u3"] {
        location.on_disk(name, Some("body"));
    }
    let done = passes(&mut location);
    let counts = done.iter().map(Vec::len).collect::<Vec<_>>();
    assert_eq!(counts, [4, 3, 1], "{done:?}");
    let once = done.iter().flatten().collect::<BTreeSet<_>>();
    assert_eq!(once.len(), 8, "each of them once");
    assert_eq!(location.told(), 0, "history has nothing to say about it");
}

/// The big one is larger than all there is room for. Small files keep coming, and all
/// of them are planned before it.
#[test]
fn a_big_file_waits_for_no_small_ones_and_stops_none() {
    let mut location = Location::new();
    location.room = bytes(8);
    location.in_drive("big", Some("a body of more than eight bytes"));
    for pass in 0..6 {
        for name in ["a", "b"] {
            location.in_drive(&format!("{name}{pass}"), Some("body"));
        }
        location.all();
        assert!(!location.tried.is_empty());
        if pass == 0 {
            assert!(location.has("a0") && location.has("b0") && !location.has("big"));
        } else {
            assert!(location.has("big"), "it had its turn in the second pass");
        }
    }
    passes(&mut location);
    assert_eq!(location.here.len(), 13);
}

/// They cost no room, and other steps count on them.
#[test]
fn folders_and_moves_go_first() {
    let mut location = Location::new();
    location.on_both("old name", Some("body"));
    assert!(location.all());
    location.room = bytes(4);
    location.in_drive("a", Some("body"));
    location.in_drive("b", Some("body"));
    location.in_drive("folder", None);
    location.in_drive("folder/file", Some("body"));
    location.row("old name").name = "z".to_string();
    location.row("old name").revision += 1;
    location.all();
    assert!(location.has("z") && location.has("folder") && location.has("a"));
    assert!(!location.has("b") && !location.has("folder/file"));
    passes(&mut location);
    assert!(location.has("b") && location.has("folder/file"));

    // Also when there is not even room for all of these. The first file always goes in.
    let mut location = Location::new();
    location.room.max_actions = 2;
    for name in ["f", "f/g", "f/g/h", "f/g/h/i"] {
        location.in_drive(name, None);
    }
    location.in_drive("f/g/h/i/file", Some("body"));
    let done = passes(&mut location);
    assert_eq!(done.iter().map(Vec::len).collect::<Vec<_>>(), [2, 3]);
}

/// "Y" waits until the name "y" is free in Drive, and the rename that frees it has no
/// room for some passes. That is no difference that lasts for no reason.
#[test]
fn what_waits_for_something_without_room_is_no_error() {
    let mut location = Location::new();
    location.on_both("y", Some("mine"));
    assert!(location.all());
    location.rename("y", "z");
    location.on_disk("Y", Some("another one"));
    for name in ["a", "a/b", "a/b/c", "a/b/c/d", "a/b/c/d/e", "a/b/c/d/e/f"] {
        location.in_drive(name, None);
    }
    location.room.max_actions = 1;
    let mut done = 0;
    while !location.all() {
        done += 1;
        assert_eq!(location.state().last_error, None, "after {done} passes");
        assert!(done < 20);
    }
    assert!(done > 3, "{done}");
    assert!(location.there.iter().any(|row| row.name == "Y"));
}

/// The question names a copy, so it comes when the copy is there.
#[test]
fn a_conflict_without_room_is_asked_about_with_its_copy() {
    let mut location = Location::new();
    location.on_both("z", Some("old"));
    assert!(location.all());
    location.room = bytes(4);
    location.in_drive("a", Some("body"));
    location.edit_in_drive("z", "theirs");
    location.on_disk("z", Some("mine"));
    assert!(!location.all());
    assert_eq!(location.state().reviews, []);
    assert!(location.coordinator.goes_on_at_once());
    assert!(location.all());
    assert_eq!(location.review().kind, ReviewKind::ContentConflict);
    assert_eq!(location.here.len(), 3);
}

/// When nothing could be done, the next pass waits for its time as always.
#[test]
fn a_pass_that_did_nothing_is_not_followed_by_another_one_at_once() {
    let mut location = Location::new();
    location.room = bytes(4);
    for name in ["a", "b", "c"] {
        location.in_drive(name, Some("body"));
    }
    let gone = |_: &SyncAction| {
        Err(DesktopError::Server {
            status: 404,
            message: "gone".to_string(),
        })
    };
    assert!(!location.pass(gone).unwrap());
    assert!(!location.coordinator.goes_on_at_once());
    location.all();
    assert!(location.coordinator.goes_on_at_once());
    location.coordinator.set_offline(true);
    assert!(!location.coordinator.goes_on_at_once(), "no line");
    location.coordinator.set_offline(false);
    assert!(location.coordinator.goes_on_at_once(), "it is back");
    let mut paused = location.coordinator.begin_lifecycle_operation().unwrap();
    let state = DesktopState {
        paused: true,
        ..location.state()
    };
    paused.finish_state(state);
    assert!(!location.coordinator.goes_on_at_once(), "paused is paused");
}

/// Three locations share the room of a cycle. Two of them have more than that to do.
#[test]
fn every_location_has_its_turn() {
    let mut state = DesktopState::default();
    let mut there = BTreeMap::<String, Vec<RemoteEntry>>::new();
    for (name, files) in [("first", 12), ("second", 12), ("third", 1)] {
        let pair = SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: name.into(),
            workspace_name: name.into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: format!("/nowhere/{name}").into(),
            local_root_identity: None,
        };
        state.configure_pair(pair.clone()).unwrap();
        let mut one = Location::new();
        for file in 0..files {
            one.in_drive(&format!("{file:02}"), Some("body"));
        }
        there.insert(crate::sync_pair_id(&pair), one.there);
    }
    let mut here = BTreeMap::<String, Vec<LocalEntry>>::new();
    let mut coordinator = MirrorCoordinator::new(state);
    // How many cycles in a row left a location with work and gave it no room.
    let mut waited = BTreeMap::<String, usize>::new();
    for cycle in 0.. {
        assert!(cycle < 10, "{waited:?}");
        let mut run = coordinator.begin_run().unwrap();
        let shown = run.selected_pair_id().unwrap();
        let mut budget = SyncCycleBudget::new(bytes(16));
        for id in run.cycle_pair_ids().unwrap() {
            run.activate_configured_pair(&id).unwrap();
            let (listing, disk) = (&there[&id], here.entry(id.clone()).or_default());
            let scan = |entries: &Vec<LocalEntry>| LocalTreeInspection {
                entries: entries.clone(),
                issues: Vec::new(),
            };
            let plan = run.plan(listing, &scan(disk), Utc::now()).unwrap();
            run.begin_actions(&plan);
            run.keep_to_budget(&plan, listing, &mut budget).unwrap();
            let before = disk.len();
            for action in &plan.actions {
                if run.begin_item(action).unwrap() {
                    let file = entry(&action.item().to_string_lossy(), Some("body"));
                    let row = listing
                        .iter()
                        .find(|row| Path::new(&row.name) == action.item());
                    run.record_synced(row.unwrap(), &file);
                    run.end_item(Ok(None), listing).unwrap();
                    disk.push(file);
                }
            }
            run.finish_pass(listing, listing, &scan(disk), Utc::now())
                .unwrap();
            let waits = disk.len() < listing.len() && disk.len() == before;
            let waited = waited.entry(id).or_default();
            *waited = if waits { *waited + 1 } else { 0 };
            // Not longer than until each of the others had its turn.
            assert!(*waited < 3, "in cycle {cycle}");
        }
        let state = run.finalize_all_roots_state(&shown).unwrap();
        run.finish_state(state);
        let done = there
            .iter()
            .all(|(id, files)| here[id].len() == files.len());
        assert_eq!(coordinator.goes_on_at_once(), !done);
        if done {
            assert_eq!(cycle, 6, "25 files, four in each cycle");
            return;
        }
        // Whose turn it is outlives the end of the app.
        coordinator = MirrorCoordinator::new(coordinator.snapshot());
    }
}
