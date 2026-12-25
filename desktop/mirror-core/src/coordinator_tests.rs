use super::*;

#[path = "coordinator_tests/run_snapshot.rs"]
mod run_snapshot;

#[path = "coordinator_tests/all_roots.rs"]
mod all_roots;

#[path = "coordinator_tests/disconnect.rs"]
mod disconnect;

#[path = "coordinator_tests/known_files.rs"]
mod known_files;

#[path = "coordinator_tests/notifications.rs"]
mod notifications;

#[path = "coordinator_tests/recheck.rs"]
mod recheck;

#[path = "coordinator_tests/exchange.rs"]
mod exchange;

#[path = "coordinator_tests/arrivals.rs"]
mod arrivals;

#[path = "coordinator_tests/share.rs"]
mod share;

#[path = "coordinator_tests/finish_pass.rs"]
mod finish_pass;

#[path = "coordinator_tests/items.rs"]
mod items;

#[test]
fn durable_intermediate_state_does_not_release_the_reservation() {
    let coordinator = MirrorCoordinator::new(DesktopState::default());
    let mut operation = coordinator.begin_lifecycle_operation().unwrap();
    let mut journaled = coordinator.snapshot();
    journaled.last_error = Some("durable journal marker".to_string());
    operation
        .publish_persisted_state(journaled.clone())
        .unwrap();
    assert_eq!(
        coordinator.snapshot().last_error,
        Some("durable journal marker".to_string())
    );
    assert!(matches!(
        coordinator.begin_lifecycle_operation(),
        Err(DesktopError::SyncAlreadyRunning)
    ));
    operation.finish_state(journaled);
}
