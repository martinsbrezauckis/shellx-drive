use super::*;

#[test]
fn admission_counts_recovery_and_reserve() {
    let budget = DownloadSpaceBudget::new(100, 200);
    let required = budget.required_bytes().unwrap();
    assert_eq!(required, 300 + FREE_SPACE_RESERVE_BYTES);
    assert!(ensure_available(required - 1, required).is_err());
    assert!(ensure_available(required, required).is_ok());
    assert!(DownloadSpaceBudget::new(u64::MAX, 1)
        .required_bytes()
        .is_err());
}

#[test]
fn write_rejects_an_oversized_requirement_before_touching_payload() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("payload");
    let mut file = File::create(&path).unwrap();
    let mut budget = DownloadSpaceBudget::new(u64::MAX, 0);
    assert!(budget.write_chunk(&mut file, b"blocked").is_err());
    assert_eq!(file.metadata().unwrap().len(), 0);

    let mut progressing = DownloadSpaceBudget::new(10, 20);
    progressing.written_bytes = 4;
    assert_eq!(
        progressing.required_bytes().unwrap(),
        26 + FREE_SPACE_RESERVE_BYTES
    );
}

/// A download is read back through the file that wrote it.
#[test]
fn a_new_private_file_can_be_read_back_and_belongs_to_nobody_else() {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("payload");
    let mut file = create_private_staged_file(&path).unwrap();
    file.write_all(b"from Drive").unwrap();
    file.sync_all().unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    assert_eq!(text, "from Drive");
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    assert!(
        create_private_staged_file(&path).is_err(),
        "never over another one"
    );
}
