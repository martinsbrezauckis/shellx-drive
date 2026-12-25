//! Recheck: the fresh plan decides which reviews stay.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use super::*;
use crate::{
    reviewed_local_subtree_matches_baseline, BaselineEntry, LocalEntry, LocalIssueKind,
    LocalPathIssue, LocalTreeInspection, RemoteEntry, RemoteEntryKind, ReviewItem, ReviewKind,
    SyncAction, SyncPair,
};

const FILE_ID: &str = "report";

fn remote(hash: &str, revision: i64) -> RemoteEntry {
    RemoteEntry {
        id: FILE_ID.to_string(),
        parent_id: None,
        name: "report.txt".to_string(),
        kind: RemoteEntryKind::File,
        revision,
        content_hash: Some(hash.to_string()),
        size_bytes: Some(4),
        trashed: false,
    }
}

fn local(path: &str, hash: &str) -> LocalEntry {
    LocalEntry {
        relative_path: PathBuf::from(path),
        content_hash: Some(hash.to_string()),
        size_bytes: 4,
        is_directory: false,
        directory_identity: None,
    }
}

fn scan(entries: &[LocalEntry]) -> LocalTreeInspection {
    LocalTreeInspection {
        entries: entries.to_vec(),
        issues: Vec::new(),
    }
}

fn paired(local_baseline_hash: &str) -> MirrorCoordinator {
    MirrorCoordinator::new(DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: PathBuf::from("/tmp/Drive"),
            local_root_identity: None,
        }),
        baseline: BTreeMap::from([(
            FILE_ID.to_string(),
            BaselineEntry {
                remote_id: FILE_ID.to_string(),
                parent_id: None,
                relative_path: PathBuf::from("report.txt"),
                kind: "file".to_string(),
                content_hash: Some(local_baseline_hash.to_string()),
                revision: 1,
                directory_identity: None,
            },
        )]),
        ..DesktopState::default()
    })
}

/// A normal sync that stops at its reviews, as every desktop records it.
fn sync_to_reviews(
    coordinator: &MirrorCoordinator,
    remote: &[RemoteEntry],
    local: &[LocalEntry],
) -> Vec<ReviewItem> {
    let mut run = coordinator.begin_run().unwrap();
    let reviews = run.plan(remote, &scan(local), Utc::now()).unwrap().reviews;
    assert_eq!(reviews.len(), 1);
    run.finish_with_reviews(reviews.clone());
    reviews
}

/// Returns whether the baseline can be finished without another transfer.
fn recheck(
    coordinator: &MirrorCoordinator,
    remote: &[RemoteEntry],
    local: &[LocalEntry],
) -> (bool, Vec<SyncAction>) {
    let mut run = coordinator.begin_run().unwrap();
    let plan = run.plan(remote, &scan(local), Utc::now()).unwrap();
    let actions = plan.actions.clone();
    let converged = run.record_recheck_plan(plan, Utc::now());
    let state = run.state().clone();
    run.finish_state(state);
    (converged, actions)
}

#[test]
fn a_conflict_settled_by_keeping_the_drive_copy_is_cleared_with_work_left_to_sync() {
    let coordinator = paired("base");
    let drive = [remote("drive", 2)];
    let reviews = sync_to_reviews(&coordinator, &drive, &[local("report.txt", "mine")]);
    assert_eq!(reviews[0].kind, ReviewKind::ContentConflict);

    // The person keeps both: their own body moves aside and the written Drive
    // copy takes the original name.
    let settled = [local("report.txt", "drive"), local("mine.txt", "mine")];
    let (converged, actions) = recheck(&coordinator, &drive, &settled);
    assert!(!converged);
    assert!(matches!(actions.as_slice(), [SyncAction::UploadNew { .. }]));
    let state = coordinator.snapshot();
    assert!(state.reviews.is_empty());
    assert_eq!(state.baseline[FILE_ID].revision, 2, "equal on both sides");
    assert!(state.last_successful_sync.is_none());
}

/// The desktop guides describe these ways, and warn about the half steps.
#[test]
fn a_conflict_ends_when_the_original_name_is_free_or_holds_the_drive_version() {
    let drive = [remote("drive", 2)];
    let conflict = || {
        let coordinator = paired("base");
        let reviews = sync_to_reviews(&coordinator, &drive, &[local("report.txt", "mine")]);
        let copy = reviews[0].relative_path.to_str().unwrap().to_string();
        (coordinator, copy)
    };
    let (_, copy) = conflict();
    for half_step in [
        vec![local("report.txt", "mine")],
        vec![local("report.txt", "mine"), local("renamed.txt", "drive")],
    ] {
        let (coordinator, _) = conflict();
        recheck(&coordinator, &drive, &half_step);
        assert!(!coordinator.snapshot().reviews.is_empty(), "{half_step:?}");
    }

    // Renamed, moved away or deleted: the Drive version comes to its name.
    for mine in [
        vec![local("mine.txt", "mine"), local(&copy, "drive")],
        vec![],
    ] {
        let (coordinator, _) = conflict();
        let (_, actions) = recheck(&coordinator, &drive, &mine);
        assert!(coordinator.snapshot().reviews.is_empty(), "{mine:?}");
        assert!(
            matches!(&actions[0], SyncAction::Download { relative_path, .. }
                if relative_path == Path::new("report.txt")),
            "{actions:?}"
        );
    }

    // Only the Drive version: the person's own file left the folder.
    let (coordinator, _) = conflict();
    let (converged, _) = recheck(&coordinator, &drive, &[local("report.txt", "drive")]);
    assert!(converged && coordinator.snapshot().reviews.is_empty());

    // Only their own: copied over it after that sync, it is an ordinary edit.
    let synced = MirrorCoordinator::new({
        let mut state = coordinator.snapshot();
        let entry = state.baseline.get_mut(FILE_ID).unwrap();
        (entry.revision, entry.content_hash) = (2, Some("drive".to_string()));
        state
    });
    let mut run = synced.begin_run().unwrap();
    let plan = run
        .plan(&drive, &scan(&[local("report.txt", "mine")]), Utc::now())
        .unwrap();
    assert!(plan.reviews.is_empty());
    assert!(matches!(
        plan.actions.as_slice(),
        [SyncAction::UploadExisting {
            base_revision: 2,
            ..
        }]
    ));
}

#[test]
fn a_deletion_undone_on_drive_is_cleared_with_a_download_left_to_sync() {
    let coordinator = paired("base");
    let mine = [local("report.txt", "base")];
    let reviews = sync_to_reviews(&coordinator, &[], &mine);
    assert_eq!(reviews[0].kind, ReviewKind::RemoteDeletion);

    // Restored on the web, then edited there.
    let (converged, actions) = recheck(&coordinator, &[remote("newer", 4)], &mine);
    assert!(!converged);
    assert!(matches!(actions.as_slice(), [SyncAction::Download { .. }]));
    assert!(coordinator.snapshot().reviews.is_empty());
}

#[test]
fn a_review_the_fresh_plan_still_contains_stays_unchanged() {
    let coordinator = paired("base");
    let drive = [remote("drive", 2)];
    let mine = [local("report.txt", "mine"), local("other.txt", "other")];
    let reviews = sync_to_reviews(&coordinator, &drive, &mine);

    let (converged, _) = recheck(&coordinator, &drive, &mine);
    assert!(!converged);
    assert_eq!(coordinator.snapshot().reviews, reviews);
}

#[test]
fn a_new_conflict_waits_for_the_sync_that_writes_its_drive_copy() {
    let coordinator = paired("base");
    sync_to_reviews(&coordinator, &[], &[local("report.txt", "base")]);

    // The deletion is undone on Drive while both bodies change. Recheck writes
    // no Drive copy, so it may not claim that one exists beside the local file.
    let drive = [remote("drive", 4)];
    let mine = [local("report.txt", "mine")];
    let (converged, _) = recheck(&coordinator, &drive, &mine);
    assert!(!converged);
    assert!(coordinator.snapshot().reviews.is_empty());

    let recorded = sync_to_reviews(&coordinator, &drive, &mine);
    assert_eq!(recorded[0].kind, ReviewKind::ContentConflict);
    assert_ne!(recorded[0].relative_path, Path::new("report.txt"));
}

#[test]
fn nothing_left_to_decide_or_transfer_lets_the_baseline_finish() {
    let coordinator = paired("base");
    let mine = [local("report.txt", "base")];
    sync_to_reviews(&coordinator, &[], &mine);
    let (converged, actions) = recheck(&coordinator, &[remote("base", 1)], &mine);
    assert!(converged);
    assert!(actions.is_empty());
    assert!(coordinator.snapshot().reviews.is_empty());
}

/// Trashed in Drive while somebody edited or renamed it here. That work is not
/// lost: it goes to Drive as a new file. An unchanged file waits for a decision.
#[test]
fn a_file_trashed_in_drive_keeps_what_was_done_to_it_here() {
    for (path, hash) in [("report.txt", "mine"), ("renamed.txt", "base")] {
        let coordinator = paired("base");
        let mut run = coordinator.begin_run().unwrap();
        let plan = run
            .plan(&[], &scan(&[local(path, hash)]), Utc::now())
            .unwrap();
        assert!(plan.reviews.is_empty(), "{path}: {:?}", plan.reviews);
        assert!(
            matches!(plan.actions.as_slice(), [SyncAction::UploadNew { relative_path, .. }]
                if relative_path == Path::new(path)),
            "{path}: {:?}",
            plan.actions
        );
    }
    let coordinator = paired("base");
    let reviews = sync_to_reviews(&coordinator, &[], &[local("report.txt", "base")]);
    assert_eq!(reviews[0].kind, ReviewKind::RemoteDeletion);
}

/// Another review is open, so only rechecks run. A file that was trashed in
/// Drive and moved to recovery here is gone on both sides. When its folder is
/// trashed as well, that folder can be moved to recovery too.
#[test]
fn a_recovered_file_does_not_block_the_recovery_of_its_folder() {
    let coordinator = paired("base");
    let mut state = coordinator.snapshot();
    let saved = state.baseline[FILE_ID].clone();
    let folder = BaselineEntry {
        kind: "folder".to_string(),
        content_hash: None,
        remote_id: "folder".to_string(),
        relative_path: "their".into(),
        ..saved.clone()
    };
    state.baseline.insert("folder".to_string(), folder);
    for name in ["a.txt", "b.txt"] {
        let path = Path::new("their").join(name);
        let entry = BaselineEntry {
            remote_id: name.to_string(),
            parent_id: Some("folder".to_string()),
            relative_path: path,
            ..saved.clone()
        };
        state.baseline.insert(name.to_string(), entry);
    }
    let coordinator = MirrorCoordinator::new(state);
    let directory = LocalEntry {
        content_hash: None,
        size_bytes: 0,
        is_directory: true,
        ..local("their", "")
    };
    let here = [
        directory,
        local("their/b.txt", "base"),
        local("report.txt", "base"),
    ];
    recheck(&coordinator, &[], &here);

    let state = coordinator.snapshot();
    assert!(!state.baseline.contains_key("a.txt"), "gone on both sides");
    assert_eq!(state.baseline.len(), 3);
    let folder = state
        .reviews
        .iter()
        .find(|review| review.is_directory)
        .expect("the folder's review");
    reviewed_local_subtree_matches_baseline(folder, &state.baseline, &here).unwrap();

    // Not gone: the scan met something there that it cannot sync.
    let mut unread = scan(&here[..2]);
    unread.issues.push(LocalPathIssue {
        path: "report.txt".into(),
        reason: "it is a link".to_string(),
        kind: LocalIssueKind::NotAFile,
        is_file: false,
        size_bytes: None,
        content_hash: None,
    });
    let mut run = coordinator.begin_run().unwrap();
    run.plan(&[], &unread, Utc::now()).unwrap();
    assert!(run.state().baseline.contains_key(FILE_ID));
}
