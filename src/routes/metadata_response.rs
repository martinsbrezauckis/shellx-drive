//! Admission and bounded delivery for bulk authenticated metadata JSON.

use std::{
    io::{self, Write},
    time::Duration,
};

use axum::{
    body::Body,
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
};
use serde::Serialize;

use crate::{
    error::{ApiError, ApiResult},
    routes::blob_response::guard_bounded_bytes_response_with_total_deadline,
    server::{AppState, PartitionedPermit, SyncResponsePermit},
};

const MAX_METADATA_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
// A valid 10,000-node tree with 4 MiB of projected paths can exceed the
// ordinary limit after JSON escaping. Preserve that bounded tree contract.
pub(crate) const MAX_TREE_METADATA_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

struct LimitedJson {
    bytes: Vec<u8>,
    exceeded: bool,
    limit: usize,
}

impl Write for LimitedJson {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            self.exceeded = true;
            return Err(io::Error::other("metadata response byte limit exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_limited<T: Serialize>(value: &T, limit: usize) -> ApiResult<Vec<u8>> {
    let mut writer = LimitedJson {
        bytes: Vec::new(),
        exceeded: false,
        limit,
    };
    if let Err(error) = serde_json::to_writer(&mut writer, value) {
        if writer.exceeded {
            return Err(ApiError::PayloadTooLarge(format!(
                "metadata response exceeds {limit} bytes"
            )));
        }
        return Err(ApiError::Io(io::Error::other(error)));
    }
    Ok(writer.bytes)
}

pub(crate) fn guarded_metadata_json_with_permit<T: Serialize>(
    state: &AppState,
    actor_email: &str,
    planning_permit: PartitionedPermit,
    value: impl FnOnce() -> T,
    terminal_authorization: impl FnOnce() -> ApiResult<()>,
) -> ApiResult<Response> {
    guarded_metadata_json_with_limit_and_permit(
        state,
        actor_email,
        planning_permit,
        MAX_METADATA_RESPONSE_BYTES,
        value,
        terminal_authorization,
    )
}

pub(crate) fn guarded_metadata_json_with_limit_and_permit<T: Serialize>(
    state: &AppState,
    actor_email: &str,
    planning_permit: PartitionedPermit,
    max_encoded_bytes: usize,
    value: impl FnOnce() -> T,
    terminal_authorization: impl FnOnce() -> ApiResult<()>,
) -> ApiResult<Response> {
    let stream_permit = state.try_authenticated_body_stream(actor_email)?;
    guarded_metadata_json(
        (planning_permit, stream_permit),
        max_encoded_bytes,
        value,
        terminal_authorization,
    )
}

/// Sync listings hold the place they waited for, see [`AppState::sync_response`].
pub(crate) fn guarded_sync_json<T: Serialize>(
    permit: SyncResponsePermit,
    value: impl FnOnce() -> T,
    terminal_authorization: impl FnOnce() -> ApiResult<()>,
) -> ApiResult<Response> {
    guarded_metadata_json(
        permit,
        MAX_METADATA_RESPONSE_BYTES,
        value,
        terminal_authorization,
    )
}

fn guarded_metadata_json<G: Send + 'static, T: Serialize>(
    guard: G,
    max_encoded_bytes: usize,
    value: impl FnOnce() -> T,
    terminal_authorization: impl FnOnce() -> ApiResult<()>,
) -> ApiResult<Response> {
    let encoded = encode_limited(&value(), max_encoded_bytes)?;
    terminal_authorization()?;
    let mut response = Body::empty().into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&encoded.len().to_string())
            .map_err(|error| ApiError::Io(io::Error::other(error)))?,
    );
    Ok(guard_bounded_bytes_response_with_total_deadline(
        response,
        encoded,
        guard,
        Duration::from_secs(10 * 60),
    ))
}

#[cfg(test)]
mod tests {
    use axum::{body::to_bytes, http::header};

    use crate::{
        auth::{Actor, AuthMode, DriveCredential},
        config::{Config, PublicOrigin},
        model::{CreateFileRequest, DriveFile, FileKind},
        routes::metadata_publication::revalidate_file_metadata_publication,
        storage::Storage,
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

    #[test]
    fn exact_limit_serializes_and_oversize_fails_without_partial_json() {
        assert_eq!(encode_limited(&"ok", 4).unwrap(), br#""ok""#);
        assert!(matches!(
            encode_limited(&"oversize", 4),
            Err(ApiError::PayloadTooLarge(_))
        ));
    }

    #[tokio::test]
    async fn ordinary_json_delivers_and_oversize_releases_admission() {
        let data = tempfile::tempdir().unwrap();
        let state = test_state(data.path().to_path_buf());
        let actor = "metadata@example.test";
        let response = guarded_metadata_json_with_permit(
            &state,
            actor,
            state.try_metadata_planning(actor).unwrap(),
            || serde_json::json!({ "files": ["ordinary"] }),
            || Ok(()),
        )
        .unwrap();
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "22");
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], br#"{"files":["ordinary"]}"#);

        let rejected = guarded_metadata_json_with_permit(
            &state,
            actor,
            state.try_metadata_planning(actor).unwrap(),
            || "x".repeat(MAX_METADATA_RESPONSE_BYTES),
            || Ok(()),
        );
        assert!(matches!(rejected, Err(ApiError::PayloadTooLarge(_))));
        let _first = state.try_metadata_planning(actor).unwrap();
        let _second = state.try_metadata_planning(actor).unwrap();
    }

    #[tokio::test]
    async fn slow_or_abandoned_reader_cannot_keep_unbounded_response_admission() {
        let data = tempfile::tempdir().unwrap();
        let state = test_state(data.path().to_path_buf());
        let actor = "slow@example.test";
        let response = guarded_metadata_json_with_permit(
            &state,
            actor,
            state.try_metadata_planning(actor).unwrap(),
            || "x".repeat(1024 * 1024),
            || Ok(()),
        )
        .unwrap();
        let _other = state.try_metadata_planning(actor).unwrap();
        tokio::task::yield_now().await;
        assert!(matches!(
            state.try_metadata_planning(actor),
            Err(ApiError::TooManyRequests)
        ));
        drop(response);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if state.try_metadata_planning(actor).is_ok() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn retained_response_runs_terminal_authorization_after_encoding() {
        let data = tempfile::tempdir().unwrap();
        let state = test_state(data.path().to_path_buf());
        let actor = "terminal@example.test";
        let encoded = std::cell::Cell::new(false);
        let permit = state.try_metadata_planning(actor).unwrap();
        let result = guarded_metadata_json_with_permit(
            &state,
            actor,
            permit,
            || {
                encoded.set(true);
                serde_json::json!({ "files": ["secret"] })
            },
            || {
                assert!(encoded.get());
                Err(ApiError::Forbidden)
            },
        );
        assert!(matches!(result, Err(ApiError::Forbidden)));
        let _first = state.try_metadata_planning(actor).unwrap();
        let _second = state.try_metadata_planning(actor).unwrap();
    }

    #[derive(Clone, Copy)]
    enum DuringEncoding {
        Unchanged,
        RevokeSession,
        TrashSelectedFile,
    }

    struct SelectedMetadata<'a> {
        storage: &'a Storage,
        files: &'a [DriveFile],
        email: &'a str,
        session_id: &'a str,
        mutation: DuringEncoding,
    }

    impl Serialize for SelectedMetadata<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            // Model a concurrent storage mutation at the encoding boundary,
            // deterministically and without a timing-dependent race.
            match self.mutation {
                DuringEncoding::Unchanged => {}
                DuringEncoding::RevokeSession => {
                    self.storage
                        .revoke_auth_session(self.session_id, self.email)
                        .unwrap();
                }
                DuringEncoding::TrashSelectedFile => {
                    self.storage.set_trashed(&self.files[0].id, true).unwrap();
                }
            }
            self.files.serialize(serializer)
        }
    }

    async fn check_selected_metadata_during_encoding(mutation: DuringEncoding) {
        let data = tempfile::tempdir().unwrap();
        let state = test_state(data.path().to_path_buf());
        let email = "encoding@example.test";
        state
            .storage
            .bootstrap_auth_account(email, "stored-password-hash")
            .unwrap();
        let account = state
            .storage
            .get_auth_account_secret(email)
            .unwrap()
            .unwrap();
        let session_id = uuid::Uuid::now_v7().to_string();
        state
            .storage
            .record_auth_session(
                &session_id,
                email,
                "local-password",
                &account.user_id,
                &format!("stored-session-token-hash-{session_id}"),
                &(chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
            )
            .unwrap();
        let actor = Actor {
            email: email.to_string(),
            is_admin: false,
            auth_mode: AuthMode::LocalAccount,
            allowed_workspace_ids: None,
        };
        let credential = DriveCredential::UserSession(session_id.clone());
        let workspace = state.storage.create_workspace("Metadata", email).unwrap().0;
        let files = vec![
            state
                .storage
                .create_file(
                    CreateFileRequest {
                        workspace_id: workspace.id,
                        parent_id: None,
                        name: "selected-before-encoding.txt".to_string(),
                        kind: FileKind::File,
                        content: None,
                        path: None,
                    },
                    None,
                )
                .unwrap()
                .0,
        ];
        let ordinary_bytes = serde_json::to_vec(&files).unwrap();
        revalidate_file_metadata_publication(&state.storage, &files, &actor, &credential).unwrap();
        let result = guarded_metadata_json_with_permit(
            &state,
            email,
            state.try_metadata_planning(email).unwrap(),
            || SelectedMetadata {
                storage: &state.storage,
                files: &files,
                email,
                session_id: &session_id,
                mutation,
            },
            || revalidate_file_metadata_publication(&state.storage, &files, &actor, &credential),
        );
        match mutation {
            DuringEncoding::Unchanged => {
                let response = result.unwrap();
                let body = to_bytes(response.into_body(), MAX_METADATA_RESPONSE_BYTES)
                    .await
                    .unwrap();
                assert_eq!(&body[..], ordinary_bytes);
            }
            DuringEncoding::RevokeSession => {
                assert!(matches!(result, Err(ApiError::Unauthenticated)));
            }
            DuringEncoding::TrashSelectedFile => {
                assert!(matches!(result, Err(ApiError::NotFound)));
            }
        }
        let _first = state.try_metadata_planning(email).unwrap();
        let _second = state.try_metadata_planning(email).unwrap();
        let _stream = state.try_authenticated_body_stream(email).unwrap();
    }

    #[tokio::test]
    async fn selected_metadata_unchanged_during_encoding_delivers_original_json() {
        check_selected_metadata_during_encoding(DuringEncoding::Unchanged).await;
    }

    #[tokio::test]
    async fn selected_metadata_revoked_during_encoding_is_not_published() {
        check_selected_metadata_during_encoding(DuringEncoding::RevokeSession).await;
    }

    #[tokio::test]
    async fn selected_metadata_trashed_during_encoding_is_not_published() {
        check_selected_metadata_during_encoding(DuringEncoding::TrashSelectedFile).await;
    }

    #[tokio::test]
    async fn maximum_tree_with_json_escaped_names_keeps_compatible_size() {
        let data = tempfile::tempdir().unwrap();
        let state = test_state(data.path().to_path_buf());
        let email = "tree@example.test";
        let workspace = state.storage.create_workspace("Tree", email).unwrap().0;
        let parent_id = uuid::Uuid::now_v7().to_string();
        let parent_name = "\"".repeat(163);
        crate::storage::validate_file_name(&parent_name).unwrap();
        let mut connection = rusqlite::Connection::open(data.path().join("drive.db")).unwrap();
        let transaction = connection.transaction().unwrap();
        let insert = "INSERT INTO files (id, workspace_id, parent_id, name, kind, revision,
            trashed, starred, content_hash, content_bytes, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, 1, 0, 0, NULL, 0,
                '2026-11-04T14:02:00.123456789+00:00', '2026-11-04T14:02:00.123456789+00:00')";
        transaction
            .execute(
                insert,
                rusqlite::params![
                    parent_id,
                    workspace.id,
                    None::<String>,
                    parent_name,
                    "folder"
                ],
            )
            .unwrap();
        for index in 0..crate::storage::MAX_FILE_TREE_NODES - 1 {
            let name = format!("{}{index:04}", "\"".repeat(251));
            crate::storage::validate_file_name(&name).unwrap();
            transaction
                .execute(
                    insert,
                    rusqlite::params![
                        uuid::Uuid::now_v7().to_string(),
                        workspace.id,
                        parent_id,
                        name,
                        "file"
                    ],
                )
                .unwrap();
        }
        transaction.commit().unwrap();
        let tree = state.storage.file_tree(&workspace.id).unwrap();
        assert_eq!(tree.nodes.len(), crate::storage::MAX_FILE_TREE_NODES);
        let expected = serde_json::to_vec(&tree).unwrap();
        assert!(expected.len() > MAX_METADATA_RESPONSE_BYTES);
        let response = guarded_metadata_json_with_limit_and_permit(
            &state,
            email,
            state.try_metadata_planning(email).unwrap(),
            MAX_TREE_METADATA_RESPONSE_BYTES,
            || tree,
            || Ok(()),
        )
        .expect("valid bounded trees must still be deliverable after JSON escaping");
        let body = to_bytes(response.into_body(), expected.len())
            .await
            .unwrap();
        assert_eq!(&body[..], expected);
    }
}
