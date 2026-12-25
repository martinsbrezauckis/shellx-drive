//! Folders in the way of each other, with links in them, or without a saved identity.

use super::*;

#[test]
fn a_folder_whose_new_name_is_taken_here_is_one_review_that_names_it() {
    let baseline = BTreeMap::from([(
        "folder".to_string(),
        folder_baseline("folder", "Projects", 1, Some(1)),
    )]);
    let taken = [
        local_directory_with_identity("Projects", 1),
        local_directory_with_identity("Renamed", 2),
    ];
    let remote = [folder_remote("folder", "Renamed", 2)];
    let plan = plan_reconciliation(&baseline, None, &remote, &taken, timestamp()).unwrap();
    assert!(plan.actions.is_empty());
    let [review] = plan.reviews.as_slice() else {
        panic!("{:?}", plan.reviews);
    };
    assert!(review.kind == ReviewKind::PathConflict && review.is_directory);
    assert!(review.summary.contains("\u{201c}Renamed\u{201d}"));
    assert!(review.summary.contains("Rename that item here"));

    // Drive changed the folder but not its place: the local name is sent.
    let remote = [folder_remote("folder", "Projects", 2)];
    let local = [local_directory_with_identity("Mine", 1)];
    let plan = plan_reconciliation(&baseline, None, &remote, &local, timestamp()).unwrap();
    assert!(plan.reviews.is_empty());
    assert!(matches!(
        plan.actions.as_slice(),
        [SyncAction::MoveRemote {
            base_revision: 2,
            ..
        }]
    ));
}

/// Somebody deletes a shared folder and makes a private one. Drive must not
/// rename the shared one to it: its people could then open the private files.
#[test]
fn another_folder_never_takes_the_place_of_a_deleted_one() {
    let known = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "shared", 1, Some(1)),
        ),
        (
            "file".to_string(),
            file_baseline("file", "folder", "shared/plan.txt", "plan", 1),
        ),
    ]);
    let row = RemoteEntry {
        parent_id: Some("folder".to_string()),
        name: "plan.txt".to_string(),
        ..remote("file", "plan", 1)
    };
    let remote = [folder_remote("folder", "shared", 1), row];
    let plan = |local: &[LocalEntry]| {
        let plan = plan_reconciliation(&known, None, &remote, local, timestamp()).unwrap();
        let mut actions = plan.actions.iter();
        let renamed = actions.any(|action| matches!(action, SyncAction::MoveRemote { .. }));
        assert!(!renamed, "{:?}", plan.actions);
        assert_eq!(plan.reviews.len(), 1, "{:?}", plan.reviews);
        assert_eq!(plan.reviews[0].kind, ReviewKind::LocalDeletion);
        plan
    };
    let private = plan(&[
        local_directory_with_identity("private", 2),
        local_at("private/salary.txt", "salary", 6),
    ]);
    assert_eq!(private.reviews[0].relative_path, Path::new("shared"));

    // The same name again is the same folder. Only what is missing is asked.
    let again = plan(&[
        local_directory_with_identity("shared", 2),
        local_at("shared/new.txt", "new", 3),
    ]);
    assert_eq!(again.reviews[0].relative_path, Path::new("shared/plan.txt"));
    assert!(matches!(
        again.actions.as_slice(),
        [SyncAction::UploadNew { relative_path, .. }]
            if relative_path == Path::new("shared/new.txt")
    ));

    // A file has its name now.
    let file = plan(&[local_at("shared", "a file", 6)]);
    assert!(file.actions.is_empty(), "{:?}", file.actions);
    assert_eq!(file.reviews[0].relative_path, Path::new("shared"));
}

/// Folders that go around in a circle are asked about once. Nothing in them
/// moves to another folder, and the answer lets every folder follow.
#[test]
fn folders_in_a_circle_are_one_question_that_names_what_to_rename() {
    let known = BTreeMap::from([
        ("a".to_string(), folder_baseline("a", "Private", 1, Some(1))),
        (
            "x".to_string(),
            file_baseline("x", "a", "Private/secret.txt", "secret", 1),
        ),
        ("b".to_string(), folder_baseline("b", "Shared", 1, Some(2))),
    ]);
    let secret = RemoteEntry {
        parent_id: Some("a".to_string()),
        name: "secret.txt".to_string(),
        ..remote("x", "secret", 1)
    };
    let here = |private: &str, shared: &str| {
        [
            local_directory_with_identity(private, 1),
            local_at(&format!("{private}/secret.txt"), "secret", 6),
            local_directory_with_identity(shared, 2),
        ]
    };
    let plan = |a: RemoteEntry, others: &[RemoteEntry], local: &[LocalEntry]| {
        let mut remote = vec![a, secret.clone()];
        remote.extend_from_slice(others);
        plan_reconciliation(&known, None, &remote, local, timestamp()).unwrap()
    };
    let question = |plan: ReconcilePlan| {
        assert!(plan.actions.is_empty(), "{:?}", plan.actions);
        let [review] = plan.reviews.as_slice() else {
            panic!("{:?}", plan.reviews);
        };
        assert_eq!(review.kind, ReviewKind::PathConflict);
        assert!(review.summary.contains("then choose Sync now"));
        review.clone()
    };
    let row = |id: &str, name: &str| folder_remote(id, name, 2);

    // The names were swapped here. One of the two gets another name.
    let unchanged = [folder_remote("b", "Shared", 1)];
    let review = question(plan(
        folder_remote("a", "Private", 1),
        &unchanged,
        &here("Shared", "Private"),
    ));
    assert!(review.summary.contains("Rename one of the two"));
    let next = plan(
        folder_remote("a", "Private", 1),
        &unchanged,
        &here("Other", "Private"),
    );
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);
    assert!(
        matches!(next.actions.as_slice(), [
            SyncAction::MoveRemote { remote_id: a, .. },
            SyncAction::MoveRemote { remote_id: b, .. },
        ] if a == "a" && b == "b"),
        "{:?}",
        next.actions
    );

    // They were swapped in Drive.
    let swapped = [row("b", "Private")];
    let review = question(plan(
        row("a", "Shared"),
        &swapped,
        &here("Private", "Shared"),
    ));
    assert!(review.summary.contains("\u{201c}Shared\u{201d}"));
    assert!(review.summary.contains("Rename that item here"));
    let next = plan(row("a", "Shared"), &swapped, &here("Private", "Other"));
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);

    // Drive has a new folder with the same name around the old one.
    let inside = RemoteEntry {
        parent_id: Some("n".to_string()),
        ..row("a", "Private")
    };
    let around = [row("n", "Private"), folder_remote("b", "Shared", 1)];
    let review = question(plan(inside.clone(), &around, &here("Private", "Shared")));
    assert_eq!(review.relative_path, Path::new("Private"));
    assert!(review.summary.contains("Rename the one here"));
    let next = plan(inside, &around, &here("Other", "Shared"));
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);
    assert!(
        matches!(next.actions.as_slice(), [
            SyncAction::EnsureLocalDirectory { remote_id: n, .. },
            SyncAction::MoveLocal { remote_id: a, to, .. },
        ] if n == "n" && a == "a" && to == Path::new("Private/Private")),
        "{:?}",
        next.actions
    );
}

/// Folders that wait for each other. Ten times as many take ten to twenty times as
/// long. With a search through everything for each folder it would be far more than
/// that. How long it takes at all depends on the computer and says nothing.
#[test]
fn many_folders_that_wait_for_each_other_take_no_search_for_each() {
    let name = |number: usize| format!("Day {number:05}");
    let tree = |folders: usize| {
        let files = 1;
        let mut known = BTreeMap::new();
        let mut remote = Vec::new();
        for number in 0..folders {
            let (id, path) = (format!("d{number}"), name(number));
            let mut saved = folder_baseline(&id, &path, 1, None);
            saved.directory_identity = Some(DirectoryIdentity::unix(1, number as u64));
            known.insert(id.clone(), saved);
            remote.push(folder_remote(&id, &path, 1));
            for file in 0..files {
                let file_id = format!("{id}-{file}");
                let at = format!("{path}/{file}");
                known.insert(
                    file_id.clone(),
                    file_baseline(&file_id, &id, &at, &file_id, 1),
                );
                remote.push(RemoteEntry {
                    parent_id: Some(id.clone()),
                    name: file.to_string(),
                    ..super::tests::remote(&file_id, &file_id, 1)
                });
            }
        }
        (known, remote)
    };
    let here = |known: &BTreeMap<String, BaselineEntry>, to: &dyn Fn(usize) -> usize| {
        let entries = known.values().map(|saved| {
            let path = saved.relative_path.to_str().unwrap();
            let number = path[4..9].parse().unwrap();
            let path = format!("{}{}", name(to(number)), &path[9..]);
            match (&saved.directory_identity, &saved.content_hash) {
                (Some(identity), _) => LocalEntry::directory(path.as_ref(), identity.clone()),
                (None, hash) => local_at(&path, hash.as_ref().unwrap(), 5),
            }
        });
        entries.collect::<Vec<_>>()
    };
    let plan =
        |known: &BTreeMap<String, BaselineEntry>, remote: &[RemoteEntry], local: &[LocalEntry]| {
            let started = busy();
            let plan = plan_reconciliation(known, None, remote, local, timestamp()).unwrap();
            (busy() - started, plan)
        };
    let is_folder = |row: &RemoteEntry| row.id.starts_with('d') && !row.id.contains('-');
    let rename = |remote: &mut [RemoteEntry], to: &dyn Fn(usize) -> usize| {
        for row in remote.iter_mut().filter(|row| is_folder(row)) {
            (row.name, row.revision) = (name(to(row.id[1..].parse().unwrap())), 2);
        }
    };
    let swap = |number| number ^ 1;
    let next = |number| number + 1;
    let same = |number| number;
    let measure = |folders: usize| {
        let mut times = Vec::new();
        let (known, mut remote) = tree(folders);
        let (took, swapped) = plan(&known, &remote, &here(&known, &swap));
        assert!(swapped.actions.is_empty() && swapped.reviews.len() == folders / 2);
        times.push(took);
        // One after the other, from the free end.
        let (took, moved) = plan(&known, &remote, &here(&known, &next));
        assert!(moved.reviews.is_empty() && moved.actions.len() == folders);
        times.push(took);
        // The same in Drive.
        rename(&mut remote, &swap);
        let (took, swapped) = plan(&known, &remote, &here(&known, &same));
        assert!(swapped.actions.is_empty() && swapped.reviews.len() == folders / 2);
        times.push(took);
        rename(&mut remote, &next);
        let (took, moved) = plan(&known, &remote, &here(&known, &same));
        assert!(moved.reviews.is_empty() && moved.actions.len() == folders);
        times.push(took);
        times
    };
    // Other programs can only make a plan slower, and not every time.
    let least = |times: &mut Vec<Duration>, folders| {
        for (least, again) in times.iter_mut().zip(measure(folders)) {
            *least = again.min(*least);
        }
    };
    let (mut few, mut many) = (vec![Duration::MAX; 4], vec![Duration::MAX; 4]);
    for _ in 0..12 {
        least(&mut few, 1_000);
        least(&mut few, 1_000);
        least(&mut many, 10_000);
        println!("{few:?}, and ten times as many {many:?}");
        if few.iter().zip(&many).all(|(few, many)| *many < *few * 35) {
            return;
        }
    }
    panic!("the time grows much faster than the number of folders");
}

/// How long this thread has worked: the tests beside it take their share of the
/// computer. Where no file tells it, the clock has to do.
fn busy() -> Duration {
    let told = fs::read_to_string("/proc/thread-self/schedstat").ok();
    let told = told.and_then(|told| told.split(' ').next()?.parse().ok());
    let clock = || {
        let now = std::time::SystemTime::now();
        now.duration_since(std::time::UNIX_EPOCH).unwrap()
    };
    told.map_or_else(clock, Duration::from_nanos)
}

/// Up to 0.1.15 the saved identity of a Linux folder had no birth time.
#[test]
fn a_folder_saved_without_its_birth_time_is_the_same_at_its_path() {
    let number = DirectoryIdentity::unix(1, 5);
    let mut saved = folder_baseline("folder", "Projects", 1, Some(1));
    saved.directory_identity = Some(number.clone());
    let known = BTreeMap::from([("folder".to_string(), saved)]);
    let born = number.clone().born(77);
    let here = |path: &str| LocalEntry::directory(path.as_ref(), born.clone());
    let plan = |remote: &[RemoteEntry], local: LocalEntry| {
        plan_from_shared(&known, None, remote, &scan(&[local]), timestamp()).unwrap()
    };

    let unchanged = [folder_remote("folder", "Projects", 1)];
    let (quiet, next) = plan(&unchanged, here("Projects"));
    assert!(quiet.actions.is_empty() && quiet.reviews.is_empty());
    assert_eq!(next["folder"].directory_identity, Some(born.clone()));

    let (renamed, _) = plan(&[folder_remote("folder", "Neu", 2)], here("Projects"));
    assert!(renamed.reviews.is_empty());
    assert!(matches!(
        renamed.actions.as_slice(),
        [SyncAction::MoveLocal { .. }]
    ));

    // Trashed in Drive: a question that was open can still be answered.
    let (trashed, next) = plan(&[], here("Projects"));
    let [question] = trashed.reviews.as_slice() else {
        panic!("{:?}", trashed.reviews);
    };
    assert_eq!(question.kind, ReviewKind::RemoteDeletion);
    for baseline in [&known, &next] {
        reviewed_local_subtree_matches_baseline(question, baseline, &[here("Projects")]).unwrap();
    }
    let other = DirectoryIdentity::unix(1, 6).born(77);
    let other = [LocalEntry::directory("Projects".as_ref(), other)];
    assert!(reviewed_local_subtree_matches_baseline(question, &known, &other).is_err());

    // At another path the number alone proves nothing. A person is asked, once
    // for all that came along, and nothing is planned.
    let mut inside = folder_baseline("inside", "Projects/Sub", 1, None);
    inside.parent_id = Some("folder".to_string());
    inside.directory_identity = Some(DirectoryIdentity::unix(1, 6));
    let mut state = DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: "/tmp/Drive".into(),
            local_root_identity: None,
        }),
        baseline: known.clone(),
        ..DesktopState::default()
    };
    state.baseline.insert("inside".to_string(), inside);
    let coordinator = MirrorCoordinator::new(state);
    let sub = DirectoryIdentity::unix(1, 6).born(5);
    let moved = [
        here("Private"),
        LocalEntry::directory("Private/Sub".as_ref(), sub),
    ];
    let mut run = coordinator.begin_run().unwrap();
    let asked = run.plan(&unchanged, &scan(&moved), timestamp()).unwrap();
    assert!(asked.actions.is_empty(), "{:?}", asked.actions);
    let [question] = asked.reviews.as_slice() else {
        panic!("{:?}", asked.reviews);
    };
    assert_eq!(question.relative_path, Path::new("Projects"));
    assert!(question.summary.contains("give it its old name and place"));
    assert!(question.summary.contains("delete \u{201c}Private\u{201d}"));

    // A file system without birth times has nothing but the number, as before.
    let here = LocalEntry::directory("Private".as_ref(), number.clone());
    let (followed, _) = plan(&unchanged, here);
    assert!(matches!(
        followed.actions.as_slice(),
        [SyncAction::MoveRemote { .. }]
    ));
}

/// The folder in it was deleted and made again under its name.
#[test]
fn moved_root_with_recreated_child_directory_moves_as_one() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child-folder".to_string(),
            BaselineEntry {
                parent_id: Some("folder".to_string()),
                ..folder_baseline("child-folder", "Projects/Child", 1, Some(2))
            },
        ),
    ]);
    let plan = plan_reconciliation(
        &baseline,
        None,
        &[
            folder_remote("folder", "Projects", 1),
            RemoteEntry {
                parent_id: Some("folder".to_string()),
                ..folder_remote("child-folder", "Child", 1)
            },
        ],
        &[
            local_directory_with_identity("Renamed", 1),
            local_directory_with_identity("Renamed/Child", 3),
        ],
        timestamp(),
    )
    .unwrap();
    assert!(plan.reviews.is_empty(), "{:?}", plan.reviews);
    assert!(
        matches!(plan.actions.as_slice(), [SyncAction::MoveRemote { remote_id, .. }] if remote_id == "folder"),
        "{:?}",
        plan.actions
    );
}

/// A folder that Drive renamed, or that was renamed here, does not take a link
/// along unseen. It waits with one question that names the link, and the rest of
/// the location goes on.
#[test]
fn a_folder_with_a_link_in_it_does_not_move_and_nothing_else_waits() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child".to_string(),
            file_baseline("child", "folder", "Projects/child.txt", "old", 1),
        ),
    ]);
    let listing = |name: &str| {
        [
            folder_remote("folder", name, 2),
            RemoteEntry {
                parent_id: Some("folder".to_string()),
                name: "child.txt".to_string(),
                ..remote("child", "new", 2)
            },
            RemoteEntry {
                name: "other.txt".to_string(),
                ..remote("other", "body", 1)
            },
        ]
    };
    for (there, here) in [("Renamed", "Projects"), ("Projects", "Renamed")] {
        let local = LocalTreeInspection {
            entries: vec![
                local_directory_with_identity(here, 1),
                local_at(&format!("{here}/child.txt"), "old", 2),
            ],
            issues: vec![LocalPathIssue {
                path: Path::new(here).join("unsafe-link"),
                reason: "it is a link".to_string(),
                kind: LocalIssueKind::NotAFile,
                is_file: false,
                size_bytes: None,
                content_hash: None,
            }],
        };
        let (mut plan, shared) =
            plan_from_shared(&baseline, None, &listing(there), &local, timestamp()).unwrap();
        plan.leave_out_what_waits(&shared);
        assert!(
            matches!(plan.actions.as_slice(), [SyncAction::Download { remote_id, .. }]
                if remote_id == "other"),
            "{:?}",
            plan.actions
        );
        let question = plan.reviews.iter().find(|review| review.is_directory);
        let question = question.expect("a question about the folder");
        assert_eq!(question.kind, ReviewKind::PathConflict);
        assert!(question.summary.contains("unsafe-link"), "{question:?}");
        assert!(plan.waiting.holds(Path::new("Renamed/child.txt")));
    }
}
