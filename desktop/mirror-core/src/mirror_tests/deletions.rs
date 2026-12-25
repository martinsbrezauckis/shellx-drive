//! What was deleted on one side, and what comes back.

use super::*;

#[test]
fn deletes_are_reviews_never_actions() {
    let plan = plan_reconciliation(
        &baseline(),
        None,
        &[remote("f1", "base", 1)],
        &[],
        timestamp(),
    )
    .unwrap();
    assert!(plan.actions.is_empty());
    assert_eq!(plan.reviews[0].kind, ReviewKind::LocalDeletion);
    assert_eq!(
        plan.reviews[0].actions,
        vec![
            ReviewAction::DeleteFromDrive,
            ReviewAction::RestoreLocalCopy
        ]
    );
}

#[test]
fn deleted_local_folder_confirmation_keeps_the_saved_descendant_impact() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            BaselineEntry {
                remote_id: "folder".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("Projects"),
                kind: "folder".to_string(),
                content_hash: None,
                revision: 1,
                directory_identity: None,
            },
        ),
        (
            "child".to_string(),
            BaselineEntry {
                remote_id: "child".to_string(),
                parent_id: Some("folder".to_string()),
                relative_path: PathBuf::from("Projects/brief.md"),
                kind: "file".to_string(),
                content_hash: Some("base".to_string()),
                revision: 1,
                directory_identity: None,
            },
        ),
    ]);
    let remote = vec![
        RemoteEntry {
            id: "folder".to_string(),
            parent_id: None,
            name: "Projects".to_string(),
            kind: RemoteEntryKind::Folder,
            revision: 1,
            content_hash: None,
            size_bytes: None,
            trashed: false,
        },
        RemoteEntry {
            id: "child".to_string(),
            parent_id: Some("folder".to_string()),
            name: "brief.md".to_string(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some("base".to_string()),
            size_bytes: Some(1),
            trashed: false,
        },
    ];
    let plan = plan_reconciliation(&baseline, None, &remote, &[], timestamp()).unwrap();
    let folder_review = plan
        .reviews
        .iter()
        .find(|item| item.relative_path == Path::new("Projects"))
        .unwrap();
    assert_eq!(folder_review.kind, ReviewKind::LocalDeletion);
    assert_eq!(folder_review.descendant_count, 1);
    assert!(folder_review.is_directory);
    assert_eq!(folder_review.actions, vec![ReviewAction::RestoreLocalCopy]);
}

#[test]
fn remote_delete_never_resurrects_the_local_file_as_upload_new() {
    let plan =
        plan_reconciliation(&baseline(), None, &[], &[local("base", 2)], timestamp()).unwrap();
    assert_eq!(plan.reviews[0].kind, ReviewKind::RemoteDeletion);
    assert!(!plan
        .actions
        .iter()
        .any(|action| matches!(action, SyncAction::UploadNew { .. })));
}

#[test]
fn missing_local_folder_subtree_is_one_root_deletion_review_without_child_leaks() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child".to_string(),
            file_baseline("child", "folder", "Projects/note.txt", "base", 1),
        ),
    ]);
    let remote = vec![
        folder_remote("folder", "Projects", 1),
        RemoteEntry {
            id: "child".to_string(),
            parent_id: Some("folder".to_string()),
            name: "note.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some("base".to_string()),
            size_bytes: Some(4),
            trashed: false,
        },
    ];
    let plan = plan_reconciliation(&baseline, None, &remote, &[], timestamp()).unwrap();
    assert!(plan.actions.is_empty());
    assert!(matches!(
        plan.reviews.as_slice(),
        [ReviewItem {
            kind: ReviewKind::LocalDeletion,
            relative_path,
            descendant_count: 1,
            is_directory: true,
            ..
        }] if relative_path == Path::new("Projects")
    ));
}

#[test]
fn missing_remote_folder_subtree_is_one_root_review_without_upload_resurrection() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "child".to_string(),
            file_baseline("child", "folder", "Projects/note.txt", "base", 1),
        ),
    ]);
    let plan = plan_reconciliation(
        &baseline,
        None,
        &[],
        &[
            local_directory_with_identity("Projects", 1),
            local_at("Projects/note.txt", "base", 4),
        ],
        timestamp(),
    )
    .unwrap();
    assert!(plan.actions.is_empty());
    assert!(matches!(
        plan.reviews.as_slice(),
        [ReviewItem {
            kind: ReviewKind::RemoteDeletion,
            relative_path,
            descendant_count: 1,
            // Both review actions pick the folder or file route from this.
            is_directory: true,
            ..
        }] if relative_path == Path::new("Projects")
    ));
}

/// Gone here and changed in Drive: the version in Drive comes back, a folder as
/// well as a file. Gone here and unchanged in Drive is a question with a button.
#[test]
fn what_is_gone_here_and_changed_in_drive_comes_back() {
    let plan = |remote: &[RemoteEntry]| {
        plan_reconciliation(&baseline(), None, remote, &[], timestamp()).unwrap()
    };
    let file = plan(&[remote("f1", "newer", 2)]);
    assert!(file.reviews.is_empty(), "{:?}", file.reviews);
    assert!(matches!(
        file.actions.as_slice(),
        [SyncAction::Download {
            precondition: DownloadPrecondition::Absent,
            ..
        }]
    ));
    assert_eq!(
        plan(&[remote("f1", "base", 1)]).reviews[0].kind,
        ReviewKind::LocalDeletion
    );

    let known = BTreeMap::from([
        (
            "folder".to_string(),
            folder_baseline("folder", "Projects", 1, Some(1)),
        ),
        (
            "f1".to_string(),
            file_baseline("f1", "folder", "Projects/report.pdf", "base", 1),
        ),
    ]);
    // Restored from the trash, renamed, or with another body in it.
    for (name, folder_revision, body) in [
        ("Projects", 3, "base"),
        ("Renamed", 2, "base"),
        ("Projects", 1, "newer"),
    ] {
        let child = RemoteEntry {
            parent_id: Some("folder".to_string()),
            ..remote("f1", body, folder_revision)
        };
        let remote = [folder_remote("folder", name, folder_revision), child];
        let unrelated = [local_directory_with_identity("Other", 9)];
        let plan = plan_reconciliation(&known, None, &remote, &unrelated, timestamp()).unwrap();
        assert!(plan.reviews.is_empty(), "{name}: {:?}", plan.reviews);
        assert!(
            matches!(plan.actions.as_slice(), [
                SyncAction::EnsureLocalDirectory { relative_path, .. },
                SyncAction::Download { .. },
                SyncAction::UploadNew { .. },
            ] if relative_path == Path::new(name)),
            "{name}: {:?}",
            plan.actions
        );
    }
}

#[test]
fn remote_trash_refuses_a_new_descendant_after_confirmation() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            BaselineEntry {
                remote_id: "folder".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("Projects"),
                kind: "folder".to_string(),
                content_hash: None,
                revision: 1,
                directory_identity: None,
            },
        ),
        (
            "saved".to_string(),
            BaselineEntry {
                remote_id: "saved".to_string(),
                parent_id: Some("folder".to_string()),
                relative_path: PathBuf::from("Projects/saved.txt"),
                kind: "file".to_string(),
                content_hash: Some("saved".to_string()),
                revision: 1,
                directory_identity: None,
            },
        ),
    ]);
    let review = remote_deletion_review(Path::new("Projects"), 1, true);
    let remote = vec![
        RemoteEntry {
            id: "folder".to_string(),
            parent_id: None,
            name: "Projects".to_string(),
            kind: RemoteEntryKind::Folder,
            revision: 1,
            content_hash: None,
            size_bytes: None,
            trashed: false,
        },
        RemoteEntry {
            id: "saved".to_string(),
            parent_id: Some("folder".to_string()),
            name: "saved.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some("saved".to_string()),
            size_bytes: Some(5),
            trashed: false,
        },
        RemoteEntry {
            id: "added".to_string(),
            parent_id: Some("folder".to_string()),
            name: "added.txt".to_string(),
            kind: RemoteEntryKind::File,
            revision: 1,
            content_hash: Some("added".to_string()),
            size_bytes: Some(5),
            trashed: false,
        },
    ];
    let wrong_impact = remote_deletion_review(Path::new("Projects"), 0, true);
    let error =
        reviewed_remote_subtree_matches_baseline(&wrong_impact, &baseline, None, &remote[..2])
            .expect_err("review impact must bind the exact saved descendant count");
    assert!(error.to_string().contains("reviewed descendant impact"));
    assert!(reviewed_remote_subtree_matches_baseline(&review, &baseline, None, &remote).is_err());
}

#[test]
fn recovery_refuses_a_local_subtree_edited_after_the_review() {
    let baseline = BTreeMap::from([
        (
            "folder".to_string(),
            BaselineEntry {
                remote_id: "folder".to_string(),
                parent_id: None,
                relative_path: PathBuf::from("Projects"),
                kind: "folder".to_string(),
                content_hash: None,
                revision: 1,
                directory_identity: None,
            },
        ),
        (
            "file".to_string(),
            BaselineEntry {
                remote_id: "file".to_string(),
                parent_id: Some("folder".to_string()),
                relative_path: PathBuf::from("Projects/notes.txt"),
                kind: "file".to_string(),
                content_hash: Some("saved".to_string()),
                revision: 1,
                directory_identity: None,
            },
        ),
    ]);
    let review = remote_deletion_review(Path::new("Projects"), 1, true);
    let local = vec![
        LocalEntry {
            relative_path: PathBuf::from("Projects"),
            content_hash: None,
            size_bytes: 0,
            is_directory: true,
            directory_identity: None,
        },
        local_at("Projects/notes.txt", "edited-after-review", 22),
    ];
    let refused = reviewed_local_subtree_matches_baseline(&review, &baseline, &local);
    let refused = refused.unwrap_err().for_person();
    // The question about a folder stays, and so do its buttons.
    assert!(refused.contains("choose Restore to Drive"), "{refused}");
}

/// A changed file is a new one for the next sync, and that can be over when the refusal
/// comes. So the text names no button, and says what becomes of the file.
#[test]
fn a_file_that_changed_before_the_answer_is_said_to_sync_as_a_new_one() {
    let baseline = baseline();
    let name = baseline["f1"].relative_path.to_str().unwrap();
    let review = remote_deletion_review(Path::new(name), 0, false);
    let refusal = |local: &[LocalEntry]| {
        let refused = reviewed_local_subtree_matches_baseline(&review, &baseline, local);
        let text = refused.unwrap_err().for_person();
        assert!(!text.contains("Restore to Drive"), "{text}");
        assert!(text.contains("so nothing was moved"), "{text}");
        text
    };
    let edited = refusal(&[local_at(name, "edited", 22)]);
    let kept = "The changed file stays here and syncs to Drive as a new file.";
    assert!(edited.contains(kept), "{edited}");
    let mut folder = local_at(name, "", 0);
    (folder.is_directory, folder.content_hash) = (true, None);
    for other in [vec![], vec![folder]] {
        let gone = refusal(&other);
        assert!(gone.contains("is not here any more"), "{gone}");
    }
}

#[test]
fn recovery_refuses_a_recreated_directory_identity_after_review() {
    let baseline = BTreeMap::from([(
        "folder".to_string(),
        folder_baseline("folder", "Projects", 1, Some(1)),
    )]);
    let review = remote_deletion_review(Path::new("Projects"), 0, true);
    let recreated = [local_directory_with_identity("Projects", 2)];
    assert!(reviewed_local_subtree_matches_baseline(&review, &baseline, &recreated).is_err());
}

/// What the app says about a synced file that is gone, with `beside` made next to it.
#[cfg(unix)]
fn told_about_a_missing_file(beside: impl Fn(&Path)) -> ReviewItem {
    let plan = plan_for_a_missing_file(beside, false);
    assert_eq!(plan.actions, []);
    let mut reviews = plan.reviews.into_iter();
    let about = |review: &ReviewItem| review.relative_path == Path::new("gone.txt");
    reviews.find(about).expect("a question about the file")
}

#[cfg(unix)]
fn plan_for_a_missing_file(beside: impl Fn(&Path), is_changed_in_drive: bool) -> ReconcilePlan {
    use sha2::{Digest, Sha256};
    let folder = tempfile::tempdir().unwrap();
    beside(folder.path());
    let hash = crate::hex_digest(&Sha256::digest(b"was here"));
    let row = match is_changed_in_drive {
        true => remote("gone", "newer", 2),
        false => remote("gone", &hash, 1),
    };
    let row = RemoteEntry {
        name: "gone.txt".to_string(),
        size_bytes: Some(8),
        ..row
    };
    let known = BaselineEntry {
        parent_id: None,
        ..file_baseline("gone", "", "gone.txt", &hash, 1)
    };
    let known = BTreeMap::from([("gone".to_string(), known)]);
    let here = inspect_local_tree(folder.path()).unwrap();
    let (plan, _) = plan_from_shared(&known, None, &[row], &here, timestamp()).unwrap();
    plan
}

/// Drive gets no deletion at all when anything that cannot sync lies in the location and
/// may be every missing file.
#[cfg(unix)]
#[test]
fn what_cannot_be_the_missing_file_takes_no_answer_away() {
    use std::os::unix::fs::PermissionsExt;
    let closed = |path: PathBuf, content: &str| {
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    };
    type Beside<'a> = &'a dyn Fn(&Path);
    let others: [(&str, Beside); 6] = [
        ("a link", &|at| {
            std::os::unix::fs::symlink("somewhere", at.join("link")).unwrap()
        }),
        ("another name that no system may have", &|at| {
            fs::write(at.join("a:b.txt"), "something else").unwrap()
        }),
        ("the same size", &|at| {
            fs::write(at.join("a:b.txt"), "not this").unwrap()
        }),
        ("nobody may read it", &|at| {
            closed(at.join("closed.txt"), "something else")
        }),
        ("two names of one file", &|at| {
            fs::write(at.join("one"), "something else").unwrap();
            fs::hard_link(at.join("one"), at.join("two")).unwrap();
        }),
        ("too large", &|at| {
            let large = fs::File::create(at.join("film.mov")).unwrap();
            large.set_len((2 << 30) + 1).unwrap();
        }),
    ];
    let ask = |what: &str, beside: Beside| {
        let review = told_about_a_missing_file(beside);
        assert_eq!(review.kind, ReviewKind::LocalDeletion, "{what}");
        let answers = [
            ReviewAction::DeleteFromDrive,
            ReviewAction::RestoreLocalCopy,
        ];
        assert_eq!(review.actions, answers, "{what}");
    };
    for (what, beside) in others {
        ask(what, beside);
        // With a newer version in Drive there is nothing to ask: that one comes back. It
        // did not, and the question that stood there had no button.
        let plan = plan_for_a_missing_file(beside, true);
        let [SyncAction::Download { relative_path, .. }] = &plan.actions[..] else {
            panic!("{what}: {:?}", plan.actions);
        };
        assert_eq!(relative_path, Path::new("gone.txt"), "{what}");
        let mut asked = plan.reviews.iter();
        assert!(!asked.any(|it| it.relative_path == Path::new("gone.txt")));
    }
}

/// One that can be the missing file: then nobody is asked about a deletion, and the text
/// says how the app can find out.
#[cfg(unix)]
#[test]
fn what_can_be_the_missing_file_is_named_with_a_way_out() {
    use std::os::unix::fs::PermissionsExt;
    let rename = |at: &Path| fs::write(at.join("a:b.txt"), "was here").unwrap();
    // Its content tells that, also with a newer version in Drive.
    assert_eq!(plan_for_a_missing_file(rename, true).actions, []);
    let renamed = told_about_a_missing_file(rename);
    assert_eq!(renamed.kind, ReviewKind::PathConflict);
    let text = "This file is not at its place any more. It may be “a:b.txt”, which cannot be synced: Windows does not allow : in a name";
    assert!(renamed.summary.starts_with(text), "{}", renamed.summary);
    assert!(
        renamed.summary.ends_with(". Rename it."),
        "{}",
        renamed.summary
    );
    let closed = told_about_a_missing_file(|at| {
        fs::write(at.join("closed.txt"), "same len").unwrap();
        let nobody = fs::Permissions::from_mode(0o000);
        fs::set_permissions(at.join("closed.txt"), nobody).unwrap();
    });
    assert_eq!(closed.kind, ReviewKind::PathConflict);
    assert_eq!(
        closed.summary,
        "This file is not at its place any more. It may be “closed.txt”, which cannot be synced: this account may not read it. Give your account access to it, or move it out of the Drive folder."
    );
}
