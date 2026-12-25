use super::*;

#[test]
fn disconnect_advances_through_every_location_marker() {
    let mut second = pair();
    second.workspace_id = "workspace-two".to_string();
    second.local_root = PathBuf::from("D:/Drive");
    let mut intent =
        DisconnectCleanupIntent::for_disconnect_pairs(vec![second, pair()], vec![]).unwrap();
    assert_eq!(intent.markers().count(), 2);
    intent.confirm_remote_retirement();
    intent.acknowledge_marker();
    assert_eq!(intent.markers().count(), 1);
    intent.acknowledge_marker();
    assert!(intent.is_complete());
}

/// Only for the folders that the app made below it, and nothing new in the saved
/// text when there is no such folder.
#[test]
fn a_cleanup_remembers_the_folder_that_the_person_chose() {
    let mut below = pair();
    below.local_root = PathBuf::from("C:/Drive/My files");
    let mut beside = pair();
    beside.local_root = PathBuf::from("D:/Other");
    let intent = DisconnectCleanupIntent::for_disconnect_pairs(vec![below, beside], vec![]);
    let intent = intent.unwrap();
    let as_before = serde_json::to_string(&intent).unwrap();
    assert!(!as_before.contains("base"), "{as_before}");
    let read: DisconnectCleanupIntent = serde_json::from_str(&as_before).unwrap();
    assert_eq!(read, intent);

    let mut state = DesktopState {
        sync_root_base: Some("C:/Drive".into()),
        ..DesktopState::default()
    };
    state.begin_disconnect_cleanup(intent).unwrap();
    let state = state.into_disconnected(Utc::now());
    let saved = serde_json::to_string(&state).unwrap();
    let state: DesktopState = serde_json::from_str(&saved).unwrap();
    let cleanup = state.pending_disconnect_cleanup().unwrap();
    let bases = cleanup.markers().map(|marker| marker.base.as_deref());
    assert_eq!(
        bases.collect::<Vec<_>>(),
        [Some(Path::new("C:/Drive")), None]
    );
}
