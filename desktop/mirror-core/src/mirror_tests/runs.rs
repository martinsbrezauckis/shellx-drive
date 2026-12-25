//! One run at a time, pause, recheck, and when a person is told.

use super::*;

#[test]
fn run_guard_serializes_watcher_and_poller() {
    let state = DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: PathBuf::from("C:/Drive"),
            local_root_identity: None,
        }),
        ..DesktopState::default()
    };
    let coordinator = MirrorCoordinator::new(state);
    let run = coordinator.begin_run().unwrap();
    assert_eq!(coordinator.status(true), SyncStatus::Syncing);
    assert!(matches!(
        coordinator.begin_run(),
        Err(DesktopError::SyncAlreadyRunning)
    ));
    drop(run);
    assert!(coordinator.begin_run().is_ok());
}

#[test]
fn disconnect_and_repair_refuse_to_clear_a_pair_while_a_run_is_active() {
    let state = DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: PathBuf::from("C:/Drive"),
            local_root_identity: None,
        }),
        ..DesktopState::default()
    };
    let coordinator = MirrorCoordinator::new(state);
    let run = coordinator.begin_run().unwrap();
    assert!(matches!(
        coordinator.disconnect(),
        Err(DesktopError::SyncAlreadyRunning)
    ));
    assert!(matches!(
        coordinator.configure_pair(SyncPair {
            server_url: "https://other.example".into(),
            account_email: "other@example.test".into(),
            workspace_id: "other".into(),
            workspace_name: "Other".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: PathBuf::from("C:/Other"),
            local_root_identity: None,
        }),
        Err(DesktopError::SyncAlreadyRunning)
    ));
    assert_eq!(
        coordinator.snapshot().pair.unwrap().workspace_id,
        "workspace"
    );
    drop(run);

    let lifecycle = coordinator.begin_lifecycle_operation().unwrap();
    assert!(matches!(
        coordinator.configure_pair(SyncPair {
            server_url: "https://other.example".into(),
            account_email: "other@example.test".into(),
            workspace_id: "other".into(),
            workspace_name: "Other".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: PathBuf::from("C:/Other"),
            local_root_identity: None,
        }),
        Err(DesktopError::SyncAlreadyRunning)
    ));
    drop(lifecycle);
}

#[test]
fn paused_coordinator_rejects_a_direct_sync_run_without_marking_it_active() {
    let state = DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: PathBuf::from("C:/Drive"),
            local_root_identity: None,
        }),
        paused: true,
        ..DesktopState::default()
    };
    let coordinator = MirrorCoordinator::new(state);
    assert!(matches!(
        coordinator.begin_run(),
        Err(DesktopError::SyncPaused)
    ));
    assert_eq!(coordinator.status(true), SyncStatus::Paused);

    let mut pause = coordinator.begin_lifecycle_operation().unwrap();
    let mut resumed = coordinator.snapshot();
    resumed.paused = false;
    pause.publish_persisted_state(resumed.clone()).unwrap();
    assert!(matches!(
        coordinator.begin_lifecycle_operation(),
        Err(DesktopError::SyncAlreadyRunning)
    ));
    pause.finish_state(resumed);
    let run = coordinator.begin_run().unwrap();
    assert_eq!(coordinator.status(true), SyncStatus::Syncing);
    drop(run);
}

#[test]
fn review_state_keeps_the_last_verified_baseline_until_a_fresh_pass_succeeds() {
    let state = DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: PathBuf::from("C:/Drive"),
            local_root_identity: None,
        }),
        baseline: baseline(),
        ..DesktopState::default()
    };
    let coordinator = MirrorCoordinator::new(state);
    let mut run = coordinator.begin_run().unwrap();
    run.finish_with_reviews(vec![local_deletion_review(
        Path::new("report.pdf"),
        0,
        false,
    )]);
    let snapshot = coordinator.snapshot();
    assert_eq!(snapshot.baseline, baseline());
    assert_eq!(snapshot.reviews.len(), 1);
    assert!(snapshot.last_successful_sync.is_none());
}

#[test]
fn recheck_keeps_a_review_until_a_planning_only_pass_can_converge() {
    let state = DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: PathBuf::from("C:/Drive"),
            local_root_identity: None,
        }),
        baseline: baseline(),
        reviews: vec![remote_deletion_review(Path::new("report.pdf"), 0, false)],
        ..DesktopState::default()
    };
    let coordinator = MirrorCoordinator::new(state);

    let mut recheck = coordinator.begin_run().unwrap();
    let same_plan = recheck
        .plan(&[], &scan(&[local("base", 2)]), timestamp())
        .unwrap();
    assert!(!recheck.record_recheck_plan(same_plan, timestamp()));
    let state = recheck.state().clone();
    recheck.finish_state(state);
    let retained = coordinator.snapshot();
    assert_eq!(retained.baseline, baseline());
    assert_eq!(retained.reviews.len(), 1);
    assert_eq!(coordinator.status(true), SyncStatus::NeedsReview);

    // This represents a later recheck after the approved recovery has
    // converged: no mutations occur until that fresh verified baseline is
    // available, and only then is the old review cleared.
    let mut converged = coordinator.begin_run().unwrap();
    converged.finish_success(BTreeMap::new(), timestamp());
    assert!(coordinator.snapshot().reviews.is_empty());
    assert_eq!(coordinator.status(true), SyncStatus::Synced);
}

#[test]
fn notification_policy_stays_quiet_until_action_is_needed() {
    let coordinator = MirrorCoordinator::new(DesktopState::default());
    coordinator.set_offline(true);
    assert!(!coordinator.should_notify(false));
    coordinator.record_error("Bearer secret should never be shown");
    assert!(coordinator.should_notify(true));
    assert!(coordinator
        .snapshot()
        .last_error
        .unwrap()
        .contains("protected request"));
}
