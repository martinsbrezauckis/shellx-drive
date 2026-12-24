//! Drive listed a location and then refused one of its items.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use shellx_drive_desktop_core::{
    sync_pair_id, ActivityEntry, DesktopError, DesktopState, DownloadPrecondition,
    MirrorCoordinator, RemoteEntry, RemoteEntryKind, SyncAction, SyncStatus,
};

use super::{tests::pair, SyncCycleTerminal};

fn download(item: &str) -> SyncAction {
    SyncAction::Download {
        remote_id: "id".to_string(),
        relative_path: item.into(),
        revision: 1,
        precondition: DownloadPrecondition::Absent,
    }
}

/// One pass over the only location, cut short by a refused item.
fn refused_pass(coordinator: &MirrorCoordinator, item: &str, status: u16) {
    pass(coordinator, |run, terminal| {
        run.begin_item(&download(item)).unwrap();
        terminal.record_root_failure(
            run,
            DesktopError::Server {
                status,
                message: "refused".to_string(),
            },
        );
    });
}

fn pass(
    coordinator: &MirrorCoordinator,
    root: impl FnOnce(&mut shellx_drive_desktop_core::SyncRun, &mut SyncCycleTerminal),
) {
    let mut run = coordinator.begin_run().unwrap();
    let selected = run.selected_pair_id().unwrap();
    run.activate_configured_pair(&selected).unwrap();
    let mut terminal = SyncCycleTerminal::default();
    root(&mut run, &mut terminal);
    let state = run.finalize_all_roots_state(&selected).unwrap();
    terminal.finish(&state).unwrap();
    run.finish_state(state);
}

fn coordinator() -> MirrorCoordinator {
    let mut state = DesktopState::default();
    state.configure_pair(pair("files")).unwrap();
    state.last_successful_sync = Some(DateTime::UNIX_EPOCH);
    MirrorCoordinator::new(state)
}

#[test]
fn an_item_that_changed_after_the_listing_stops_nothing_and_alarms_nobody() {
    for status in [403, 404, 410] {
        let coordinator = coordinator();
        refused_pass(&coordinator, "trashed.txt", status);
        let state = coordinator.snapshot();
        assert_eq!(state.last_error, None, "{status}");
        assert!(state.reviews.is_empty(), "{status}");
        assert_eq!(coordinator.status(true), SyncStatus::Syncing, "{status}");
        assert!(!coordinator.should_notify(true), "{status}");
        let completed = Some(DateTime::UNIX_EPOCH);
        assert_eq!(
            state.last_successful_sync, completed,
            "it is not a completed sync"
        );
        assert_eq!(state.activity.len(), 1, "History says why it was short");
    }
}

#[test]
fn many_items_trashed_one_after_another_stay_quiet_until_the_location_completes() {
    let coordinator = coordinator();
    for item in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        refused_pass(&coordinator, item, 404);
        assert_eq!(coordinator.snapshot().last_error, None, "{item}");
    }
    pass(&coordinator, |run, _| {
        run.record_success(BTreeMap::new(), Utc::now());
    });
    assert_eq!(coordinator.status(true), SyncStatus::Synced);
    // Much later the same item can change at the wrong moment again.
    refused_pass(&coordinator, "a.txt", 404);
    assert_eq!(coordinator.snapshot().last_error, None);
}

#[test]
fn an_item_drive_keeps_refusing_becomes_an_error_that_names_it() {
    // The text is our own, so words such as password in a name stay readable.
    let item = "Team/Passwords 2026.kdbx";
    let coordinator = coordinator();
    refused_pass(&coordinator, item, 403);
    refused_pass(&coordinator, item, 403);
    let shown = coordinator.snapshot().last_error.expect("a visible error");
    assert!(shown.contains(item), "{shown}");
    assert!(shown.contains("403"), "{shown}");
    assert_eq!(coordinator.status(true), SyncStatus::Error);
    assert!(coordinator.should_notify(true));

    // It stays while Drive refuses, and ends with the refusal.
    refused_pass(&coordinator, item, 403);
    assert!(coordinator.snapshot().last_error.is_some());
    pass(&coordinator, |run, _| {
        run.record_success(BTreeMap::new(), Utc::now());
    });
    assert_eq!(coordinator.status(true), SyncStatus::Synced);
}

#[test]
fn each_location_remembers_its_own_refused_item() {
    let mut state = DesktopState::default();
    state.configure_pair(pair("one")).unwrap();
    state.configure_pair(pair("two")).unwrap();
    let coordinator = MirrorCoordinator::new(state);
    let mut run = coordinator.begin_run().unwrap();
    let selected = run.selected_pair_id().unwrap();
    let mut terminal = SyncCycleTerminal::default();
    for workspace in ["one", "two"] {
        run.activate_configured_pair(&sync_pair_id(&pair(workspace)))
            .unwrap();
        run.begin_item(&download("same name.txt")).unwrap();
        terminal.record_root_failure(
            &mut run,
            DesktopError::Server {
                status: 404,
                message: "refused".to_string(),
            },
        );
    }
    let state = run.finalize_all_roots_state(&selected).unwrap();
    assert!(!state.has_any_pair_error());
    let activity: &[ActivityEntry] = &state.activity;
    assert_eq!(activity.len(), 1);
}

/// Drive had a newer state of the item each time the pass came to it.
fn changed_pass(coordinator: &MirrorCoordinator, action: &SyncAction, revision: i64) {
    let listing = [RemoteEntry {
        id: "id".to_string(),
        parent_id: None,
        name: "report.txt".to_string(),
        kind: RemoteEntryKind::File,
        revision,
        content_hash: Some("body".to_string()),
        size_bytes: Some(4),
        trashed: false,
    }];
    pass(coordinator, |run, _| {
        run.begin_item(action).unwrap();
        assert!(run.record_refused_item(&DesktopError::ChangedDuringSync, &listing, Utc::now()));
    });
}

#[test]
fn an_item_renamed_or_edited_in_drive_during_the_pass_asks_nobody() {
    let coordinator = coordinator();
    for revision in 1..6 {
        changed_pass(&coordinator, &download("report.txt"), revision);
        let state = coordinator.snapshot();
        assert_eq!(state.last_error, None, "revision {revision}");
        assert!(state.reviews.is_empty());
        assert!(!coordinator.should_notify(true));
        assert_eq!(coordinator.status(true), SyncStatus::Syncing);
    }
}

#[test]
fn an_item_that_never_gets_past_the_same_state_is_shown() {
    let coordinator = coordinator();
    changed_pass(&coordinator, &download("report.txt"), 1);
    changed_pass(&coordinator, &download("report.txt"), 1);
    let shown = coordinator.snapshot().last_error.expect("a visible error");
    assert!(shown.contains("report.txt"), "{shown}");
}

/// Its name contains the time, so every pass plans another one.
#[test]
fn a_refused_conflict_copy_is_recognised_by_the_file_it_belongs_to() {
    let coordinator = coordinator();
    for time in ["120000", "120020"] {
        pass(&coordinator, |run, terminal| {
            run.begin_item(&SyncAction::WriteRemoteConflictCopy {
                remote_id: "id".to_string(),
                local_path: "report.txt".into(),
                conflict_path: format!("report (Drive conflict 2026-12-23 {time}).txt").into(),
            })
            .unwrap();
            terminal.record_root_failure(
                run,
                DesktopError::Server {
                    status: 403,
                    message: "refused".to_string(),
                },
            );
        });
    }
    let shown = coordinator.snapshot().last_error.expect("a visible error");
    assert!(shown.contains("report.txt"), "{shown}");
}
