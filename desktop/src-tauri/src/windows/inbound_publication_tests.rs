//! Windows inbound publication and recovery regression coverage.

use std::{
    cell::Cell,
    collections::BTreeMap,
    fs,
    io::Write,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use super::verified_staging::{move_verified_staged_file, VerifiedStagedFile};

use super::*;
use shellx_drive_desktop_core::{MirrorCoordinator, SyncRootKind, SyncRootRole};

#[path = "inbound_recovery_tests.rs"]
mod recovery;

static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "shellx-drive-desktop-{label}-{}-{}",
            process::id(),
            NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::AcqRel),
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn entry(root: &Path, relative: &Path) -> LocalEntry {
    scan_local_tree(root)
        .unwrap()
        .into_iter()
        .find(|entry| entry.relative_path == relative)
        .unwrap()
}

fn staged(root: &Path, name: &str, body: &[u8]) -> PathBuf {
    let path = root.parent().unwrap().join(name);
    fs::write(&path, body).unwrap();
    path
}

#[test]
fn stable_upload_snapshot_matches_source_and_retires_on_ntfs() {
    let parent = TestDirectory::new("upload-snapshot");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    let relative = Path::new("from-local.txt");
    fs::write(root.join(relative), b"stable local upload body").unwrap();
    let mut budget = local_read_budget_for_sync_pass();

    let snapshot = snapshot_upload_source(&root, relative, &mut budget).unwrap();

    assert!(upload_source_still_matches(&root, &snapshot, &mut budget).unwrap());
    assert!(verify_upload_snapshot(&snapshot).unwrap());
    retire_upload_snapshot(&snapshot).unwrap();
}

#[test]
fn root_level_staged_payload_reuses_its_verified_batch_directory() {
    let batch = TestDirectory::new("root-level-staged-payload");

    ensure_local_directory(batch.path(), Path::new("")).unwrap();

    assert!(batch.path().is_dir());
}

/// End a pass over the files that are in the pair's folder now. Returns whether
/// both sides were equal, and the baseline it leaves.
fn end_pass(
    pair: &SyncPair,
    planned: &[RemoteEntry],
    current: &[RemoteEntry],
    prior: &BTreeMap<String, BaselineEntry>,
) -> (bool, BTreeMap<String, BaselineEntry>) {
    let coordinator = shellx_drive_desktop_core::MirrorCoordinator::new(DesktopState {
        pair: Some(pair.clone()),
        baseline: prior.clone(),
        ..DesktopState::default()
    });
    let local = inspect_local_tree_with_directory_identities(&pair.local_root).unwrap();
    let mut run = coordinator.begin_run().unwrap();
    let complete = run
        .finish_pass(planned, current, &local, Utc::now())
        .expect("a change during a pass is no failure");
    assert!(run.state().reviews.is_empty() && run.state().last_error.is_none());
    (complete, run.state().baseline.clone())
}

#[test]
fn outbound_folder_postpatch_edit_stops_child_actions_and_baseline_adoption() {
    let parent = TestDirectory::new("outbound-folder-postpatch-edit");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(root.join("Renamed/Child")).unwrap();
    fs::write(root.join("Renamed/Child/note.txt"), b"baseline").unwrap();
    let inspection = inspect_local_tree_with_directory_identities(&root).unwrap();
    let identity = capture_directory_identity(&root, Path::new("Renamed")).unwrap();
    let entries = inspection
        .entries
        .iter()
        .filter(|entry| entry.relative_path.starts_with("Renamed"))
        .map(|entry| {
            (
                entry
                    .relative_path
                    .strip_prefix("Renamed")
                    .unwrap()
                    .to_path_buf(),
                shellx_drive_desktop_core::FolderMoveEntry {
                    content_hash: entry.content_hash.clone(),
                    is_directory: entry.is_directory,
                    directory_identity: entry.directory_identity.clone(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let precondition = FolderMovePrecondition {
        identity,
        entries,
        remote_witness: None,
    };
    assert!(folder_move_source_still_matches(&root, Path::new("Renamed"), &precondition,).unwrap());

    // Model a child edit after Drive has accepted the root PATCH and
    // before the executor can start any next action/final baseline.
    fs::write(root.join("Renamed/Child/note.txt"), b"late local edit").unwrap();
    let outcome = finish_outbound_folder_move_postpatch(
        Path::new("Renamed"),
        &precondition,
        folder_move_source_still_matches(&root, Path::new("Renamed"), &precondition).unwrap(),
    );
    let descendant_or_baseline_advanced = Cell::new(false);
    match outcome {
        NonDeleteExecution::NeedsReview(reviews) => {
            assert_eq!(reviews.len(), 1);
            assert!(reviews[0].id.contains("postpatch"));
            assert_eq!(reviews[0].descendant_count, 2);
            assert!(reviews[0]
                .summary
                .contains("Drive accepted the folder rename"));
        }
        NonDeleteExecution::Complete => descendant_or_baseline_advanced.set(true),
    }
    assert!(!descendant_or_baseline_advanced.get());
    assert_eq!(
        fs::read(root.join("Renamed/Child/note.txt")).unwrap(),
        b"late local edit"
    );
}

#[test]
fn handle_relative_replace_publishes_exact_bodies_without_backups() {
    let parent = TestDirectory::new("replace");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    let destination = root.join("report.bin");
    fs::write(&destination, b"baseline").unwrap();
    for round in 0..3 {
        let precondition =
            DownloadPrecondition::observed(Some(&entry(&root, Path::new("report.bin"))));
        let boundary = capture_local_operation_boundary(&root, &destination).unwrap();
        let body = format!("remote-body-{round}");
        let replacement = staged(
            &root,
            &format!("verified-remote-{round}.bin"),
            body.as_bytes(),
        );
        let outcome = publish_staged_download(
            &root,
            Path::new("report.bin"),
            &destination,
            &replacement,
            &precondition,
            &boundary,
        )
        .unwrap();

        assert!(matches!(outcome, DownloadPublication::Published));
        assert_eq!(fs::read(&destination).unwrap(), body.as_bytes());
        assert!(!replacement.exists());
    }
    assert_eq!(
        fs::read_dir(parent.path()).unwrap().count(),
        1,
        "handle-relative replacement must not accumulate backup paths"
    );
}

#[test]
fn verified_staged_handle_rejects_writers_through_native_publication() {
    let parent = TestDirectory::new("verified-staged-handle");
    let root = parent.path().join("pair");
    let batch = parent.path().join("batch");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&batch).unwrap();
    let staged = batch.join("payload");
    let destination = root.join("report.bin");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .access_mode(
            windows_sys::Win32::Foundation::GENERIC_WRITE
                | windows_sys::Win32::Storage::FileSystem::DELETE
                | windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES,
        )
        .create_new(true)
        .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&staged)
        .unwrap();
    file.write_all(b"hash-verified-body").unwrap();
    file.sync_all().unwrap();
    let verified = VerifiedStagedFile(file);
    assert!(fs::OpenOptions::new().write(true).open(&staged).is_err());

    move_verified_staged_file(
        &batch,
        &staged,
        &verified,
        &destination,
        &root,
        false,
        || {
            assert!(fs::OpenOptions::new().write(true).open(&staged).is_err());
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(fs::read(&destination).unwrap(), b"hash-verified-body");
    drop(verified);
}

#[test]
fn replacement_race_keeps_local_bytes_and_asks_nobody() {
    let parent = TestDirectory::new("replacement-race");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    let destination = root.join("report.bin");
    fs::write(&destination, b"baseline").unwrap();
    let precondition = DownloadPrecondition::observed(Some(&entry(&root, Path::new("report.bin"))));
    let boundary = capture_local_operation_boundary(&root, &destination).unwrap();
    let replacement = staged(&root, "verified-remote.bin", b"remote-body");
    fs::write(&destination, b"local-edit-after-download").unwrap();

    let outcome = publish_staged_download(
        &root,
        Path::new("report.bin"),
        &destination,
        &replacement,
        &precondition,
        &boundary,
    );

    assert!(matches!(outcome, Err(DesktopError::ChangedDuringSync)));
    assert_eq!(
        fs::read(&destination).unwrap(),
        b"local-edit-after-download"
    );
    assert_eq!(fs::read(&replacement).unwrap(), b"remote-body");
}

/// Files beside it were renamed, edited and deleted while it was downloaded.
#[test]
fn a_download_arrives_although_other_files_in_its_folder_change() {
    let parent = TestDirectory::new("busy-folder");
    let root = parent.path().join("pair");
    fs::create_dir_all(root.join("d")).unwrap();
    for name in ["d1.bin", "d2.bin", "d3.bin"] {
        fs::write(root.join("d").join(name), b"synced").unwrap();
    }
    let relative = Path::new("d/d4.bin");
    let destination = root.join(relative);
    let boundary = capture_local_operation_boundary(&root, &destination).unwrap();
    let body = staged(&root, "verified-remote.bin", b"remote-body");
    std::thread::sleep(std::time::Duration::from_millis(50));
    fs::rename(root.join("d/d1.bin"), root.join("d/d1-renamed.bin")).unwrap();
    fs::write(root.join("d/d2.bin"), b"edited here").unwrap();
    fs::remove_file(root.join("d/d3.bin")).unwrap();

    let outcome = publish_staged_download(
        &root,
        relative,
        &destination,
        &body,
        &DownloadPrecondition::Absent,
        &boundary,
    )
    .unwrap();

    assert!(matches!(outcome, DownloadPublication::Published));
    assert_eq!(fs::read(&destination).unwrap(), b"remote-body");
}

/// Drive renamed the folder and moved one file out of it. An edit and a new
/// file here move along.
#[test]
fn a_folder_that_drive_renamed_moves_with_everything_in_it() {
    let parent = TestDirectory::new("renamed-folder");
    let root = parent.path().join("pair");
    fs::create_dir_all(root.join("c")).unwrap();
    fs::write(root.join("c/c1.bin"), b"moved out").unwrap();
    fs::write(root.join("c/c2.bin"), b"synced").unwrap();
    let row = |id: &str, parent: Option<&str>, name: &str, revision| {
        let folder = id == "folder";
        let synced = (!folder).then(|| entry(&root, &Path::new("c").join(name)));
        RemoteEntry {
            id: id.to_string(),
            parent_id: parent.map(str::to_string),
            name: name.to_string(),
            kind: if folder {
                RemoteEntryKind::Folder
            } else {
                RemoteEntryKind::File
            },
            revision,
            content_hash: synced.as_ref().and_then(|entry| entry.content_hash.clone()),
            size_bytes: synced.map(|entry| entry.size_bytes),
            trashed: false,
        }
    };
    let synced = [
        row("folder", None, "c", 1),
        row("one", Some("folder"), "c1.bin", 1),
        row("two", Some("folder"), "c2.bin", 1),
    ];
    let current = [
        row("folder", None, "c-ren", 2),
        row("one", None, "c1.bin", 2),
        synced[2].clone(),
    ];
    let pair = SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "owner@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Workspace".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: None,
    };
    let (complete, baseline) = end_pass(&pair, &synced, &synced, &BTreeMap::new());
    assert!(complete);
    fs::write(root.join("c/c2.bin"), b"edited here").unwrap();
    fs::write(root.join("c/mine.txt"), b"only here").unwrap();

    let local = inspect_local_tree_with_directory_identities(&root).unwrap();
    let plan = shellx_drive_desktop_core::plan_reconciliation(
        &baseline,
        None,
        &current,
        &local.entries,
        Utc::now(),
    )
    .unwrap();
    assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
    for action in &plan.actions {
        if let SyncAction::MoveLocal {
            from,
            to,
            precondition,
            folder_precondition,
            ..
        } = action
        {
            match folder_precondition {
                Some(folder) => move_unchanged_local_folder(&root, from, to, precondition, folder),
                None => move_unchanged_local_path(&root, from, to, precondition),
            }
            .unwrap();
        }
    }
    assert!(!root.join("c").exists());
    assert_eq!(fs::read(root.join("c1.bin")).unwrap(), b"moved out");
    assert_eq!(fs::read(root.join("c-ren/c2.bin")).unwrap(), b"edited here");
    assert_eq!(fs::read(root.join("c-ren/mine.txt")).unwrap(), b"only here");
}

#[test]
fn conflict_copy_without_a_visible_bound_review_is_rejected_before_transfer() {
    let error = validate_planned_conflict_copy_review(
        &[],
        Path::new("report (Drive conflict 2026-09-03 120000).bin"),
    )
    .expect_err("unbound copy");

    assert!(error
        .to_string()
        .contains("matching visible content-conflict review"));
}

#[test]
fn movefileex_moves_only_an_unchanged_source_without_a_duplicate() {
    let parent = TestDirectory::new("move");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    let from = Path::new("before.bin");
    let to = Path::new("after.bin");
    fs::write(root.join(from), b"baseline").unwrap();
    let precondition = DownloadPrecondition::observed(Some(&entry(&root, from)));

    move_unchanged_local_path(&root, from, to, &precondition).unwrap();

    assert!(!root.join(from).exists());
    assert_eq!(fs::read(root.join(to)).unwrap(), b"baseline");
    assert_eq!(scan_local_tree(&root).unwrap().len(), 1);
}

#[test]
fn occupied_move_destination_preserves_the_source() {
    let parent = TestDirectory::new("move-race");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    let from = Path::new("before.bin");
    let to = Path::new("after.bin");
    fs::write(root.join(from), b"baseline").unwrap();
    let precondition = DownloadPrecondition::observed(Some(&entry(&root, from)));
    fs::write(root.join(to), b"local-destination").unwrap();

    assert!(move_unchanged_local_path(&root, from, to, &precondition).is_err());
    assert_eq!(fs::read(root.join(from)).unwrap(), b"baseline");
    assert_eq!(fs::read(root.join(to)).unwrap(), b"local-destination");
}

#[test]
fn replacement_refuses_a_reparse_target_without_touching_its_target() {
    use std::os::windows::fs::symlink_file;

    let parent = TestDirectory::new("reparse");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    let destination = root.join("report.bin");
    let outside = parent.path().join("outside.bin");
    fs::write(&destination, b"baseline").unwrap();
    fs::write(&outside, b"outside-bytes").unwrap();
    let precondition = DownloadPrecondition::observed(Some(&entry(&root, Path::new("report.bin"))));
    let boundary = capture_local_operation_boundary(&root, &destination).unwrap();
    let replacement = staged(&root, "verified-remote.bin", b"remote-body");
    fs::remove_file(&destination).unwrap();
    if let Err(error) = symlink_file(&outside, &destination) {
        // Some Windows test hosts prohibit unprivileged symlink
        // creation. The installed NTFS acceptance case remains the
        // required proof there; compilation still covers the same
        // no-follow executor path.
        if error.raw_os_error() == Some(1314) {
            return;
        }
        panic!("could not create reparse-point test fixture: {error}");
    }

    let outcome = publish_staged_download(
        &root,
        Path::new("report.bin"),
        &destination,
        &replacement,
        &precondition,
        &boundary,
    );

    assert!(matches!(outcome, Err(DesktopError::ChangedDuringSync)));
    assert_eq!(fs::read(&outside).unwrap(), b"outside-bytes");
    assert_eq!(fs::read(&replacement).unwrap(), b"remote-body");
}

#[test]
fn checked_ntfs_directory_identity_survives_move_but_not_copy_or_recreate() {
    let parent = TestDirectory::new("directory-identity");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("Projects")).unwrap();
    let original = capture_directory_identity(&root, Path::new("Projects")).unwrap();

    fs::rename(root.join("Projects"), root.join("Renamed")).unwrap();
    assert_eq!(
        capture_directory_identity(&root, Path::new("Renamed")).unwrap(),
        original
    );

    fs::create_dir(root.join("Copy")).unwrap();
    assert_ne!(
        capture_directory_identity(&root, Path::new("Copy")).unwrap(),
        original
    );
    fs::remove_dir(root.join("Renamed")).unwrap();
    fs::create_dir(root.join("Renamed")).unwrap();
    assert_ne!(
        capture_directory_identity(&root, Path::new("Renamed")).unwrap(),
        original
    );
}

#[test]
fn verified_baseline_persists_checked_directory_identity_for_future_moves() {
    let parent = TestDirectory::new("baseline-directory-identity");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("Projects")).unwrap();
    let pair = SyncPair {
        server_url: "https://drive.test.invalid".to_string(),
        account_email: "acceptance@example.invalid".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Acceptance".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: None,
    };
    let listing = [RemoteEntry {
        id: "folder".to_string(),
        parent_id: None,
        name: "Projects".to_string(),
        kind: RemoteEntryKind::Folder,
        revision: 1,
        content_hash: None,
        size_bytes: None,
        trashed: false,
    }];
    let (complete, baseline) = end_pass(&pair, &listing, &listing, &BTreeMap::new());
    assert!(complete);
    assert_eq!(
        baseline["folder"].directory_identity,
        Some(capture_directory_identity(&root, Path::new("Projects")).unwrap())
    );
}

#[test]
fn finalization_refuses_a_recreated_folder_and_keeps_the_prior_baseline() {
    let parent = TestDirectory::new("finalization-identity-swap");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("Projects")).unwrap();
    let pair = SyncPair {
        server_url: "https://drive.test.invalid".to_string(),
        account_email: "acceptance@example.invalid".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Acceptance".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: None,
    };
    let remote = vec![RemoteEntry {
        id: "folder".to_string(),
        parent_id: None,
        name: "Projects".to_string(),
        kind: RemoteEntryKind::Folder,
        revision: 1,
        content_hash: None,
        size_bytes: None,
        trashed: false,
    }];
    let (complete, prior) = end_pass(&pair, &remote, &remote, &BTreeMap::new());
    assert!(complete, "initial checked baseline must complete");
    let original_identity = prior["folder"]
        .directory_identity
        .clone()
        .expect("initial baseline captured the folder identity");

    // This models a replacement between a completed root move/PATCH
    // and the final fresh manifest/baseline pass.
    fs::remove_dir(root.join("Projects")).unwrap();
    fs::create_dir(root.join("Projects")).unwrap();
    assert_ne!(
        capture_directory_identity(&root, Path::new("Projects")).unwrap(),
        original_identity
    );

    // The next plan asks about it, see the core test of the same rule.
    let (complete, baseline) = end_pass(&pair, &remote, &remote, &prior);
    assert!(!complete);
    assert_eq!(baseline, prior);
    assert_eq!(
        baseline["folder"].directory_identity,
        Some(original_identity)
    );
    assert!(root.join("Projects").is_dir());
}

#[test]
fn a_completed_folder_move_is_recorded_when_drive_moves_the_folder_again() {
    let parent = TestDirectory::new("finalization-folder-moved-again");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("Q")).unwrap();
    let pair = SyncPair {
        server_url: "https://drive.test.invalid".to_string(),
        account_email: "acceptance@example.invalid".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Acceptance".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: None,
    };
    let identity = capture_directory_identity(&root, Path::new("Q")).unwrap();
    let prior = BTreeMap::from([(
        "folder".to_string(),
        BaselineEntry {
            remote_id: "folder".to_string(),
            parent_id: None,
            relative_path: PathBuf::from("P"),
            kind: "folder".to_string(),
            content_hash: None,
            revision: 1,
            directory_identity: Some(identity.clone()),
        },
    )]);
    let remote = vec![RemoteEntry {
        id: "folder".to_string(),
        parent_id: None,
        name: "R".to_string(),
        kind: RemoteEntryKind::Folder,
        revision: 3,
        content_hash: None,
        size_bytes: None,
        trashed: false,
    }];

    // The pass moved the folder from P to Q, as planned.
    let mut planned = remote.clone();
    (planned[0].name, planned[0].revision) = ("Q".to_string(), 2);
    let (complete, baseline) = end_pass(&pair, &planned, &remote, &prior);
    assert!(!complete);
    assert_eq!(baseline["folder"].relative_path, Path::new("Q"));
    assert_eq!(baseline["folder"].revision, 2);
    assert_eq!(baseline["folder"].directory_identity, Some(identity));
    assert!(root.join("Q").is_dir());
    assert!(!root.join("R").exists());
}

#[test]
fn a_folder_moved_again_onto_a_local_item_leaves_both_in_place() {
    let parent = TestDirectory::new("finalization-folder-moved-again-collision");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("Q")).unwrap();
    fs::write(root.join("R"), b"different local item").unwrap();
    let pair = SyncPair {
        server_url: "https://drive.test.invalid".to_string(),
        account_email: "acceptance@example.invalid".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Acceptance".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: None,
    };
    let identity = capture_directory_identity(&root, Path::new("Q")).unwrap();
    let prior = BTreeMap::from([(
        "folder".to_string(),
        BaselineEntry {
            remote_id: "folder".to_string(),
            parent_id: None,
            relative_path: PathBuf::from("P"),
            kind: "folder".to_string(),
            content_hash: None,
            revision: 1,
            directory_identity: Some(identity.clone()),
        },
    )]);
    let remote = vec![RemoteEntry {
        id: "folder".to_string(),
        parent_id: None,
        name: "R".to_string(),
        kind: RemoteEntryKind::Folder,
        revision: 3,
        content_hash: None,
        size_bytes: None,
        trashed: false,
    }];

    // The pass moved the folder from P to Q, as planned.
    let mut planned = remote.clone();
    (planned[0].name, planned[0].revision) = ("Q".to_string(), 2);
    let (complete, baseline) = end_pass(&pair, &planned, &remote, &prior);
    assert!(!complete);
    assert_eq!(baseline["folder"].relative_path, Path::new("Q"));
    assert_eq!(baseline["folder"].revision, 2);
    assert_eq!(baseline["folder"].directory_identity, Some(identity));
    assert!(root.join("Q").is_dir());
    assert_eq!(fs::read(root.join("R")).unwrap(), b"different local item");
}

#[test]
fn finalization_allows_a_remote_child_body_update_when_folder_identity_is_stable() {
    let parent = TestDirectory::new("finalization-child-body");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("Projects")).unwrap();
    fs::write(root.join("Projects/report.txt"), b"new remote body").unwrap();
    let pair = SyncPair {
        server_url: "https://drive.test.invalid".to_string(),
        account_email: "acceptance@example.invalid".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Acceptance".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: None,
    };
    let folder_identity = capture_directory_identity(&root, Path::new("Projects")).unwrap();
    let body = entry(&root, Path::new("Projects/report.txt"));
    let prior = BTreeMap::from([
        (
            "folder".to_string(),
            BaselineEntry {
                remote_id: "folder".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("Projects"),
                kind: "folder".to_string(),
                content_hash: None,
                revision: 1,
                directory_identity: Some(folder_identity.clone()),
            },
        ),
        (
            "child".to_string(),
            BaselineEntry {
                remote_id: "child".to_string(),
                parent_id: Some("folder".to_string()),
                relative_path: PathBuf::from("Projects/report.txt"),
                kind: "file".to_string(),
                content_hash: Some("old body".to_string()),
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
            name: "report.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 2,
            content_hash: body.content_hash.clone(),
            size_bytes: Some(body.size_bytes),
            trashed: false,
        },
    ];

    let (complete, baseline) = end_pass(&pair, &remote, &remote, &prior);
    assert!(
        complete,
        "a remote child body update must not look like a folder identity swap"
    );
    assert_eq!(baseline["folder"].directory_identity, Some(folder_identity));
    assert_eq!(baseline["child"].content_hash, body.content_hash);
}

#[test]
fn native_folder_move_keeps_root_identity_and_moves_no_duplicate_children() {
    let parent = TestDirectory::new("folder-move-success");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(root.join("Projects/Child")).unwrap();
    fs::write(root.join("Projects/Child/note.txt"), b"baseline").unwrap();
    fs::create_dir(root.join("Archive")).unwrap();
    let inspection = inspect_local_tree_with_directory_identities(&root).unwrap();
    let identity = capture_directory_identity(&root, Path::new("Projects")).unwrap();
    let entries = inspection
        .entries
        .iter()
        .filter(|entry| entry.relative_path.starts_with("Projects"))
        .map(|entry| {
            (
                entry
                    .relative_path
                    .strip_prefix("Projects")
                    .unwrap()
                    .to_path_buf(),
                shellx_drive_desktop_core::FolderMoveEntry {
                    content_hash: entry.content_hash.clone(),
                    is_directory: entry.is_directory,
                    directory_identity: entry.directory_identity.clone(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let precondition = FolderMovePrecondition {
        identity: identity.clone(),
        entries,
        remote_witness: None,
    };
    move_unchanged_local_folder(
        &root,
        Path::new("Projects"),
        Path::new("Archive/Projects"),
        &DownloadPrecondition::ExactLocal {
            content_hash: None,
            size_bytes: 0,
            is_directory: true,
        },
        &precondition,
    )
    .unwrap();
    assert!(!root.join("Projects").exists());
    assert_eq!(
        capture_directory_identity(&root, Path::new("Archive/Projects")).unwrap(),
        identity
    );
    assert_eq!(
        fs::read(root.join("Archive/Projects/Child/note.txt")).unwrap(),
        b"baseline"
    );
}

#[test]
fn handle_bound_move_pins_destination_parent_and_ancestors_through_the_native_call() {
    let parent = TestDirectory::new("handle-bound-move");
    let root = parent.path().join("pair");
    let outside = parent.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::create_dir_all(root.join("Archive/Nested")).unwrap();
    fs::write(root.join("before.txt"), b"baseline").unwrap();
    let precondition = DownloadPrecondition::observed(Some(&entry(&root, Path::new("before.txt"))));

    move_unchanged_local_path_before_native(
        &root,
        Path::new("before.txt"),
        Path::new("Archive/Nested/after.txt"),
        &precondition,
        || {
            // Both pins are already held without FILE_SHARE_DELETE.
            // An attacker cannot replace either visible ancestor with
            // a junction in the only remaining pre-native window.
            assert!(fs::rename(root.join("Archive"), root.join("Archive-swapped")).is_err());
            assert!(fs::rename(
                root.join("Archive/Nested"),
                root.join("Archive/Nested-swapped"),
            )
            .is_err());
            assert!(!outside.join("after.txt").exists());
            Ok(())
        },
    )
    .unwrap();

    assert!(!root.join("before.txt").exists());
    assert_eq!(
        fs::read(root.join("Archive/Nested/after.txt")).unwrap(),
        b"baseline"
    );
    assert!(!outside.join("after.txt").exists());
}

#[test]
fn handle_bound_recovery_move_pins_its_recovery_ancestry() {
    let parent = TestDirectory::new("handle-bound-recovery");
    let root = parent.path().join("pair");
    let recovery_root = parent.path().join(".shellx-drive-recovery");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("Projects")).unwrap();
    fs::create_dir_all(recovery_root.join("batch")).unwrap();

    move_existing_entry_by_verified_parent(
        &root,
        &root.join("Projects"),
        &recovery_root.join("batch/Projects"),
        &recovery_root,
        || {
            assert!(fs::rename(
                recovery_root.join("batch"),
                recovery_root.join("batch-swapped"),
            )
            .is_err());
            assert!(fs::rename(&recovery_root, parent.path().join("recovery-swapped"),).is_err());
            Ok(())
        },
    )
    .unwrap();

    assert!(!root.join("Projects").exists());
    assert!(recovery_root.join("batch/Projects").is_dir());
}

#[test]
fn handle_bound_download_replacement_pins_destination_ancestry() {
    let parent = TestDirectory::new("handle-bound-download-replace");
    let root = parent.path().join("pair");
    let staging_root = parent.path().join("staging");
    fs::create_dir_all(root.join("Nested")).unwrap();
    fs::create_dir(&staging_root).unwrap();
    let destination = root.join("Nested/report.bin");
    let staged = staging_root.join("payload");
    fs::write(&destination, b"baseline").unwrap();
    fs::write(&staged, b"verified remote").unwrap();

    replace_existing_entry_by_verified_parent(&staging_root, &staged, &destination, &root, || {
        assert!(fs::rename(root.join("Nested"), root.join("Nested-swapped")).is_err());
        Ok(())
    })
    .unwrap();

    assert_eq!(fs::read(destination).unwrap(), b"verified remote");
    assert!(!staged.exists());
}

#[test]
fn native_folder_move_refuses_a_changed_descendant_and_preserves_the_source() {
    let parent = TestDirectory::new("folder-move-identity");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(root.join("Projects/Child")).unwrap();
    fs::write(root.join("Projects/Child/note.txt"), b"baseline").unwrap();
    fs::create_dir(root.join("Archive")).unwrap();
    let inspection = inspect_local_tree_with_directory_identities(&root).unwrap();
    let identity = capture_directory_identity(&root, Path::new("Projects")).unwrap();
    let entries = inspection
        .entries
        .iter()
        .filter(|entry| entry.relative_path.starts_with("Projects"))
        .map(|entry| {
            let tail = entry
                .relative_path
                .strip_prefix("Projects")
                .unwrap()
                .to_path_buf();
            (
                tail,
                shellx_drive_desktop_core::FolderMoveEntry {
                    content_hash: entry.content_hash.clone(),
                    is_directory: entry.is_directory,
                    directory_identity: entry.directory_identity.clone(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let precondition = FolderMovePrecondition {
        identity,
        entries,
        remote_witness: None,
    };
    fs::write(root.join("Projects/Child/late.txt"), b"late edit").unwrap();

    assert!(move_unchanged_local_folder(
        &root,
        Path::new("Projects"),
        Path::new("Archive/Projects"),
        &DownloadPrecondition::ExactLocal {
            content_hash: None,
            size_bytes: 0,
            is_directory: true,
        },
        &precondition,
    )
    .is_err());
    assert!(root.join("Projects/Child/note.txt").exists());
    assert!(!root.join("Archive/Projects").exists());
}

#[test]
fn native_folder_move_never_creates_an_unplanned_destination_parent() {
    let parent = TestDirectory::new("folder-move-parent");
    let root = parent.path().join("pair");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("Projects")).unwrap();
    let identity = capture_directory_identity(&root, Path::new("Projects")).unwrap();
    let precondition = FolderMovePrecondition {
        identity: identity.clone(),
        entries: BTreeMap::from([(
            PathBuf::new(),
            shellx_drive_desktop_core::FolderMoveEntry {
                content_hash: None,
                is_directory: true,
                directory_identity: Some(identity),
            },
        )]),
        remote_witness: None,
    };

    assert!(move_unchanged_local_folder(
        &root,
        Path::new("Projects"),
        Path::new("Missing/Projects"),
        &DownloadPrecondition::ExactLocal {
            content_hash: None,
            size_bytes: 0,
            is_directory: true,
        },
        &precondition,
    )
    .is_err());
    assert!(root.join("Projects").is_dir());
    assert!(!root.join("Missing").exists());
}

#[test]
fn native_moves_refuse_a_reparse_parent_without_creating_outside_children() {
    use std::os::windows::fs::symlink_dir;

    let parent = TestDirectory::new("move-reparse-parent");
    let root = parent.path().join("pair");
    let outside = parent.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::create_dir(root.join("Projects")).unwrap();
    fs::write(root.join("before.txt"), b"baseline").unwrap();
    // Capture the legitimate source witness before introducing the hostile
    // parent. A fresh whole-tree scan must reject that reparse point.
    let file_precondition =
        DownloadPrecondition::observed(Some(&entry(&root, Path::new("before.txt"))));
    if let Err(error) = symlink_dir(&outside, root.join("Linked")) {
        // Unprivileged Windows hosts can decline symlink creation.
        // The installed NTFS matrix retains the junction/reparse proof.
        if error.raw_os_error() == Some(1314) {
            return;
        }
        panic!("could not create reparse-point test fixture: {error}");
    }
    assert!(matches!(
        scan_local_tree(&root),
        Err(DesktopError::UnsafePath(_))
    ));
    let folder_identity = capture_directory_identity(&root, Path::new("Projects")).unwrap();
    let folder_precondition = FolderMovePrecondition {
        identity: folder_identity.clone(),
        entries: BTreeMap::from([(
            PathBuf::new(),
            shellx_drive_desktop_core::FolderMoveEntry {
                content_hash: None,
                is_directory: true,
                directory_identity: Some(folder_identity),
            },
        )]),
        remote_witness: None,
    };

    assert!(move_unchanged_local_folder(
        &root,
        Path::new("Projects"),
        Path::new("Linked/Projects"),
        &DownloadPrecondition::ExactLocal {
            content_hash: None,
            size_bytes: 0,
            is_directory: true,
        },
        &folder_precondition,
    )
    .is_err());
    assert!(move_unchanged_local_path(
        &root,
        Path::new("before.txt"),
        Path::new("Linked/after.txt"),
        &file_precondition,
    )
    .is_err());
    assert!(root.join("Projects").is_dir());
    assert_eq!(fs::read(root.join("before.txt")).unwrap(), b"baseline");
    assert!(!outside.join("Projects").exists());
    assert!(!outside.join("after.txt").exists());
}

/// “k” was renamed here after the plan was made. The pass ends there, and makes
/// no second folder under the old name.
#[tokio::test]
async fn nothing_goes_into_a_folder_that_was_renamed_meanwhile() {
    let directory = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(directory.path()).unwrap();
    std::fs::create_dir(root.join("k-here-name")).unwrap();
    let pair = SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "owner@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Workspace".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: None,
    };
    let row = |id: &str, kind, parent: Option<&str>, name: &str| RemoteEntry {
        id: id.to_string(),
        parent_id: parent.map(str::to_string),
        name: name.to_string(),
        kind,
        revision: 1,
        content_hash: Some("hash".to_string()),
        size_bytes: Some(4),
        trashed: false,
    };
    let remote = [
        row("k", RemoteEntryKind::Folder, None, "k"),
        row("sub", RemoteEntryKind::Folder, Some("k"), "sub"),
        row("file", RemoteEntryKind::File, Some("k"), "k3.bin"),
    ];
    let folder = SyncAction::EnsureLocalDirectory {
        remote_id: "sub".to_string(),
        relative_path: "k/sub".into(),
    };
    let file = SyncAction::Download {
        remote_id: "file".to_string(),
        relative_path: "k/k3.bin".into(),
        revision: 1,
        precondition: DownloadPrecondition::Absent,
    };
    let coordinator = MirrorCoordinator::new(DesktopState {
        pair: Some(pair.clone()),
        ..DesktopState::default()
    });
    // Nothing listens there: both steps end before the first request.
    let client = DriveHttpClient::new("https://127.0.0.1:9").unwrap();
    let sync_root = SyncRoot {
        id: "workspace-owner".to_string(),
        kind: SyncRootKind::Workspace,
        workspace_id: "workspace".to_string(),
        root_file_id: None,
        grant_id: None,
        owner_label: "Owner".to_string(),
        role: SyncRootRole::Owner,
        access_generation: 1,
        expires_at: None,
        label: "My files".to_string(),
    };
    for action in [folder, file] {
        let mut run = coordinator.begin_run().unwrap();
        let error = execute_non_delete_actions(
            &mut run,
            &client,
            "",
            &pair,
            &sync_root,
            &remote,
            &ReconcilePlan {
                actions: vec![action],
                ..ReconcilePlan::default()
            },
            &mut local_read_budget_for_sync_pass(),
        )
        .await
        .err()
        .unwrap();
        assert!(
            run.record_refused_item(&error, &remote, Utc::now()),
            "{error}"
        );
        assert_eq!(run.state().last_error, None);
        assert!(!root.join("k").exists());
    }
}

/// Only upper and lower case change. Windows finds the item under its new name
/// as well, and that is no other item.
#[test]
fn a_name_that_changes_only_in_case_is_applied_both_ways() {
    let parent = TestDirectory::new("case-only");
    let root = parent.path().join("pair");
    fs::create_dir_all(root.join("h/Report")).unwrap();
    fs::create_dir_all(root.join("h/Empty")).unwrap();
    fs::write(root.join("h/Report/one.txt"), b"one").unwrap();
    fs::write(root.join("h/File.txt"), b"file").unwrap();
    let rows = |change: fn(&str) -> String, revision| {
        let row = |id: &str, parent: Option<&str>, name: &str, path: &str| {
            let here = entry(&root, Path::new(path));
            RemoteEntry {
                id: id.to_string(),
                parent_id: parent.map(str::to_string),
                name: name.to_string(),
                kind: if here.is_directory {
                    RemoteEntryKind::Folder
                } else {
                    RemoteEntryKind::File
                },
                revision,
                content_hash: here.content_hash.clone(),
                size_bytes: (!here.is_directory).then_some(here.size_bytes),
                trashed: false,
            }
        };
        [
            row("h", None, "h", "h"),
            row("report", Some("h"), &change("Report"), "h/Report"),
            row("one", Some("report"), "one.txt", "h/Report/one.txt"),
            row("empty", Some("h"), &change("Empty"), "h/Empty"),
            row("file", Some("h"), &change("File.txt"), "h/File.txt"),
        ]
    };
    let pair = SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "owner@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Workspace".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.clone(),
        local_root_identity: None,
    };
    let names = || {
        let names = fs::read_dir(root.join("h")).unwrap();
        let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut names = names.collect::<Vec<_>>();
        names.sort();
        names
    };
    let plan = |baseline: &BTreeMap<String, _>, remote: &[RemoteEntry]| {
        let local = inspect_local_tree_with_directory_identities(&root).unwrap();
        let plan = shellx_drive_desktop_core::plan_reconciliation(
            baseline,
            None,
            remote,
            &local.entries,
            Utc::now(),
        )
        .unwrap();
        assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
        assert_eq!(plan.actions.len(), 3, "{:?}", plan.actions);
        plan.actions
    };
    let synced = rows(|name| name.to_string(), 1);
    let renamed = rows(|name| name.to_lowercase(), 2);
    let (complete, baseline) = end_pass(&pair, &synced, &synced, &BTreeMap::new());
    assert!(complete);

    for action in plan(&baseline, &renamed) {
        let SyncAction::MoveLocal {
            from,
            to,
            precondition,
            folder_precondition,
            ..
        } = action
        else {
            panic!("{action:?}");
        };
        match folder_precondition {
            Some(folder) => move_unchanged_local_folder(&root, &from, &to, &precondition, &folder),
            None => move_unchanged_local_path(&root, &from, &to, &precondition),
        }
        .unwrap();
    }
    assert_eq!(names(), ["empty", "file.txt", "report"]);
    assert_eq!(fs::read(root.join("h/report/one.txt")).unwrap(), b"one");
    let (complete, baseline) = end_pass(&pair, &renamed, &renamed, &baseline);
    assert!(complete);

    for (from, to) in [
        ("report", "REPORT"),
        ("empty", "Empty"),
        ("file.txt", "File.TXT"),
    ] {
        fs::rename(root.join("h").join(from), root.join("h").join(to)).unwrap();
    }
    assert_eq!(names(), ["Empty", "File.TXT", "REPORT"]);
    for action in plan(&baseline, &renamed) {
        let SyncAction::MoveRemote {
            to,
            folder_precondition,
            ..
        } = action
        else {
            panic!("{action:?}");
        };
        if let Some(folder) = folder_precondition {
            assert!(folder_move_source_still_matches(&root, &to, &folder).unwrap());
        }
    }
}

/// The parent was still there when the step began.
#[test]
fn a_planned_folder_is_made_only_in_a_parent_that_is_there() {
    let parent = TestDirectory::new("one-folder");
    let root = parent.path().join("pair");
    fs::create_dir_all(root.join("k")).unwrap();
    create_local_directory(&root, Path::new("k/sub")).unwrap();
    create_local_directory(&root, Path::new("k/sub")).unwrap();
    assert!(root.join("k/sub").is_dir());

    require_local_parent(&root, Path::new("k/new")).unwrap();
    fs::rename(root.join("k"), root.join("mine")).unwrap();
    let error = create_local_directory(&root, Path::new("k/new")).unwrap_err();
    assert!(
        matches!(&error, DesktopError::Io(error) if error.kind() == std::io::ErrorKind::NotFound),
        "{error}"
    );
    assert!(!root.join("k").exists());
}
