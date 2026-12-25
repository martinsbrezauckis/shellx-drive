//! A new file has one name at every moment. One that an older version left with two
//! gets back to one.

use std::{os::unix::fs::MetadataExt, path::PathBuf};

use shellx_drive_desktop_core::{
    download_staging_root, initialize_owned_staging_root, remove_second_names, OwnedStagingRoot,
};

use super::{super::TestFixtureDirectory, *};

fn mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A location, and a finished download for it in its transfer folder.
fn downloaded() -> (TestFixtureDirectory, PathBuf, OwnedStagingRoot, PathBuf) {
    let directory = test_fixture_directory();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).unwrap();
    let area = download_staging_root(&root).unwrap();
    let area = initialize_owned_staging_root(&root, &area, "download").unwrap();
    let batch = area.create_batch(1).unwrap();
    fs::write(batch.join("payload"), b"from Drive").unwrap();
    mode(&batch.join("payload"), 0o600);
    (directory, root, area, batch)
}

fn names(path: &Path) -> u64 {
    fs::metadata(path).unwrap().nlink()
}

/// In a folder that nobody may write in, a file can get another name but not lose the
/// one that it has. That is where a crash between the two steps ends as well.
#[test]
fn a_new_file_never_has_two_names() {
    let (_directory, root, _area, batch) = downloaded();
    let guard = UnixRootGuard::acquire(&root, None).unwrap();
    let publish =
        || guard.publish_staged_file(&batch.join("payload"), Path::new("report.txt"), false);
    mode(&batch, 0o500);
    let stopped = publish();
    mode(&batch, 0o700);
    assert!(stopped.is_err());
    assert_eq!(names(&batch.join("payload")), 1);
    assert!(!root.join("report.txt").exists());

    publish().unwrap();
    assert!(!batch.join("payload").exists());
    assert_eq!(fs::read(root.join("report.txt")).unwrap(), b"from Drive");
}

#[test]
fn a_second_name_that_an_older_version_left_does_not_stop_the_location() {
    let (_directory, root, area, batch) = downloaded();
    fs::create_dir(root.join("Reports")).unwrap();
    let published = root.join("Reports/report.txt");
    fs::hard_link(batch.join("payload"), &published).unwrap();
    assert_eq!(remove_second_names(&root), 1);
    assert!(!batch.join("payload").exists());
    assert_eq!(fs::read(&published).unwrap(), b"from Drive");
    assert_eq!(names(&published), 1);
    area.remove_batch(&batch).unwrap();
}

fn not_synced(root: &Path) -> Vec<String> {
    let issues = shellx_drive_desktop_core::inspect_local_tree(root).unwrap();
    let issues = issues.issues.into_iter();
    issues
        .map(|issue| issue.path.display().to_string())
        .collect()
}

/// Only the name that the app itself gave goes, and only from a plain download.
#[test]
fn a_second_name_that_the_person_gave_stays_and_keeps_only_that_file_from_syncing() {
    for marked_as in ["local-recovery", ".shellx-drive-staging-retained-v1"] {
        let (_directory, root, _area, batch) = downloaded();
        fs::write(batch.join(marked_as), b"kept").unwrap();
        fs::hard_link(batch.join("payload"), root.join("report.txt")).unwrap();
        assert_eq!(remove_second_names(&root), 0);
        assert_eq!(names(&batch.join("payload")), 2, "{marked_as}");
        assert_eq!(not_synced(&root), ["report.txt"]);
    }
    // One of the person's, beside one that the app left.
    let (directory, root, _area, batch) = downloaded();
    fs::hard_link(batch.join("payload"), root.join("report.txt")).unwrap();
    fs::write(root.join("mine.txt"), b"mine").unwrap();
    fs::hard_link(root.join("mine.txt"), directory.path().join("mine too.txt")).unwrap();
    assert_eq!(remove_second_names(&root), 1);
    assert_eq!(not_synced(&root), ["mine.txt"]);
    assert_eq!(names(&root.join("mine.txt")), 2);
    assert_eq!(names(&root.join("report.txt")), 1);

    // The other name is not in the location. It is no obstacle, and nobody knows it.
    let (directory, root, _area, batch) = downloaded();
    fs::hard_link(batch.join("payload"), directory.path().join("elsewhere")).unwrap();
    assert_eq!(remove_second_names(&root), 0);
    assert_eq!(names(&batch.join("payload")), 2);
}
