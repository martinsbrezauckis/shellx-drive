use std::time::Duration as StdDuration;

use axum::{body::to_bytes, http::HeaderValue};

use crate::{
    auth::{Actor, AuthMode, DriveCredential},
    config::{Config, PublicOrigin},
    model::{AgentPermission, CreateFileRequest},
};

use super::*;

fn test_state(data_dir: std::path::PathBuf) -> AppState {
    AppState::open(Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        data_dir,
        token: "test-token".to_string(),
        bootstrap_token: None,
        e2e_enabled: true,
        email_transport: "capture".to_string(),
        email_from: "ShellX Drive <noreply@example.test>".to_string(),
        public_origin: PublicOrigin::parse("http://127.0.0.1").unwrap(),
        email_smtp_host_source: "not_configured".to_string(),
        email_smtp_port: None,
        email_smtp_user_source: "not_configured".to_string(),
        maintenance_token_source: "not_configured".to_string(),
        maintenance_sudo_source: "not_configured".to_string(),
        local_session_ttl_seconds: 2_592_000,
        office_provider_name: "Office editor".to_string(),
        office_provider_url: None,
        office_session_ttl_seconds: 900,
        hosted_mode: false,
        hosted_billing_provider: "none".to_string(),
        hosted_public_rate_limit_per_minute: 60,
        backup_max_archive_bytes: 9 * 1024 * 1024 * 1024 * 1024,
        secure_cookies: false,
        trust_proxy_headers: false,
        update_repo: None,
    })
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn unread_agent_tree_keeps_its_admission_until_delivery_ends() {
    let data = tempfile::tempdir().unwrap();
    let state = test_state(data.path().to_path_buf());
    let (workspace, _, _) = state
        .storage
        .create_workspace("Agent tree", "owner@example.test")
        .unwrap();
    let (root, _) = state
        .storage
        .create_file(
            CreateFileRequest {
                workspace_id: workspace.id.clone(),
                parent_id: None,
                name: "granted".to_string(),
                kind: FileKind::Folder,
                content: None,
                path: None,
            },
            None,
        )
        .unwrap();
    let token = format!("{AGENT_TOKEN_PREFIX}tree-delivery-fixture");
    let (access, _) = state
        .storage
        .create_agent_access(
            "tree-reader",
            &workspace.id,
            &root.id,
            AgentPermission::View,
            &token_hash(&token),
            &(Utc::now() + Duration::hours(1)).to_rfc3339(),
            &Actor {
                email: "system@local".to_string(),
                is_admin: true,
                auth_mode: AuthMode::Operator,
                allowed_workspace_ids: None,
            },
            &DriveCredential::Operator,
        )
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    let read_tree = || {
        agent_tree(
            State(state.clone()),
            headers.clone(),
            Path(access.grant_id.clone()),
        )
    };
    let planning = format!("agent:{}", access.token_id);

    let unread = read_tree().await.unwrap().into_response();
    assert_eq!(unread.status(), StatusCode::OK);
    let second = state.try_metadata_planning(&planning).unwrap();
    assert!(
        matches!(
            state.try_metadata_planning(&planning),
            Err(ApiError::TooManyRequests)
        ),
        "an unread tree response must keep its planning permit"
    );
    // The body shares the per-agent stream limit with file downloads.
    let mut streams = Vec::new();
    while let Ok(permit) = state.try_authenticated_body_stream(&access.principal_id) {
        streams.push(permit);
    }
    assert_eq!(streams.len(), 15);

    tokio::task::yield_now().await;
    tokio::time::advance(StdDuration::from_secs(10 * 60 + 1)).await;
    tokio::task::yield_now().await;
    assert!(state.try_metadata_planning(&planning).is_ok());
    assert!(state
        .try_authenticated_body_stream(&access.principal_id)
        .is_ok());
    drop((unread, second, streams));

    let delivered = read_tree().await.unwrap().into_response();
    assert_eq!(
        delivered.headers()[header::CONTENT_TYPE],
        "application/json"
    );
    let body = to_bytes(delivered.into_body(), 1024 * 1024).await.unwrap();
    let tree: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(tree["grant"]["grant_id"], access.grant_id);
    assert_eq!(tree["files"][0]["id"], root.id);
}
