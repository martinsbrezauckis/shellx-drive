use std::time::Duration;

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

use crate::{
    config::{Config, PublicOrigin},
    model::{CreateFileRequest, FileKind},
    routes::sync_roots,
};

use super::*;

const OPERATOR: &str = "system@local";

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

async fn free_places(state: &AppState) -> usize {
    let mut held = Vec::new();
    while let Ok(permit) =
        tokio::time::timeout(Duration::from_millis(50), state.sync_response(OPERATOR)).await
    {
        held.push(permit.unwrap());
    }
    held.len()
}

#[tokio::test]
async fn sync_listings_keep_their_place_until_they_are_delivered() {
    let data = tempfile::tempdir().unwrap();
    let state = test_state(data.path().to_path_buf());
    let (workspace, _, _) = state.storage.create_workspace("Sync", OPERATOR).unwrap();
    let hash = blob::put_blob(data.path(), b"synced text").unwrap();
    let (file, _) = state
        .storage
        .create_file(
            CreateFileRequest {
                workspace_id: workspace.id.clone(),
                parent_id: None,
                name: "notes.txt".to_string(),
                kind: FileKind::File,
                content: Some("synced text".to_string()),
                path: None,
            },
            Some(hash),
        )
        .unwrap();
    let router = super::router()
        .merge(sync_roots::router())
        .with_state(state.clone());
    let get = |uri: String| {
        let request = Request::get(uri)
            .header(header::AUTHORIZATION, "Bearer test-token")
            .body(Body::empty())
            .unwrap();
        router.clone().oneshot(request)
    };
    let json = |body: Body| async move {
        let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    };
    let roots = json(get("/sync/roots".to_string()).await.unwrap().into_body()).await;
    let root = roots["roots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|root| root["workspace_id"] == workspace.id)
        .unwrap();
    let all = free_places(&state).await;

    for (uri, listing) in [
        (
            format!(
                "/sync/roots/{}/manifest?access_generation={}",
                root["id"].as_str().unwrap(),
                root["access_generation"]
            ),
            "files",
        ),
        ("/sync/mobile/offline".to_string(), "files"),
        (format!("/sync/files/{}/chunks", file.id), "chunks"),
    ] {
        let unread = get(uri.clone()).await.unwrap();
        assert_eq!(unread.status(), StatusCode::OK, "{uri}");
        assert_eq!(free_places(&state).await, all - 1, "{uri} while unread");
        let body = json(unread.into_body()).await;
        assert!(body[listing].is_array(), "{uri}: {body}");
        assert_eq!(free_places(&state).await, all, "{uri} after delivery");
    }
}
