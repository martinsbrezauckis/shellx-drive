//! A folder that was renamed or moved, on either side, and what was in it.

use super::*;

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
