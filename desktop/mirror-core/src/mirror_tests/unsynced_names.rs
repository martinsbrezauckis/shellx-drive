//! Names Drive never syncs must not reach a plan as work or as a deletion.

use super::*;
use crate::{state::StateStore, LocalTreeInspection, SyncPairState};

const OWNER_FILE: &str = "~$report.docx";

fn remote_file(id: &str, parent_id: Option<&str>, name: &str) -> RemoteEntry {
    RemoteEntry {
        id: id.to_string(),
        parent_id: parent_id.map(str::to_string),
        name: name.to_string(),
        ..remote(id, "body", 1)
    }
}

fn scan(root: &Path) -> LocalTreeInspection {
    inspect_local_tree(root).unwrap()
}

fn plan(
    baseline: &BTreeMap<String, BaselineEntry>,
    remote: &[RemoteEntry],
    local: &[LocalEntry],
) -> ReconcilePlan {
    plan_reconciliation(baseline, None, remote, local, timestamp()).unwrap()
}

#[test]
fn hidden_and_office_owner_files_are_neither_uploaded_nor_downloaded() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join(".git/objects")).unwrap();
    for name in [".DS_Store", OWNER_FILE, ".~lock.a.odt#", ".git/objects/a"] {
        fs::write(root.path().join(name), b"local only").unwrap();
    }
    fs::write(root.path().join("a.odt"), b"document").unwrap();
    let local = scan(root.path());
    assert!(local.issues.is_empty());
    let folder = RemoteEntry {
        name: "~$old".to_string(),
        ..folder_remote("folder", "~$old", 1)
    };
    let remote = [
        remote_file("owner", None, "~$other.docx"),
        folder,
        remote_file("child", Some("folder"), "inside.txt"),
    ];

    let plan = plan(&BTreeMap::new(), &remote, &local.entries);
    assert!(plan.reviews.is_empty());
    assert!(matches!(
        plan.actions.as_slice(),
        [SyncAction::UploadNew { relative_path, .. }] if relative_path == Path::new("a.odt")
    ));
}

#[test]
fn a_folder_deleted_in_drive_is_reviewed_and_recoverable_while_it_holds_a_hidden_file() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("Projects")).unwrap();
    fs::write(root.path().join("Projects/note.txt"), b"note").unwrap();
    let body = scan(root.path()).entries[1].content_hash.clone().unwrap();
    for name in [".DS_Store", OWNER_FILE] {
        fs::write(root.path().join("Projects").join(name), b"hidden").unwrap();
    }
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, None),
        ),
        (
            "note".to_string(),
            file_baseline("note", "folder", "Projects/note.txt", &body, 1),
        ),
    ]);

    let local = scan(root.path()).entries;
    let plan = plan(&baseline, &[], &local);
    assert!(plan.actions.is_empty(), "{:?}", plan.actions);
    let [review] = plan.reviews.as_slice() else {
        panic!("one review for the whole folder: {:?}", plan.reviews);
    };
    assert_eq!(review.kind, ReviewKind::RemoteDeletion);
    assert_eq!(review.descendant_count, 1);
    // Remove local copy moves the complete folder, hidden files included, to
    // the recovery area once this exact check passes.
    reviewed_local_subtree_matches_baseline(review, &baseline, &local).unwrap();
}

#[test]
fn an_owner_file_that_0_1_15_synced_leaves_the_plan_without_a_deletion_on_either_side() {
    let owner_baseline = || {
        BTreeMap::from([(
            "owner".to_string(),
            BaselineEntry {
                parent_id: None,
                ..file_baseline("owner", "", OWNER_FILE, "body", 1)
            },
        )])
    };
    let owner_review = || vec![local_deletion_review(Path::new(OWNER_FILE), 0, false)];
    let pair = |folder: &str| SyncPair {
        server_url: "https://drive.example".into(),
        account_email: "owner@example.test".into(),
        workspace_id: folder.into(),
        workspace_name: folder.into(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: std::env::temp_dir().join(folder),
        local_root_identity: None,
    };
    let directory = tempfile::tempdir().unwrap();
    let store = StateStore::new(directory.path().join("state.json"));
    store
        .save(&DesktopState {
            pair: Some(pair("one")),
            baseline: owner_baseline(),
            reviews: owner_review(),
            inactive_pairs: vec![SyncPairState {
                pair: pair("two"),
                baseline: owner_baseline(),
                change_cursor: 0,
                reviews: owner_review(),
                activity: Vec::new(),
                paused: false,
                work_left: false,
                last_successful_sync: None,
                last_error: None,
            }],
            ..DesktopState::default()
        })
        .unwrap();

    let state = store.load().unwrap();
    let other = &state.inactive_pairs[0];
    assert!(state.reviews.is_empty() && other.reviews.is_empty());
    for baseline in [&state.baseline, &other.baseline] {
        // The document is closed, still open, or its owner file is gone from Drive.
        for (remote, local) in [
            (vec![remote_file("owner", None, OWNER_FILE)], vec![]),
            (vec![], vec![local_at("copy.docx", "body", 4)]),
        ] {
            let plan = plan(baseline, &remote, &local);
            assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
            assert!(plan
                .actions
                .iter()
                .all(|action| matches!(action, SyncAction::UploadNew { .. })));
        }
    }
}

#[cfg(unix)]
#[test]
fn a_link_inside_a_hidden_folder_is_still_reported() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(".venv")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/env", root.path().join(".venv/python")).unwrap();
    fs::write(root.path().join(".venv/one"), b"x").unwrap();
    fs::hard_link(root.path().join(".venv/one"), root.path().join(".venv/two")).unwrap();
    // Every later safety check of the whole folder refuses links, so the person
    // has to see which ones they are.
    assert_eq!(scan(root.path()).issues.len(), 3);
}
