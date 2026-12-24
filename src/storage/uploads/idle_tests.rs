use super::{UploadAdmissionPolicy, UploadSessionCreate};
use crate::{
    auth::{Actor, AuthMode, DriveCredential},
    error::ApiError,
    storage::Storage,
};

#[test]
fn idle_uploads_end_only_where_the_token_works_and_when_that_makes_room() {
    let temp = tempfile::tempdir().unwrap();
    let storage = Storage::open(temp.path().join("drive.db")).unwrap();
    storage.migrate().unwrap();
    let workspace = |name: &str| {
        let created = storage.create_workspace(name, "owner@example.test");
        created.unwrap().0.id
    };
    let (here, there) = (workspace("Here"), workspace("There"));
    let upload = |workspace_id: &str, actor_email: &str| {
        let session = storage.create_upload_session(
            UploadSessionCreate {
                workspace_id,
                actor_email,
                parent_id: None,
                name: "cut-off.bin",
                total_size: Some(3),
                path: None,
                duplicate_policy: "keep_both",
            },
            UploadAdmissionPolicy::default(),
        );
        session.unwrap().id
    };
    let elsewhere = upload(&there, "owner@example.test");
    let first = upload(&here, "owner@example.test");
    let second = upload(&here, "owner@example.test");
    upload(&here, "colleague@example.test");

    let (elsewhere, first, second) = (&*elsewhere, &*first, &*second);

    let account = Actor {
        email: "owner@example.test".to_string(),
        is_admin: false,
        auth_mode: AuthMode::LocalAccount,
        allowed_workspace_ids: None,
    };
    let token = |workspace_id: &str| Actor {
        auth_mode: AuthMode::AppToken,
        allowed_workspace_ids: Some([workspace_id.to_string()].into()),
        ..account.clone()
    };
    let limit = UploadAdmissionPolicy::default();
    let ending_for = |size, policy, actor: &Actor| {
        let ids = storage.idle_uploads_in_the_way(&here, size, 0, policy, actor);
        ids.unwrap()
    };
    let ending = |policy, actor: &Actor| ending_for(3, policy, actor);

    // There is room, so nothing ends.
    assert!(ending(limit, &account).is_empty());
    // As many as needed, here first, then the longest idle one.
    let three = UploadAdmissionPolicy {
        max_actor_sessions: 3,
        ..limit
    };
    let one = UploadAdmissionPolicy {
        max_actor_sessions: 1,
        ..limit
    };
    let nine_bytes = UploadAdmissionPolicy {
        max_actor_reserved_bytes: 9,
        ..limit
    };
    assert_eq!(ending(three, &account), [first]);
    assert_eq!(ending(nine_bytes, &account), [first]);
    assert_eq!(ending(one, &account), [first, second, elsewhere]);
    // A token for one workspace ends nothing in another one.
    assert_eq!(ending(three, &token(&there)), [elsewhere]);
    assert!(ending(one, &token(&here)).is_empty());
    // Where the uploads of somebody else take the room, nothing ends in vain.
    let two_here = UploadAdmissionPolicy {
        max_workspace_sessions: 2,
        ..limit
    };
    let one_here = UploadAdmissionPolicy {
        max_workspace_sessions: 1,
        ..limit
    };
    assert_eq!(ending(two_here, &account), [first, second]);
    assert!(ending(one_here, &account).is_empty());
    // Nor where the storage limit of the workspace refuses the upload anyway.
    let policy = serde_json::from_value(serde_json::json!({"quota_bytes": 10}));
    let operator = DriveCredential::Operator;
    let admin = Actor {
        is_admin: true,
        auth_mode: AuthMode::Operator,
        ..account.clone()
    };
    let changed = storage.update_workspace_policy(&here, policy.unwrap(), &admin, &operator);
    changed.unwrap();
    assert_eq!(ending_for(4, three, &account), [first]);
    assert_eq!(ending_for(5, three, &account), [first, second]);
    assert!(ending_for(8, three, &account).is_empty());

    // To find out changes nothing, and a revoked token ends nothing either.
    let open = |id: &str| !storage.get_upload_session(id).unwrap().unwrap().canceled;
    let revoked = DriveCredential::AppToken("revoked".to_string());
    let refused = storage.reap_idle_upload_in_the_way(first, 0, &account, &revoked);
    assert!(matches!(refused, Err(ApiError::Unauthenticated)));
    assert!(open(first) && open(second) && open(elsewhere));
    let ended = storage.reap_idle_upload_in_the_way(first, 0, &account, &operator);
    assert!(ended.unwrap().is_some() && !open(first));
}
