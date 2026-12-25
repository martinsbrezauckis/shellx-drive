use std::sync::Arc;

use shellx_drive_desktop_core::{
    DesktopState, FakeCredentialStore, PairMarker, ReviewItem, ReviewKind, StateStore,
};

use super::*;
#[cfg(unix)]
use crate::application::unix_sync::story_tests::system;
#[cfg(windows)]
use crate::application::windows::story_tests::system;
use crate::application::{
    review::prepare_review_confirmation_for_pair, runtime::tests::TestPlatform,
};

/// A location with one question. Nobody is signed in.
struct Asked {
    folder: tempfile::TempDir,
    pair: SyncPair,
    runtime: Arc<Runtime>,
    manager: ConnectionManager,
}

fn runtime(store: StateStore, state: DesktopState) -> CoreResult<Runtime> {
    let platform = TestPlatform(FakeCredentialStore::default());
    Ok(Runtime::from_loaded_state(Box::new(platform), store, state))
}

fn asked(kind: ReviewKind, path: &str, action: ReviewAction) -> Asked {
    let folder = tempfile::tempdir().unwrap();
    let local_root = folder.path().join("Drive");
    std::fs::create_dir(&local_root).unwrap();
    let pair = SyncPair {
        server_url: "https://drive.example.test".to_string(),
        account_email: "person@example.test".to_string(),
        workspace_id: "workspace".to_string(),
        workspace_name: "Shared work".to_string(),
        remote_root_id: None,
        remote_root_name: None,
        local_root_identity: Some(system::identity_of(&local_root)),
        local_root,
    };
    system::mark(&pair.local_root, &PairMarker::from(&pair));
    std::fs::write(pair.local_root.join("mine"), "mine").unwrap();
    let state = DesktopState {
        pair: Some(pair.clone()),
        reviews: vec![ReviewItem {
            id: "question".to_string(),
            kind,
            relative_path: path.into(),
            descendant_count: 0,
            is_directory: path.is_empty(),
            summary: "A question.".to_string(),
            actions: vec![action],
        }],
        ..DesktopState::default()
    };
    let store = StateStore::new(folder.path().join("app").join("state.json"));
    store.save(&state).unwrap();
    let shared = Arc::new(runtime(store, state).unwrap());
    let manager = ConnectionManager::load(shared.clone(), runtime).unwrap();
    Asked {
        folder,
        pair,
        runtime: shared,
        manager,
    }
}

impl Asked {
    async fn answer(
        &self,
        action: ReviewAction,
        refresh: impl std::future::Future<Output = CoreResult<()>>,
    ) -> Result<CoreResult<()>, String> {
        let id = sync_pair_id(&self.pair);
        let confirmed =
            prepare_review_confirmation_for_pair(&self.runtime, id, "question".into(), action);
        let confirmed = confirmed.unwrap().confirmation_id;
        let (runtime, manager) = (&self.runtime, &self.manager);
        answer_review(runtime, manager, "question", action, &confirmed, refresh).await
    }
}

fn is_below(folder: &Path, name: &str) -> bool {
    let mut inside = std::fs::read_dir(folder).unwrap().flatten();
    inside.any(|entry| match entry.path() {
        folder if folder.is_dir() => is_below(&folder, name),
        _ => entry.file_name() == name,
    })
}

/// Whose access has ended may be signed out as well, or without a network.
#[tokio::test]
async fn a_folder_without_access_goes_without_a_word_to_drive() {
    let action = ReviewAction::RemoveLocalCopy;
    let it = asked(ReviewKind::AccessRemoved, "", action);
    let refresh = async { panic!("Drive was asked") };
    it.answer(action, refresh).await.unwrap().unwrap();
    assert!(!it.pair.local_root.exists());
    let state = it.runtime.coordinator.snapshot();
    assert_eq!((state.pair, state.reviews), (None, Vec::new()));
    assert_eq!(state.activity.len(), 1);
    assert!(is_below(it.folder.path(), "mine"));
}

/// The app was stopped after it had moved the folder and before it could save that, or
/// the person has deleted the folder.
#[tokio::test]
async fn a_folder_without_access_that_is_gone_still_ends_its_location() {
    let action = ReviewAction::RemoveLocalCopy;
    let it = asked(ReviewKind::AccessRemoved, "", action);
    std::fs::rename(&it.pair.local_root, it.folder.path().join("elsewhere")).unwrap();
    // Until then it is no error, so that the question can be seen.
    let folders = it.manager.validate_connection_folders(&it.runtime).await;
    folders.expect("nothing to sync and nothing to look for");
    let run = it.runtime.coordinator.begin_run().unwrap();
    assert_eq!(run.cycle_pair_ids().unwrap(), [] as [String; 0]);
    drop(run);
    let refresh = async { panic!("Drive was asked") };
    it.answer(action, refresh).await.unwrap().unwrap();
    let state = it.runtime.store.load().unwrap();
    assert_eq!((state.pair, state.reviews), (None, Vec::new()));
    assert_eq!(state.activity.len(), 1);
    let told = &state.activity[0].result;
    assert!(told.contains("nothing was deleted") && !told.contains("recovery"));
    let left = std::fs::read_dir(it.folder.path()).unwrap().flatten();
    let mut left = left.map(|entry| entry.file_name()).collect::<Vec<_>>();
    left.sort();
    assert_eq!(left, ["app", "elsewhere"]);
}

/// Somebody else's folder has the path now.
#[tokio::test]
async fn another_folder_at_the_path_is_left_alone() {
    let action = ReviewAction::RemoveLocalCopy;
    let it = asked(ReviewKind::AccessRemoved, "", action);
    std::fs::rename(&it.pair.local_root, it.folder.path().join("elsewhere")).unwrap();
    std::fs::create_dir(&it.pair.local_root).unwrap();
    std::fs::write(it.pair.local_root.join("theirs"), "theirs").unwrap();
    let refresh = async { panic!("Drive was asked") };
    it.answer(action, refresh).await.unwrap_err();
    assert!(it.pair.local_root.join("theirs").exists());
    assert!(it.runtime.coordinator.snapshot().pair.is_some());
}

/// It can take hours, and the schedule may begin the next pass at any moment.
#[tokio::test]
async fn an_answer_does_not_wait_until_a_large_upload_is_complete() {
    const A_MOMENT: std::time::Duration = std::time::Duration::from_millis(5);
    let action = ReviewAction::RemoveLocalCopy;
    let it = asked(ReviewKind::AccessRemoved, "", action);
    let _another_server = it.manager.acquire_sync_permit().await.unwrap();
    let permit = it.manager.acquire_sync_permit_for(&it.runtime).await;
    let coordinator = it.runtime.coordinator.clone();
    let first = coordinator.begin_run().unwrap();
    let passes = std::thread::spawn(move || {
        let is_stopped = |run: SyncRun| {
            (0..2_000).any(|_| {
                std::thread::sleep(A_MOMENT);
                run.ensure_not_cancelled().is_err()
            })
        };
        let first = is_stopped(first);
        let next = (0..2_000).find_map(|_| {
            std::thread::sleep(A_MOMENT);
            coordinator.begin_run().ok()
        });
        drop(permit);
        (first, is_stopped(next.unwrap()))
    });
    let refresh = async { panic!("Drive was asked") };
    it.answer(action, refresh).await.unwrap().unwrap();
    assert_eq!(passes.join().unwrap(), (true, true));
    assert!(it.runtime.coordinator.snapshot().pair.is_none());
}

#[tokio::test]
async fn an_answer_for_drive_waits_for_the_next_sign_in() {
    let action = ReviewAction::DeleteFromDrive;
    let it = asked(ReviewKind::LocalDeletion, "gone", action);
    let refresh = async { Err(DesktopError::NeedsReconnect) };
    let answered = it.answer(action, refresh).await.unwrap();
    assert!(matches!(answered, Err(DesktopError::NeedsReconnect)));
    let state = it.runtime.coordinator.snapshot();
    assert_eq!(state.reviews.len(), 1);
    assert!(state.activity.is_empty());
}
