//! One notification for each thing that newly needs the person.

use super::*;
use crate::{ReviewItem, ReviewKind, SyncPair};

fn review(name: &str) -> ReviewItem {
    ReviewItem {
        id: format!("RemoteDeletion:{name}"),
        kind: ReviewKind::RemoteDeletion,
        relative_path: name.into(),
        descendant_count: 0,
        is_directory: false,
        summary: "Deleted in Drive.".to_string(),
        actions: Vec::new(),
    }
}

fn state() -> DesktopState {
    DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: "/tmp/Drive".into(),
            local_root_identity: None,
        }),
        ..DesktopState::default()
    }
}

/// One finished check, as every desktop reports it. Checks run every 20 seconds
/// by default.
fn check(coordinator: &MirrorCoordinator, reviews: &[&str], error: Option<&str>) -> bool {
    let mut run = coordinator.begin_run().unwrap();
    run.record_reviews(reviews.iter().map(|name| review(name)).collect());
    if let Some(error) = error {
        run.record_active_error(error);
    }
    let state = run.state().clone();
    run.finish_state(state);
    coordinator.should_notify(true)
}

#[test]
fn a_waiting_review_notifies_once_and_again_only_for_a_new_one() {
    let coordinator = MirrorCoordinator::new(state());
    assert!(!check(&coordinator, &[], None));
    assert!(check(&coordinator, &["a.txt"], None));
    assert!(!check(&coordinator, &["a.txt"], None));
    assert!(!check(&coordinator, &["a.txt"], None));
    assert!(check(&coordinator, &["a.txt", "b.txt"], None));
    assert!(!check(&coordinator, &["b.txt"], None), "one was settled");
    assert!(!check(&coordinator, &[], None));
    assert!(check(&coordinator, &["b.txt"], None), "it came back");
}

#[test]
fn a_lasting_error_notifies_once_until_it_has_been_solved() {
    let coordinator = MirrorCoordinator::new(state());
    assert!(check(&coordinator, &[], Some("the folder is missing")));
    assert!(!check(&coordinator, &[], Some("the folder is missing")));
    // Another wording is still the same location asking for attention.
    assert!(!check(&coordinator, &[], Some("the folder was replaced")));
    assert!(check(&coordinator, &["a.txt"], Some("the disk is full")));
    assert!(!check(&coordinator, &[], None));
    assert!(check(&coordinator, &[], Some("the folder is missing")));
}

#[test]
fn an_error_that_was_not_reported_as_lasting_still_notifies_once_it_is() {
    let coordinator = MirrorCoordinator::new(state());
    coordinator.record_error("the folder is missing");
    assert!(!coordinator.should_notify(false));
    assert!(coordinator.should_notify(true));
    assert!(!coordinator.should_notify(false));
    assert!(!coordinator.should_notify(true));
}
