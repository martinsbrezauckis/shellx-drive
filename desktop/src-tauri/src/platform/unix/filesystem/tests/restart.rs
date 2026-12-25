//! A disk can have another number after a restart. A folder on it is still the
//! one that was saved, and nothing else becomes that folder.

use std::path::PathBuf;

use chrono::Utc;
use shellx_drive_desktop_core::{
    reviewed_local_subtree_matches_baseline, DesktopState, DisconnectMarkerCleanup,
    MirrorCoordinator, ReviewItem, ReviewKind, SyncAction, SyncPair,
};

use super::planning::{planning_tree, synced_rows};
use super::*;

/// The folder as it was saved before the restart.
fn before_restart(mut identity: DirectoryIdentity) -> DirectoryIdentity {
    identity.volume_serial += 1;
    identity
}

/// A location that was paired before the restart: its folder and its marker.
fn paired(root: &Path) -> SyncPair {
    fs::create_dir_all(root).unwrap();
    let guard = UnixRootGuard::acquire(root, None).unwrap();
    let pair = SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "owner@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Workspace".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: root.to_path_buf(),
        local_root_identity: Some(before_restart(guard.identity().clone())),
    };
    guard
        .write_or_recognize_pair_marker(&PairMarker::from(&pair))
        .unwrap();
    pair
}

fn acquire(pair: &SyncPair) -> shellx_drive_desktop_core::Result<UnixRootGuard> {
    UnixRootGuard::acquire(&pair.local_root, pair.local_root_identity.as_ref())
}

#[test]
fn the_paired_folder_is_the_same_one_after_a_restart() {
    let directory = test_fixture_directory();
    let pair = paired(&directory.path().join("Drive"));
    let guard = acquire(&pair).unwrap();
    guard
        .require_exact_pair_marker(&PairMarker::from(&pair))
        .unwrap();
    guard.ensure_identity("a pass").unwrap();
    assert_eq!(Some(guard.identity()), pair.local_root_identity.as_ref());
    let root = guard.local_directory_identity(Path::new("")).unwrap();
    assert_eq!(&root, guard.identity());

    // Within a run nothing changes: another folder at the path stops it.
    fs::rename(&pair.local_root, directory.path().join("aside")).unwrap();
    fs::create_dir(&pair.local_root).unwrap();
    assert!(guard.ensure_identity("a pass").is_err());
}

/// A start with another number, one more, and one with the first number again.
/// A test cannot change the number of the disk, so it changes the saved one.
#[test]
fn the_marker_stays_as_it_was_after_a_restart_and_another_one() {
    let directory = test_fixture_directory();
    let mut pair = paired(&directory.path().join("Drive"));
    let marker = pair.local_root.join(PAIR_MARKER_FILE);
    let now = pair.local_root_identity.as_ref().unwrap().volume_serial - 1;
    for saved in [now + 1, now + 2, now] {
        pair.local_root_identity.as_mut().unwrap().volume_serial = saved;
        let bytes = serde_json::to_vec(&PairMarker::from(&pair)).unwrap();
        fs::write(&marker, &bytes).unwrap();
        let guard = acquire(&pair).unwrap();
        guard
            .require_exact_pair_marker(&PairMarker::from(&pair))
            .unwrap();
        assert_eq!(Some(guard.identity()), pair.local_root_identity.as_ref());
        assert_eq!(fs::read(&marker).unwrap(), bytes);
    }
}

#[test]
fn another_folder_is_still_refused_after_a_restart() {
    let directory = test_fixture_directory();
    let refused = |pair: &SyncPair| match acquire(pair) {
        Ok(_) => panic!("another folder was taken for the paired one"),
        Err(error) => assert!(error.to_string().contains("was replaced"), "{error}"),
    };
    let marker_file = |pair: &SyncPair| pair.local_root.join(PAIR_MARKER_FILE);

    // Deleted and made again, also with everything copied back into it.
    let pair = paired(&directory.path().join("made again"));
    let marker = fs::read(marker_file(&pair)).unwrap();
    fs::rename(&pair.local_root, directory.path().join("aside")).unwrap();
    fs::create_dir(&pair.local_root).unwrap();
    refused(&pair);
    fs::write(marker_file(&pair), &marker).unwrap();
    refused(&pair);

    // A folder that happens to have the same inode on another disk: without a
    // marker, with one that cannot be read, or with that of another pairing.
    let pair = paired(&directory.path().join("other disk"));
    fs::remove_file(marker_file(&pair)).unwrap();
    refused(&pair);
    let whole = serde_json::to_vec(&PairMarker::from(&pair)).unwrap();
    let mut too_large = whole.clone();
    too_large.resize(64 * 1024 + 1, b' ');
    for bytes in [&b""[..], b"{", b"null", &too_large] {
        fs::write(marker_file(&pair), bytes).unwrap();
        refused(&pair);
    }
    fs::write(marker_file(&pair), &whole).unwrap();
    acquire(&pair).unwrap();
    let mut mode = fs::metadata(marker_file(&pair)).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o000);
    fs::set_permissions(marker_file(&pair), mode).unwrap();
    // Refused with the rest of the folder, before the marker is looked at.
    assert!(acquire(&pair).is_err());
    fs::remove_file(marker_file(&pair)).unwrap();
    fs::create_dir(marker_file(&pair)).unwrap();
    refused(&pair);
    fs::remove_dir(marker_file(&pair)).unwrap();
    // A link as well.
    let elsewhere = directory.path().join("elsewhere");
    fs::write(&elsewhere, &whole).unwrap();
    std::os::unix::fs::symlink(&elsewhere, marker_file(&pair)).unwrap();
    assert!(acquire(&pair).is_err());
    fs::remove_file(marker_file(&pair)).unwrap();
    let mut other = PairMarker::from(&pair);
    other.local_root_identity = pair.local_root_identity.clone().map(before_restart);
    fs::write(marker_file(&pair), serde_json::to_vec(&other).unwrap()).unwrap();
    refused(&pair);

    // Two disks can have had the same number, each at its own pairing. Then the
    // marker still says which location it belongs to.
    let mut other = PairMarker::from(&pair);
    other.workspace_id = "another workspace".to_string();
    fs::write(marker_file(&pair), serde_json::to_vec(&other).unwrap()).unwrap();
    let guard = acquire(&pair).unwrap();
    assert!(guard
        .require_exact_pair_marker(&PairMarker::from(&pair))
        .is_err());
}

/// The folders inside, over real files: nothing is asked, nothing is sent again,
/// and a rename is still a rename. The second time as 0.1.15 saved them.
#[test]
fn the_folders_inside_are_the_same_ones_after_a_restart() {
    for only_numbers in [false, true] {
        let directory = test_fixture_directory();
        let root = directory.path().join("Drive");
        fs::create_dir_all(root.join("Folder/Sub")).unwrap();
        fs::write(root.join("Folder/Sub/deep.txt"), "deep").unwrap();
        fs::write(root.join("Folder/file.txt"), "file").unwrap();
        let ids = [
            ("folder", None, "Folder"),
            ("sub", Some("folder"), "Folder/Sub"),
            ("deep", Some("sub"), "Folder/Sub/deep.txt"),
            ("file", Some("folder"), "Folder/file.txt"),
        ];
        let live = UnixRootGuard::acquire(&root, None).unwrap();
        let (mut baseline, remote) = synced_rows(&planning_tree(&live, &root), &ids);
        for entry in baseline.values_mut() {
            let identity = entry.directory_identity.take();
            let identity = identity.map(|identity| match only_numbers {
                true => identity.number(),
                false => identity,
            });
            entry.directory_identity = identity.map(before_restart);
        }
        let pair = paired(&root);
        let coordinator = MirrorCoordinator::new(DesktopState {
            pair: Some(pair.clone()),
            baseline: baseline.clone(),
            last_error: Some("the configured Drive folder was replaced".to_string()),
            ..DesktopState::default()
        });

        let guard = acquire(&pair).unwrap();
        let local = planning_tree(&guard, &root);
        let mut run = coordinator.begin_run().unwrap();
        let plan = run.plan(&remote, &local, Utc::now()).unwrap();
        assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
        assert!(plan.actions.is_empty(), "{:?}", plan.actions);
        assert!(run
            .finish_pass(&remote, &remote, &local, Utc::now())
            .unwrap());
        assert_eq!(run.state().last_error, None);
        if !only_numbers {
            assert_eq!(run.state().baseline, baseline, "the saved state changed");
        }

        // An open question about a folder can still be answered.
        let item = ReviewItem {
            id: "RemoteDeletion:Folder".to_string(),
            kind: ReviewKind::RemoteDeletion,
            relative_path: PathBuf::from("Folder"),
            descendant_count: 3,
            is_directory: true,
            summary: String::new(),
            actions: Vec::new(),
        };
        reviewed_local_subtree_matches_baseline(&item, &baseline, &local.entries).unwrap();

        fs::rename(root.join("Folder"), root.join("Renamed")).unwrap();
        let local = planning_tree(&guard, &root);
        let plan = run.plan(&remote, &local, Utc::now()).unwrap();
        assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
        assert!(
            matches!(&plan.actions[..], [SyncAction::MoveRemote { remote_id, .. }]
                if remote_id == "folder"),
            "{:?}",
            plan.actions
        );
    }
}

/// 0.1.16 stopped the location, and both sides changed meanwhile. Only what
/// changed is sent or asked about.
#[test]
fn a_location_that_stood_still_goes_on_where_it_was_after_a_restart() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir_all(root.join("Moved")).unwrap();
    let ids = [
        ("moved", None, "Moved"),
        ("inside", Some("moved"), "Moved/inside.txt"),
        ("same", None, "same.txt"),
        ("edited here", None, "edited here.txt"),
        ("edited there", None, "edited there.txt"),
        ("edited twice", None, "edited twice.txt"),
        ("deleted here", None, "deleted here.txt"),
        ("trashed there", None, "trashed there.txt"),
    ];
    for (id, _, path) in &ids[1..] {
        fs::write(root.join(path), id).unwrap();
    }
    let live = UnixRootGuard::acquire(&root, None).unwrap();
    let (mut baseline, mut remote) = synced_rows(&planning_tree(&live, &root), &ids);
    for entry in baseline.values_mut() {
        entry.directory_identity = entry.directory_identity.take().map(before_restart);
    }
    let pair = paired(&root);
    let coordinator = MirrorCoordinator::new(DesktopState {
        pair: Some(pair.clone()),
        baseline,
        last_error: Some("the configured Drive folder was replaced".to_string()),
        ..DesktopState::default()
    });

    fs::write(root.join("edited here.txt"), "new here").unwrap();
    fs::write(root.join("edited twice.txt"), "new here").unwrap();
    fs::write(root.join("added here.txt"), "added here").unwrap();
    fs::remove_file(root.join("deleted here.txt")).unwrap();
    fs::rename(root.join("Moved"), root.join("Moved here")).unwrap();
    for row in &mut remote {
        match row.id.as_str() {
            "edited there" | "edited twice" => {
                (row.content_hash, row.revision) = (Some("new there".to_string()), 2);
            }
            "trashed there" => (row.trashed, row.revision) = (true, 2),
            _ => {}
        }
    }
    let mut added = remote.iter().find(|row| row.id == "same").unwrap().clone();
    (added.id, added.name) = ("added there".to_string(), "added there.txt".to_string());
    added.content_hash = Some("added there".to_string());
    remote.push(added);

    let guard = acquire(&pair).unwrap();
    let mut run = coordinator.begin_run().unwrap();
    let local = planning_tree(&guard, &root);
    let plan = run.plan(&remote, &local, Utc::now()).unwrap();
    let asked = plan.reviews.iter();
    let asked = asked.map(|item| format!("{:?} {}", item.kind, item.relative_path.display()));
    let mut asked = asked.collect::<Vec<_>>();
    asked.sort();
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(
        asked[0].starts_with("ContentConflict edited twice"),
        "{asked:?}"
    );
    assert_eq!(
        asked[1..],
        [
            "LocalDeletion deleted here.txt",
            "RemoteDeletion trashed there.txt"
        ]
    );
    let steps = plan.actions.iter().filter_map(|action| match action {
        SyncAction::Download { relative_path, .. } => Some(("down", relative_path)),
        SyncAction::UploadNew { relative_path, .. }
        | SyncAction::UploadExisting { relative_path, .. } => Some(("up", relative_path)),
        SyncAction::MoveRemote { to, .. } => Some(("move", to)),
        SyncAction::WriteRemoteConflictCopy { .. } => None,
        other => panic!("unexpected {other:?}"),
    });
    let mut steps = steps.collect::<Vec<_>>();
    steps.sort();
    let expected = [
        ("down", "added there.txt"),
        ("down", "edited there.txt"),
        ("move", "Moved here"),
        ("up", "added here.txt"),
        ("up", "edited here.txt"),
    ];
    let expected = expected.map(|(way, path)| (way, PathBuf::from(path)));
    let steps = steps.into_iter().map(|(way, path)| (way, path.clone()));
    assert_eq!(steps.collect::<Vec<_>>(), expected);
}

#[test]
fn a_removal_that_was_left_open_finishes_after_a_restart() {
    let directory = test_fixture_directory();
    let cleanup = |pair: &SyncPair| DisconnectMarkerCleanup::from(pair);
    let pair = paired(&directory.path().join("Drive"));
    let [kept, same, link] = ["kept.txt", "same.txt", "link"].map(|it| pair.local_root.join(it));
    fs::write(&kept, b"user bytes").unwrap();
    // A link stops the sync, but not the removal.
    fs::hard_link(&kept, &same).unwrap();
    std::os::unix::fs::symlink(directory.path(), &link).unwrap();
    UnixRootGuard::clean_disconnected_folder(&cleanup(&pair));
    assert!(!pair.local_root.join(PAIR_MARKER_FILE).exists());
    assert_eq!(fs::read(&same).unwrap(), b"user bytes");
    assert!(kept.exists() && fs::read_link(&link).unwrap() == directory.path());

    // What cannot be recognized as the marker of this location stays.
    let pair = paired(&directory.path().join("Unknown"));
    let marker = pair.local_root.join(PAIR_MARKER_FILE);
    fs::write(&marker, b"{").unwrap();
    UnixRootGuard::clean_disconnected_folder(&cleanup(&pair));
    assert_eq!(fs::read(&marker).unwrap(), b"{");

    // Another folder at the path is left alone, whatever it holds.
    let pair = paired(&directory.path().join("Other"));
    let marker = pair.local_root.join(PAIR_MARKER_FILE);
    let bytes = fs::read(&marker).unwrap();
    fs::rename(&pair.local_root, directory.path().join("aside")).unwrap();
    fs::create_dir(&pair.local_root).unwrap();
    fs::write(&marker, &bytes).unwrap();
    UnixRootGuard::clean_disconnected_folder(&cleanup(&pair));
    assert_eq!(fs::read(&marker).unwrap(), bytes);
}

#[test]
fn a_retained_folder_moves_to_recovery_and_back_after_a_restart() {
    let directory = test_fixture_directory();
    let pair = paired(&directory.path().join("Drive"));
    fs::write(pair.local_root.join("keep.txt"), b"user bytes").unwrap();
    let batch = directory.path().join("recovery-batch");
    shellx_drive_desktop_core::ensure_private_staging_directory(&batch).unwrap();
    let recovery = batch.join("Drive");
    let marker = PairMarker::from(&pair);

    let guard = acquire(&pair).unwrap();
    guard
        .move_complete_root_to_recovery(&marker, &recovery, || Ok(()))
        .unwrap();
    let moved = UnixRootGuard::acquire(&recovery, pair.local_root_identity.as_ref()).unwrap();
    moved
        .move_complete_root_to_recovery(&marker, &pair.local_root, || Ok(()))
        .unwrap();
    assert_eq!(
        fs::read(pair.local_root.join("keep.txt")).unwrap(),
        b"user bytes"
    );
}

/// Two disks inside each other: only the folders on the disk of the root get
/// the saved number, also when the other disk has that very number by now.
#[test]
fn a_disk_mounted_inside_is_never_the_disk_of_the_root_after_a_restart() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir_all(root.join("mounted")).unwrap();
    let mut guard = UnixRootGuard::acquire(&root, None).unwrap();
    let mounted = fs::File::open(root.join("mounted")).unwrap();
    let its_number = guard.identity.volume_serial;
    let mut reported = |root_saved: u64, root_now: u64| {
        guard.identity.volume_serial = root_saved;
        guard.disk = root_now;
        let identity = super::super::descriptor::saved_identity(&guard, &mounted);
        identity.unwrap().volume_serial
    };
    let (saved, now) = (its_number + 1, its_number + 2);
    assert_eq!(
        reported(saved, its_number),
        saved,
        "on the disk of the root"
    );
    assert_eq!(reported(saved, now), its_number, "on another disk");
    assert_eq!(reported(its_number, now), now, "it has the old number now");
}
