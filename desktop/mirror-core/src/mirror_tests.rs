//! Reconciliation planner and coordinator regression coverage.

use std::fs;

use super::*;
use crate::{DesktopState, DirectoryIdentity, MirrorCoordinator, SyncPair, SyncStatus};

#[path = "mirror_tests/convergence.rs"]
mod convergence;

#[path = "mirror_tests/upload_plan_witness.rs"]
mod upload_plan_witness;

#[path = "mirror_tests/unsynced_names.rs"]
mod unsynced_names;

const WHEN: &str = "2026-08-12T17:30:45Z";

fn timestamp() -> DateTime<Utc> {
    WHEN.parse().unwrap()
}

fn remote(id: &str, hash: &str, revision: i64) -> RemoteEntry {
    RemoteEntry {
        id: id.into(),
        parent_id: None,
        name: "report.pdf".into(),
        kind: RemoteEntryKind::File,
        revision,
        content_hash: Some(hash.into()),
        size_bytes: Some(2),
        trashed: false,
    }
}

fn local(hash: &str, size_bytes: u64) -> LocalEntry {
    local_at("report.pdf", hash, size_bytes)
}

fn local_at(path: &str, hash: &str, size_bytes: u64) -> LocalEntry {
    LocalEntry {
        relative_path: PathBuf::from(path),
        content_hash: Some(hash.into()),
        size_bytes,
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

fn local_directory(path: &str) -> LocalEntry {
    LocalEntry {
        relative_path: PathBuf::from(path),
        content_hash: None,
        size_bytes: 0,
        is_directory: true,
        directory_identity: None,
    }
}

fn directory_identity(byte: u8) -> DirectoryIdentity {
    DirectoryIdentity::windows(42, [byte; 16])
}

fn local_directory_with_identity(path: &str, byte: u8) -> LocalEntry {
    LocalEntry {
        directory_identity: Some(directory_identity(byte)),
        ..local_directory(path)
    }
}

fn folder_baseline(id: &str, path: &str, revision: i64, identity: Option<u8>) -> BaselineEntry {
    BaselineEntry {
        remote_id: id.to_string(),
        parent_id: None,
        relative_path: PathBuf::from(path),
        kind: "folder".to_string(),
        content_hash: None,
        revision,
        directory_identity: identity.map(directory_identity),
    }
}

fn file_baseline(
    id: &str,
    parent_id: &str,
    path: &str,
    hash: &str,
    revision: i64,
) -> BaselineEntry {
    BaselineEntry {
        remote_id: id.to_string(),
        parent_id: Some(parent_id.to_string()),
        relative_path: PathBuf::from(path),
        kind: "file".to_string(),
        content_hash: Some(hash.to_string()),
        revision,
        directory_identity: None,
    }
}

fn folder_remote(id: &str, name: &str, revision: i64) -> RemoteEntry {
    RemoteEntry {
        id: id.to_string(),
        parent_id: None,
        name: name.to_string(),
        kind: RemoteEntryKind::Folder,
        revision,
        content_hash: None,
        size_bytes: None,
        trashed: false,
    }
}

fn baseline() -> BTreeMap<String, BaselineEntry> {
    BTreeMap::from([(
        "f1".into(),
        BaselineEntry {
            remote_id: "f1".into(),
            parent_id: None,
            relative_path: PathBuf::from("report.pdf"),
            kind: "file".into(),
            content_hash: Some("base".into()),
            revision: 1,
            directory_identity: None,
        },
    )])
}

#[test]
fn both_changed_preserves_a_named_conflict_copy() {
    let plan = plan_reconciliation(
        &baseline(),
        None,
        &[remote("f1", "remote", 2)],
        &[local("local", 2)],
        timestamp(),
    )
    .unwrap();
    assert!(matches!(
        plan.actions.as_slice(),
        [SyncAction::WriteRemoteConflictCopy { conflict_path, .. }]
            if conflict_path == &PathBuf::from("report (Drive conflict 2026-08-12 173045).pdf")
    ));
    assert_eq!(plan.reviews[0].kind, ReviewKind::ContentConflict);
    assert_eq!(plan.reviews[0].id, "ContentConflict:report.pdf");
}

#[test]
fn pending_content_conflict_keeps_its_written_copy_path_on_recheck() {
    let first = plan_reconciliation(
        &baseline(),
        None,
        &[remote("f1", "remote", 2)],
        &[local("local", 2)],
        timestamp(),
    )
    .unwrap();
    let mut recheck = plan_reconciliation(
        &baseline(),
        None,
        &[remote("f1", "remote", 2)],
        &[local("local", 2)],
        "2026-08-12T17:31:45Z".parse().unwrap(),
    )
    .unwrap();

    crate::conflicts::stabilize_pending_content_conflicts(&mut recheck, &first.reviews);

    assert_eq!(recheck.reviews, first.reviews);
    assert!(matches!(
        (&first.actions[0], &recheck.actions[0]),
        (
            SyncAction::WriteRemoteConflictCopy {
                conflict_path: first_path,
                ..
            },
            SyncAction::WriteRemoteConflictCopy {
                conflict_path: recheck_path,
                ..
            }
        ) if first_path == recheck_path
    ));
}

#[test]
fn pending_content_conflict_never_reuses_an_unrelated_or_escaping_path() {
    let mut pending = plan_reconciliation(
        &baseline(),
        None,
        &[remote("f1", "remote", 2)],
        &[local("local", 2)],
        timestamp(),
    )
    .unwrap()
    .reviews;
    pending[0].relative_path = PathBuf::from("../outside.txt");
    let mut recheck = plan_reconciliation(
        &baseline(),
        None,
        &[remote("f1", "remote", 2)],
        &[local("local", 2)],
        "2026-08-12T17:31:45Z".parse().unwrap(),
    )
    .unwrap();
    let generated = recheck.reviews[0].relative_path.clone();

    crate::conflicts::stabilize_pending_content_conflicts(&mut recheck, &pending);

    assert_eq!(recheck.reviews[0].relative_path, generated);
    assert_ne!(recheck.reviews[0].relative_path, pending[0].relative_path);
}

#[test]
fn deletes_are_reviews_never_actions() {
    let plan = plan_reconciliation(
        &baseline(),
        None,
        &[remote("f1", "base", 1)],
        &[],
        timestamp(),
    )
    .unwrap();
    assert!(plan.actions.is_empty());
    assert_eq!(plan.reviews[0].kind, ReviewKind::LocalDeletion);
    assert_eq!(
        plan.reviews[0].actions,
        vec![
            ReviewAction::DeleteFromDrive,
            ReviewAction::RestoreLocalCopy
        ]
    );
}

#[test]
fn deleted_local_folder_confirmation_keeps_the_saved_descendant_impact() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            BaselineEntry {
                remote_id: "folder".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("Projects"),
                kind: "folder".to_string(),
                content_hash: None,
                revision: 1,
                directory_identity: None,
            },
        ),
        (
            "child".to_string(),
            BaselineEntry {
                remote_id: "child".to_string(),
                parent_id: Some("folder".to_string()),
                relative_path: PathBuf::from("Projects/brief.md"),
                kind: "file".to_string(),
                content_hash: Some("base".to_string()),
                revision: 1,
                directory_identity: None,
            },
        ),
    ]);
    let remote = vec![
        RemoteEntry {
            id: "folder".to_string(),
            parent_id: None,
            name: "Projects".to_string(),
            kind: RemoteEntryKind::Folder,
            revision: 1,
            content_hash: None,
            size_bytes: None,
            trashed: false,
        },
        RemoteEntry {
            id: "child".to_string(),
            parent_id: Some("folder".to_string()),
            name: "brief.md".to_string(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some("base".to_string()),
            size_bytes: Some(1),
            trashed: false,
        },
    ];
    let plan = plan_reconciliation(&baseline, None, &remote, &[], timestamp()).unwrap();
    let folder_review = plan
        .reviews
        .iter()
        .find(|item| item.relative_path == Path::new("Projects"))
        .unwrap();
    assert_eq!(folder_review.kind, ReviewKind::LocalDeletion);
    assert_eq!(folder_review.descendant_count, 1);
    assert!(folder_review.is_directory);
    assert_eq!(folder_review.actions, vec![ReviewAction::RestoreLocalCopy]);
}

#[test]
fn remote_delete_never_resurrects_the_local_file_as_upload_new() {
    let plan =
        plan_reconciliation(&baseline(), None, &[], &[local("base", 2)], timestamp()).unwrap();
    assert_eq!(plan.reviews[0].kind, ReviewKind::RemoteDeletion);
    assert!(!plan
        .actions
        .iter()
        .any(|action| matches!(action, SyncAction::UploadNew { .. })));
}

#[test]
fn unbaselined_remote_never_downloads_over_existing_local_bytes() {
    let plan = plan_reconciliation(
        &BTreeMap::new(),
        None,
        &[remote("new", "remote", 1)],
        &[local("local", 2)],
        timestamp(),
    )
    .unwrap();
    assert!(plan.actions.is_empty());
    assert_eq!(plan.reviews[0].kind, ReviewKind::PathConflict);
}

#[test]
fn unique_local_file_rename_moves_the_same_remote_id_with_its_baseline_revision() {
    let plan = plan_reconciliation(
        &baseline(),
        None,
        &[remote("f1", "base", 1)],
        &[local_at("renamed.pdf", "base", 2)],
        timestamp(),
    )
    .unwrap();
    assert!(plan.reviews.is_empty());
    assert!(matches!(
        plan.actions.as_slice(),
        [SyncAction::MoveRemote {
            remote_id,
            from,
            to,
            base_revision: 1,
            ..
        }] if remote_id == "f1" && from == Path::new("report.pdf") && to == Path::new("renamed.pdf")
    ));
    assert!(!plan
        .actions
        .iter()
        .any(|action| matches!(action, SyncAction::UploadNew { .. })));
}

#[test]
fn unchanged_exact_baseline_path_is_not_mistaken_for_another_missing_file() {
    let baseline = BTreeMap::from([
        (
            "a".to_string(),
            BaselineEntry {
                remote_id: "a".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("a.txt"),
                kind: "file".to_string(),
                content_hash: Some("same".to_string()),
                revision: 1,
                directory_identity: None,
            },
        ),
        (
            "b".to_string(),
            BaselineEntry {
                remote_id: "b".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("b.txt"),
                kind: "file".to_string(),
                content_hash: Some("same".to_string()),
                revision: 1,
                directory_identity: None,
            },
        ),
    ]);
    let remote = vec![
        RemoteEntry {
            id: "a".to_string(),
            parent_id: None,
            name: "a.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some("same".to_string()),
            size_bytes: Some(4),
            trashed: false,
        },
        RemoteEntry {
            id: "b".to_string(),
            parent_id: None,
            name: "b.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some("same".to_string()),
            size_bytes: Some(4),
            trashed: false,
        },
    ];
    let plan = plan_reconciliation(
        &baseline,
        None,
        &remote,
        &[local_at("b.txt", "same", 4)],
        timestamp(),
    )
    .unwrap();
    assert!(plan.actions.is_empty());
    assert!(plan.reviews.iter().any(|review| {
        review.kind == ReviewKind::LocalDeletion && review.relative_path == Path::new("a.txt")
    }));
    assert!(!plan
        .reviews
        .iter()
        .any(|review| review.kind == ReviewKind::UnsupportedTransfer));
}

#[test]
fn ambiguous_same_hash_file_rename_is_a_deletion_to_decide() {
    let plan = plan_reconciliation(
        &baseline(),
        None,
        &[remote("f1", "base", 1)],
        &[
            local_at("first-name.pdf", "base", 2),
            local_at("second-name.pdf", "base", 2),
        ],
        timestamp(),
    )
    .unwrap();
    assert!(plan
        .actions
        .iter()
        .all(|action| matches!(action, SyncAction::UploadNew { .. })));
    assert!(plan.reviews.iter().any(|review| {
        review.kind == ReviewKind::LocalDeletion && review.relative_path == Path::new("report.pdf")
    }));
}

#[test]
fn folders_do_not_infer_a_rename_from_a_shared_none_hash() {
    let baseline = BTreeMap::from([
        (
            "a".to_string(),
            BaselineEntry {
                remote_id: "a".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("A"),
                kind: "folder".to_string(),
                content_hash: None,
                revision: 1,
                directory_identity: None,
            },
        ),
        (
            "b".to_string(),
            BaselineEntry {
                remote_id: "b".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("B"),
                kind: "folder".to_string(),
                content_hash: None,
                revision: 1,
                directory_identity: None,
            },
        ),
    ]);
    let remote = vec![
        RemoteEntry {
            id: "a".to_string(),
            parent_id: None,
            name: "A".to_string(),
            kind: RemoteEntryKind::Folder,
            revision: 1,
            content_hash: None,
            size_bytes: None,
            trashed: false,
        },
        RemoteEntry {
            id: "b".to_string(),
            parent_id: None,
            name: "B".to_string(),
            kind: RemoteEntryKind::Folder,
            revision: 1,
            content_hash: None,
            size_bytes: None,
            trashed: false,
        },
    ];
    let local = [LocalEntry {
        relative_path: PathBuf::from("B"),
        content_hash: None,
        size_bytes: 0,
        is_directory: true,
        directory_identity: None,
    }];
    let plan = plan_reconciliation(&baseline, None, &remote, &local, timestamp()).unwrap();
    assert!(plan.actions.is_empty());
    assert!(plan.reviews.iter().any(|review| {
        review.kind == ReviewKind::LocalDeletion && review.relative_path == Path::new("A")
    }));
    assert!(!plan
        .reviews
        .iter()
        .any(|review| review.kind == ReviewKind::UnsupportedTransfer));
}

#[test]
fn download_precondition_detects_post_scan_create_and_edit() {
    let absent = DownloadPrecondition::Absent;
    assert!(download_precondition_matches(&absent, None));
    assert!(!download_precondition_matches(
        &absent,
        Some(&local_at("report.pdf", "created-after-scan", 18))
    ));

    let observed = local_at("report.pdf", "base", 2);
    let exact = DownloadPrecondition::observed(Some(&observed));
    assert!(download_precondition_matches(&exact, Some(&observed)));
    assert!(!download_precondition_matches(
        &exact,
        Some(&local_at("report.pdf", "edited-after-scan", 22))
    ));
    assert!(!download_precondition_matches(&exact, None));
}

#[test]
fn exact_tracked_remote_updates_publish_without_a_private_backup() {
    let local = local_at("report.pdf", "base", 2);
    let expected = DownloadPrecondition::observed(Some(&local));
    for _ in 0..3 {
        assert_eq!(
            download_publication_disposition(&expected, Some(&local)),
            DownloadPublicationDisposition::PublishReplacing
        );
    }
}

#[test]
fn changed_local_body_or_publish_failure_leaves_the_tracked_bytes_in_place() {
    let original = local_at("report.pdf", "base", 2);
    let expected = DownloadPrecondition::observed(Some(&original));
    let late_edit = local_at("report.pdf", "late-edit", 9);
    assert_eq!(
        download_publication_disposition(&expected, Some(&late_edit)),
        DownloadPublicationDisposition::NeedsReviewWithoutMutation
    );
    // The unchanged case is eligible for a single native replacement with
    // no app-owned backup path. A native failure remains a review in the
    // Windows executor and the original path is never renamed away first.
    assert_eq!(
        download_publication_disposition(&expected, Some(&original)),
        DownloadPublicationDisposition::PublishReplacing
    );
}

#[test]
fn only_an_absent_destination_allows_a_nonreplacing_drive_publish() {
    assert_eq!(
        download_publication_disposition(&DownloadPrecondition::Absent, None),
        DownloadPublicationDisposition::PublishNonReplacing
    );
    assert_eq!(
        download_publication_disposition(
            &DownloadPrecondition::Absent,
            Some(&local_at("report.pdf", "user-created", 12))
        ),
        DownloadPublicationDisposition::NeedsReviewWithoutMutation
    );
}

#[test]
fn unchanged_file_follows_an_inbound_remote_move_without_a_duplicate() {
    let mut moved = remote("f1", "base", 2);
    moved.name = "renamed.pdf".to_string();
    let plan = plan_reconciliation(
        &baseline(),
        None,
        &[moved],
        &[local("base", 2)],
        timestamp(),
    )
    .unwrap();
    assert!(matches!(
        plan.actions.as_slice(),
        [SyncAction::MoveLocal { from, to, precondition, .. }]
            if from == Path::new("report.pdf")
                && to == Path::new("renamed.pdf")
                && *precondition == DownloadPrecondition::ExactLocal {
                    content_hash: Some("base".to_string()),
                    size_bytes: 2,
                    is_directory: false,
                }
    ));
    assert!(plan.reviews.is_empty());
}

#[test]
fn inbound_remote_move_with_a_changed_body_moves_then_replaces_the_baseline_file() {
    let mut moved = remote("f1", "remote", 2);
    moved.name = "renamed.pdf".to_string();
    let plan = plan_reconciliation(
        &baseline(),
        None,
        &[moved],
        &[local("base", 2)],
        timestamp(),
    )
    .unwrap();
    assert!(matches!(
        plan.actions.as_slice(),
        [
            SyncAction::MoveLocal { from, to, .. },
            SyncAction::Download { relative_path, precondition, .. }
        ] if from == Path::new("report.pdf")
            && to == Path::new("renamed.pdf")
            && relative_path == Path::new("renamed.pdf")
            && *precondition == DownloadPrecondition::ExactLocal {
                content_hash: Some("base".to_string()),
                size_bytes: 2,
                is_directory: false,
            }
    ));
    assert!(plan.reviews.is_empty());
}

#[test]
fn interrupted_inbound_file_move_resumes_the_download_at_the_new_path() {
    let mut moved = remote("f1", "remote", 2);
    moved.name = "renamed.pdf".to_string();

    // First pass pairs an atomic local move with a verified replacement.
    let first = plan_reconciliation(
        &baseline(),
        None,
        &[moved.clone()],
        &[local("base", 2)],
        timestamp(),
    )
    .unwrap();
    assert!(matches!(
        first.actions.as_slice(),
        [SyncAction::MoveLocal { .. }, SyncAction::Download { .. }]
    ));

    // Simulate a connection stop after the move: the old baseline body is
    // now exactly at Drive's current path. This is one unambiguous file
    // identity, so resume the download rather than reporting PathConflict.
    let second = plan_reconciliation(
        &baseline(),
        None,
        &[moved],
        &[local_at("renamed.pdf", "base", 2)],
        timestamp(),
    )
    .unwrap();
    assert!(matches!(
        second.actions.as_slice(),
        [SyncAction::Download {
            relative_path,
            precondition: DownloadPrecondition::ExactLocal {
                content_hash: Some(hash),
                size_bytes: 2,
                is_directory: false,
            },
            ..
        }] if relative_path == Path::new("renamed.pdf") && hash == "base"
    ));
    assert!(second.reviews.is_empty());

    let mut move_only = remote("f1", "base", 2);
    move_only.name = "renamed.pdf".to_string();
    let converged = plan_reconciliation(
        &baseline(),
        None,
        &[move_only],
        &[local_at("renamed.pdf", "base", 2)],
        timestamp(),
    )
    .unwrap();
    assert!(converged.actions.is_empty());
    assert!(converged.reviews.is_empty());
}

/// A folder with an unchanged file, one that changed on one side, and a new
/// local one, as `Projects` and as `Renamed`.
fn renamed_projects(drive: &str, body: &str, here: &str, mine: &str) -> ReconcilePlan {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "steady".to_string(),
            file_baseline("steady", "folder", "Projects/steady.md", "steady", 1),
        ),
        (
            "changed".to_string(),
            file_baseline("changed", "folder", "Projects/changed.md", "base", 1),
        ),
    ]);
    let file = |id: &str, hash: &str| RemoteEntry {
        parent_id: Some("folder".to_string()),
        name: format!("{id}.md"),
        ..remote(id, hash, if hash == "remote-change" { 2 } else { 1 })
    };
    let revision = if drive == "Projects" { 1 } else { 2 };
    let remote = vec![
        folder_remote("folder", drive, revision),
        file("steady", "steady"),
        file("changed", body),
    ];
    let local = [
        local_directory_with_identity(here, 1),
        local_at(&format!("{here}/steady.md"), "steady", 6),
        local_at(&format!("{here}/changed.md"), mine, 4),
        local_at(&format!("{here}/local-only.md"), "local-only", 10),
    ];
    plan_reconciliation(&baseline, None, &remote, &local, timestamp()).unwrap()
}

#[test]
fn inbound_folder_rename_takes_changed_and_new_files_along() {
    let plan = renamed_projects("Renamed", "remote-change", "Projects", "base");
    assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
    assert!(
        matches!(plan.actions.as_slice(), [
            SyncAction::MoveLocal { folder_precondition: Some(folder), .. },
            SyncAction::Download { relative_path: changed, .. },
            SyncAction::UploadNew { relative_path: new, .. },
        ] if folder.entries.contains_key(Path::new("local-only.md"))
            && changed == Path::new("Renamed/changed.md")
            && new == Path::new("Renamed/local-only.md")),
        "{:?}",
        plan.actions
    );
}

#[test]
fn outbound_folder_rename_takes_changed_and_new_files_along() {
    let plan = renamed_projects("Projects", "base", "Renamed", "local-change");
    assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
    assert!(
        matches!(plan.actions.as_slice(), [
            SyncAction::MoveRemote { folder_precondition: Some(_), .. },
            SyncAction::UploadNew { relative_path: new, .. },
            SyncAction::UploadExisting { relative_path: changed, .. },
        ] if changed == Path::new("Renamed/changed.md")
            && new == Path::new("Renamed/local-only.md")),
        "{:?}",
        plan.actions
    );
}

#[test]
fn empty_folder_rename_uses_only_its_persisted_ntfs_identity() {
    let baseline = BTreeMap::from([(
        "folder".to_string(),
        folder_baseline("folder", "Projects", 1, Some(1)),
    )]);
    let plan = plan_reconciliation(
        &baseline,
        None,
        &[folder_remote("folder", "Projects", 1)],
        &[local_directory_with_identity("Renamed", 1)],
        timestamp(),
    )
    .unwrap();
    assert!(plan.reviews.is_empty());
    assert!(matches!(
        plan.actions.as_slice(),
        [SyncAction::MoveRemote {
            remote_id,
            from,
            to,
            base_revision: 1,
            folder_precondition: Some(_),
        }] if remote_id == "folder" && from == Path::new("Projects") && to == Path::new("Renamed")
    ));
}

#[test]
fn nonempty_inbound_folder_rename_moves_only_the_root_then_downloads_child_body() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child".to_string(),
            file_baseline("child", "folder", "Projects/report.txt", "base", 1),
        ),
    ]);
    let remote = vec![
        folder_remote("folder", "Renamed", 2),
        RemoteEntry {
            id: "child".to_string(),
            parent_id: Some("folder".to_string()),
            name: "report.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 2,
            content_hash: Some("remote".to_string()),
            size_bytes: Some(6),
            trashed: false,
        },
    ];
    let plan = plan_reconciliation(
        &baseline,
        None,
        &remote,
        &[
            local_directory_with_identity("Projects", 1),
            local_at("Projects/report.txt", "base", 4),
        ],
        timestamp(),
    )
    .unwrap();
    assert!(plan.reviews.is_empty());
    assert!(matches!(
        plan.actions.as_slice(),
        [
            SyncAction::MoveLocal { folder_precondition: Some(_), .. },
            SyncAction::Download { remote_id, relative_path, .. },
        ] if remote_id == "child" && relative_path == Path::new("Renamed/report.txt")
    ));
    assert_eq!(
        plan.actions
            .iter()
            .filter(|action| matches!(action, SyncAction::MoveLocal { .. }))
            .count(),
        1
    );
}

#[test]
fn inbound_folder_remote_witness_rejects_preflight_and_postmove_manifest_divergence() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child".to_string(),
            file_baseline("child", "folder", "Projects/report.txt", "base", 1),
        ),
    ]);
    let remote = vec![
        folder_remote("folder", "Renamed", 2),
        RemoteEntry {
            id: "child".to_string(),
            parent_id: Some("folder".to_string()),
            name: "report.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 2,
            content_hash: Some("remote".to_string()),
            size_bytes: Some(6),
            trashed: false,
        },
    ];
    let plan = plan_reconciliation(
        &baseline,
        None,
        &remote,
        &[
            local_directory_with_identity("Projects", 1),
            local_at("Projects/report.txt", "base", 4),
        ],
        timestamp(),
    )
    .unwrap();
    let witness = plan
        .actions
        .iter()
        .find_map(|action| match action {
            SyncAction::MoveLocal {
                folder_precondition: Some(precondition),
                ..
            } => Some(precondition),
            _ => None,
        })
        .expect("inbound folder move carries a remote witness");
    assert!(folder_remote_witness_matches(witness, None, &remote));

    // This is both the executor's preflight seam and its post-native-rename
    // seam: a changed child body/revision blocks the native root move
    // before it starts, or stops all descendants/baseline afterward.
    let mut changed_child = remote.clone();
    let child = changed_child
        .iter_mut()
        .find(|entry| entry.id == "child")
        .unwrap();
    child.revision = 3;
    child.content_hash = Some("changed-again".to_string());
    assert!(!folder_remote_witness_matches(
        witness,
        None,
        &changed_child
    ));

    let mut extra_descendant = remote.clone();
    extra_descendant.push(RemoteEntry {
        id: "extra".to_string(),
        parent_id: Some("folder".to_string()),
        name: "extra.txt".to_string(),
        kind: RemoteEntryKind::File,
        revision: 1,
        content_hash: Some("extra".to_string()),
        size_bytes: Some(5),
        trashed: false,
    });
    assert!(!folder_remote_witness_matches(
        witness,
        None,
        &extra_descendant
    ));
}

#[test]
fn inbound_folder_remote_witness_binds_the_selected_root_effective_location() {
    let baseline = BTreeMap::from([(
        "folder".to_string(),
        folder_baseline("folder", "Projects", 1, Some(1)),
    )]);
    let remote = vec![
        RemoteEntry {
            id: "workspace".to_string(),
            parent_id: Some("account".to_string()),
            name: "Selected workspace".to_string(),
            kind: RemoteEntryKind::Folder,
            revision: 7,
            content_hash: None,
            size_bytes: None,
            trashed: false,
        },
        RemoteEntry {
            id: "account".to_string(),
            parent_id: None,
            name: "Account root".to_string(),
            kind: RemoteEntryKind::Folder,
            revision: 4,
            content_hash: None,
            size_bytes: None,
            trashed: false,
        },
        RemoteEntry {
            id: "folder".to_string(),
            parent_id: Some("workspace".to_string()),
            name: "Renamed".to_string(),
            kind: RemoteEntryKind::Folder,
            revision: 2,
            content_hash: None,
            size_bytes: None,
            trashed: false,
        },
    ];
    let plan = plan_reconciliation(
        &baseline,
        Some("workspace"),
        &remote,
        &[local_directory_with_identity("Projects", 1)],
        timestamp(),
    )
    .unwrap();
    let witness = plan
        .actions
        .iter()
        .find_map(|action| match action {
            SyncAction::MoveLocal {
                folder_precondition: Some(precondition),
                ..
            } => Some(precondition),
            _ => None,
        })
        .expect("selected-root inbound move carries a witness");
    assert!(folder_remote_witness_matches(
        witness,
        Some("workspace"),
        &remote
    ));

    let mut moved_selected_root = remote.clone();
    let selected_root = moved_selected_root
        .iter_mut()
        .find(|entry| entry.id == "workspace")
        .unwrap();
    selected_root.parent_id = None;
    selected_root.revision = 8;
    assert!(!folder_remote_witness_matches(
        witness,
        Some("workspace"),
        &moved_selected_root
    ));
}

/// The folder is gone, and another one or two copies are new. Its ID stays with
/// the folder in Drive, which can be restored here.
#[test]
fn delete_recreate_or_copy_never_reuses_a_folder_remote_id() {
    let baseline = BTreeMap::from([(
        "folder".to_string(),
        folder_baseline("folder", "Projects", 1, Some(1)),
    )]);
    for local in [
        vec![local_directory_with_identity("Renamed", 2)],
        vec![
            local_directory_with_identity("First", 1),
            local_directory_with_identity("Second", 1),
        ],
    ] {
        let plan = plan_reconciliation(
            &baseline,
            None,
            &[folder_remote("folder", "Projects", 1)],
            &local,
            timestamp(),
        )
        .unwrap();
        assert!(plan
            .actions
            .iter()
            .all(|action| matches!(action, SyncAction::UploadNew { .. })));
        assert!(matches!(
            plan.reviews.as_slice(),
            [ReviewItem {
                kind: ReviewKind::LocalDeletion,
                is_directory: true,
                ..
            }]
        ));
    }
}

#[test]
fn legacy_identity_missing_never_auto_moves_then_future_identity_enables_empty_rename() {
    let legacy = BTreeMap::from([(
        "folder".to_string(),
        folder_baseline("folder", "Projects", 1, None),
    )]);
    let legacy_plan = plan_reconciliation(
        &legacy,
        None,
        &[folder_remote("folder", "Projects", 1)],
        &[local_directory_with_identity("Renamed", 1)],
        timestamp(),
    )
    .unwrap();
    assert!(matches!(
        legacy_plan.actions.as_slice(),
        [SyncAction::UploadNew { .. }]
    ));
    assert_eq!(legacy_plan.reviews[0].kind, ReviewKind::LocalDeletion);

    // This represents the baseline persisted after an unchanged v1 pair
    // was scanned by the checked Windows handle path.
    let observed = BTreeMap::from([(
        "folder".to_string(),
        folder_baseline("folder", "Projects", 1, Some(1)),
    )]);
    let moved_plan = plan_reconciliation(
        &observed,
        None,
        &[folder_remote("folder", "Projects", 1)],
        &[local_directory_with_identity("Renamed", 1)],
        timestamp(),
    )
    .unwrap();
    assert!(matches!(
        moved_plan.actions.as_slice(),
        [SyncAction::MoveRemote {
            folder_precondition: Some(_),
            ..
        }]
    ));
}

#[test]
fn a_folder_whose_new_name_is_taken_here_is_one_review_that_names_it() {
    let baseline = BTreeMap::from([(
        "folder".to_string(),
        folder_baseline("folder", "Projects", 1, Some(1)),
    )]);
    let taken = [
        local_directory_with_identity("Projects", 1),
        local_directory_with_identity("Renamed", 2),
    ];
    let remote = [folder_remote("folder", "Renamed", 2)];
    let plan = plan_reconciliation(&baseline, None, &remote, &taken, timestamp()).unwrap();
    assert!(plan.actions.is_empty());
    let [review] = plan.reviews.as_slice() else {
        panic!("{:?}", plan.reviews);
    };
    assert!(review.kind == ReviewKind::PathConflict && review.is_directory);
    assert!(review.summary.contains("\u{201c}Renamed\u{201d}"));
    assert!(review.summary.contains("Rename that item here"));

    // Drive changed the folder but not its place: the local name is sent.
    let remote = [folder_remote("folder", "Projects", 2)];
    let local = [local_directory_with_identity("Mine", 1)];
    let plan = plan_reconciliation(&baseline, None, &remote, &local, timestamp()).unwrap();
    assert!(plan.reviews.is_empty());
    assert!(matches!(
        plan.actions.as_slice(),
        [SyncAction::MoveRemote {
            base_revision: 2,
            ..
        }]
    ));
}

#[test]
fn interrupted_inbound_folder_move_resumes_at_the_identity_bound_destination() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child".to_string(),
            file_baseline("child", "folder", "Projects/report.txt", "base", 1),
        ),
    ]);
    let remote = vec![
        folder_remote("folder", "Renamed", 2),
        RemoteEntry {
            id: "child".to_string(),
            parent_id: Some("folder".to_string()),
            name: "report.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 2,
            content_hash: Some("remote".to_string()),
            size_bytes: Some(6),
            trashed: false,
        },
    ];
    let plan = plan_reconciliation(
        &baseline,
        None,
        &remote,
        &[
            local_directory_with_identity("Renamed", 1),
            local_at("Renamed/report.txt", "base", 4),
        ],
        timestamp(),
    )
    .unwrap();
    assert!(plan.reviews.is_empty());
    assert!(matches!(
        plan.actions.as_slice(),
        [SyncAction::Download { relative_path, .. }]
            if relative_path == Path::new("Renamed/report.txt")
    ));
}

/// The folder has its new name already, here as in Drive. What is in it is
/// planned there in the ordinary way.
#[test]
fn a_folder_with_its_new_name_on_both_sides_is_planned_there() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child".to_string(),
            BaselineEntry {
                parent_id: Some("folder".to_string()),
                ..folder_baseline("child", "Projects/Child", 1, Some(2))
            },
        ),
    ]);
    let remote = vec![
        folder_remote("folder", "Renamed", 2),
        RemoteEntry {
            parent_id: Some("folder".to_string()),
            ..folder_remote("child", "Child", 1)
        },
    ];
    let plan = |inside: &[LocalEntry]| {
        let mut local = vec![local_directory_with_identity("Renamed", 1)];
        local.extend_from_slice(inside);
        plan_reconciliation(&baseline, None, &remote, &local, timestamp()).unwrap()
    };
    let extra = plan(&[
        local_directory_with_identity("Renamed/Child", 2),
        local_at("Renamed/extra.txt", "extra", 5),
    ]);
    assert!(extra.reviews.is_empty(), "{:?}", extra.reviews);
    assert!(matches!(
        extra.actions.as_slice(),
        [SyncAction::UploadNew { .. }]
    ));
    let missing = plan(&[]);
    assert_eq!(missing.reviews[0].kind, ReviewKind::LocalDeletion);
    assert_eq!(missing.reviews[0].relative_path, Path::new("Renamed/Child"));
    let made_again = plan(&[local_directory_with_identity("Renamed/Child", 3)]);
    assert!(made_again.actions.is_empty() && made_again.reviews.is_empty());
}

/// Somebody deletes a shared folder and makes a private one. Drive must not
/// rename the shared one to it: its people could then open the private files.
#[test]
fn another_folder_never_takes_the_place_of_a_deleted_one() {
    let known = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "shared", 1, Some(1)),
        ),
        (
            "file".to_string(),
            file_baseline("file", "folder", "shared/plan.txt", "plan", 1),
        ),
    ]);
    let row = RemoteEntry {
        parent_id: Some("folder".to_string()),
        name: "plan.txt".to_string(),
        ..remote("file", "plan", 1)
    };
    let remote = [folder_remote("folder", "shared", 1), row];
    let plan = |local: &[LocalEntry]| {
        let plan = plan_reconciliation(&known, None, &remote, local, timestamp()).unwrap();
        let mut actions = plan.actions.iter();
        let renamed = actions.any(|action| matches!(action, SyncAction::MoveRemote { .. }));
        assert!(!renamed, "{:?}", plan.actions);
        assert_eq!(plan.reviews.len(), 1, "{:?}", plan.reviews);
        assert_eq!(plan.reviews[0].kind, ReviewKind::LocalDeletion);
        plan
    };
    let private = plan(&[
        local_directory_with_identity("private", 2),
        local_at("private/salary.txt", "salary", 6),
    ]);
    assert_eq!(private.reviews[0].relative_path, Path::new("shared"));

    // The same name again is the same folder. Only what is missing is asked.
    let again = plan(&[
        local_directory_with_identity("shared", 2),
        local_at("shared/new.txt", "new", 3),
    ]);
    assert_eq!(again.reviews[0].relative_path, Path::new("shared/plan.txt"));
    assert!(matches!(
        again.actions.as_slice(),
        [SyncAction::UploadNew { relative_path, .. }]
            if relative_path == Path::new("shared/new.txt")
    ));

    // A file has its name now.
    let file = plan(&[local_at("shared", "a file", 6)]);
    assert!(file.actions.is_empty(), "{:?}", file.actions);
    assert_eq!(file.reviews[0].relative_path, Path::new("shared"));
}

/// Folders that go around in a circle are asked about once. Nothing in them
/// moves to another folder, and the answer lets every folder follow.
#[test]
fn folders_in_a_circle_are_one_question_that_names_what_to_rename() {
    let known = BTreeMap::from([
        ("a".to_string(), folder_baseline("a", "Private", 1, Some(1))),
        (
            "x".to_string(),
            file_baseline("x", "a", "Private/secret.txt", "secret", 1),
        ),
        ("b".to_string(), folder_baseline("b", "Shared", 1, Some(2))),
    ]);
    let secret = RemoteEntry {
        parent_id: Some("a".to_string()),
        name: "secret.txt".to_string(),
        ..remote("x", "secret", 1)
    };
    let here = |private: &str, shared: &str| {
        [
            local_directory_with_identity(private, 1),
            local_at(&format!("{private}/secret.txt"), "secret", 6),
            local_directory_with_identity(shared, 2),
        ]
    };
    let plan = |a: RemoteEntry, others: &[RemoteEntry], local: &[LocalEntry]| {
        let mut remote = vec![a, secret.clone()];
        remote.extend_from_slice(others);
        plan_reconciliation(&known, None, &remote, local, timestamp()).unwrap()
    };
    let question = |plan: ReconcilePlan| {
        assert!(plan.actions.is_empty(), "{:?}", plan.actions);
        let [review] = plan.reviews.as_slice() else {
            panic!("{:?}", plan.reviews);
        };
        assert_eq!(review.kind, ReviewKind::PathConflict);
        assert!(review.summary.contains("then choose Recheck review"));
        review.clone()
    };
    let row = |id: &str, name: &str| folder_remote(id, name, 2);

    // The names were swapped here. One of the two gets another name.
    let unchanged = [folder_remote("b", "Shared", 1)];
    let review = question(plan(
        folder_remote("a", "Private", 1),
        &unchanged,
        &here("Shared", "Private"),
    ));
    assert!(review.summary.contains("Rename one of the two"));
    let next = plan(
        folder_remote("a", "Private", 1),
        &unchanged,
        &here("Other", "Private"),
    );
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);
    assert!(
        matches!(next.actions.as_slice(), [
            SyncAction::MoveRemote { remote_id: a, .. },
            SyncAction::MoveRemote { remote_id: b, .. },
        ] if a == "a" && b == "b"),
        "{:?}",
        next.actions
    );

    // They were swapped in Drive.
    let swapped = [row("b", "Private")];
    let review = question(plan(
        row("a", "Shared"),
        &swapped,
        &here("Private", "Shared"),
    ));
    assert!(review.summary.contains("\u{201c}Shared\u{201d}"));
    assert!(review.summary.contains("Rename that item here"));
    let next = plan(row("a", "Shared"), &swapped, &here("Private", "Other"));
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);

    // Drive has a new folder with the same name around the old one.
    let inside = RemoteEntry {
        parent_id: Some("n".to_string()),
        ..row("a", "Private")
    };
    let around = [row("n", "Private"), folder_remote("b", "Shared", 1)];
    let review = question(plan(inside.clone(), &around, &here("Private", "Shared")));
    assert_eq!(review.relative_path, Path::new("Private"));
    assert!(review.summary.contains("Rename the one here"));
    let next = plan(inside, &around, &here("Other", "Shared"));
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);
    assert!(
        matches!(next.actions.as_slice(), [
            SyncAction::EnsureLocalDirectory { remote_id: n, .. },
            SyncAction::MoveLocal { remote_id: a, to, .. },
        ] if n == "n" && a == "a" && to == Path::new("Private/Private")),
        "{:?}",
        next.actions
    );
}

/// Thousands of folders that wait for each other, in a tree of 50,000 items. The
/// bound is far above what this takes, and far below a search per folder.
#[test]
fn many_folders_that_wait_for_each_other_are_planned_quickly() {
    let name = |number: usize| format!("Day {number:05}");
    let tree = |folders: usize| {
        let files = 50_000 / folders - 1;
        let mut known = BTreeMap::new();
        let mut remote = Vec::new();
        for number in 0..folders {
            let (id, path) = (format!("d{number}"), name(number));
            let mut saved = folder_baseline(&id, &path, 1, None);
            saved.directory_identity = Some(DirectoryIdentity::unix(1, number as u64));
            known.insert(id.clone(), saved);
            remote.push(folder_remote(&id, &path, 1));
            for file in 0..files {
                let file_id = format!("{id}-{file}");
                let at = format!("{path}/{file}");
                known.insert(
                    file_id.clone(),
                    file_baseline(&file_id, &id, &at, &file_id, 1),
                );
                remote.push(RemoteEntry {
                    parent_id: Some(id.clone()),
                    name: file.to_string(),
                    ..super::tests::remote(&file_id, &file_id, 1)
                });
            }
        }
        (known, remote)
    };
    let here = |known: &BTreeMap<String, BaselineEntry>, to: &dyn Fn(usize) -> usize| {
        let entries = known.values().map(|saved| {
            let path = saved.relative_path.to_str().unwrap();
            let number = path[4..9].parse().unwrap();
            let path = format!("{}{}", name(to(number)), &path[9..]);
            match (&saved.directory_identity, &saved.content_hash) {
                (Some(identity), _) => LocalEntry::directory(path.as_ref(), identity.clone()),
                (None, hash) => local_at(&path, hash.as_ref().unwrap(), 5),
            }
        });
        entries.collect::<Vec<_>>()
    };
    let quickly =
        |known: &BTreeMap<String, BaselineEntry>, remote: &[RemoteEntry], local: &[LocalEntry]| {
            let started = std::time::Instant::now();
            let plan = plan_reconciliation(known, None, remote, local, timestamp()).unwrap();
            let took = started.elapsed();
            println!(
                "{took:?}, {} steps, {} questions",
                plan.actions.len(),
                plan.reviews.len()
            );
            assert!(took < std::time::Duration::from_secs(30), "{took:?}");
            plan
        };

    let (known, mut remote) = tree(5_000);
    let swap = |number| number ^ 1;
    let plan = quickly(&known, &remote, &here(&known, &swap));
    assert!(plan.actions.is_empty() && plan.reviews.len() == 2_500);
    for row in remote
        .iter_mut()
        .filter(|row| row.id.starts_with('d') && !row.id.contains('-'))
    {
        (row.name, row.revision) = (name(swap(row.id[1..].parse().unwrap())), 2);
    }
    let plan = quickly(&known, &remote, &here(&known, &|number| number));
    assert!(plan.actions.is_empty() && plan.reviews.len() == 2_500);

    // One after the other, from the free end.
    let (known, mut remote) = tree(2_000);
    let plan = quickly(&known, &remote, &here(&known, &|number| number + 1));
    assert!(plan.reviews.is_empty() && plan.actions.len() == 2_000);
    for row in remote.iter_mut().filter(|row| !row.id.contains('-')) {
        (row.name, row.revision) = (name(row.id[1..].parse::<usize>().unwrap() + 1), 2);
    }
    let plan = quickly(&known, &remote, &here(&known, &|number| number));
    assert!(plan.reviews.is_empty() && plan.actions.len() == 2_000);
}

/// Up to 0.1.15 the saved identity of a Linux folder had no birth time.
#[test]
fn a_folder_saved_without_its_birth_time_is_the_same_at_its_path() {
    let number = DirectoryIdentity::unix(1, 5);
    let mut saved = folder_baseline("folder", "Projects", 1, Some(1));
    saved.directory_identity = Some(number.clone());
    let known = BTreeMap::from([("folder".to_string(), saved)]);
    let born = number.clone().born(77);
    let here = |path: &str| LocalEntry::directory(path.as_ref(), born.clone());
    let plan = |remote: &[RemoteEntry], local: LocalEntry| {
        plan_from_shared(&known, None, remote, &scan(&[local]), timestamp()).unwrap()
    };

    let unchanged = [folder_remote("folder", "Projects", 1)];
    let (quiet, next) = plan(&unchanged, here("Projects"));
    assert!(quiet.actions.is_empty() && quiet.reviews.is_empty());
    assert_eq!(next["folder"].directory_identity, Some(born.clone()));

    let (renamed, _) = plan(&[folder_remote("folder", "Neu", 2)], here("Projects"));
    assert!(renamed.reviews.is_empty());
    assert!(matches!(
        renamed.actions.as_slice(),
        [SyncAction::MoveLocal { .. }]
    ));

    // Trashed in Drive: a question that was open can still be answered.
    let (trashed, next) = plan(&[], here("Projects"));
    let [question] = trashed.reviews.as_slice() else {
        panic!("{:?}", trashed.reviews);
    };
    assert_eq!(question.kind, ReviewKind::RemoteDeletion);
    for baseline in [&known, &next] {
        reviewed_local_subtree_matches_baseline(question, baseline, &[here("Projects")]).unwrap();
    }
    let other = DirectoryIdentity::unix(1, 6).born(77);
    let other = [LocalEntry::directory("Projects".as_ref(), other)];
    assert!(reviewed_local_subtree_matches_baseline(question, &known, &other).is_err());

    // At another path the number alone proves nothing. A person is asked, once
    // for all that came along, and nothing is planned.
    let mut inside = folder_baseline("inside", "Projects/Sub", 1, None);
    inside.parent_id = Some("folder".to_string());
    inside.directory_identity = Some(DirectoryIdentity::unix(1, 6));
    let mut state = DesktopState {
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
        baseline: known.clone(),
        ..DesktopState::default()
    };
    state.baseline.insert("inside".to_string(), inside);
    let coordinator = MirrorCoordinator::new(state);
    let sub = DirectoryIdentity::unix(1, 6).born(5);
    let moved = [
        here("Private"),
        LocalEntry::directory("Private/Sub".as_ref(), sub),
    ];
    let mut run = coordinator.begin_run().unwrap();
    let asked = run.plan(&unchanged, &scan(&moved), timestamp()).unwrap();
    assert!(asked.actions.is_empty(), "{:?}", asked.actions);
    let [question] = asked.reviews.as_slice() else {
        panic!("{:?}", asked.reviews);
    };
    assert_eq!(question.relative_path, Path::new("Projects"));
    assert!(question.summary.contains("give it its old name and place"));
    assert!(question.summary.contains("delete \u{201c}Private\u{201d}"));

    // A file system without birth times has nothing but the number, as before.
    let here = LocalEntry::directory("Private".as_ref(), number.clone());
    let (followed, _) = plan(&unchanged, here);
    assert!(matches!(
        followed.actions.as_slice(),
        [SyncAction::MoveRemote { .. }]
    ));
}

/// The folder in it was deleted and made again under its name.
#[test]
fn moved_root_with_recreated_child_directory_moves_as_one() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child-folder".to_string(),
            BaselineEntry {
                parent_id: Some("folder".to_string()),
                ..folder_baseline("child-folder", "Projects/Child", 1, Some(2))
            },
        ),
    ]);
    let plan = plan_reconciliation(
        &baseline,
        None,
        &[
            folder_remote("folder", "Projects", 1),
            RemoteEntry {
                parent_id: Some("folder".to_string()),
                ..folder_remote("child-folder", "Child", 1)
            },
        ],
        &[
            local_directory_with_identity("Renamed", 1),
            local_directory_with_identity("Renamed/Child", 3),
        ],
        timestamp(),
    )
    .unwrap();
    assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
    assert!(
        matches!(plan.actions.as_slice(), [SyncAction::MoveRemote { remote_id, .. }] if remote_id == "folder"),
        "{:?}",
        plan.actions
    );
}

#[test]
fn unsafe_child_reparse_replaces_a_planned_folder_move_with_one_root_review() {
    let plan = ReconcilePlan {
        actions: vec![
            SyncAction::MoveLocal {
                remote_id: "folder".to_string(),
                from: PathBuf::from("Projects"),
                to: PathBuf::from("Renamed"),
                precondition: DownloadPrecondition::ExactLocal {
                    content_hash: None,
                    size_bytes: 0,
                    is_directory: true,
                },
                folder_precondition: Some(FolderMovePrecondition {
                    identity: directory_identity(1),
                    entries: BTreeMap::from([(
                        PathBuf::new(),
                        FolderMoveEntry {
                            content_hash: None,
                            is_directory: true,
                            directory_identity: Some(directory_identity(1)),
                        },
                    )]),
                    remote_witness: None,
                }),
            },
            SyncAction::Download {
                remote_id: "child".to_string(),
                relative_path: PathBuf::from("Renamed/child.txt"),
                revision: 2,
                precondition: DownloadPrecondition::Absent,
            },
        ],
        reviews: Vec::new(),
        remote_paths: BTreeMap::new(),
    };
    let reviewed = apply_local_path_compatibility_reviews(
        plan,
        &[LocalPathIssue {
            path: PathBuf::from("Projects/unsafe-link"),
            reason: "it is a symbolic link or Windows reparse point".to_string(),
        }],
    );
    assert!(reviewed.actions.is_empty());
    assert!(matches!(
        reviewed.reviews.as_slice(),
        [ReviewItem {
            kind: ReviewKind::UnsafeLink,
            relative_path,
            is_directory: true,
            ..
        }] if relative_path == Path::new("Projects")
    ));
}

#[test]
fn missing_local_folder_subtree_is_one_root_deletion_review_without_child_leaks() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child".to_string(),
            file_baseline("child", "folder", "Projects/note.txt", "base", 1),
        ),
    ]);
    let remote = vec![
        folder_remote("folder", "Projects", 1),
        RemoteEntry {
            id: "child".to_string(),
            parent_id: Some("folder".to_string()),
            name: "note.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some("base".to_string()),
            size_bytes: Some(4),
            trashed: false,
        },
    ];
    let plan = plan_reconciliation(&baseline, None, &remote, &[], timestamp()).unwrap();
    assert!(plan.actions.is_empty());
    assert!(matches!(
        plan.reviews.as_slice(),
        [ReviewItem {
            kind: ReviewKind::LocalDeletion,
            relative_path,
            descendant_count: 1,
            is_directory: true,
            ..
        }] if relative_path == Path::new("Projects")
    ));
}

#[test]
fn missing_remote_folder_subtree_is_one_root_review_without_upload_resurrection() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child".to_string(),
            file_baseline("child", "folder", "Projects/note.txt", "base", 1),
        ),
    ]);
    let plan = plan_reconciliation(
        &baseline,
        None,
        &[],
        &[
            local_directory_with_identity("Projects", 1),
            local_at("Projects/note.txt", "base", 4),
        ],
        timestamp(),
    )
    .unwrap();
    assert!(plan.actions.is_empty());
    assert!(matches!(
        plan.reviews.as_slice(),
        [ReviewItem {
            kind: ReviewKind::RemoteDeletion,
            relative_path,
            descendant_count: 1,
            // Both review actions pick the folder or file route from this.
            is_directory: true,
            ..
        }] if relative_path == Path::new("Projects")
    ));
}

#[test]
fn inbound_remote_move_takes_a_local_edit_along() {
    let mut moved = remote("f1", "base", 2);
    moved.name = "renamed.pdf".to_string();
    let edited = [local("local-edit", 10)];
    let plan = plan_reconciliation(&baseline(), None, &[moved.clone()], &edited, timestamp());
    let plan = plan.unwrap();
    assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
    assert!(
        matches!(plan.actions.as_slice(), [
            SyncAction::MoveLocal { .. },
            SyncAction::UploadExisting { relative_path, base_revision: 2, local, .. },
        ] if relative_path == Path::new("renamed.pdf") && local.relative_path == *relative_path),
        "{:?}",
        plan.actions
    );

    // Both bodies changed as well: that is a decision, and nothing moves.
    moved.content_hash = Some("drive-edit".to_string());
    let plan = plan_reconciliation(&baseline(), None, &[moved], &edited, timestamp()).unwrap();
    assert!(plan.actions.is_empty());
    assert_eq!(plan.reviews[0].kind, ReviewKind::PathConflict);
}

/// Gone here and changed in Drive: the version in Drive comes back, a folder as
/// well as a file. Gone here and unchanged in Drive is a question with a button.
#[test]
fn what_is_gone_here_and_changed_in_drive_comes_back() {
    let plan = |remote: &[RemoteEntry]| {
        plan_reconciliation(&baseline(), None, remote, &[], timestamp()).unwrap()
    };
    let file = plan(&[remote("f1", "newer", 2)]);
    assert!(file.reviews.is_empty(), "{:?}", file.reviews);
    assert!(matches!(
        file.actions.as_slice(),
        [SyncAction::Download {
            precondition: DownloadPrecondition::Absent,
            ..
        }]
    ));
    assert_eq!(
        plan(&[remote("f1", "base", 1)]).reviews[0].kind,
        ReviewKind::LocalDeletion
    );

    let known = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "f1".to_string(),
            file_baseline("f1", "folder", "Projects/report.pdf", "base", 1),
        ),
    ]);
    // Restored from the trash, renamed, or with another body in it.
    for (name, folder_revision, body) in [
        ("Projects", 3, "base"),
        ("Renamed", 2, "base"),
        ("Projects", 1, "newer"),
    ] {
        let child = RemoteEntry {
            parent_id: Some("folder".to_string()),
            ..remote("f1", body, folder_revision)
        };
        let remote = [folder_remote("folder", name, folder_revision), child];
        let unrelated = [local_directory_with_identity("Other", 9)];
        let plan = plan_reconciliation(&known, None, &remote, &unrelated, timestamp()).unwrap();
        assert!(plan.reviews.is_empty(), "{name}: {:?}", plan.reviews);
        assert!(
            matches!(plan.actions.as_slice(), [
                SyncAction::EnsureLocalDirectory { relative_path, .. },
                SyncAction::Download { .. },
                SyncAction::UploadNew { .. },
            ] if relative_path == Path::new(name)),
            "{name}: {:?}",
            plan.actions
        );
    }
}

#[test]
fn ordinary_dot_suffix_file_is_an_upload_never_client_scratch() {
    let plan = plan_reconciliation(
        &BTreeMap::new(),
        None,
        &[remote("server", "remote", 1)],
        &[local_at(".report.pdf.shellx-download", "user-bytes", 10)],
        timestamp(),
    )
    .unwrap();
    assert!(plan.actions.iter().any(|action| {
        matches!(
            action,
            SyncAction::UploadNew { relative_path, is_directory: false, .. }
                if relative_path == Path::new(".report.pdf.shellx-download")
        )
    }));
}

#[test]
fn remote_trash_refuses_a_new_descendant_after_confirmation() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            BaselineEntry {
                remote_id: "folder".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("Projects"),
                kind: "folder".to_string(),
                content_hash: None,
                revision: 1,
                directory_identity: None,
            },
        ),
        (
            "saved".to_string(),
            BaselineEntry {
                remote_id: "saved".to_string(),
                parent_id: Some("folder".to_string()),
                relative_path: PathBuf::from("Projects/saved.txt"),
                kind: "file".to_string(),
                content_hash: Some("saved".to_string()),
                revision: 1,
                directory_identity: None,
            },
        ),
    ]);
    let review = remote_deletion_review(Path::new("Projects"), 1, true);
    let remote = vec![
        RemoteEntry {
            id: "folder".to_string(),
            parent_id: None,
            name: "Projects".to_string(),
            kind: RemoteEntryKind::Folder,
            revision: 1,
            content_hash: None,
            size_bytes: None,
            trashed: false,
        },
        RemoteEntry {
            id: "saved".to_string(),
            parent_id: Some("folder".to_string()),
            name: "saved.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some("saved".to_string()),
            size_bytes: Some(5),
            trashed: false,
        },
        RemoteEntry {
            id: "added".to_string(),
            parent_id: Some("folder".to_string()),
            name: "added.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some("added".to_string()),
            size_bytes: Some(5),
            trashed: false,
        },
    ];
    let wrong_impact = remote_deletion_review(Path::new("Projects"), 0, true);
    let error =
        reviewed_remote_subtree_matches_baseline(&wrong_impact, &baseline, None, &remote[..2])
            .expect_err("review impact must bind the exact saved descendant count");
    assert!(error.to_string().contains("reviewed descendant impact"));
    assert!(reviewed_remote_subtree_matches_baseline(&review, &baseline, None, &remote).is_err());
}

#[test]
fn large_replacements_use_the_optimistic_resumable_executor() {
    let plan = plan_reconciliation(
        &baseline(),
        None,
        &[remote("f1", "base", 1)],
        &[local("changed", SIMPLE_EXISTING_REPLACEMENT_LIMIT + 1)],
        timestamp(),
    )
    .unwrap();
    assert!(plan.reviews.is_empty());
    assert!(matches!(
        plan.actions.as_slice(),
        [SyncAction::UploadExisting { relative_path, base_revision: 1, .. }]
            if relative_path == Path::new("report.pdf")
    ));
}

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
fn incompatible_remote_paths_project_stable_reviews_without_planned_mutation() {
    let local_root = tempfile::tempdir().unwrap();
    let before = fs::read_dir(local_root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    let state = DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: local_root.path().to_path_buf(),
            local_root_identity: None,
        }),
        ..DesktopState::default()
    };
    let coordinator = MirrorCoordinator::new(state);
    let incompatible = vec![RemoteEntry {
        id: "reserved".into(),
        parent_id: None,
        name: "AUX.txt".into(),
        kind: RemoteEntryKind::File,
        revision: 1,
        content_hash: Some("remote".into()),
        size_bytes: Some(1),
        trashed: false,
    }];

    let mut first = coordinator.begin_run().unwrap();
    let first_plan = first.plan(&incompatible, &scan(&[]), timestamp()).unwrap();
    assert!(first_plan.actions.is_empty());
    assert_eq!(first_plan.reviews.len(), 1);
    assert_eq!(first_plan.reviews[0].kind, ReviewKind::UnsafePath);
    assert_eq!(
        first_plan.reviews[0].relative_path,
        PathBuf::from("AUX.txt")
    );
    assert_eq!(first_plan.reviews[0].actions, Vec::<ReviewAction>::new());
    assert!(first_plan.reviews[0]
        .summary
        .contains("reserved by Windows"));
    assert!(first_plan.reviews[0]
        .summary
        .contains("No local files were changed"));
    assert_eq!(first_plan.reviews[0].kind, ReviewKind::UnsafePath);
    let after_plan = fs::read_dir(local_root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(after_plan, before);
    first.finish_with_reviews(first_plan.reviews.clone());
    let persisted = coordinator.snapshot();
    assert_eq!(coordinator.status(true), SyncStatus::NeedsReview);

    // Replanning the same manifest reproduces the exact UI-facing review
    // and remains pure: there are still no transfer actions to execute.
    let mut same_manifest_recheck = coordinator.begin_run().unwrap();
    let same_plan = same_manifest_recheck
        .plan(&incompatible, &scan(&[]), timestamp())
        .unwrap();
    assert_eq!(same_plan.reviews, persisted.reviews);
    assert!(same_plan.actions.is_empty());
    same_manifest_recheck.finish_with_reviews(same_plan.reviews);
    assert_eq!(coordinator.snapshot().reviews, persisted.reviews);

    // A compatible ordinary Latvian name removes the path-only review by
    // planning alone.  The resulting download is intentionally not run
    // here; it remains the next explicit normal-sync action.
    let compatible = vec![RemoteEntry {
        id: "latvian".into(),
        parent_id: None,
        name: "Ābols Žurnāls.txt".into(),
        kind: RemoteEntryKind::File,
        revision: 1,
        content_hash: Some("remote".into()),
        size_bytes: Some(1),
        trashed: false,
    }];
    let mut compatible_recheck = coordinator.begin_run().unwrap();
    let compatible_plan = compatible_recheck
        .plan(&compatible, &scan(&[]), timestamp())
        .unwrap();
    assert!(compatible_plan.reviews.is_empty());
    assert!(compatible_plan.requires_transfer());
    assert!(!compatible_recheck.record_recheck_plan(compatible_plan, timestamp()));
    let state = compatible_recheck.state().clone();
    compatible_recheck.finish_state(state);
    let cleared = coordinator.snapshot();
    assert!(cleared.reviews.is_empty());
    assert!(cleared.baseline.is_empty());
    assert!(cleared.last_successful_sync.is_none());
}

#[test]
fn ordinary_precomposed_latvian_paths_plan_download_and_upload() {
    let remote_path = "Ābols Žurnāls.txt";
    let remote = RemoteEntry {
        id: "remote-latvian".into(),
        parent_id: None,
        name: remote_path.into(),
        kind: RemoteEntryKind::File,
        revision: 1,
        content_hash: Some("remote".into()),
        size_bytes: Some(1),
        trashed: false,
    };
    let download =
        plan_reconciliation(&BTreeMap::new(), None, &[remote], &[], timestamp()).unwrap();
    assert!(download.reviews.is_empty());
    assert!(matches!(
        download.actions.as_slice(),
        [SyncAction::Download { relative_path, .. }] if relative_path == Path::new(remote_path)
    ));

    let local_root = tempfile::tempdir().unwrap();
    fs::write(local_root.path().join(remote_path), b"x").unwrap();
    let local = inspect_local_tree(local_root.path()).unwrap();
    assert!(local.issues.is_empty());
    let upload =
        plan_reconciliation(&BTreeMap::new(), None, &[], &local.entries, timestamp()).unwrap();
    assert!(upload.reviews.is_empty());
    assert!(matches!(
        upload.actions.as_slice(),
        [SyncAction::UploadNew { relative_path, is_directory: false, .. }]
            if relative_path == Path::new(remote_path)
    ));
}

#[cfg(not(target_os = "windows"))]
#[test]
fn local_incompatible_paths_project_stable_reviews_without_uploading() {
    let local_root = tempfile::tempdir().unwrap();
    fs::write(local_root.path().join("AUX.txt"), b"local").unwrap();
    let state = DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: local_root.path().to_path_buf(),
            local_root_identity: None,
        }),
        ..DesktopState::default()
    };
    let coordinator = MirrorCoordinator::new(state);
    let remote = vec![RemoteEntry {
        id: "remote".into(),
        parent_id: None,
        name: "Drive file.txt".into(),
        kind: RemoteEntryKind::File,
        revision: 1,
        content_hash: Some("remote".into()),
        size_bytes: Some(1),
        trashed: false,
    }];

    let local = inspect_local_tree(local_root.path()).unwrap();
    assert!(local.entries.is_empty());
    assert_eq!(
        local.issues,
        vec![LocalPathIssue {
            path: PathBuf::from("AUX.txt"),
            reason: "name is reserved by Windows".to_string(),
        }]
    );
    assert!(matches!(
        scan_local_tree(local_root.path()),
        Err(DesktopError::UnsafePath(_))
    ));

    let mut first = coordinator.begin_run().unwrap();
    let first_plan = apply_local_path_compatibility_reviews(
        first.plan(&remote, &local, timestamp()).unwrap(),
        &local.issues,
    );
    assert!(first_plan.actions.is_empty());
    assert_eq!(first_plan.reviews.len(), 1);
    assert_eq!(first_plan.reviews[0].relative_path, Path::new("AUX.txt"));
    assert!(first_plan.reviews[0]
        .summary
        .contains("No local files were uploaded"));
    assert_eq!(first_plan.reviews[0].kind, ReviewKind::UnsafePath);
    first.finish_with_reviews(first_plan.reviews.clone());
    let persisted = coordinator.snapshot();
    assert_eq!(coordinator.status(true), SyncStatus::NeedsReview);

    let local_recheck = inspect_local_tree(local_root.path()).unwrap();
    let mut same_recheck = coordinator.begin_run().unwrap();
    let same_plan = apply_local_path_compatibility_reviews(
        same_recheck
            .plan(&remote, &local_recheck, timestamp())
            .unwrap(),
        &local_recheck.issues,
    );
    assert_eq!(same_plan.reviews, persisted.reviews);
    assert!(same_plan.actions.is_empty());
    same_recheck.finish_with_reviews(same_plan.reviews);

    fs::remove_file(local_root.path().join("AUX.txt")).unwrap();
    let compatible_local = inspect_local_tree(local_root.path()).unwrap();
    let mut compatible_recheck = coordinator.begin_run().unwrap();
    let compatible_plan = apply_local_path_compatibility_reviews(
        compatible_recheck
            .plan(&remote, &compatible_local, timestamp())
            .unwrap(),
        &compatible_local.issues,
    );
    assert!(compatible_plan.reviews.is_empty());
    assert!(compatible_plan.requires_transfer());
    assert!(!compatible_recheck.record_recheck_plan(compatible_plan, timestamp()));
    let state = compatible_recheck.state().clone();
    compatible_recheck.finish_state(state);
    assert!(coordinator.snapshot().reviews.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn local_case_collisions_are_inspected_as_needs_review_data() {
    let local_root = tempfile::tempdir().unwrap();
    fs::write(local_root.path().join("Report.txt"), b"upper").unwrap();
    fs::write(local_root.path().join("report.txt"), b"lower").unwrap();

    let inspection = inspect_local_tree(local_root.path()).unwrap();
    assert!(inspection.entries.is_empty());
    assert_eq!(inspection.issues.len(), 2);
    assert!(inspection.issues.iter().all(|issue| {
        issue.reason
            == "Windows treats this local path as the same path when matching case-insensitively"
    }));
    let plan = apply_local_path_compatibility_reviews(ReconcilePlan::default(), &inspection.issues);
    assert!(plan.actions.is_empty());
    assert_eq!(plan.reviews.len(), 2);
    assert!(plan
        .reviews
        .iter()
        .all(|item| item.kind == ReviewKind::UnsafePath));
}

#[test]
fn local_ambiguous_unicode_is_reviewed_without_an_upload_action() {
    let local_root = tempfile::tempdir().unwrap();
    let path = "Cafe\u{301}.txt";
    fs::write(local_root.path().join(path), b"local").unwrap();

    let inspection = inspect_local_tree(local_root.path()).unwrap();
    assert!(inspection.entries.is_empty());
    assert_eq!(inspection.issues.len(), 1);
    assert_eq!(inspection.issues[0].path, Path::new(path));
    assert!(inspection.issues[0]
        .reason
        .contains("normalization or case mapping"));
    let plan = apply_local_path_compatibility_reviews(
        plan_reconciliation(
            &BTreeMap::new(),
            None,
            &[],
            &inspection.entries,
            timestamp(),
        )
        .unwrap(),
        &inspection.issues,
    );
    assert!(plan.actions.is_empty());
    assert_eq!(plan.reviews.len(), 1);
    assert_eq!(plan.reviews[0].kind, ReviewKind::UnsafePath);
}

#[test]
fn recovery_refuses_a_local_subtree_edited_after_the_review() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            BaselineEntry {
                remote_id: "folder".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("Projects"),
                kind: "folder".to_string(),
                content_hash: None,
                revision: 1,
                directory_identity: None,
            },
        ),
        (
            "file".to_string(),
            BaselineEntry {
                remote_id: "file".to_string(),
                parent_id: Some("folder".to_string()),
                relative_path: PathBuf::from("Projects/notes.txt"),
                kind: "file".to_string(),
                content_hash: Some("saved".to_string()),
                revision: 1,
                directory_identity: None,
            },
        ),
    ]);
    let review = remote_deletion_review(Path::new("Projects"), 1, true);
    let local = vec![
        LocalEntry {
            relative_path: PathBuf::from("Projects"),
            content_hash: None,
            size_bytes: 0,
            is_directory: true,
            directory_identity: None,
        },
        local_at("Projects/notes.txt", "edited-after-review", 22),
    ];
    assert!(reviewed_local_subtree_matches_baseline(&review, &baseline, &local).is_err());
}

#[test]
fn recovery_refuses_a_recreated_directory_identity_after_review() {
    let baseline = BTreeMap::from([(
        "folder".to_string(),
        folder_baseline("folder", "Projects", 1, Some(1)),
    )]);
    let review = remote_deletion_review(Path::new("Projects"), 0, true);
    let recreated = [local_directory_with_identity("Projects", 2)];
    assert!(reviewed_local_subtree_matches_baseline(&review, &baseline, &recreated).is_err());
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
