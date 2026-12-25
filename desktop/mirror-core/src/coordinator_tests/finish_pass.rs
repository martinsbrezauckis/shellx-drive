//! Files that change while a pass runs.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Instant,
};

use super::*;
use crate::{
    BaselineEntry, DirectoryIdentity, LocalEntry, LocalIssueKind, LocalPathIssue,
    LocalTreeInspection, ReconcilePlan, RemoteEntry, RemoteEntryKind, ReviewKind, SyncAction,
    SyncPair, SyncStatus,
};

fn remote(id: &str, name: &str, hash: &str, revision: i64) -> RemoteEntry {
    RemoteEntry {
        id: id.to_string(),
        parent_id: None,
        name: name.to_string(),
        kind: RemoteEntryKind::File,
        revision,
        content_hash: Some(hash.to_string()),
        size_bytes: Some(4),
        trashed: false,
    }
}

fn local(files: &[(&str, &str)]) -> LocalTreeInspection {
    let entries = files.iter().map(|(path, hash)| LocalEntry {
        relative_path: PathBuf::from(path),
        content_hash: Some(hash.to_string()),
        size_bytes: 4,
        is_directory: false,
        directory_identity: None,
    });
    LocalTreeInspection {
        entries: entries.collect(),
        issues: Vec::new(),
    }
}

fn synced(row: &RemoteEntry) -> (String, BaselineEntry) {
    let entry = BaselineEntry {
        remote_id: row.id.clone(),
        parent_id: None,
        relative_path: PathBuf::from(&row.name),
        kind: "file".to_string(),
        content_hash: row.content_hash.clone(),
        revision: row.revision,
        directory_identity: None,
    };
    (row.id.clone(), entry)
}

fn location(baseline: &[RemoteEntry]) -> MirrorCoordinator {
    MirrorCoordinator::new(DesktopState {
        pair: Some(SyncPair {
            server_url: "https://drive.example".into(),
            account_email: "owner@example.test".into(),
            workspace_id: "workspace".into(),
            workspace_name: "Workspace".into(),
            remote_root_id: None,
            remote_root_name: None,
            local_root: PathBuf::from("/tmp/Drive"),
            local_root_identity: None,
        }),
        baseline: baseline.iter().map(synced).collect(),
        ..DesktopState::default()
    })
}

/// End one pass the way every desktop does, and return what the next one plans.
fn pass(
    coordinator: &MirrorCoordinator,
    planned: &[RemoteEntry],
    current: &[RemoteEntry],
    local: &LocalTreeInspection,
) -> (bool, ReconcilePlan) {
    let mut run = coordinator.begin_run().unwrap();
    let selected = run.selected_pair_id().unwrap();
    run.activate_configured_pair(&selected).unwrap();
    let complete = run
        .finish_pass(planned, current, local, Utc::now())
        .expect("a change during a pass is no failure");
    let next = run.plan(current, local, Utc::now()).unwrap();
    let state = run.finalize_all_roots_state(&selected).unwrap();
    run.finish_state(state);
    (complete, next)
}

/// Work is left: the location still says Syncing, also after a restart, and
/// nobody is alarmed.
fn assert_quiet(coordinator: &MirrorCoordinator) {
    let state = coordinator.snapshot();
    assert_eq!(state.last_error, None);
    assert_eq!(coordinator.status(true), SyncStatus::Syncing);
    assert_eq!(restarted(&state).status(true), SyncStatus::Syncing);
    assert!(!coordinator.should_notify(true));
    assert_eq!(state.last_successful_sync, None);
}

fn restarted(state: &DesktopState) -> MirrorCoordinator {
    let saved = serde_json::to_vec(state).unwrap();
    MirrorCoordinator::new(serde_json::from_slice(&saved).unwrap())
}

#[test]
fn an_upload_by_somebody_else_leaves_only_that_file_to_the_next_pass() {
    let coordinator = location(&[]);
    let mine = [remote("a", "a.txt", "1", 1), remote("b", "b.txt", "2", 1)];
    let mut current = mine.to_vec();
    current.push(remote("new", "new.txt", "3", 1));
    let here = local(&[("a.txt", "1"), ("b.txt", "2")]);

    let (complete, next) = pass(&coordinator, &mine, &current, &here);
    assert!(!complete);
    assert_quiet(&coordinator);
    let baseline = coordinator.snapshot().baseline;
    assert_eq!(baseline.keys().collect::<Vec<_>>(), ["a", "b"]);
    assert!(next.reviews.is_empty());
    assert!(
        matches!(next.actions.as_slice(), [SyncAction::Download { remote_id, .. }] if remote_id == "new")
    );

    let here = local(&[("a.txt", "1"), ("b.txt", "2"), ("new.txt", "3")]);
    assert!(pass(&coordinator, &current, &current, &here).0);
    assert_eq!(coordinator.status(true), SyncStatus::Synced);
    assert!(coordinator.snapshot().last_successful_sync.is_some());
}

#[test]
fn a_file_renamed_after_its_download_is_renamed_here_and_not_transferred_again() {
    let coordinator = location(&[]);
    let planned = [remote("a", "old.txt", "1", 1)];
    let current = [remote("a", "new.txt", "1", 2)];
    let (_, next) = pass(
        &coordinator,
        &planned,
        &current,
        &local(&[("old.txt", "1")]),
    );
    assert_quiet(&coordinator);
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);
    assert!(
        matches!(next.actions.as_slice(), [SyncAction::MoveLocal { from, to, .. }]
            if from.ends_with("old.txt") && to.ends_with("new.txt")),
        "{:?}",
        next.actions
    );
}

#[test]
fn a_file_trashed_after_its_download_is_asked_about_and_not_uploaded_again() {
    let coordinator = location(&[]);
    let planned = [remote("a", "a.txt", "1", 1)];
    let (_, next) = pass(&coordinator, &planned, &[], &local(&[("a.txt", "1")]));
    assert_quiet(&coordinator);
    assert!(next.actions.is_empty(), "{:?}", next.actions);
    assert_eq!(next.reviews[0].kind, ReviewKind::RemoteDeletion);
}

#[test]
fn a_file_changed_here_during_the_pass_is_uploaded_by_the_next_one() {
    let before = [remote("a", "a.txt", "1", 1)];
    let coordinator = location(&before);
    let (_, next) = pass(&coordinator, &before, &before, &local(&[("a.txt", "2")]));
    assert_quiet(&coordinator);
    assert!(matches!(
        next.actions.as_slice(),
        [SyncAction::UploadExisting {
            base_revision: 1,
            ..
        }]
    ));
}

#[test]
fn a_replaced_folder_is_never_recorded_as_the_synced_one() {
    let mut row = remote("folder", "Projects", "", 1);
    row.kind = RemoteEntryKind::Folder;
    (row.content_hash, row.size_bytes) = (None, None);
    let identity = |inode| DirectoryIdentity::unix(1, inode);
    let folder = |inode| LocalTreeInspection {
        entries: vec![LocalEntry {
            relative_path: "Projects".into(),
            content_hash: None,
            size_bytes: 0,
            is_directory: true,
            directory_identity: Some(identity(inode)),
        }],
        issues: Vec::new(),
    };
    let coordinator = location(&[]);
    let listing = [row];
    assert!(pass(&coordinator, &listing, &listing, &folder(1)).0);

    let mut run = coordinator.begin_run().unwrap();
    let complete = run.finish_pass(&listing, &listing, &folder(2), Utc::now());
    assert!(!complete.unwrap());
    let saved = |run: &SyncRun| run.state().baseline["folder"].directory_identity.clone();
    assert_eq!(saved(&run), Some(identity(1)));

    // The next plan takes it for the same folder and compares what is in it.
    let next = run.plan(&listing, &folder(2), Utc::now()).unwrap();
    assert!(next.actions.is_empty() && next.reviews.is_empty());
    assert_eq!(saved(&run), Some(identity(2)));
}

#[test]
fn a_name_that_cannot_sync_waits_for_the_next_plan() {
    let listing = [remote("a", "a.txt", "1", 1)];
    let coordinator = location(&[]);
    let mut here = local(&[("a.txt", "1")]);
    here.issues.push(LocalPathIssue {
        path: "link".into(),
        reason: "it is a link".to_string(),
        kind: LocalIssueKind::NotAFile,
        is_file: false,
        size_bytes: None,
        content_hash: None,
    });
    assert!(!pass(&coordinator, &listing, &listing, &here).0);
    assert_quiet(&coordinator);
    let mut current = listing.to_vec();
    current.push(remote("bad", "CON", "2", 1));
    assert!(!pass(&coordinator, &listing, &current, &local(&[("a.txt", "1")])).0);
    assert_eq!(coordinator.snapshot().baseline.len(), 1);
}

#[test]
fn a_difference_that_a_whole_pass_did_not_settle_becomes_an_error_that_names_it() {
    let coordinator = location(&[]);
    let listing = [remote("a", "a.txt", "1", 1), remote("b", "b.txt", "2", 1)];
    let here = local(&[("a.txt", "1"), ("b.txt", "other")]);
    pass(&coordinator, &listing, &listing, &here);
    assert_quiet(&coordinator);

    // The same two versions are still there after another whole pass.
    pass(&coordinator, &listing, &listing, &here);
    let shown = coordinator.snapshot().last_error.expect("a visible error");
    assert!(
        shown.contains("b.txt") && !shown.contains("a.txt"),
        "{shown}"
    );
    assert!(!shown.contains("baseline"), "{shown}");
    assert_eq!(coordinator.status(true), SyncStatus::Error);

    // It ends by itself when the two sides agree.
    let here = local(&[("a.txt", "1"), ("b.txt", "2")]);
    assert!(pass(&coordinator, &listing, &listing, &here).0);
    assert_eq!(coordinator.status(true), SyncStatus::Synced);
}

/// The file was uploaded on the web at the end of one pass. The next one brought
/// it, and then somebody renamed it here: Drive has it and this computer does
/// not, as before, but the pass did its part.
#[test]
fn a_file_that_arrived_and_was_renamed_at_once_is_no_lasting_difference() {
    let coordinator = location(&[]);
    let listing = [remote("a", "a.txt", "1", 1)];
    pass(&coordinator, &[], &listing, &local(&[]));
    assert_quiet(&coordinator);

    let mut run = coordinator.begin_run().unwrap();
    run.plan(&listing, &local(&[]), Utc::now()).unwrap();
    run.record_synced(&listing[0], &local(&[("a.txt", "1")]).entries[0]);
    let renamed = local(&[("mine.txt", "1")]);
    run.finish_pass(&listing, &listing, &renamed, Utc::now())
        .unwrap();
    let next = run.plan(&listing, &renamed, Utc::now()).unwrap();
    let state = run.state().clone();
    run.finish_state(state);
    assert_quiet(&coordinator);
    assert!(matches!(
        next.actions.as_slice(),
        [SyncAction::MoveRemote { .. }]
    ));
}

#[test]
fn a_file_that_keeps_changing_never_becomes_an_error() {
    let coordinator = location(&[]);
    let first = [remote("a", "a.txt", "1", 1)];
    for body in ["2", "3", "4", "5"] {
        pass(&coordinator, &first, &first, &local(&[("a.txt", body)]));
        assert_quiet(&coordinator);
    }
}

/// A pass that ended early, for any reason, after these downloads.
fn interrupted(coordinator: &MirrorCoordinator, downloaded: &[RemoteEntry]) {
    let mut run = coordinator.begin_run().unwrap();
    let selected = run.selected_pair_id().unwrap();
    run.activate_configured_pair(&selected).unwrap();
    for row in downloaded {
        let here = local(&[(&row.name, row.content_hash.as_deref().unwrap())]);
        run.record_synced(row, &here.entries[0]);
    }
    run.record_active_error("the network went away");
    let state = run.finalize_all_roots_state(&selected).unwrap();
    run.finish_state(state);
}

fn next_plan(
    coordinator: &MirrorCoordinator,
    listing: &[RemoteEntry],
    local: &LocalTreeInspection,
) -> ReconcilePlan {
    let mut run = coordinator.begin_run().unwrap();
    let plan = run.plan(listing, local, Utc::now()).unwrap();
    let state = run.state().clone();
    run.finish_state(state);
    plan
}

#[test]
fn a_file_written_by_an_interrupted_pass_is_renamed_and_not_uploaded() {
    let coordinator = location(&[]);
    interrupted(&coordinator, &[remote("d4", "d4.bin", "1", 1)]);
    let next = next_plan(
        &coordinator,
        &[remote("d4", "d4-renamed.bin", "1", 2)],
        &local(&[("d4.bin", "1")]),
    );
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);
    assert!(
        matches!(next.actions.as_slice(), [SyncAction::MoveLocal { remote_id, .. }] if remote_id == "d4"),
        "{:?}",
        next.actions
    );
}

#[test]
fn a_file_uploaded_by_an_interrupted_pass_keeps_its_drive_id() {
    // Drive answered the upload with this row; then somebody edited it there.
    let coordinator = location(&[]);
    interrupted(&coordinator, &[remote("new", "mine.txt", "1", 1)]);
    let next = next_plan(
        &coordinator,
        &[remote("new", "mine.txt", "2", 2)],
        &local(&[("mine.txt", "1")]),
    );
    assert!(
        next.reviews.is_empty(),
        "no false conflict: {:?}",
        next.reviews
    );
    assert!(matches!(
        next.actions.as_slice(),
        [SyncAction::Download { revision: 2, .. }]
    ));
}

#[test]
fn what_an_earlier_pass_wrote_unrecorded_is_adopted_before_the_next_one_works() {
    let coordinator = location(&[]);
    let listing = [remote("a", "a.txt", "1", 1), remote("b", "b.txt", "2", 1)];
    // Another file still has to come, and that pass is interrupted as well.
    next_plan(&coordinator, &listing, &local(&[("a.txt", "1")]));
    let renamed = [remote("a", "a new.txt", "1", 2), listing[1].clone()];
    let next = next_plan(&coordinator, &renamed, &local(&[("a.txt", "1")]));
    assert!(
        !next
            .actions
            .iter()
            .any(|action| matches!(action, SyncAction::UploadNew { .. })),
        "{:?}",
        next.actions
    );
}

#[test]
fn only_what_was_compared_equal_is_recorded_at_once() {
    let coordinator = location(&[]);
    let mut run = coordinator.begin_run().unwrap();
    let row = remote("a", "a.txt", "1", 1);
    run.record_synced(&row, &local(&[("a.txt", "2")]).entries[0]);
    assert!(run.state().baseline.is_empty());
    run.record_synced(&row, &local(&[("a.txt", "1")]).entries[0]);
    assert_eq!(run.state().baseline.len(), 1);
    // Another item that now has this name replaces the entry of the first.
    let other = remote("b", "a.txt", "1", 1);
    run.record_synced(&other, &local(&[("a.txt", "1")]).entries[0]);
    assert_eq!(run.state().baseline.keys().collect::<Vec<_>>(), ["b"]);
}

/// Both sides changed the only file, and Drive changed it again before its
/// conflict copy was here.
#[test]
fn a_refused_conflict_copy_leaves_the_time_of_the_last_complete_sync() {
    let listing = [remote("a", "a.txt", "1", 1)];
    let coordinator = location(&[]);
    assert_eq!(coordinator.status(true), SyncStatus::Syncing);
    assert!(pass(&coordinator, &listing, &listing, &local(&[("a.txt", "1")])).0);
    let completed = coordinator.snapshot().last_successful_sync;

    let mut run = coordinator.begin_run().unwrap();
    run.begin_item(&SyncAction::WriteRemoteConflictCopy {
        remote_id: "a".into(),
        local_path: "a.txt".into(),
        conflict_path: "a (Drive conflict).txt".into(),
    })
    .unwrap();
    assert!(run.record_refused_item(&DesktopError::ChangedDuringSync, &listing, Utc::now()));
    let state = run.state().clone();
    run.finish_state(state);
    let state = coordinator.snapshot();
    assert_eq!(coordinator.status(true), SyncStatus::Syncing);
    assert_eq!(restarted(&state).status(true), SyncStatus::Syncing);
    assert_eq!(state.last_successful_sync, completed);
    assert!(!coordinator.should_notify(true));
}

/// A cycle over two locations that were up to date. The first receives a.txt
/// and the second one b.txt; `work` runs in the second. Then the process ends,
/// both files are trashed in Drive, and the next start plans.
fn crash_in_the_second_of_two(work: impl FnOnce(&mut SyncRun, &StateStore, &dyn Fn(&mut SyncRun))) {
    let directory = tempfile::tempdir().unwrap();
    let store = StateStore::new(directory.path().join("state.json"));
    let mut state = location(&[]).snapshot();
    state.last_successful_sync = Some(Utc::now());
    let mut other = state.pair.clone().unwrap();
    (other.workspace_id, other.local_root) = ("other".into(), "/tmp/Other".into());
    state.configure_pair(other).unwrap();
    state.last_successful_sync = Some(Utc::now());
    let locations = state.pairs().map(sync_pair_id).collect::<Vec<_>>();
    let coordinator = MirrorCoordinator::new(state.clone());
    assert_eq!(coordinator.status(true), SyncStatus::Synced);
    state.inactive_pairs[0].work_left = true;
    assert_eq!(restarted(&state).status(true), SyncStatus::Syncing);

    let receive = |run: &mut SyncRun, name: &str| {
        let action = SyncAction::EnsureLocalDirectory {
            remote_id: name.into(),
            relative_path: name.into(),
        };
        run.begin_item(&action).unwrap();
        run.record_synced(
            &remote(name, name, "1", 1),
            &local(&[(name, "1")]).entries[0],
        );
    };
    let mut run = coordinator.begin_run().unwrap();
    run.save_progress_in(&store);
    run.activate_configured_pair(&locations[0]).unwrap();
    receive(&mut run, "a.txt");
    run.activate_configured_pair(&locations[1]).unwrap();
    work(&mut run, &store, &|run| receive(run, "b.txt"));
    // The remote agent writes the state file during a sync as well.
    coordinator
        .update_desktop_agent_control(|_| Ok(()), |state| store.save(state))
        .unwrap();
    std::mem::forget(run);

    let next = MirrorCoordinator::new(store.load().unwrap());
    let status = next.status(true);
    for (location, name) in locations.iter().zip(["a.txt", "b.txt"]) {
        next.activate_pair(location).unwrap();
        let plan = next_plan(&next, &[], &local(&[(name, "1")]));
        assert!(plan.actions.is_empty(), "{:?}", plan.actions);
        assert_eq!(plan.reviews[0].kind, ReviewKind::RemoteDeletion, "{name}");
    }
    assert_eq!(status, SyncStatus::Syncing);
}

#[test]
fn a_save_in_one_location_keeps_what_another_one_finished() {
    crash_in_the_second_of_two(|run, _, receive| {
        run.progress.as_mut().unwrap().1 = None;
        receive(run);
    });
}

#[test]
fn a_file_finished_shortly_after_a_save_is_saved_too() {
    crash_in_the_second_of_two(|run, store, receive| {
        let started = Instant::now();
        while !std::fs::read_to_string(store.path())
            .unwrap()
            .contains("b.txt")
        {
            assert!(started.elapsed().as_secs() < 10, "not saved");
            receive(run);
        }
    });
}

#[test]
fn a_download_is_published_only_while_drive_still_has_its_body() {
    let planned = remote("a", "a.txt", "1", 1);
    let path = std::path::Path::new("a.txt");
    let current = |rows: &[RemoteEntry]| crate::download_is_current(rows, None, &planned, path);
    assert!(current(std::slice::from_ref(&planned)));
    assert!(current(&[remote("a", "renamed.txt", "1", 2)]), "renamed");
    assert!(!current(&[remote("a", "a.txt", "2", 2)]), "edited");
    assert!(!current(&[]), "deleted");
    let mut trashed = planned.clone();
    trashed.trashed = true;
    assert!(!current(&[trashed]), "trashed");
    // Its name already belongs to another item, which the next pass downloads.
    let taken = [
        remote("a", "renamed.txt", "1", 2),
        remote("b", "a.txt", "3", 1),
    ];
    assert!(!current(&taken));
}

fn folder_row(id: &str, name: &str, revision: i64) -> RemoteEntry {
    RemoteEntry {
        kind: RemoteEntryKind::Folder,
        content_hash: None,
        size_bytes: None,
        ..remote(id, name, "", revision)
    }
}

fn inside(mut row: RemoteEntry, folder: &str) -> RemoteEntry {
    row.parent_id = Some(folder.to_string());
    row
}

/// The parent folder is renamed on the web while its files arrive, and the pass
/// ends before the last one: the folder moves, and only the last file comes.
#[test]
fn a_folder_renamed_while_its_files_arrive_moves_with_what_it_has() {
    let coordinator = location(&[]);
    let here = LocalTreeInspection {
        entries: vec![
            LocalEntry {
                relative_path: "Old".into(),
                content_hash: None,
                size_bytes: 0,
                is_directory: true,
                directory_identity: Some(DirectoryIdentity::unix(1, 7)),
            },
            LocalEntry {
                relative_path: "Old/a.txt".into(),
                ..local(&[("a.txt", "1")]).entries[0].clone()
            },
        ],
        issues: Vec::new(),
    };
    let mut run = coordinator.begin_run().unwrap();
    run.record_synced(&folder_row("dir", "Old", 1), &here.entries[0]);
    let first = inside(remote("a", "a.txt", "1", 1), "dir");
    run.record_synced(&first, &here.entries[1]);
    let state = run.state().clone();
    run.finish_state(state);

    let last = inside(remote("b", "b.txt", "2", 1), "dir");
    let listing = [folder_row("dir", "New", 2), first, last];
    let next = next_plan(&coordinator, &listing, &here);
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);
    assert!(
        matches!(next.actions.as_slice(), [
            SyncAction::MoveLocal { from, to, .. },
            SyncAction::Download { relative_path, .. },
        ] if from.ends_with("Old") && to.ends_with("New") && relative_path.ends_with("New/b.txt")),
        "{:?}",
        next.actions
    );

    // A new subfolder is made after the folder has moved.
    let mut listing = listing.to_vec();
    listing.push(inside(folder_row("sub", "Sub", 1), "dir"));
    let next = next_plan(&coordinator, &listing, &here);
    assert!(next.reviews.is_empty(), "{:?}", next.reviews);
    assert!(
        matches!(next.actions.as_slice(), [
            SyncAction::MoveLocal { .. },
            SyncAction::EnsureLocalDirectory { relative_path, .. },
            SyncAction::Download { .. },
        ] if relative_path.ends_with("New/Sub")),
        "{:?}",
        next.actions
    );
}

/// The pass moved the folder from P to Q, and Drive moved it on to R meanwhile.
#[test]
fn a_folder_that_drive_moves_twice_follows_with_what_changed_here() {
    let here = |inode, extra: &[(&str, &str)]| {
        let mut here = local(&[("Q/a.txt", "1")]);
        here.entries.extend(local(extra).entries);
        here.entries.push(LocalEntry::directory(
            "Q".as_ref(),
            DirectoryIdentity::unix(1, inode),
        ));
        here
    };
    let file = inside(remote("a", "a.txt", "1", 1), "dir");
    let listing = |name, revision| [folder_row("dir", name, revision), file.clone()];
    let next = |here: &LocalTreeInspection| {
        let mut before = here.clone();
        for entry in &mut before.entries {
            let tail = entry.relative_path.strip_prefix("Q").unwrap();
            entry.relative_path = PathBuf::from("P").join(tail);
        }
        before
            .entries
            .retain(|entry| entry.is_directory || entry.relative_path.ends_with("a.txt"));
        let coordinator = location(&[]);
        assert!(pass(&coordinator, &listing("P", 1), &listing("P", 1), &before).0);
        let (complete, next) = pass(&coordinator, &listing("Q", 2), &listing("R", 3), here);
        assert!(!complete);
        assert_eq!(coordinator.snapshot().last_error, None);
        next
    };
    let follows = next(&here(7, &[]));
    assert!(follows.reviews.is_empty(), "{:?}", follows.reviews);
    assert!(
        matches!(follows.actions.as_slice(), [SyncAction::MoveLocal { from, to, .. }]
            if from.ends_with("Q") && to.ends_with("R")),
        "{:?}",
        follows.actions
    );
    // A file that somebody added here moves along and is uploaded there.
    let follows = next(&here(7, &[("Q/mine.txt", "2")]));
    assert!(follows.reviews.is_empty(), "{:?}", follows.reviews);
    assert!(
        matches!(follows.actions.as_slice(), [
            SyncAction::MoveLocal { .. },
            SyncAction::UploadNew { relative_path, .. },
        ] if relative_path.ends_with("R/mine.txt")),
        "{:?}",
        follows.actions
    );
}

/// Adoption at the start of a pass must keep the same safety rules.
#[test]
fn adopting_equal_files_never_loses_or_transfers_one() {
    let bodies = [None, Some("1"), Some("2")];
    for synced_before in &listings() {
        let prior = listing(*synced_before, None, 1);
        for now in &listings() {
            let listed = listing(*now, Some((synced_before, &prior)), 2);
            for (a, b) in bodies
                .iter()
                .flat_map(|a| bodies.iter().map(move |b| (*a, *b)))
            {
                let files = [("a", a), ("b", b)];
                let files = files
                    .iter()
                    .filter_map(|(name, body)| Some((*name, (*body)?)))
                    .collect::<Vec<_>>();
                let coordinator = location(&prior);
                let next = next_plan(&coordinator, &listed, &local(&files));
                let baseline = coordinator.snapshot().baseline;
                let case = format!("prior {prior:?}\nlisted {listed:?}\nhere {files:?}\nbaseline {baseline:?}\nnext {next:?}");
                let is_here = |row: &RemoteEntry| {
                    files.contains(&(row.name.as_str(), row.content_hash.as_deref().unwrap()))
                };
                for row in listed.iter().filter(|row| is_here(row)) {
                    assert_eq!(baseline.get(&row.id), Some(&synced(row).1), "{case}");
                    let touched = next.actions.iter().any(|a| a.item().ends_with(&row.name));
                    assert!(!touched, "{case}");
                }
                for row in prior.iter().filter(|row| !baseline.contains_key(&row.id)) {
                    let replaced = baseline
                        .values()
                        .any(|entry| entry.relative_path.ends_with(&row.name));
                    let both_gone = !listed.iter().any(|now| now.id == row.id) && !is_here(row);
                    assert!(replaced || both_gone, "{case}");
                }
            }
        }
    }
}

type File = Option<(&'static str, &'static str)>;

/// Every state two files can have in one listing: absent, or one of two names
/// with one of two bodies.
fn listings() -> Vec<[File; 2]> {
    let mut states: Vec<File> = vec![None];
    for name in ["a", "b"] {
        states.extend(["1", "2"].map(|body| Some((name, body))));
    }
    let pairs = states.iter().flat_map(|x| states.iter().map(|y| [*x, *y]));
    pairs
        .filter(|[x, y]| x.is_none() || x.map(|file| file.0) != y.map(|file| file.0))
        .collect()
}

fn listing(
    files: [File; 2],
    before: Option<(&[File; 2], &[RemoteEntry])>,
    revision: i64,
) -> Vec<RemoteEntry> {
    let ids = ["x", "y"];
    let rows = files.iter().enumerate().filter_map(|(at, file)| {
        let (name, body) = (*file)?;
        let same = before
            .filter(|(files, _)| files[at] == *file)
            .and_then(|(_, rows)| rows.iter().find(|row| row.id == ids[at]));
        Some(remote(
            ids[at],
            name,
            body,
            same.map_or(revision, |row| row.revision),
        ))
    });
    rows.collect()
}

/// Over 44,000 combinations of what was synced before, what the pass planned
/// from, what Drive holds at its end, and what is on this computer.
#[test]
fn no_combination_of_two_files_records_or_loses_anything_it_should_not() {
    let all = listings();
    let bodies = [None, Some("1"), Some("2")];
    for synced_before in &all {
        let prior = listing(*synced_before, None, 1);
        for planned_files in &all {
            let planned = listing(*planned_files, Some((synced_before, &prior)), 2);
            for current_files in &all {
                let current = listing(*current_files, Some((planned_files, &planned)), 3);
                for (a, b) in bodies
                    .iter()
                    .flat_map(|a| bodies.iter().map(move |b| (*a, *b)))
                {
                    check(&prior, &planned, &current, a, b);
                }
            }
        }
    }
}

fn check(
    prior: &[RemoteEntry],
    planned: &[RemoteEntry],
    current: &[RemoteEntry],
    a: Option<&str>,
    b: Option<&str>,
) {
    let files = [("a", a), ("b", b)];
    let files = files
        .iter()
        .filter_map(|(name, body)| Some((*name, (*body)?)))
        .collect::<Vec<_>>();
    let here = files.iter().copied().collect::<BTreeMap<_, _>>();
    let coordinator = location(prior);
    let (complete, next) = pass(&coordinator, planned, current, &local(&files));
    let baseline = coordinator.snapshot().baseline;
    let case = format!("prior {prior:?}\nplanned {planned:?}\ncurrent {current:?}\nhere {here:?}\nbaseline {baseline:?}\nnext {next:?}");
    let is_here =
        |row: &RemoteEntry| here.get(row.name.as_str()) == row.content_hash.as_deref().as_ref();

    // Complete means equal, and nothing else does.
    let equal = current.len() == here.len() && current.iter().all(is_here);
    assert_eq!(complete, equal, "{case}");
    if complete {
        assert_eq!(baseline, current.iter().map(synced).collect(), "{case}");
    }
    // Every entry was compared equal in this pass, or is the earlier one.
    let compared = planned.iter().chain(current).filter(|row| is_here(row));
    let compared = compared.map(synced).collect::<Vec<_>>();
    let earlier = prior.iter().map(synced).collect::<Vec<_>>();
    for (id, entry) in &baseline {
        let entry = (id.clone(), entry.clone());
        assert!(
            compared.contains(&entry) || earlier.contains(&entry),
            "{case}"
        );
    }
    for (id, entry) in &baseline {
        let here = here.contains_key(entry.relative_path.to_str().unwrap());
        assert!(here || current.iter().any(|row| row.id == *id), "{case}");
    }
    // One name belongs to one file.
    let names = baseline.values().map(|entry| &entry.relative_path);
    assert_eq!(
        names.collect::<std::collections::BTreeSet<_>>().len(),
        baseline.len(),
        "{case}"
    );
    // An earlier entry leaves only for another file now synced under its name,
    // or when the file is gone on both sides.
    for (id, entry) in earlier.iter().filter(|_| !complete) {
        let replaced = baseline
            .values()
            .any(|now| now.relative_path == entry.relative_path);
        let gone = !current.iter().any(|row| row.id == *id)
            && !here.contains_key(entry.relative_path.to_str().unwrap());
        assert!(baseline.contains_key(id) || replaced || gone, "{case}");
    }

    let touches = |name: &str| {
        next.actions
            .iter()
            .any(|action| action.item().ends_with(name))
    };
    // What is equal on both sides is not transferred again.
    for row in current.iter().filter(|row| is_here(row)) {
        assert!(!touches(&row.name), "{case}");
    }
    let uploads_new = |name: &str| {
        next.actions.iter().any(|action| {
            matches!(action, SyncAction::UploadNew { relative_path, .. } if relative_path.ends_with(name))
        })
    };
    // A file that Drive had and somebody trashed there is not sent back, except
    // as a second file beside the one that is known under another name.
    for row in prior.iter().chain(planned).filter(|row| is_here(row)) {
        let gone = !current
            .iter()
            .any(|now| now.id == row.id || now.name == row.name);
        let known_elsewhere = baseline
            .get(&row.id)
            .is_some_and(|entry| !entry.relative_path.ends_with(&row.name));
        if gone && !known_elsewhere {
            assert!(!uploads_new(&row.name), "{case}");
        }
    }
    // A synced file that was deleted here is not fetched back.
    for row in prior.iter().filter(|row| current.contains(row)) {
        if here.is_empty() {
            assert!(!touches(&row.name), "{case}");
        }
    }
}

/// A folder that a person moved during the pass is a change like any other. A
/// location without its own folder is not.
#[test]
fn only_what_is_missing_inside_the_location_is_a_change() {
    let missing = || DesktopError::Io(std::io::Error::from(std::io::ErrorKind::NotFound));
    let root = tempfile::tempdir().unwrap();
    for (folder, a_change) in [("", true), ("moved away", false)] {
        let mut state = location(&[]).snapshot();
        state.pair.as_mut().unwrap().local_root = root.path().join(folder);
        let mut run = MirrorCoordinator::new(state).begin_run().unwrap();
        assert_eq!(
            run.record_refused_item(&missing(), &[], Utc::now()),
            a_change
        );
        assert_eq!(run.state().last_error, None);
    }
}

/// Another program holds a file of the app for a moment. Only when that lasts,
/// somebody has to do something.
#[test]
fn a_list_of_uploads_that_cannot_be_read_is_told_only_when_that_lasts() {
    let coordinator = location(&[]);
    for told in [false, true] {
        let locked = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let error = DesktopError::AppDataNotSaved(locked);
        let mut run = coordinator.begin_run().unwrap();
        assert!(run.record_refused_item(&error, &[], Utc::now()));
        let state = run.state().clone();
        assert!(state.work_left);
        assert_eq!(state.activity.is_empty(), !told);
        let text = state.last_error.clone().unwrap_or_default();
        assert_eq!(
            text.ends_with("Until then this location does not sync."),
            told
        );
        assert!(told || text.is_empty());
        run.finish_state(state);
    }
}

/// Somebody works in the location while it is read. The next pass reads it again, and
/// nobody has to do anything. Only when that does not end the person hears of it, once.
#[test]
fn a_disturbed_reading_is_told_only_when_it_lasts() {
    let row = remote("a", "a", "same", 1);
    let here = local(&[("a", "same")]);
    let coordinator = location(&[]);
    let root = tempfile::tempdir().unwrap();
    let mut state = coordinator.snapshot();
    state.pair.as_mut().unwrap().local_root = root.path().to_path_buf();
    let coordinator = MirrorCoordinator::new(state);
    let pass = |disturbed: Option<usize>| {
        let mut run = coordinator.begin_run().unwrap();
        let listing = std::slice::from_ref(&row);
        if let Some(number) = disturbed {
            let error = went_away(&format!("build/{number}.tmp"));
            assert!(run.record_refused_item(&error, &[], Utc::now()));
        } else {
            run.plan(listing, &here, Utc::now()).unwrap();
            assert!(run
                .finish_pass(listing, listing, &here, Utc::now())
                .unwrap());
        }
        let shown = run.selected_pair_id().unwrap();
        let state = run.finalize_all_roots_state(&shown).unwrap();
        run.finish_state(state);
    };
    for _ in 0..2 {
        for number in 1..=4 {
            pass(Some(number));
            let state = coordinator.snapshot();
            assert_eq!(state.last_error, None, "{number}");
            assert_eq!(state.activity.len(), 0, "{number}");
            assert_eq!(coordinator.status(true), SyncStatus::Syncing);
            assert!(!coordinator.should_notify(true));
        }
        // It is quiet for once, and what was before does not count any more.
        pass(None);
        assert_eq!(coordinator.status(true), SyncStatus::Synced);
    }
    let told = coordinator.snapshot().activity.len();
    for number in 1..=7 {
        pass(Some(number));
    }
    let state = coordinator.snapshot();
    let error = state.last_error.expect("it lasts");
    assert!(error.contains("\u{201c}build/7.tmp\u{201d}"), "{error}");
    assert_eq!(state.activity.len(), told + 1, "history tells it once");
    pass(None);
    assert_eq!(coordinator.snapshot().last_error, None);
}

fn went_away(item: &str) -> DesktopError {
    let not_found = std::io::Error::from(std::io::ErrorKind::NotFound);
    DesktopError::Io(not_found).while_reading(Path::new(item))
}
