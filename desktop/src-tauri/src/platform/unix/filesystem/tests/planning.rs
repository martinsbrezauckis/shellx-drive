//! Planning must observe the same native directory identities as its baseline.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use chrono::Utc;
use shellx_drive_desktop_core::{
    folder_subtree_matches_precondition, inspect_local_tree_with_cancellation, plan_reconciliation,
    BaselineEntry, DesktopError, RemoteEntry, RemoteEntryKind, SyncAction,
};

use super::{test_fixture_directory, UnixRootGuard};

#[test]
fn unchanged_tracked_unix_folder_does_not_require_review() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).expect("paired root");
    fs::create_dir(root.join("Folder")).expect("tracked folder");
    let guard = UnixRootGuard::acquire(&root, None).expect("root guard");
    let baseline = saved_folder(&guard);
    let local = planning_tree(&guard, &root);

    let plan = plan_reconciliation(
        &baseline,
        None,
        &[remote_folder("Folder", 1)],
        &local.entries,
        Utc::now(),
    )
    .expect("unchanged plan");
    assert!(plan.actions.is_empty());
    assert!(
        plan.reviews.is_empty(),
        "unchanged folder needs no decision: {:?}",
        plan.reviews
    );
}

#[test]
fn native_unix_folder_rename_plans_one_outbound_folder_move() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).expect("paired root");
    fs::create_dir(root.join("Folder")).expect("tracked folder");
    let guard = UnixRootGuard::acquire(&root, None).expect("root guard");
    let baseline = saved_folder(&guard);
    fs::rename(root.join("Folder"), root.join("Renamed")).expect("native local rename");
    let local = planning_tree(&guard, &root);

    let plan = plan_reconciliation(
        &baseline,
        None,
        &[remote_folder("Folder", 1)],
        &local.entries,
        Utc::now(),
    )
    .expect("outbound folder plan");
    assert!(
        plan.reviews.is_empty(),
        "identity-preserving rename: {:?}",
        plan.reviews
    );
    assert_eq!(plan.actions.len(), 1);
    assert!(
        matches!(&plan.actions[0], SyncAction::MoveRemote { from, to, folder_precondition: Some(_), .. }
        if from == &PathBuf::from("Folder") && to == &PathBuf::from("Renamed"))
    );
}

#[test]
fn remote_unix_folder_rename_plans_one_inbound_folder_move() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).expect("paired root");
    fs::create_dir(root.join("Folder")).expect("tracked folder");
    let guard = UnixRootGuard::acquire(&root, None).expect("root guard");
    let baseline = saved_folder(&guard);
    let local = planning_tree(&guard, &root);

    let plan = plan_reconciliation(
        &baseline,
        None,
        &[remote_folder("Renamed", 2)],
        &local.entries,
        Utc::now(),
    )
    .expect("inbound folder plan");
    assert!(
        plan.reviews.is_empty(),
        "verified unchanged source: {:?}",
        plan.reviews
    );
    assert_eq!(plan.actions.len(), 1);
    assert!(
        matches!(&plan.actions[0], SyncAction::MoveLocal { from, to, folder_precondition: Some(_), .. }
        if from == &PathBuf::from("Folder") && to == &PathBuf::from("Renamed"))
    );
}

/// Somebody deleted the folder and made it again, as an archive does that is
/// unpacked once more.
#[test]
fn a_unix_folder_made_again_under_its_name_is_the_same_folder() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).expect("paired root");
    fs::create_dir(root.join("Folder")).expect("tracked folder");
    let guard = UnixRootGuard::acquire(&root, None).expect("root guard");
    let baseline = saved_folder(&guard);
    // Retain the original inode outside the paired root so the replacement
    // cannot accidentally reuse its identity on the temporary filesystem.
    fs::rename(
        root.join("Folder"),
        directory.path().join("retained-original"),
    )
    .expect("retain original folder");
    fs::create_dir(root.join("Folder")).expect("different folder at the saved path");
    let local = planning_tree(&guard, &root);

    let plan = plan_reconciliation(
        &baseline,
        None,
        &[remote_folder("Folder", 1)],
        &local.entries,
        Utc::now(),
    )
    .expect("replacement plan");
    assert!(plan.actions.is_empty() && plan.reviews.is_empty());
}

/// Drive renamed the folder, moved one of its files out, changed another one
/// and added a third, all before this computer saw any of it. Somebody works in
/// the folder here as well.
#[test]
fn a_renamed_unix_folder_moves_with_everything_in_it() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir_all(root.join("Folder/Sub")).expect("tracked folders");
    for (path, body) in [
        ("Folder/out.txt", "moved out"),
        ("Folder/old.txt", "old body"),
        ("Folder/Sub/deep.txt", "deep"),
        ("Folder/edited.txt", "before"),
    ] {
        fs::write(root.join(path), body).expect("tracked file");
    }
    let guard = UnixRootGuard::acquire(&root, None).expect("root guard");
    let synced = planning_tree(&guard, &root);
    let ids = [
        ("folder", None, "Folder"),
        ("sub", Some("folder"), "Folder/Sub"),
        ("out", Some("folder"), "Folder/out.txt"),
        ("old", Some("folder"), "Folder/old.txt"),
        ("deep", Some("sub"), "Folder/Sub/deep.txt"),
        ("edited", Some("folder"), "Folder/edited.txt"),
    ];
    let (baseline, mut remote) = synced_rows(&synced, &ids);
    (remote[0].name, remote[0].revision) = ("Renamed".to_string(), 2);
    (remote[2].parent_id, remote[2].revision) = (None, 2);
    (remote[3].content_hash, remote[3].revision) = (Some("new body".to_string()), 2);
    let mut added = remote[3].clone();
    (added.id, added.name) = ("added".to_string(), "added.txt".to_string());
    remote.push(added);
    fs::write(root.join("Folder/edited.txt"), "edited here").expect("local edit");
    fs::write(root.join("Folder/mine.txt"), "only here").expect("new local file");

    let local = planning_tree(&guard, &root);
    let plan = plan_reconciliation(&baseline, None, &remote, &local.entries, Utc::now()).unwrap();
    assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
    for action in &plan.actions {
        let SyncAction::MoveLocal {
            from,
            to,
            folder_precondition,
            ..
        } = action
        else {
            continue;
        };
        if let Some(folder) = folder_precondition {
            let now = planning_tree(&guard, &root);
            assert!(folder_subtree_matches_precondition(
                folder,
                from,
                &now.entries
            ));
        }
        guard
            .move_entry_noreplace(from, to, folder_precondition.is_some(), || Ok(()))
            .expect("planned native move");
    }
    let text = |path: &str| fs::read_to_string(root.join(path)).expect(path);
    assert_eq!(text("out.txt"), "moved out");
    assert_eq!(text("Renamed/Sub/deep.txt"), "deep");
    assert_eq!(text("Renamed/edited.txt"), "edited here");
    assert_eq!(text("Renamed/mine.txt"), "only here");
    assert!(!root.join("Folder").exists());

    // What is left are the transfers, all at the new place.
    let transfers = plan.actions.iter().filter_map(|action| match action {
        SyncAction::MoveLocal { .. } => None,
        SyncAction::Download { relative_path, .. } => Some(("down", relative_path.clone())),
        SyncAction::UploadNew { relative_path, .. }
        | SyncAction::UploadExisting { relative_path, .. } => Some(("up", relative_path.clone())),
        other => panic!("unexpected {other:?}"),
    });
    let mut transfers = transfers.collect::<Vec<_>>();
    transfers.sort();
    let expected = [
        ("down", "Renamed/added.txt"),
        ("down", "Renamed/old.txt"),
        ("up", "Renamed/edited.txt"),
        ("up", "Renamed/mine.txt"),
    ];
    assert_eq!(transfers, expected.map(|(way, path)| (way, path.into())));
}

/// Only upper and lower case change. A disk that does not tell them apart finds
/// the item under its new name as well, and that is no other item.
#[test]
fn a_unix_name_that_changes_only_in_case_is_applied_both_ways() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir_all(root.join("h/Report")).expect("folder with content");
    fs::create_dir_all(root.join("h/Empty")).expect("empty folder");
    fs::write(root.join("h/Report/one.txt"), "one").expect("file inside");
    fs::write(root.join("h/File.txt"), "file").expect("file");
    let guard = UnixRootGuard::acquire(&root, None).expect("root guard");
    let names = || {
        let names = fs::read_dir(root.join("h")).unwrap();
        let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut names = names.collect::<Vec<_>>();
        names.sort();
        names
    };
    let plan = |baseline: &BTreeMap<_, _>, remote: &[RemoteEntry]| {
        let local = planning_tree(&guard, &root);
        let plan = plan_reconciliation(baseline, None, remote, &local.entries, Utc::now()).unwrap();
        assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
        assert_eq!(plan.actions.len(), 3, "{:?}", plan.actions);
        plan.actions
    };
    let ids = |[report, empty, file, one]: [&'static str; 4]| {
        [
            ("h", None, "h"),
            ("report", Some("h"), report),
            ("empty", Some("h"), empty),
            ("file", Some("h"), file),
            ("one", Some("report"), one),
        ]
    };
    let before = ids(["h/Report", "h/Empty", "h/File.txt", "h/Report/one.txt"]);
    let (baseline, mut remote) = synced_rows(&planning_tree(&guard, &root), &before);
    for row in &mut remote[1..4] {
        (row.name, row.revision) = (row.name.to_lowercase(), 2);
    }

    for action in plan(&baseline, &remote) {
        let SyncAction::MoveLocal {
            from,
            to,
            folder_precondition,
            ..
        } = action
        else {
            panic!("{action:?}");
        };
        // macOS finds the item under its new name as well. It is not in its own way.
        assert_eq!(guard.name_in_the_way(&to, Some(&from)).unwrap(), None);
        guard
            .move_entry_noreplace(&from, &to, folder_precondition.is_some(), || Ok(()))
            .expect("planned native move");
    }
    assert_eq!(names(), ["empty", "file.txt", "report"]);
    assert_eq!(
        fs::read_to_string(root.join("h/report/one.txt")).unwrap(),
        "one"
    );

    let after = ids(["h/report", "h/empty", "h/file.txt", "h/report/one.txt"]);
    let (baseline, remote) = synced_rows(&planning_tree(&guard, &root), &after);
    for (from, to) in [
        ("report", "REPORT"),
        ("empty", "Empty"),
        ("file.txt", "File.TXT"),
    ] {
        fs::rename(root.join("h").join(from), root.join("h").join(to)).unwrap();
    }
    assert_eq!(names(), ["Empty", "File.TXT", "REPORT"]);
    let actions = plan(&baseline, &remote);
    assert!(
        actions
            .iter()
            .all(|action| matches!(action, SyncAction::MoveRemote { .. })),
        "{actions:?}"
    );

    // Another item at the destination is still in the way.
    let (from, to) = (
        std::path::Path::new("h/REPORT"),
        std::path::Path::new("h/Empty"),
    );
    assert!(guard.name_in_the_way(to, Some(from)).unwrap().is_some());
    assert!(guard
        .move_entry_noreplace(from, to, true, || Ok(()))
        .is_err());
}

/// The parent was still there when the step began.
#[test]
fn a_planned_unix_folder_is_made_only_in_a_parent_that_is_there() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir_all(root.join("k")).expect("parent folder");
    let guard = UnixRootGuard::acquire(&root, None).expect("root guard");
    let path = |path: &'static str| std::path::Path::new(path);
    guard.create_directory(path("k/sub")).expect("new folder");
    guard.create_directory(path("k/sub")).expect("the same one");
    assert!(root.join("k/sub").is_dir());

    guard.require_parent(path("k/new")).expect("still there");
    fs::rename(root.join("k"), root.join("mine")).unwrap();
    let error = guard.create_directory(path("k/new")).unwrap_err();
    assert!(
        matches!(&error, shellx_drive_desktop_core::DesktopError::Io(error)
            if error.kind() == std::io::ErrorKind::NotFound),
        "{error}"
    );
    assert!(!root.join("k").exists());
}

/// What both sides had at the last sync: ID, folder in Drive and path.
pub(super) fn synced_rows(
    synced: &shellx_drive_desktop_core::LocalTreeInspection,
    ids: &[(&str, Option<&str>, &str)],
) -> (BTreeMap<String, BaselineEntry>, Vec<RemoteEntry>) {
    let mut baseline = BTreeMap::new();
    let mut remote = Vec::new();
    for (id, parent, path) in ids.iter().copied() {
        let path = PathBuf::from(path);
        let mut entries = synced.entries.iter();
        let entry = entries.find(|entry| entry.relative_path == path).unwrap();
        let kind = if entry.is_directory { "folder" } else { "file" };
        let saved = BaselineEntry {
            remote_id: id.to_string(),
            parent_id: parent.map(str::to_string),
            relative_path: path.clone(),
            kind: kind.to_string(),
            content_hash: entry.content_hash.clone(),
            revision: 1,
            directory_identity: entry.directory_identity.clone(),
        };
        baseline.insert(id.to_string(), saved);
        remote.push(RemoteEntry {
            id: id.to_string(),
            parent_id: parent.map(str::to_string),
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            kind: if entry.is_directory {
                RemoteEntryKind::Folder
            } else {
                RemoteEntryKind::File
            },
            revision: 1,
            content_hash: entry.content_hash.clone(),
            size_bytes: (!entry.is_directory).then_some(entry.size_bytes),
            trashed: false,
        });
    }
    (baseline, remote)
}

/// The folders are looked at once more after the scan, and a person does not wait for
/// that.
#[test]
fn a_folder_that_goes_after_the_scan_is_named() {
    let folder = test_fixture_directory();
    let root = folder.path().join("Drive");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    let mut local = inspect_local_tree_with_cancellation(&root, || Ok(())).unwrap();
    fs::rename(root.join("b"), root.join("c")).unwrap();
    let error = guard.observe_directory_identities(&mut local, || Ok(()));
    assert!(matches!(error, Err(DesktopError::WentAway(item)) if item == Path::new("b")));
}

pub(super) fn planning_tree(
    guard: &UnixRootGuard,
    root: &std::path::Path,
) -> shellx_drive_desktop_core::LocalTreeInspection {
    let mut local =
        inspect_local_tree_with_cancellation(root, || Ok(())).expect("bounded planning scan");
    guard
        .observe_directory_identities(&mut local, || Ok(()))
        .expect("native planning identities");
    local
}

fn saved_folder(guard: &UnixRootGuard) -> BTreeMap<String, BaselineEntry> {
    BTreeMap::from([(
        "folder".to_string(),
        BaselineEntry {
            remote_id: "folder".to_string(),
            parent_id: None,
            relative_path: PathBuf::from("Folder"),
            kind: "folder".to_string(),
            content_hash: None,
            revision: 1,
            directory_identity: Some(
                guard
                    .local_directory_identity(std::path::Path::new("Folder"))
                    .expect("saved native identity"),
            ),
        },
    )])
}

fn remote_folder(name: &str, revision: i64) -> RemoteEntry {
    RemoteEntry {
        id: "folder".to_string(),
        parent_id: None,
        name: name.to_string(),
        kind: RemoteEntryKind::Folder,
        revision,
        content_hash: None,
        size_bytes: None,
        trashed: false,
    }
}
