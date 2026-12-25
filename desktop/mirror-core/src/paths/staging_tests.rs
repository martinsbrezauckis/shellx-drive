use std::fs;

use super::*;

#[cfg(target_os = "windows")]
#[test]
fn long_local_root_preserves_private_staging_and_owned_batch_cleanup() {
    use std::os::windows::ffi::OsStrExt;

    let directory = tempfile::tempdir().unwrap();
    let mut parent = directory.path().to_path_buf();
    while parent.as_os_str().encode_wide().count() < 300 {
        parent.push("legal-nested-local-root-segment");
    }
    fs::create_dir_all(&parent).unwrap();
    let root = parent.join("Drive");
    fs::create_dir(&root).unwrap();
    let untouched = parent.join("unrelated.txt");
    fs::write(&untouched, b"preserve unrelated sibling").unwrap();

    for (kind, staging) in [
        ("upload", upload_staging_root(&root).unwrap()),
        ("download", download_staging_root(&root).unwrap()),
        ("restore", restore_staging_root(&root).unwrap()),
    ] {
        assert!(staging.as_os_str().encode_wide().count() > 260);
        let area = initialize_owned_staging_root(&root, &staging, kind).unwrap();
        private_staging::validate_private_directory(area.root()).unwrap();
        let batch = area.create_batch(1).unwrap();
        private_staging::validate_private_directory(&batch).unwrap();
        let body = batch.join("body.txt");
        fs::write(&body, b"owned temporary body").unwrap();
        assert_eq!(fs::read(&body).unwrap(), b"owned temporary body");
        area.remove_batch(&batch).unwrap();
        assert!(!batch.exists());
        area.validate_root().unwrap();
    }
    assert_eq!(fs::read(&untouched).unwrap(), b"preserve unrelated sibling");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_api_path_encoding_keeps_absolute_namespaces_and_rejects_traversal() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    for (input, expected) in [
        (r"C:\parent\child", r"\\?\C:\parent\child"),
        (r"C:/parent/./child", r"\\?\C:\parent\child"),
        (r"\\server\share\child", r"\\?\UNC\server\share\child"),
        (r"\\?\C:\parent\child", r"\\?\C:\parent\child"),
        (r"\\?\UNC\server\share\child", r"\\?\UNC\server\share\child"),
    ] {
        let wide = windows_absolute_path_wide(Path::new(input)).unwrap();
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(
            OsString::from_wide(&wide[..wide.len() - 1]),
            OsStr::new(expected)
        );
    }
    for input in [
        r"relative\child",
        r"C:child",
        r"C:\parent\..\child",
        r"\\.\C:\child",
    ] {
        assert!(windows_absolute_path_wide(Path::new(input)).is_err());
    }
    let nul = OsString::from_wide(&[b'C' as u16, b':' as u16, b'\\' as u16, 0, b'x' as u16]);
    assert!(windows_absolute_path_wide(Path::new(&nul)).is_err());
}

/// One that takes the name of a file right after the scan has looked at it.
#[cfg(target_os = "windows")]
#[test]
fn a_link_is_never_opened_as_the_file_behind_it() {
    let directory = tempfile::tempdir().unwrap();
    let [file, link] = ["file", "link"].map(|name| directory.path().join(name));
    fs::write(&file, b"outside").unwrap();
    open_local_regular_file(&file).unwrap();
    match std::os::windows::fs::symlink_file(&file, &link) {
        Err(error) if matches!(error.raw_os_error(), Some(5 | 1314)) => {
            return eprintln!("NOT TESTED: this account may not make a link to a file");
        }
        made => made.unwrap(),
    }
    let refused = open_local_regular_file(&link).map(|_| ());
    assert!(
        matches!(refused, Err(DesktopError::UnsafeLink(_))),
        "{refused:?}"
    );
}

#[test]
fn staging_roots_are_namespaced_siblings() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).unwrap();

    for (prefix, staging) in [
        (RESTORE_STAGING_DIR, restore_staging_root(&root).unwrap()),
        (DOWNLOAD_STAGING_DIR, download_staging_root(&root).unwrap()),
        (UPLOAD_STAGING_DIR, upload_staging_root(&root).unwrap()),
    ] {
        assert_eq!(staging.parent(), root.parent());
        assert!(!staging.starts_with(&root));
        let name = staging.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with(&format!("{prefix}-")));
        assert_eq!(name.len(), prefix.len() + 1 + STAGING_NAMESPACE_HEX_CHARS);
    }
}

#[test]
fn sibling_pairs_have_independent_owned_staging_roots() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("Drive A");
    let second = directory.path().join("Drive B");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();

    for (kind, first_staging, second_staging) in [
        (
            "restore",
            restore_staging_root(&first).unwrap(),
            restore_staging_root(&second).unwrap(),
        ),
        (
            "download",
            download_staging_root(&first).unwrap(),
            download_staging_root(&second).unwrap(),
        ),
        (
            "upload",
            upload_staging_root(&first).unwrap(),
            upload_staging_root(&second).unwrap(),
        ),
    ] {
        assert_ne!(first_staging, second_staging);
        let first_area = initialize_owned_staging_root(&first, &first_staging, kind).unwrap();
        let second_area = initialize_owned_staging_root(&second, &second_staging, kind).unwrap();
        assert_ne!(first_area.root(), second_area.root());
        first_area.validate_root().unwrap();
        second_area.validate_root().unwrap();
    }
}

#[test]
fn a_killed_transfer_is_removed_before_the_next_pass_and_kept_bytes_stay() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).unwrap();
    remove_interrupted_transfers(&root);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);

    let mut left = Vec::new();
    for (kind, staging) in [
        ("download", download_staging_root(&root).unwrap()),
        ("upload", upload_staging_root(&root).unwrap()),
        ("restore", restore_staging_root(&root).unwrap()),
    ] {
        let area = initialize_owned_staging_root(&root, &staging, kind).unwrap();
        let killed = area.create_batch(1).unwrap();
        fs::write(killed.join("payload"), b"half a file").unwrap();
        let kept = area.create_batch(2).unwrap();
        fs::write(kept.join("local-recovery"), b"mine").unwrap();
        area.retain_batch(&kept).unwrap();
        // Killed after the exchange and before anybody judged it: the payload is
        // the file of the person now, and nothing says so but the recovery copy.
        let exchanged = area.create_batch(3).unwrap();
        fs::write(exchanged.join("local-recovery"), b"before").unwrap();
        fs::write(exchanged.join("payload"), b"mine").unwrap();
        // The same on Windows, with the place empty and later taken by the new one.
        let aside = area.create_batch(4).unwrap();
        fs::write(aside.join("old"), b"before").unwrap();
        fs::write(aside.join("payload"), b"new").unwrap();
        let done = area.create_batch(5).unwrap();
        fs::write(done.join("old"), b"before").unwrap();
        left.push((killed, kept, exchanged, aside, done));
    }
    remove_interrupted_transfers(&root);
    for (killed, kept, exchanged, aside, done) in left {
        assert!(!killed.exists() && !done.exists());
        assert_eq!(fs::read(aside.join("old")).unwrap(), b"before");
        assert_eq!(fs::read(kept.join("local-recovery")).unwrap(), b"mine");
        assert_eq!(fs::read(exchanged.join("payload")).unwrap(), b"mine");
    }
}

/// What a marker file can hold when the app was killed or the power went away while it
/// was written: nothing yet, a part, or its whole length without the content.
fn cut_markers(marker: &Path) -> [Option<Vec<u8>>; 4] {
    let whole = fs::read(marker).unwrap();
    let part = whole[..40].to_vec();
    [
        None,
        Some(Vec::new()),
        Some(part),
        Some(vec![0; whole.len()]),
    ]
}

/// The same, cut after every single character, and each with zeros up to the end.
pub(super) fn cut_at_every_length(marker: &Path) -> Vec<Option<Vec<u8>>> {
    let whole = fs::read(marker).unwrap();
    let parts = (0..whole.len()).flat_map(|length| {
        let part = whole[..length].to_vec();
        let mut filled = part.clone();
        filled.resize(whole.len(), 0);
        [Some(part), Some(filled)]
    });
    std::iter::once(None).chain(parts).collect()
}

pub(super) fn set(marker: &Path, content: Option<&[u8]>) {
    fs::remove_file(marker).unwrap();
    if let Some(content) = content {
        fs::write(marker, content).unwrap();
    }
}

#[test]
fn a_transfer_that_was_cut_off_at_its_start_does_not_stop_later_ones() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).unwrap();
    let staging = download_staging_root(&root).unwrap();
    let begin = || initialize_owned_staging_root(&root, &staging, "download");
    let first = begin().unwrap().create_batch(1).unwrap();

    for cut in cut_markers(&first.join(STAGING_BATCH_MARKER)) {
        let batch = begin().unwrap().create_batch(2).unwrap();
        set(&batch.join(STAGING_BATCH_MARKER), cut.as_deref());
        // The rest of a pass goes on, and the next one removes it.
        let later = begin().unwrap().create_batch(3).unwrap();
        begin().unwrap().remove_batch(&later).unwrap();
        assert!(batch.exists());
        remove_interrupted_transfers(&root);
        assert!(!batch.exists(), "{cut:?}");
    }
    let marker = staging.join(STAGING_ROOT_MARKER);
    for cut in cut_at_every_length(&marker) {
        set(&marker, cut.as_deref());
        assert!(begin().is_ok(), "{cut:?}");
    }
    let batch = begin().unwrap().create_batch(4).unwrap();
    begin().unwrap().remove_batch(&batch).unwrap();
}

#[test]
fn a_batch_that_the_app_cannot_read_stays_and_stops_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("Drive");
    fs::create_dir(&root).unwrap();
    for (kind, staging) in [
        ("download", download_staging_root(&root).unwrap()),
        ("upload", upload_staging_root(&root).unwrap()),
    ] {
        let begin = || initialize_owned_staging_root(&root, &staging, kind);
        let marker = begin().unwrap().create_batch(1).unwrap();
        let marker = marker.join(STAGING_BATCH_MARKER);
        let mut unread = Vec::new();
        for (number, cut) in cut_markers(&marker).into_iter().enumerate() {
            let batch = begin().unwrap().create_batch(number as u64 + 2).unwrap();
            set(&batch.join(STAGING_BATCH_MARKER), cut.as_deref());
            fs::write(batch.join("payload"), b"mine").unwrap();
            unread.push(batch);
        }
        let batch = begin().unwrap().create_batch(9).unwrap();
        fs::write(batch.join(STAGING_BATCH_MARKER), b"something else").unwrap();
        // Kept for the person, and the power went away while that was written down.
        let kept = begin().unwrap().create_batch(10).unwrap();
        fs::write(kept.join("payload"), b"mine").unwrap();
        fs::write(kept.join(STAGING_RETAINED_MARKER), b"").unwrap();
        unread.push(kept);
        remove_interrupted_transfers(&root);
        begin()
            .unwrap()
            .cleanup_aged_batches(Duration::ZERO)
            .unwrap();
        assert!(batch.exists());
        for batch in &unread {
            assert_eq!(fs::read(batch.join("payload")).unwrap(), b"mine");
        }
        let later = begin().unwrap().create_batch(11).unwrap();
        begin().unwrap().remove_batch(&later).unwrap();
    }
}
