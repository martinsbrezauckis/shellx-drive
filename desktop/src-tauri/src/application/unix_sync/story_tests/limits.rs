//! What the server refuses for all items at once: a full workspace, and a role that
//! changes while the app sends files. Downloads go on, and no file is lost. And a
//! location with more to transfer than one pass may.

use super::*;

impl Story {
    /// Asked by the administrator of the server.
    pub(super) fn admin(
        &self,
        method: &str,
        path: &str,
        body: String,
    ) -> Answer<serde_json::Value> {
        let token = fs::read_to_string(setting("DRIVE_STORY_TOKEN_FILE").unwrap()).unwrap();
        let path = format!("/workspaces/{}/{path}", self.pair.workspace_id);
        ask(
            &self.pair.server_url,
            token.trim(),
            method,
            &path,
            Some(&body),
        )
    }

    fn set_room(&self, bytes: Option<u64>) {
        let body = serde_json::json!({ "quota_bytes": bytes });
        let set = self.admin("PATCH", "policy", body.to_string());
        set.expect("a new limit");
    }

    /// Another one owns the workspace now, so that the rights of this account can change.
    pub(super) fn is_owned_by_another(&self) {
        let owner = serde_json::json!({ "email": "owner@example.test", "role": "editor" });
        self.admin("POST", "members", owner.to_string()).unwrap();
        let owner = serde_json::json!({ "email": "owner@example.test" });
        let path = format!("/workspaces/{}/transfer-owner", self.pair.workspace_id);
        let owns = self.ask("POST", &path, Some(&owner.to_string()));
        owns.expect("a new owner");
    }

    pub(super) fn end_access(&self) {
        self.is_owned_by_another();
        let body = serde_json::json!({ "email": self.pair.account_email });
        let gone = self.admin("DELETE", "members", body.to_string());
        gone.expect("no member any more");
    }

    pub(super) fn set_role(&self, role: &str) {
        let body = serde_json::json!({ "email": self.pair.account_email, "role": role });
        let set = self.admin("POST", "members", body.to_string());
        set.expect("a new role");
    }

    fn write_by_another(&mut self, name: &str) {
        self.versions += 1;
        let token = fs::read_to_string(setting("DRIVE_STORY_TOKEN_FILE").unwrap()).unwrap();
        let text = text(self.versions);
        self.make_as(token.trim(), None, name, &text).unwrap();
    }

    fn write_many(&mut self, names: &str, count: usize) {
        for number in 0..count {
            self.versions += 1;
            let path = self.pair.local_root.join(format!("{names} {number}"));
            fs::write(path, text(self.versions)).unwrap();
        }
    }
}

#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_full_workspace_stops_only_what_needs_room() {
    let mut story = Story::new(1);
    story.write_many("before", 2);
    assert_eq!(story.pass(Kill::Never), None);
    story.write_by_another("from Drive");
    // Room for two or three more.
    story.set_room(Some(700));
    story.write_many("new", 12);
    fs::rename(
        story.at(Path::new("before 0")),
        story.at(Path::new("moved")),
    )
    .unwrap();
    for _ in 0..3 {
        assert_eq!(story.pass(Kill::Never), None);
        let error = story.state().last_error.expect("a message");
        assert!(error.starts_with("The storage limit"), "{error}");
        assert!(error.contains("Changes from Drive keep coming."), "{error}");
        assert_eq!(story.state().reviews, []);
    }
    let there = story.there();
    assert!(story.at(Path::new("from Drive")).exists());
    assert!(there.contains_key(Path::new("moved")), "{there:?}");
    assert!((4..=6).contains(&there.len()), "{there:?}");
    assert_eq!(story.here().len(), 15);
    story.set_room(None);
    for _ in 0..3 {
        story.pass(Kill::Never);
    }
    assert_eq!(story.state().last_error, None);
    assert_eq!(story.here(), story.there());
}

#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_role_that_ends_while_files_are_sent_leaves_them_here() {
    let mut story = Story::new(2);
    story.is_owned_by_another();
    story.set_role("editor");
    story.write_many("old", 3);
    assert_eq!(story.pass(Kill::Never), None);
    assert_eq!(story.there().len(), 3);

    story.write_many("new", 80);
    let pass = story.begin(None, Kill::Never);
    while story.there().len() < 5 {
        std::thread::sleep(Duration::from_millis(5));
    }
    story.set_role("viewer");
    let refused = story.end(pass, Kill::Never);
    let sent = story.there().len();
    println!(
        "{sent} of 83 were sent, then: {refused:?}, {:?}",
        story.state().last_error
    );
    assert!(sent < 83, "the role changed too late to say anything");
    story.write_by_another("from Drive");
    for _ in 0..3 {
        assert_eq!(story.pass(Kill::Never), None);
    }
    assert!(story.at(Path::new("from Drive")).exists());
    assert_eq!(story.here().len(), 84);
    assert_eq!(story.there().len(), sent + 1);
    let state = story.state();
    println!("{:?} {:?}", state.last_error, state.reviews.first());
    assert!(state.last_error.is_some() || !state.reviews.is_empty());

    story.set_role("editor");
    for _ in 0..3 {
        story.pass(Kill::Never);
    }
    assert_eq!(story.state().last_error, None);
    assert_eq!(story.state().reviews, []);
    assert_eq!(story.here(), story.there());
}

/// Every step looks at what Drive has. When each of them read the whole listing, a pass
/// ended after 447 files, the next one after 184, and 10,000 files were never done.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn hundreds_of_files_are_done_in_one_pass() {
    let mut story = Story::new(4);
    for number in 0..100 {
        story.write_there("", &format!("{number} from Drive"));
    }
    story.write_many("mine", 500);
    assert_eq!(story.pass(Kill::Never), None);
    let state = story.state();
    assert_eq!((state.last_error, state.work_left), (None, false));
    assert_eq!(story.here().len(), 600);
    assert_eq!(story.here(), story.there());
}

/// Ten files on each side, and a pass takes three and one that is larger than all the
/// room there is. Nobody is asked, nothing is an error, and it ends, also when the app
/// is killed once in the middle.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn more_than_one_pass_may_transfer_is_done_in_several() {
    for kill in [Kill::Never, Kill::At(10)] {
        let mut story = Story::new(3);
        story.room = 350;
        story.folder_there("", "folder");
        for number in 0..10 {
            story.write_there("folder", &format!("{number} from Drive"));
        }
        story.write_many("mine", 10);
        // 500 bytes and more.
        story.versions = 400;
        story.write_there("", "a big one");
        let mut before = 0;
        for pass in 1.. {
            assert!(pass < 12, "{}", story.log.join("\n"));
            let kill = if pass == 2 { kill } else { Kill::Never };
            assert_eq!(story.pass(kill), None);
            let state = story.state();
            assert_eq!((state.last_error, state.reviews), (None, Vec::new()));
            let (here, there) = (story.here(), story.there());
            if here == there {
                assert!(!state.work_left);
                assert!(pass > 3, "it did not keep to the limit");
                break;
            }
            assert!(state.work_left);
            let done = here.len() + there.len();
            assert!(done > before, "a pass did nothing");
            before = done;
        }
        assert_eq!(story.here().len(), 22);
    }
}
