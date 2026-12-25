//! Names that cannot be on every system.

use super::*;

/// Drive may keep items for ever that cannot be here. An answer, a move and a
/// download look only at what they change.
#[test]
fn a_name_that_cannot_be_here_refuses_nothing_elsewhere() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "saved".to_string(),
            file_baseline("saved", "folder", "Projects/saved.txt", "saved", 1),
        ),
    ]);
    let saved = RemoteEntry {
        parent_id: Some("folder".to_string()),
        name: "saved.txt".to_string(),
        ..remote("saved", "saved", 1)
    };
    let odd = |id: &str, parent: Option<&str>, name: &str| RemoteEntry {
        parent_id: parent.map(str::to_string),
        name: name.to_string(),
        ..remote(id, id, 1)
    };
    let mut listing = vec![
        folder_remote("folder", "Projects", 1),
        saved.clone(),
        odd("one", None, "CON"),
        odd("two", None, "Notes"),
        odd("three", None, "notes"),
        odd("four", Some("folder"), "what?"),
    ];
    let review = local_deletion_review(Path::new("Projects"), 1, true);
    let check = |listing: &[RemoteEntry]| {
        reviewed_remote_subtree_matches_baseline(&review, &baseline, None, listing)
    };
    check(&listing).unwrap();
    let path = Path::new("Projects/saved.txt");
    assert!(download_is_current(&listing, None, &saved, path));
    let witness = capture_folder_remote_witness("folder", None, &listing).unwrap();
    assert_eq!(witness.entries.len(), 2);

    // Its own name is another matter.
    listing[1].name = "NUL".to_string();
    let error = check(&listing).unwrap_err().to_string();
    assert!(error.contains("“NUL”"), "{error}");
    assert!(!download_is_current(&listing, None, &listing[1], path));

    // A deleted item comes back only to a name that is free, whatever has it.
    let restorable = |path: &str| {
        let saved = file_baseline("gone", "folder", path, "gone", 1);
        ensure_reviewed_item_is_restorable(&saved, None, &listing).is_ok()
    };
    assert!(restorable("Projects/gone.txt"));
    assert!(!restorable("Projects/WHAT?"));
    assert!(!restorable("notes"));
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
        .contains("AUX is a name that Windows keeps"));
    assert!(first_plan.reviews[0].summary.contains("AUX.txt"));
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
            reason: "AUX is a name that Windows keeps for itself".to_string(),
            kind: LocalIssueKind::Name,
            is_file: true,
            size_bytes: Some(5),
            content_hash: local.issues[0].content_hash.clone(),
        }]
    );
    assert!(matches!(
        scan_local_tree(local_root.path()),
        Err(DesktopError::UnsafePath(_))
    ));

    let mut first = coordinator.begin_run().unwrap();
    let first_plan = first.plan(&remote, &local, timestamp()).unwrap();
    // Only this file waits. What Drive has comes.
    assert!(matches!(
        first_plan.actions.as_slice(),
        [SyncAction::Download { .. }]
    ));
    assert_eq!(first_plan.reviews.len(), 1);
    assert_eq!(first_plan.reviews[0].relative_path, Path::new("AUX.txt"));
    assert!(first_plan.reviews[0].summary.contains("Rename it"));
    assert_eq!(first_plan.reviews[0].kind, ReviewKind::UnsafePath);
    first.finish_with_reviews(first_plan.reviews.clone());
    let persisted = coordinator.snapshot();
    assert_eq!(coordinator.status(true), SyncStatus::NeedsReview);

    let local_recheck = inspect_local_tree(local_root.path()).unwrap();
    let mut same_recheck = coordinator.begin_run().unwrap();
    let same_plan = same_recheck
        .plan(&remote, &local_recheck, timestamp())
        .unwrap();
    assert_eq!(same_plan.reviews, persisted.reviews);
    same_recheck.finish_with_reviews(same_plan.reviews);

    fs::remove_file(local_root.path().join("AUX.txt")).unwrap();
    let compatible_local = inspect_local_tree(local_root.path()).unwrap();
    let mut compatible_recheck = coordinator.begin_run().unwrap();
    let compatible_plan = compatible_recheck
        .plan(&remote, &compatible_local, timestamp())
        .unwrap();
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
    assert!(inspection
        .issues
        .iter()
        .all(|issue| issue.reason.contains("nearly the same name")));
    let empty = BTreeMap::new();
    let (plan, _) = plan_from_shared(&empty, None, &[], &inspection, timestamp()).unwrap();
    assert!(plan.actions.is_empty());
    assert_eq!(plan.reviews.len(), 2);
    assert!(plan
        .reviews
        .iter()
        .all(|item| item.kind == ReviewKind::UnsafePath));
}
