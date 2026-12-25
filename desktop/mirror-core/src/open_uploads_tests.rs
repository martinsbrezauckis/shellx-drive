use serde_json::{json, Value};

use super::*;
use crate::LocalEntry;

const SESSION: &str = "01900000-0000-7000-8000-00000000000a";

fn pair() -> SyncPair {
    SyncPair {
        server_url: "https://drive.example".to_string(),
        account_email: "owner@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Workspace".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root: PathBuf::from("/tmp/Drive"),
        local_root_identity: None,
    }
}

fn upload(session: &str, path: &str) -> OpenUpload {
    OpenUpload {
        session: session.to_string().try_into().unwrap(),
        location: "pair-v1-location".to_string(),
        upload: Upload {
            relative_path: PathBuf::from(path),
            replaces: Some((format!("file of {path}"), 7)),
            folder: None,
            content_hash: "ab".repeat(32),
            size_bytes: 1_572_864,
        },
        stage: Stage::Open,
    }
}

fn saved() -> (tempfile::TempDir, StateStore, OpenUploads) {
    let folder = tempfile::tempdir().unwrap();
    let store = StateStore::new(folder.path().join("state.json"));
    let uploads = OpenUploads::beside(&store, &pair());
    (folder, store, uploads)
}

fn change(uploads: &OpenUploads, change: impl FnOnce(&mut Value)) {
    let mut value = serde_json::from_slice(&fs::read(&uploads.path).unwrap()).unwrap();
    change(&mut value);
    fs::write(&uploads.path, value.to_string()).unwrap();
}

#[test]
fn an_open_upload_is_saved_until_it_ends() {
    let (folder, _, uploads) = saved();
    assert_eq!(uploads.read().unwrap(), []);
    let first = upload(SESSION, "films/party.mov");
    let second = upload(&SESSION.replace('a', "b"), "films/trip.mov");
    uploads.add(first.clone()).unwrap();
    uploads.add(second.clone()).unwrap();
    assert_eq!(uploads.read().unwrap(), [first.clone(), second.clone()]);
    uploads.forget(&first.session);
    assert_eq!(uploads.read().unwrap(), std::slice::from_ref(&second));
    uploads.forget(&second.session);
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn the_file_has_the_rights_of_the_state_file() {
    use std::os::unix::fs::PermissionsExt as _;
    let (_folder, store, uploads) = saved();
    store.save(&crate::DesktopState::default()).unwrap();
    uploads.add(upload(SESSION, "party.mov")).unwrap();
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&uploads.path), 0o600);
    assert_eq!(mode(&uploads.path), mode(store.path()));
}

/// The state file is the one that older versions read.
#[test]
fn the_state_file_knows_nothing_of_it() {
    let (_folder, store, uploads) = saved();
    store.save(&crate::DesktopState::default()).unwrap();
    let before = fs::read(store.path()).unwrap();
    uploads.add(upload(SESSION, "party.mov")).unwrap();
    assert!(fs::read(store.path()).unwrap() == before);
}

#[test]
fn a_file_that_cannot_be_ours_counts_as_empty() {
    let (_folder, store, uploads) = saved();
    type Change = fn(&mut Value);
    let cases: [(&str, Change); 9] = [
        ("newer", |file| file["version"] = json!(2)),
        ("other server", |file| {
            file["server_url"] = json!("https://elsewhere.example")
        }),
        ("other account", |file| {
            file["account_email"] = json!("guest@example.test")
        }),
        ("too many", |file| {
            let one = file["uploads"][0].clone();
            file["uploads"] = json!(vec![one; MAX_UPLOADS + 1]);
        }),
        ("an address as ID", |file| {
            file["uploads"][0]["session"] = json!("../../admin/users")
        }),
        ("an ID in capitals", |file| {
            file["uploads"][0]["session"] = json!(SESSION.to_uppercase())
        }),
        ("no ID", |file| file["uploads"][0]["session"] = json!(null)),
        ("a negative size", |file| {
            file["uploads"][0]["size_bytes"] = json!(-1)
        }),
        ("too large", |file| {
            file["uploads"][0]["location"] = json!("x".repeat(MAX_FILE_BYTES as usize))
        }),
    ];
    for (case, damage) in cases {
        uploads.add(upload(SESSION, "party.mov")).unwrap();
        assert_eq!(uploads.read().unwrap().len(), 1, "{case}");
        change(&uploads, damage);
        assert_eq!(uploads.read().unwrap(), [], "{case}");
        // The next one that is saved replaces it.
        uploads.add(upload(SESSION, "party.mov")).unwrap();
        assert_eq!(uploads.read().unwrap().len(), 1, "{case}");
        forget_open_uploads(&store).unwrap();
    }
    for bytes in [&b"{ cut off"[..], b"", b"\xff\xfe", b"[]"] {
        fs::write(&uploads.path, bytes).unwrap();
        assert_eq!(uploads.read().unwrap(), []);
    }
}

/// The same account in another spelling is the same account.
#[test]
fn the_account_is_compared_like_everywhere() {
    let (_folder, _, uploads) = saved();
    uploads.add(upload(SESSION, "party.mov")).unwrap();
    change(&uploads, |file| {
        file["server_url"] = json!("https://drive.example/");
        file["account_email"] = json!("Owner@Example.test");
    });
    assert_eq!(uploads.read().unwrap().len(), 1);
}

#[test]
fn a_full_list_gives_up_the_oldest_for_a_new_one() {
    let (_folder, _, uploads) = saved();
    for number in 0..MAX_UPLOADS + 3 {
        let session = format!("01900000-0000-7000-8000-{number:012x}");
        let path = format!("party {number}.mov");
        uploads.add(upload(&session, &path)).unwrap();
    }
    let saved = uploads.read().unwrap();
    assert_eq!(saved.len(), MAX_UPLOADS);
    assert!(saved[0].session.to_string().ends_with("003"));
    let newest = format!("{:03x}", MAX_UPLOADS + 2);
    assert!(saved[MAX_UPLOADS - 1]
        .session
        .to_string()
        .ends_with(&newest));
}

/// Many small files are done before the state is saved. A large one that waits to
/// go on does not have to leave for them.
#[test]
fn a_full_list_gives_up_a_finished_one_first() {
    let (_folder, _, uploads) = saved();
    let large = upload(SESSION, "party.mov");
    uploads.add(large.clone()).unwrap();
    for number in 0..MAX_UPLOADS * 2 {
        let session = format!("01900000-0000-7000-8000-1{number:011x}");
        let small = upload(&session, &format!("photo {number}.jpg"));
        uploads.add(small.clone()).unwrap();
        uploads.mark(&small.session, Stage::Done(format!("file {number}")));
    }
    let saved = uploads.read().unwrap();
    assert_eq!(saved.len(), MAX_UPLOADS);
    assert_eq!(saved[0], large);
    let newest = Stage::Done(format!("file {}", MAX_UPLOADS * 2 - 1));
    assert_eq!(saved[MAX_UPLOADS - 1].stage, newest);
}

#[test]
fn an_upload_is_reachable_while_its_place_is_listed() {
    let row = |id: &str, trashed| RemoteEntry {
        id: id.to_string(),
        parent_id: None,
        name: id.to_string(),
        kind: crate::RemoteEntryKind::Folder,
        revision: 1,
        content_hash: None,
        size_bytes: None,
        trashed,
    };
    let listing = [row("films", false), row("old", true)];
    let changed = |item: &str| {
        let mut changed = upload(SESSION, "party.mov");
        changed.upload.replaces = Some((item.to_string(), 7));
        changed
    };
    let new = |folder: Option<&str>| {
        let mut new = upload(SESSION, "party.mov");
        new.upload.replaces = None;
        new.upload.folder = folder.map(str::to_string);
        new
    };
    for (upload, reachable) in [
        (changed("films"), true),
        (changed("old"), false),
        (changed("gone"), false),
        (new(None), true),
        (new(Some("films")), true),
        (new(Some("old")), false),
        (new(Some("gone")), false),
        // The folder of the location itself.
        (new(Some("root")), true),
    ] {
        let found = upload.is_reachable_in(&listing, Some("root"));
        assert_eq!(found, reachable, "{upload:?}");
    }
}

/// What cannot be read at the moment may still name open sessions.
#[test]
fn a_file_that_cannot_be_read_is_not_replaced() {
    let (_folder, _, uploads) = saved();
    fs::create_dir(&uploads.path).unwrap();
    let read = uploads.read();
    assert!(matches!(read, Err(DesktopError::AppDataNotSaved(_))));
    let added = uploads.add(upload(SESSION, "party.mov"));
    assert!(matches!(added, Err(DesktopError::AppDataNotSaved(_))));
    assert!(uploads.path.is_dir());
}

/// Another program has the file open and shares nothing.
#[cfg(windows)]
#[test]
fn a_file_that_is_held_is_read_when_it_is_free() {
    use crate::state::saved_file_tests::{hold, let_go_soon};
    let (_folder, _, uploads) = saved();
    uploads.add(upload(SESSION, "party.mov")).unwrap();
    let person = let_go_soon(hold(&uploads.path, 0));
    assert_eq!(uploads.read().unwrap().len(), 1);
    person.join().unwrap();
    let held = hold(&uploads.path, 0);
    let read = uploads.read();
    assert!(matches!(read, Err(DesktopError::AppDataNotSaved(_))));
    drop(held);
    assert_eq!(uploads.read().unwrap().len(), 1);
}

#[test]
fn only_planned_bodies_are_uploads() {
    let local = LocalEntry {
        relative_path: PathBuf::from("party.mov"),
        content_hash: Some("ab".repeat(32)),
        size_bytes: 5,
        is_directory: false,
        directory_identity: None,
    };
    let new = SyncAction::UploadNew {
        relative_path: local.relative_path.clone(),
        is_directory: false,
        local: local.clone(),
    };
    let changed = SyncAction::UploadExisting {
        remote_id: "file-42".to_string(),
        relative_path: local.relative_path.clone(),
        base_revision: 7,
        local: local.clone(),
    };
    let folder = SyncAction::UploadNew {
        relative_path: PathBuf::from("films"),
        is_directory: true,
        local: LocalEntry {
            is_directory: true,
            content_hash: None,
            ..local.clone()
        },
    };
    let into = |id: &str| Some(Some(id.to_string()));
    let changed = Upload::planned(&changed, None).unwrap();
    assert_eq!(changed.replaces, Some(("file-42".to_string(), 7)));
    assert_eq!(Upload::planned(&folder, into("films")), None);
    assert_eq!(
        Upload::planned(&new, None),
        None,
        "its folder is not there yet"
    );
    let new = |folder: &str| Upload::planned(&new, into(folder)).unwrap();
    assert_eq!(new("films").replaces, None);

    // A path only shows an item. When a folder around it moves, it is the same one.
    let elsewhere = |upload: &Upload, path: &str| Upload {
        relative_path: path.into(),
        ..upload.clone()
    };
    let films = new("films");
    assert!(films.is_same(&elsewhere(&films, "other/party.mov")));
    assert!(changed.is_same(&elsewhere(&changed, "other/trip.mov")));
    for other in [new("other"), elsewhere(&films, "trip.mov"), changed.clone()] {
        assert!(
            !films.is_same(&other) && !other.is_same(&films),
            "{other:?}"
        );
    }
    let newer = Upload {
        replaces: Some(("file-42".to_string(), 8)),
        ..changed.clone()
    };
    assert!(!changed.is_same(&newer) && changed.has_place_of(&newer));
    // The next version of a file that was new a moment ago.
    assert!(films.has_place_of(&changed) && changed.has_place_of(&films));
    assert!(!new("other").has_place_of(&films));
}
