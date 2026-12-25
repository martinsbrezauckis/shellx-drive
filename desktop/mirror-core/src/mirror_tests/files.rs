//! Two versions of a file, files that were renamed, and what a transfer needs.

use super::*;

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

    crate::conflicts::stabilize_pending_content_conflicts(&mut recheck, &first.reviews, |_| false);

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

    crate::conflicts::stabilize_pending_content_conflicts(&mut recheck, &pending, |_| false);

    assert_eq!(recheck.reviews[0].relative_path, generated);
    assert_ne!(recheck.reviews[0].relative_path, pending[0].relative_path);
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
