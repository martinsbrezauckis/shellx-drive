//! An app that runs all day and keeps the last listing in its memory, see `KeptListing`:
//! what it asks when nobody has done anything, and how soon it sees what somebody did.

use shellx_drive_desktop_core::{SyncRootKind, SyncRootRole};

use super::*;

/// Asked by the administrator of the server.
fn as_owner(it: &Story, method: &str, path: &str, body: serde_json::Value) -> serde_json::Value {
    let token = fs::read_to_string(setting("DRIVE_STORY_TOKEN_FILE").unwrap()).unwrap();
    let (server, body) = (&it.pair.server_url, body.to_string());
    ask(server, token.trim(), method, path, Some(&body)).unwrap()
}

impl Story {
    fn running(seed: u64) -> Self {
        // The line begins with the first question about it.
        drop(plan());
        let mut it = Self::new(seed);
        it.app_keeps_running = true;
        it
    }

    /// The person of this story is only invited to a folder of somebody else.
    fn invited() -> (Self, String) {
        let mut it = Self::running(1);
        let of_owner = serde_json::json!({
            "name": "of somebody else", "owner_email": "owner@example.test",
        });
        let made = as_owner(&it, "POST", "/workspaces", of_owner);
        it.pair.workspace_id = made["workspace"]["id"].as_str().unwrap().to_string();
        let folder = serde_json::json!({
            "workspace_id": it.pair.workspace_id, "name": "shared", "kind": "folder",
        });
        let made = as_owner(&it, "POST", "/files", folder);
        let folder = made["file"]["id"].as_str().unwrap().to_string();
        let grant = serde_json::json!({
            "principal_kind": "account", "principal_ref": it.pair.account_email,
            "role": "editor",
        });
        let grants = format!("/files/{folder}/human-grants");
        as_owner(&it, "POST", &grants, grant);
        let roots = it.client.discover_sync_roots(&it.token);
        let mut roots = it.executor.block_on(roots).unwrap().into_iter();
        let root = roots.find(|root| root.workspace_id == it.pair.workspace_id);
        it.root = root.expect("the folder");
        assert_eq!(it.root.kind, SyncRootKind::ItemGrant);
        it.pair.remote_root_id = Some(folder.clone());
        it.pair.remote_root_name = Some("shared".to_string());
        it.pair.local_root = it.folder.path().join("shared");
        fs::create_dir(&it.pair.local_root).unwrap();
        it.pair.local_root_identity = Some(system::identity_of(&it.pair.local_root));
        system::mark(&it.pair.local_root, &PairMarker::from(&it.pair));
        let mut state = DesktopState::default();
        state.configure_pair(it.pair.clone()).unwrap();
        state.record_sync_root(&it.pair, it.root.clone()).unwrap();
        it.store().save(&state).unwrap();
        (it, folder)
    }

    /// Nothing happens in these passes, so the last listing is in the memory.
    fn comes_to_rest(&mut self) {
        for _ in 0..3 {
            self.done();
        }
        let state = self.state();
        assert!(!state.work_left && state.reviews.is_empty(), "{state:?}");
    }

    fn has(&self, path: &str) -> bool {
        self.at(Path::new(path)).exists()
    }

    /// The names of the requests of one pass, and how many bytes of answers it got.
    fn asks(&mut self) -> (Vec<String>, usize) {
        asked_in(|| self.done())
    }
}

/// So many files in Drive, a hundred in a folder.
fn fill(it: &mut Story, count: usize) {
    for folder in 0..count.div_ceil(100) {
        let folder = format!("folder {folder}");
        let mut entries = vec![serde_json::json!({ "path": folder, "kind": "folder" })];
        entries.extend((1..100).map(|number| {
            let path = format!("{folder}/document {number}.txt");
            let body = format!("{path:.<200}");
            serde_json::json!({ "path": path, "kind": "file", "content": body })
        }));
        let path = format!("/workspaces/{}/import/rclone", it.pair.workspace_id);
        let body = serde_json::json!({ "entries": entries });
        it.ask("POST", &path, Some(&body.to_string())).unwrap();
    }
}

/// With `DRIVE_STORY_FILES` files, or 200.
#[test]
#[ignore = "needs a server, see the top of uploads.rs"]
fn a_quiet_pass_asks_two_small_questions() {
    let mut it = Story::running(1);
    let count = setting("DRIVE_STORY_FILES").map_or(200, |count| count.parse().unwrap());
    fill(&mut it, count);
    while it.here().len() < count {
        it.done();
    }
    it.comes_to_rest();
    for _ in 0..3 {
        let (asked, bytes) = it.asks();
        println!("{count} items, a quiet pass: {bytes} bytes, {asked:?}");
        assert_eq!(
            asked,
            ["POST sync/roots/revalidate", "GET sync/workspaces/changes"]
        );
        assert!(bytes < 2_000, "{bytes}");
    }
    // One listing when somebody has done something, and one at the end.
    it.write_there("", "new");
    let (asked, bytes) = it.asks();
    println!("{count} items, one new file: {bytes} bytes, {asked:?}");
    assert!(it.has("new"));
    let (asked, _) = it.asks();
    assert_eq!(asked.len(), 2, "{asked:?}");
}

/// The next pass brings it, as it was before the app kept a listing.
#[test]
#[ignore = "needs a server, see the top of uploads.rs"]
fn whatever_somebody_does_in_drive_is_here_after_the_next_pass() {
    // Locations of a common folder, and a single one of an early version.
    for common in [true, false] {
        let mut it = Story::running(2);
        let mut state = it.state();
        state.sync_root_base = common.then(|| it.folder.path().to_path_buf());
        it.store().save(&state).unwrap();
        everything_is_seen(&mut it);
    }
}

fn everything_is_seen(it: &mut Story) {
    it.folder_there("", "folder");
    for name in ["one", "two", "three"] {
        it.write_there("folder", name);
    }
    it.comes_to_rest();

    it.write_there("", "new");
    it.done();
    assert!(it.has("new"));
    it.comes_to_rest();
    it.edit_there("folder/one");
    it.done();
    assert_eq!(it.here(), it.there(), "an edited file");
    it.comes_to_rest();
    let id = it.id_there("folder/one").unwrap();
    let file = it.in_drive[&id].clone();
    assert!(it.move_in_drive(&file, None, "moved"));
    it.done();
    assert!(it.has("moved") && !it.has("folder/one"));
    it.comes_to_rest();

    // Two ticked files, and both out of the trash again.
    let ids = ["folder/two", "folder/three"].map(|path| it.id_there(path).unwrap());
    assert!(it.tick("trash", &ids));
    it.done();
    let asked = |it: &Story| ["folder/two", "folder/three"].map(|path| it.question(path));
    assert!(asked(it).iter().all(Option::is_some), "{:?}", it.log);
    // Also while the questions stay open for a while.
    for _ in 0..3 {
        it.done();
    }
    assert!(asked(it).iter().all(Option::is_some));
    assert!(it.tick("restore", &ids));
    it.done();
    assert_eq!(asked(it), [None, None]);
    assert_eq!(it.here(), it.there());
    it.comes_to_rest();

    // An empty one, which has no size to look at.
    it.folder_there("", "empty");
    it.comes_to_rest();
    let empty = [it.id_there("empty").unwrap()];
    assert!(it.tick("trash", &empty));
    it.done();
    assert!(!it.has("empty") || it.question("empty").is_some());
}

/// Both change something before the same pass, so its plan begins with the old listing.
#[test]
#[ignore = "needs a server, see the top of uploads.rs"]
fn a_change_here_does_not_hide_one_in_drive() {
    let mut it = Story::running(3);
    for name in ["one", "two", "three"] {
        it.write_there("", name);
    }
    it.comes_to_rest();
    let two = [it.id_there("two").unwrap()];
    assert!(it.tick("trash", &two));
    it.edit_there("three");
    it.written.insert(it.versions);
    it.write("one");
    it.write("two");
    it.write("here");
    it.settle();
    it.check();
}

/// Somebody who is only invited sees everything at once as well, although Drive does not
/// tell them what has changed.
#[test]
#[ignore = "needs a server, see the top of uploads.rs"]
fn somebody_who_is_invited_sees_a_change_in_the_next_pass() {
    let (mut it, folder) = Story::invited();
    let make = |it: &Story, name: &str| {
        let body = serde_json::json!({
            "workspace_id": it.pair.workspace_id, "parent_id": folder, "name": name,
            "kind": "file", "content": format!("{name:.<200}"),
        });
        let made = as_owner(it, "POST", "/files", body);
        made["file"]["id"].as_str().unwrap().to_string()
    };
    make(&it, "first");
    it.comes_to_rest();
    assert!(it.has("first"));
    for number in 0..3 {
        let name = format!("file {number}");
        make(&it, &name);
        it.done();
        assert!(it.has(&name));
        it.comes_to_rest();
    }
    it.write("mine");
    it.comes_to_rest();
    let names = it.listing().into_iter().map(|file| file.name);
    assert!(names.collect::<Vec<_>>().contains(&"mine".to_string()));

    let (asked, _) = it.asks();
    assert_eq!(
        asked,
        ["POST sync/roots/revalidate", "GET sync/roots/manifest"]
    );
}

/// A right that ends or changes is known as soon as before.
#[test]
#[ignore = "needs a server, see the top of uploads.rs"]
fn another_right_counts_in_the_next_pass() {
    let mut it = Story::running(4);
    it.write_there("", "file");
    it.is_owned_by_another();
    it.comes_to_rest();
    let role = |it: &Story| {
        let state = it.state();
        let metadata = state.sync_root_for_pair(&it.pair).unwrap().clone();
        (metadata.root.role, metadata.access_removed.is_some())
    };
    assert_eq!(role(&it), (SyncRootRole::Editor, false));
    it.set_role("viewer");
    it.done();
    assert_eq!(role(&it), (SyncRootRole::Viewer, false));
    it.write("not for Drive");
    it.pass(Kill::Never);
    assert!(it.id_there("not for Drive").is_none());
    it.set_role("editor");
    it.pass(Kill::Never);
    it.pass(Kill::Never);
    assert!(it.id_there("not for Drive").is_some());
    it.comes_to_rest();
    let body = serde_json::json!({ "email": it.pair.account_email });
    it.admin("DELETE", "members", body.to_string()).unwrap();
    it.pass(Kill::Never);
    assert!(role(&it).1, "{}", it.log.join("\n"));
    assert!(it.has("file"));
}
