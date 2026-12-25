//! Windows native command and execution implementation.

use super::lifecycle::persist_paused_state;
use super::*;
use crate::application::candidate_admission::ensure_candidate_admission;
use crate::application::commands::SignInError;
use crate::application::review::answers::{answer_review, ReviewExecution};
use crate::application::sync_terminal::session::admit_user_session_response;

#[path = "../windows/app_shell.rs"]
mod app_shell;
#[path = "../windows/app_updates.rs"]
mod app_updates;
#[path = "../windows/candidate_recovery_runtime.rs"]
mod candidate_recovery_runtime;
#[path = "../windows/candidate_startup_recovery.rs"]
mod candidate_startup_recovery;
#[path = "../windows/disconnect_cleanup.rs"]
pub(crate) mod disconnect_cleanup;
#[path = "../windows/disconnect_retirement.rs"]
mod disconnect_retirement;
#[path = "../windows/handle_relative_file.rs"]
mod handle_relative_file;
#[path = "../windows/instance_lock.rs"]
mod instance_lock;
#[path = "../windows/local_side.rs"]
mod local_side;
#[path = "../windows/pair_marker.rs"]
mod pair_marker;
#[path = "../windows/pair_root_identity.rs"]
mod pair_root_identity;
#[path = "../windows/pair_root_publication.rs"]
mod pair_root_publication;
#[path = "../windows/pair_selection.rs"]
pub(crate) mod pair_selection;
#[path = "../windows/pending_session_retirement.rs"]
mod pending_session_retirement;
#[path = "../windows/recovery.rs"]
mod recovery;
#[path = "../windows/remote_revocations.rs"]
mod remote_revocations;
#[path = "../windows/replacement.rs"]
mod replacement;
#[path = "../windows/root_materialization.rs"]
mod root_materialization;
#[path = "../windows/root_sync.rs"]
pub(crate) mod root_sync;
#[path = "../windows/second_start.rs"]
mod second_start;
#[path = "../windows/session_credentials.rs"]
mod session_credentials;
#[path = "../windows/startup.rs"]
pub(crate) mod startup;
#[path = "../windows/sync_runtime.rs"]
pub(crate) mod sync_runtime;
#[path = "../windows/transfer_execution.rs"]
mod transfer_execution;
#[path = "../windows/uninstall_offboarding.rs"]
mod uninstall_offboarding;

pub(crate) use app_shell::update_tray;
use app_shell::{notify_actionable, user_error};
use candidate_startup_recovery::recover_staged_candidates_before_polling;
use local_side::HeldLocation;
use pair_root_identity::guard_configured_pair_roots;
pub(super) use recovery::rollback_retained_root;
use remote_revocations::retire_canceled_login;
use root_materialization::*;
use session_credentials::{disconnect_credentials, publish_authenticated_session};
use sync_runtime::{
    recheck_reviews_impl, settle_reconciliation_result, start_polling, stop_polling, sync_now_impl,
};
use transfer_execution::*;

use crate::session_identity::{
    disconnect_identity, stored_credential_needs_remote_retirement, ServiceCredentialKey,
    SessionIdentity,
};

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{Seek, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use chrono::Utc;
use serde::Serialize;
use sha2::{Digest, Sha256};
use shellx_drive_desktop_core::{
    answer_question, candidate_recovery_locator, capture_local_operation_boundary,
    classify_exact_credential_readback, classify_exact_credential_removal,
    classify_exact_credential_write, compare_staged_candidate_recovery_order,
    confirm_direct_retirement, confirm_pending_remote_retirements, confirm_remote_retirement,
    converge_sync_roots, default_state_path, download_precondition_matches, download_staging_root,
    ensure_only_leftovers, ensure_private_staging_directory, hex_digest,
    initialize_owned_staging_root, inspect_local_tree_with_budget_and_cancellation,
    is_open_elsewhere, name_in_the_way, pending_record_requires_authorized_retirement,
    plan_local_root_locations, remove_interrupted_transfers, remove_leftovers,
    restore_staging_root, select_pending_retirement_authorizer, staged_candidate_recovery_action,
    state_after_confirmed_remote_retirement, sync_pair_id, upload_precondition_matches,
    upload_staging_root, verify_local_operation_boundary, CredentialStore, DesktopError,
    DesktopState, DisconnectCleanupIntent, DisconnectRequest, DownloadPrecondition,
    DriveHttpClient, ExactCredentialRead, ExactCredentialRemoval, ExactCredentialWrite, KnownFiles,
    LocalEntry, LocalScanLimits, LoginOutcome, OwnedStagingRoot, PairMarker, PairMarkerDisposition,
    PendingWindowsCredentialStore, ReadBudget, RemoteSessionRecord, Result as CoreResult,
    ReviewAction, ReviewDecision, ReviewItem, StagedCandidateRecoveryAction, StateStore,
    SyncCycleBudget, SyncPair, SyncRoot, SyncRun, WindowsCredentialStore, WindowsDirectoryIdentity,
    CANDIDATE_RECOVERY_PAUSED_ERROR,
};
use tauri::{Manager, State};

use tauri_plugin_notification::NotificationExt;
const MAX_DESKTOP_SYNC_PASS_DURATION: Duration = Duration::from_secs(2 * 60 * 60);
const DESKTOP_SYNC_FREE_SPACE_RESERVE_BYTES: u64 = 512 * 1024 * 1024;
static NEXT_STAGING_BATCH: AtomicU64 = AtomicU64::new(0);

impl Runtime {
    fn new() -> CoreResult<Self> {
        let (store, state) = Self::load_state()?;
        Self::load_connection(store, state)
    }

    pub(crate) fn load_connection(store: StateStore, mut state: DesktopState) -> CoreResult<Self> {
        let platform = Box::new(crate::platform::windows::WindowsPlatformServices::default());
        if disconnect_cleanup::resume_disconnected_local_cleanup(&store, &mut state).is_err() {
            // The durable journal remains intact. Launch in its Error
            // projection so the user can retry the same exact cleanup
            // through Disconnect instead of being locked out of the app.
            state.last_error =
                Some(disconnect_cleanup::DISCONNECT_CLEANUP_PENDING_ERROR.to_string());
            let _ = store.save(&state);
        }
        Ok(Self::from_loaded_state(platform, store, state))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LoginReply {
    kind: &'static str,
    account_email: String,
}

#[tauri::command]
async fn login_password(
    app: tauri::AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
    server_url: String,
    email: String,
    password: String,
) -> Result<LoginReply, SignInError> {
    manager.ensure_mutation_allowed().map_err(user_error)?;
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(user_error)?;
    runtime
        .ensure_disconnect_cleanup_complete()
        .map_err(user_error)?;
    let client = DriveHttpClient::new(&server_url).map_err(user_error)?;
    runtime
        .require_candidate_recovery_login_identity(client.normalized_url(), &email)
        .map_err(user_error)?;
    // A fresh password attempt invalidates any older in-memory 202
    // continuation before this request starts. Never leave a prior
    // password reachable after a replacement login attempt.
    let generation = runtime.auth_offboarding.admit_login().map_err(user_error)?;
    *runtime.pending_login.lock().expect("pending login lock") = None;
    runtime
        .ensure_login_matches_retained_pair(client.normalized_url(), &email)
        .map_err(user_error)?;
    // Retain this runtime's stop request through the HTTP response and its
    // terminal publication. Removal cannot retire the catalog entry while a
    // late response can still need an exact credential recovery locator.
    let mut stopped = crate::application::request_disconnect_after_sync(&runtime)
        .await
        .map_err(user_error)?;
    if !runtime.auth_offboarding.may_publish(generation) {
        return Err("Sign-in was canceled; start sign-in again."
            .to_string()
            .into());
    }
    ensure_candidate_admission(&runtime.coordinator.snapshot()).map_err(user_error)?;
    let outcome = async {
        let outcome = client.login_password(&email, &password).await?;
        Ok::<_, DesktopError>((client, outcome))
    }
    .await;
    let (client, outcome) = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            if runtime.auth_offboarding.may_publish(generation) {
                *runtime.pending_login.lock().expect("pending login lock") = None;
            }
            return Err(user_error(error).into());
        }
    };
    let _publication = runtime.auth_publication.lock().await;
    if !runtime.auth_offboarding.may_publish(generation) {
        retire_canceled_login(&runtime, &mut stopped, &client, &outcome)
            .await
            .map_err(user_error)?;
        return Err("Sign-in was canceled by a newer sign-in or disconnect."
            .to_string()
            .into());
    }
    match outcome {
        LoginOutcome::Authenticated {
            bearer_token,
            account_email,
            session_id,
            expires_at,
            ..
        } => {
            *runtime.pending_login.lock().expect("pending login lock") = None;
            reserve_authenticated_identity(
                &manager,
                &runtime,
                &mut stopped,
                &client,
                &bearer_token,
                &account_email,
                &session_id,
                expires_at,
            )
            .await?;
            publish_authenticated_session(
                &runtime,
                &mut stopped,
                &client,
                &bearer_token,
                &account_email,
                &session_id,
                expires_at,
                generation,
            )
            .await?;
            update_tray(&app, &runtime);
            Ok(LoginReply {
                kind: "authenticated",
                account_email,
            })
        }
        LoginOutcome::RequiresSecondFactor { account_email } => {
            runtime
                .ensure_login_matches_retained_pair(client.normalized_url(), &account_email)
                .map_err(user_error)?;
            *runtime.pending_login.lock().expect("pending login lock") = Some(PendingLogin {
                server_url: client.normalized_url().to_string(),
                email: account_email.clone(),
                password,
                generation,
            });
            Ok(LoginReply {
                kind: "requires_second_factor",
                account_email,
            })
        }
    }
}

#[tauri::command]
async fn continue_login(
    app: tauri::AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
    email: String,
    password: String,
    totp_code: Option<String>,
    recovery_code: Option<String>,
) -> Result<LoginReply, SignInError> {
    manager.ensure_mutation_allowed().map_err(user_error)?;
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(user_error)?;
    runtime
        .ensure_disconnect_cleanup_complete()
        .map_err(user_error)?;
    let pending_server_url = runtime
        .pending_login
        .lock()
        .expect("pending login lock")
        .as_ref()
        .map(|pending| pending.server_url.clone())
        .ok_or_else(|| {
            "Start with password sign-in before entering a second factor.".to_string()
        })?;
    let client = DriveHttpClient::new(&pending_server_url).map_err(user_error)?;
    runtime
        .require_candidate_recovery_login_identity(client.normalized_url(), &email)
        .map_err(user_error)?;
    let pending = runtime
        .pending_login
        .lock()
        .expect("pending login lock")
        .take()
        .ok_or_else(|| {
            "Start with password sign-in before entering a second factor.".to_string()
        })?;
    // The webview repeats the fields so a refresh can recover its form. The
    // in-memory values must still match the 202 continuation; never use a
    // secret received from persistent state.
    if pending.email != email || pending.password != password {
        return Err("Password sign-in changed; start sign-in again."
            .to_string()
            .into());
    }
    if !runtime.auth_offboarding.may_publish(pending.generation) {
        return Err("Sign-in was canceled; start sign-in again."
            .to_string()
            .into());
    }
    runtime
        .ensure_login_matches_retained_pair(client.normalized_url(), &email)
        .map_err(user_error)?;
    let mut stopped = crate::application::request_disconnect_after_sync(&runtime)
        .await
        .map_err(user_error)?;
    if !runtime.auth_offboarding.may_publish(pending.generation) {
        return Err("Sign-in was canceled; start sign-in again."
            .to_string()
            .into());
    }
    ensure_candidate_admission(&runtime.coordinator.snapshot()).map_err(user_error)?;
    let outcome = async {
        let outcome = client
            .continue_login(
                &email,
                &password,
                totp_code.as_deref(),
                recovery_code.as_deref(),
            )
            .await?;
        Ok::<_, DesktopError>((client, outcome))
    }
    .await;
    let (client, outcome) = outcome.map_err(user_error)?;
    let _publication = runtime.auth_publication.lock().await;
    if !runtime.auth_offboarding.may_publish(pending.generation) {
        retire_canceled_login(&runtime, &mut stopped, &client, &outcome)
            .await
            .map_err(user_error)?;
        return Err("Sign-in was canceled by a newer sign-in or disconnect."
            .to_string()
            .into());
    }
    match outcome {
        LoginOutcome::Authenticated {
            bearer_token,
            account_email,
            session_id,
            expires_at,
            ..
        } => {
            reserve_authenticated_identity(
                &manager,
                &runtime,
                &mut stopped,
                &client,
                &bearer_token,
                &account_email,
                &session_id,
                expires_at,
            )
            .await?;
            publish_authenticated_session(
                &runtime,
                &mut stopped,
                &client,
                &bearer_token,
                &account_email,
                &session_id,
                expires_at,
                pending.generation,
            )
            .await?;
            update_tray(&app, &runtime);
            Ok(LoginReply {
                kind: "authenticated",
                account_email,
            })
        }
        LoginOutcome::RequiresSecondFactor { account_email } => Err(format!(
            "Drive still requires a second factor for {}. Enter one current code.",
            account_email
        )
        .into()),
    }
}

#[tauri::command]
async fn set_paused(
    app: tauri::AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
    paused: bool,
) -> Result<DesktopView, String> {
    manager.ensure_mutation_allowed().map_err(user_error)?;
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(user_error)?;
    persist_paused_state(&runtime, paused)
        .await
        .map_err(user_error)?;
    update_tray(&app, &runtime);
    Ok(runtime.view())
}

#[tauri::command]
async fn disconnect(
    app: tauri::AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
) -> Result<DesktopView, String> {
    manager.ensure_mutation_allowed().map_err(user_error)?;
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(user_error)?;
    disconnect_cleanup::disconnect_impl(&app, &runtime, false).await
}

#[allow(clippy::too_many_arguments)]
async fn reserve_authenticated_identity(
    manager: &ConnectionManager,
    runtime: &Runtime,
    stopped: &mut DisconnectRequest,
    client: &DriveHttpClient,
    bearer_token: &str,
    account_email: &str,
    session_id: &str,
    expires_at: chrono::DateTime<Utc>,
) -> Result<(), SignInError> {
    let id = manager.id_for_runtime(runtime).ok_or_else(|| {
        "This server is not in the app any more. Open Servers and try again.".to_string()
    })?;
    if let Err(error) = manager.reserve_identity(&id, client.normalized_url(), account_email) {
        // Reject only this freshly issued session. An existing connection's
        // canonical credential remains outside the rejected runtime's scope.
        remote_revocations::retire_unpublished_session(
            runtime,
            stopped,
            client,
            bearer_token,
            account_email,
            session_id,
            expires_at,
        )
        .await?;
        return Err(error.into());
    }
    Ok(())
}

pub(crate) fn start_connection_polling(app: &tauri::AppHandle, runtime: &Arc<Runtime>) {
    start_polling(app, runtime);
}

pub(crate) use pair_root_identity::validate_connection_folder_identity;

/// Execute the same confirmation-bound review action as the native UI.
/// The desktop-agent adapter obtains its confirmation through the shared
/// preparation path. Renderer IPC requires an independent native dialog in
/// application::review before it can reach this executor.
pub(crate) async fn choose_review_action_impl(
    app: &tauri::AppHandle,
    runtime: &Runtime,
    review_id: String,
    action: ReviewAction,
    confirmation_id: String,
) -> Result<DesktopView, String> {
    let manager = app.state::<ConnectionManager>();
    let refresh = root_sync::refresh_authorized_roots(runtime);
    let answered = answer_review(
        runtime,
        &manager,
        &review_id,
        action,
        &confirmation_id,
        refresh,
    )
    .await?;
    settle_reconciliation_result(app, runtime, answered)
}

/// The next pass compares both sides. See `answer_question`.
pub(super) async fn execute_review(
    runtime: &Runtime,
    run: &mut SyncRun,
    item: &ReviewItem,
    decision: ReviewDecision,
) -> CoreResult<ReviewExecution> {
    if decision == ReviewDecision::RemoveRetainedRoot {
        let state = run.state();
        let pair = state.pair.clone().ok_or(DesktopError::NeedsSetup)?;
        // Held, the folder could not be renamed. The rename looks at it once more.
        drop(guard_configured_pair_roots(state, &pair.local_root)?);
        return Ok(ReviewExecution::RetainedRootMoved {
            recovery: recovery::move_retained_root(&pair)?,
            pair: Box::new(pair),
        });
    }
    let session = runtime.current_session()?;
    let bearer = runtime.current_token(&session)?;
    let pair = run.state().pair.as_ref().ok_or(DesktopError::NeedsSetup)?;
    let location = pair.local_root.clone();
    let answered = async {
        let state = run.state().clone();
        let pair = state.pair.as_ref().ok_or(DesktopError::NeedsSetup)?;
        let here = HeldLocation::hold(&state, pair, run.known_files())?;
        answer_question(run, &here, &session.server_url, &bearer, item, decision).await?;
        Ok(ReviewExecution::Recheck)
    };
    let answered = shellx_drive_desktop_core::with_read_budget_for_answer(
        &location,
        &item.relative_path,
        answered,
    );
    let answered = tokio::time::timeout(MAX_DESKTOP_SYNC_PASS_DURATION, answered).await;
    let answered = answered.unwrap_or_else(|_| {
        Err(DesktopError::InvalidState(
            "This took too long, so it was stopped. Choose Sync now to see how it ended."
                .to_string(),
        ))
    });
    admit_user_session_response(runtime, &session, &bearer, answered).await
}

#[cfg(test)]
use sync_runtime::reconcile_all_roots;

#[cfg(test)]
#[path = "unix_sync/story_tests.rs"]
pub(super) mod story_tests;

pub fn run_from_args() -> i32 {
    app_shell::run_from_args()
}
