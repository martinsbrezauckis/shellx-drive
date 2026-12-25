use std::{fs, os::unix::fs::OpenOptionsExt, path::Path};

use shellx_drive_desktop_core::{
    DesktopError, DirectoryIdentity, DirectoryIdentityPlatform, PairMarker, PairMarkerDisposition,
};

use super::{marker::PAIR_MARKER_FILE, test_fixture_directory, UnixRootGuard};

mod child_root;
mod links;
mod mutations;
mod planning;
mod publication;
mod restart;
mod restore_publication;

#[cfg(target_os = "macos")]
mod macos_mutations;

#[test]
fn unix_identity_rejects_a_legacy_windows_record() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).unwrap();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    assert_eq!(guard.identity().platform, DirectoryIdentityPlatform::Unix);
    assert!(UnixRootGuard::acquire(&root, Some(&DirectoryIdentity::windows(7, [3; 16]))).is_err());
}
#[test]
fn unix_root_refuses_a_symlink() {
    let directory = test_fixture_directory();
    let real = directory.path().join("real");
    let link = directory.path().join("link");
    fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(UnixRootGuard::acquire(&link, None).is_err());
}

#[test]
fn root_identity_revalidation_rejects_a_replaced_configured_path() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    let displaced = directory.path().join("Drive-displaced");
    fs::create_dir(&root).unwrap();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();

    fs::rename(&root, &displaced).unwrap();
    fs::create_dir(&root).unwrap();

    assert!(guard.ensure_identity("test replacement").is_err());
}

/// Linux gives the number of a deleted folder to the next new one. A folder
/// keeps its identity when it is renamed, and never leaves it to another one.
#[test]
fn a_new_folder_never_gets_the_identity_of_a_deleted_one() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).unwrap();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    let identity = |name: &str| guard.local_directory_identity(name.as_ref()).unwrap();
    let mut same_number = 0;
    for _ in 0..6 {
        fs::create_dir(root.join("shared")).unwrap();
        let shared = identity("shared");
        fs::rename(root.join("shared"), root.join("renamed")).unwrap();
        assert_eq!(identity("renamed"), shared);
        // Longer than a file system needs for the next step of its clock.
        std::thread::sleep(std::time::Duration::from_millis(25));

        fs::remove_dir(root.join("renamed")).unwrap();
        fs::create_dir(root.join("private")).unwrap();
        let private = identity("private");
        same_number += usize::from(private.file_id[..8] == shared.file_id[..8]);
        // A file system without birth times has nothing but the number.
        if cfg!(target_os = "macos") || shared.file_id[8..] != [0; 8] {
            assert_ne!(private, shared);
        }
        fs::remove_dir(root.join("private")).unwrap();
    }
    println!("the number was given again {same_number} of 6 times");
    // The root is saved and compared since 0.1.15, so it stays as it was.
    assert_eq!(guard.identity().file_id[8..], [0; 8]);
    assert_eq!(&identity(""), guard.identity());
}

#[test]
fn no_replace_move_rejects_a_hardlinked_source() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).unwrap();
    let source = root.join("tracked.txt");
    fs::write(&source, b"tracked").unwrap();
    fs::hard_link(&source, root.join("alias.txt")).unwrap();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    let (from, to) = (Path::new("tracked.txt"), Path::new("moved.txt"));
    let moved = guard.move_entry_noreplace(from, to, false, || Ok(()));
    assert!(matches!(moved, Err(DesktopError::UnsafeLink(_))));
    assert_eq!(fs::read(&source).unwrap(), b"tracked");
    assert!(!root.join("moved.txt").exists());
}

#[test]
fn atomic_new_publication_keeps_existing_staging_on_collision() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    let staging = directory.path().join("private");
    fs::create_dir(&root).unwrap();
    shellx_drive_desktop_core::ensure_private_staging_directory(&staging).unwrap();
    let staged = staging.join("body");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)
        .unwrap();
    use std::io::Write;
    file.write_all(b"new body").unwrap();
    drop(file);

    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    guard
        .publish_staged_file(&staged, Path::new("report.txt"), false)
        .unwrap();
    assert_eq!(fs::read(root.join("report.txt")).unwrap(), b"new body");
    assert!(!staged.exists());

    let staged_collision = staging.join("collision");
    let mut collision = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged_collision)
        .unwrap();
    collision.write_all(b"retain me").unwrap();
    drop(collision);
    assert!(guard
        .publish_staged_file(&staged_collision, Path::new("report.txt"), false)
        .is_err());
    assert_eq!(fs::read(&staged_collision).unwrap(), b"retain me");
}

#[test]
fn marker_is_exact_and_removal_preserves_other_root_content() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).unwrap();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    let marker = PairMarker {
        schema_version: 2,
        workspace_id: "workspace".to_string(),
        remote_root_id: Some("folder".to_string()),
        server_url: "https://drive.example.test".to_string(),
        local_root_identity: Some(guard.identity().clone()),
    };

    assert_eq!(
        guard.write_or_recognize_pair_marker(&marker).unwrap(),
        PairMarkerDisposition::Created
    );
    guard.require_exact_pair_marker(&marker).unwrap();
    assert_eq!(
        guard.write_or_recognize_pair_marker(&marker).unwrap(),
        PairMarkerDisposition::ExistingIdentical
    );
    // One of another connection is there, so it is not called missing.
    let other = PairMarker {
        workspace_id: "other".to_string(),
        ..marker.clone()
    };
    for refused in [
        guard.require_exact_pair_marker(&other).unwrap_err(),
        guard.write_or_recognize_pair_marker(&other).unwrap_err(),
    ] {
        let text = refused.for_person();
        assert!(text.contains("belongs to another location"), "{text}");
        assert!(text.contains(root.to_str().unwrap()), "{text}");
    }
    fs::write(root.join("kept.txt"), b"user bytes").unwrap();
    assert!(guard.remove_exact_pair_marker(&marker).unwrap());
    assert_eq!(fs::read(root.join("kept.txt")).unwrap(), b"user bytes");
    assert!(!root.join(PAIR_MARKER_FILE).exists());
    let missing = guard.require_exact_pair_marker(&marker).unwrap_err();
    let text = missing.for_person();
    assert!(
        text.contains(".shellx-drive-pair.json is missing"),
        "{text}"
    );
    assert!(text.contains(root.to_str().unwrap()), "{text}");
}

#[test]
fn directory_creation_reopens_each_component_without_following_links() {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).unwrap();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    guard
        .ensure_directory(Path::new("Shared with me/Avery/Reports"))
        .unwrap();
    assert!(root.join("Shared with me/Avery/Reports").is_dir());

    let outside = directory.path().join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("unsafe")).unwrap();
    assert!(guard.ensure_directory(Path::new("unsafe/child")).is_err());
    assert!(!outside.join("child").exists());
}
