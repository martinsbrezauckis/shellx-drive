//! Remove server, another folder in Edit server, and choosing the same local Drive
//! folder again.

use std::{fs, path::Path};

use shellx_drive_desktop_core::{
    download_staging_root, initialize_owned_staging_root, restore_staging_root,
    upload_staging_root, DisconnectCleanupIntent, MirrorCoordinator, StateStore, SyncRootKind,
    SyncRootRole,
};

use super::replacement::{fresh_folder_state, use_new_folder};
use super::*;
use crate::application::linux::disconnect::complete_local_cleanup_with_slot_cleanup;

const SERVER: &str = "https://drive.example.test";
const MARKER: &str = ".shellx-drive-pair.json";

/// The person's own files, and two folders that Avery shared.
fn roots() -> [SyncRoot; 3] {
    let own = SyncRoot {
        id: "workspace:one".to_string(),
        kind: SyncRootKind::Workspace,
        workspace_id: "one".to_string(),
        root_file_id: None,
        grant_id: None,
        owner_label: "Owner".to_string(),
        role: SyncRootRole::Owner,
        access_generation: 1,
        expires_at: None,
        label: "My files".to_string(),
    };
    let shared = |label: &str| SyncRoot {
        id: format!("grant:{label}"),
        kind: SyncRootKind::ItemGrant,
        workspace_id: "two".to_string(),
        root_file_id: Some(format!("file {label}")),
        grant_id: Some(format!("grant {label}")),
        owner_label: "Avery".to_string(),
        role: SyncRootRole::Editor,
        label: label.to_string(),
        ..own.clone()
    };
    [own.clone(), shared("Plans"), shared("Reports")]
}

/// Choose this folder for a server that has no folder yet, and sync once.
fn connect(base: &Path) -> CoreResult<DesktopState> {
    let mut state = DesktopState::default();
    let session = SessionIdentity::new(SERVER, "person@example.test");
    let base = Some(base.to_path_buf());
    let created = materialize_discovered_roots(&mut state, &roots(), base, &session, SERVER)?;
    assert_eq!(created.len(), 3);
    for pair in state.pairs() {
        let root = &pair.local_root;
        for (kind, area) in [
            ("download", download_staging_root(root)?),
            ("upload", upload_staging_root(root)?),
            ("restore", restore_staging_root(root)?),
        ] {
            let area = initialize_owned_staging_root(root, &area, kind)?;
            let batch = area.create_batch(1)?;
            fs::write(batch.join("payload"), b"in transfer")?;
            area.remove_batch(&batch)?;
        }
    }
    Ok(state)
}

/// Remove server, from the moment when Drive confirmed the sign-out.
fn remove_server(directory: &Path, mut state: DesktopState) {
    let pairs = state.pairs().cloned().collect();
    let mut intent = DisconnectCleanupIntent::for_disconnect_pairs(pairs, Vec::new()).unwrap();
    intent.confirm_remote_retirement();
    state.begin_disconnect_cleanup(intent).unwrap();
    let store = StateStore::new(directory.join("state.json"));
    store.save(&state.into_disconnected(Utc::now())).unwrap();
    let mut state = store.load().unwrap();
    let finish = DesktopState::finish_disconnect_cleanup;
    complete_local_cleanup_with_slot_cleanup(&store, &mut state, finish, |_| Ok(())).unwrap();
    assert!(store.load().unwrap().uninstall_cleanup_ready());
}

/// What 0.1.15 to 0.1.17 did: only the markers went.
fn remove_server_as_before(state: &DesktopState) {
    rollback_created_markers(&state.pairs().cloned().collect::<Vec<_>>(), None);
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names = names.collect::<Vec<_>>();
    names.sort();
    names
}

/// With everything below it.
fn all_names(folder: &Path) -> Vec<String> {
    let mut all = Vec::new();
    for name in names(folder) {
        if folder.join(&name).is_dir() {
            let below = all_names(&folder.join(&name)).into_iter();
            all.extend(below.map(|below| format!("{name}/{below}")));
        }
        all.push(name);
    }
    all.sort();
    all
}

#[test]
fn a_removed_server_leaves_the_chosen_folder_empty() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap().join("Drive");
    fs::create_dir(&base).unwrap();
    let state = connect(&base).unwrap();
    assert!(names(&base).len() > 2);
    remove_server(directory.path(), state);
    assert_eq!(names(&base), [""; 0]);
    connect(&base).unwrap();
}

#[test]
fn a_folder_with_what_an_earlier_version_left_can_be_chosen_again() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap().join("Drive");
    fs::create_dir(&base).unwrap();
    remove_server_as_before(&connect(&base).unwrap());
    assert!(names(&base).len() > 2);
    connect(&base).unwrap();
}

#[test]
fn a_folder_with_files_of_the_person_stays_and_is_not_taken_again() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap().join("Drive");
    fs::create_dir(&base).unwrap();
    let state = connect(&base).unwrap();
    let kept = base.join("Shared with me/Avery/Plans/mine.txt");
    fs::write(&kept, b"mine").unwrap();
    remove_server(directory.path(), state);
    assert_eq!(names(&base), ["Shared with me"]);
    assert_eq!(names(&base.join("Shared with me/Avery")), ["Plans"]);
    assert_eq!(names(kept.parent().unwrap()), ["mine.txt"]);
    let refused = connect(&base).unwrap_err();
    assert!(matches!(refused, DesktopError::LocalFolderNotEmpty(_)));
    assert_eq!(names(&base), ["Shared with me"]);
    assert_eq!(fs::read(&kept).unwrap(), b"mine");
}

/// Drive has signed out by then, so the server goes from the app whatever is in the
/// folder. What the app cannot tell to be its own stays there as it is.
#[test]
fn nothing_in_the_folder_stops_the_end_of_remove_server() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    fn mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    // In "My files", with a folder elsewhere that holds one file.
    type Change = fn(&Path, &Path);
    let changes: [(&str, Change, &str); 9] = [
        (
            "a link",
            |it, other| symlink(other, it.join("link")).unwrap(),
            "link",
        ),
        (
            "a second name",
            |it, other| fs::hard_link(other.join("file"), it.join("same")).unwrap(),
            "same",
        ),
        (
            "half a marker",
            |it, _| fs::write(it.join(MARKER), b"{").unwrap(),
            MARKER,
        ),
        (
            "another marker",
            |it, _| {
                let marker = fs::read_to_string(it.join(MARKER)).unwrap();
                fs::write(
                    it.join(MARKER),
                    marker.replace("drive.example", "other.example"),
                )
                .unwrap();
            },
            MARKER,
        ),
        (
            "a link as marker",
            |it, other| {
                fs::rename(it.join(MARKER), other.join("marker")).unwrap();
                symlink(other.join("marker"), it.join(MARKER)).unwrap();
            },
            MARKER,
        ),
        (
            "a marker with a second name",
            |it, other| fs::hard_link(it.join(MARKER), other.join("marker")).unwrap(),
            MARKER,
        ),
        (
            "a folder as marker",
            |it, _| {
                fs::remove_file(it.join(MARKER)).unwrap();
                fs::create_dir(it.join(MARKER)).unwrap();
            },
            MARKER,
        ),
        ("a folder nobody may read", |it, _| mode(it, 0o000), MARKER),
        (
            "a folder nobody may write in",
            |it, _| mode(it, 0o500),
            MARKER,
        ),
    ];
    for (what, change, left) in changes {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap().join("Drive");
        let elsewhere = directory.path().join("elsewhere");
        for folder in [&base, &elsewhere] {
            fs::create_dir(folder).unwrap();
        }
        fs::write(elsewhere.join("file"), b"mine").unwrap();
        let state = connect(&base).unwrap();
        let my_files = base.join("My files");
        change(&my_files, &elsewhere);
        let there = names(&elsewhere);
        remove_server(directory.path(), state);
        mode(&my_files, 0o700);
        assert_eq!(names(&base), ["My files"], "{what}");
        assert_eq!(names(&my_files), [left], "{what}");
        assert_eq!(names(&elsewhere), there, "{what}");
        assert_eq!(fs::read(elsewhere.join("file")).unwrap(), b"mine", "{what}");
    }
}

/// Edit server, from the moment when the new folder is ready.
fn change_folder(directory: &Path, old: &DesktopState, base: &Path) -> CoreResult<DesktopState> {
    let session = SessionIdentity::new(SERVER, "person@example.test");
    let mut state = fresh_folder_state(old, base.to_path_buf());
    let base = Some(base.to_path_buf());
    let created = materialize_discovered_roots(&mut state, &roots(), base, &session, SERVER)?;
    let coordinator = MirrorCoordinator::new(old.clone());
    let mut operation = coordinator.begin_lifecycle_operation()?;
    let store = StateStore::new(directory.join("state.json"));
    let used = use_new_folder(&store, &mut operation, old, state, &created);
    drop(operation);
    used.map(|()| coordinator.snapshot())
}

#[test]
fn after_a_change_of_folder_the_old_one_has_only_the_files_of_the_person() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let (old, new) = (path.join("Drive"), path.join("New"));
    for folder in [&old, &new] {
        fs::create_dir(folder).unwrap();
    }
    let state = connect(&old).unwrap();
    let kept = old.join("Shared with me/Avery/Plans/mine.txt");
    fs::write(&kept, b"mine").unwrap();
    let before = all_names(&old);

    // The new folder could not be saved: the old one is used as before. The new one
    // can be chosen again.
    fs::write(path.join("a file"), b"").unwrap();
    change_folder(&path.join("a file"), &state, &new).unwrap_err();
    assert_eq!(all_names(&old), before);
    assert_eq!(names(&new), [""; 0]);

    let state = change_folder(&path, &state, &new).unwrap();
    assert!(state
        .pairs()
        .all(|pair| pair.local_root.starts_with(&new) && pair.local_root.join(MARKER).is_file()));
    assert_eq!(
        all_names(&old),
        [
            "Shared with me",
            "Shared with me/Avery",
            "Shared with me/Avery/Plans",
            "Shared with me/Avery/Plans/mine.txt"
        ]
    );
    assert_eq!(fs::read(&kept).unwrap(), b"mine");
    let saved = StateStore::new(path.join("state.json")).load().unwrap();
    assert_eq!(saved.sync_root_base.as_ref(), Some(&new));
}
