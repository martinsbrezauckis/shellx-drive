use axum::{body::Body, http::Request};
use tower::ServiceExt as _;

use super::super::process_backup_job_once;
use super::{test_state, write_test_v2_generation, SCHEDULED_BACKUP_ACTOR};

#[test]
fn failed_restore_reopens_the_server_when_its_result_cannot_be_recorded() {
    let data_dir = tempfile::tempdir().unwrap();
    let state = test_state(data_dir.path().to_path_buf());
    let job = state
        .storage
        .enqueue_scheduled_backup_job("restore", "missing-archive", SCHEDULED_BACKUP_ACTOR)
        .unwrap();
    // Stands in for a full disk: every write of the final job state fails.
    rusqlite::Connection::open(data_dir.path().join("drive.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_terminal_job_state BEFORE UPDATE ON backup_jobs
             WHEN NEW.status = 'failed'
             BEGIN SELECT RAISE(ABORT, 'fixture disk full'); END;",
        )
        .unwrap();

    assert!(process_backup_job_once(&state).is_err());

    let job = state.storage.get_backup_job(&job.id).unwrap().unwrap();
    assert_eq!(job.status, "running");
    assert!(state.backup_maintenance().is_none());
}

#[tokio::test]
async fn pending_job_status_does_not_read_the_archive() {
    let data_dir = tempfile::tempdir().unwrap();
    let state = test_state(data_dir.path().to_path_buf());
    write_test_v2_generation(data_dir.path(), "polled", "2026-12-23T00:00:00Z");
    let job = state
        .storage
        .enqueue_scheduled_backup_job("validate", "polled", SCHEDULED_BACKUP_ACTOR)
        .unwrap();
    let status = || async {
        let request = Request::get(format!("/admin/backup-jobs/{}", job.id))
            .header("Authorization", "Bearer test-token")
            .body(Body::empty())
            .unwrap();
        let app = crate::server::router(state.clone());
        let body = app.oneshot(request).await.unwrap().into_body();
        let bytes = axum::body::to_bytes(body, 64 * 1024).await.unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    };

    let pending = status().await;
    assert_eq!(pending["job"]["status"], "queued", "{pending}");
    assert!(pending["backup"].is_null(), "{pending}");

    process_backup_job_once(&state).unwrap();
    let finished = status().await;
    assert_eq!(finished["job"]["status"], "failed", "{finished}");
    assert_eq!(finished["backup"]["backup_id"], "polled", "{finished}");
}
