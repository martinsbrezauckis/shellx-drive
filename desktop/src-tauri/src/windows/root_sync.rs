//! Role-aware desktop root discovery and deterministic local materialization.
//!
//! The server remains the sole authority for root IDs and roles. This module
//! retains those opaque subjects in non-secret state, while individual pair
//! folders remain independently marker-bound for the existing sync engine.

use super::*;
use crate::application::sync_terminal::session::admit_user_session_response_during_publication;
use crate::application::{begin_stopped, stop_sync};
use shellx_drive_desktop_core::{
    remove_empty_folders, DisconnectMarkerCleanup, LifecycleOperation,
};
use tauri::AppHandle;

/// Refresh configured authority before any manual, periodic, or startup sync.
/// Adding a newly available root requires an explicit picker choice.
pub(crate) async fn refresh_authorized_roots(runtime: &Runtime) -> CoreResult<()> {
    // Discovery can create a configured root, local directory, and pair
    // marker. A pending Disconnect journal owns a frozen cleanup scope, so
    // reject before reserving or observing any new authority.
    runtime.ensure_disconnect_cleanup_complete()?;
    let mut operation = runtime.coordinator.begin_lifecycle_operation()?;
    let current = runtime.coordinator.snapshot();
    // Every pass and every answer begins here, also while the server cannot be
    // reached.
    replacement::put_back(&current);
    let refresh = async {
        let session = runtime.current_session()?;
        let token = runtime.current_token(&session)?;
        let client = DriveHttpClient::new(&session.server_url)?;
        let (roots, overflow) = crate::application::root_discovery::discover_for_sync_refresh(
            runtime, &session, &token, &client, &current,
        )
        .await?;
        let mut candidate = current.clone();
        candidate.root_discovery_overflow = overflow;
        let requested_base = candidate.sync_root_base.clone();
        let materialized = materialize_discovered_roots(
            &mut candidate,
            &roots,
            requested_base,
            &session,
            client.normalized_url(),
            false,
        )?;
        if let Err(error) = runtime.store.save(&candidate) {
            materialized.take_back(candidate.sync_root_base.as_deref());
            return Err(error);
        }
        operation.finish_state(candidate);
        drop(materialized);
        Ok(())
    }
    .await;
    if refresh.is_err() {
        // Drop releases the lifecycle reservation without publishing its
        // in-memory candidate. Existing local bytes and markers remain exact.
    }
    refresh
}

#[tauri::command]
pub(super) async fn start_pair(
    app: tauri::AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
    workspace_id: String,
    remote_root_id: Option<String>,
    sync_root_id: String,
    local_root: String,
) -> Result<DesktopView, String> {
    manager.ensure_mutation_allowed().map_err(user_error)?;
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(user_error)?;
    start_pair_impl(
        &app,
        &runtime,
        &manager,
        workspace_id,
        remote_root_id,
        sync_root_id,
        local_root,
    )
    .await
}

pub(crate) async fn start_pair_impl(
    app: &tauri::AppHandle,
    runtime: &Arc<Runtime>,
    manager: &ConnectionManager,
    workspace_id: String,
    remote_root_id: Option<String>,
    sync_root_id: String,
    local_root: String,
) -> Result<DesktopView, String> {
    manager.ensure_mutation_allowed().map_err(user_error)?;
    runtime
        .require_candidate_recovery_complete()
        .map_err(user_error)?;
    // Pairing discovers authority and may create a local directory and pair
    // marker. Honor the durable Disconnect cleanup journal before reserving a
    // lifecycle operation or contacting the server.
    runtime
        .ensure_disconnect_cleanup_complete()
        .map_err(user_error)?;
    let pairing_generation = runtime.auth_offboarding.admit_login().map_err(user_error)?;
    let mut stopped = stop_sync(runtime).await.map_err(user_error)?;
    let _auth_publication = runtime.auth_publication.lock().await;
    let mut operation = begin_stopped(&mut stopped).map_err(user_error)?;
    let current = runtime.coordinator.snapshot();
    let base = PathBuf::from(local_root.trim());
    if !base.exists() {
        return Err("Choose an existing empty folder for the local Drive tree.".to_string());
    }
    let session = runtime.current_session().map_err(user_error)?;
    let token = runtime.current_token(&session).map_err(user_error)?;
    let client = DriveHttpClient::new(&session.server_url).map_err(user_error)?;
    let selected = admit_user_session_response_during_publication(
        runtime,
        &session,
        &token,
        client
            .revalidate_selected_sync_root(
                &token,
                sync_root_id.trim(),
                workspace_id.trim(),
                remote_root_id.as_deref(),
            )
            .await,
    )
    .map_err(user_error)?;
    // Pairing validates the exact opaque subject up front. An item grant can
    // never fall back to its workspace manifest or reveal a sibling locally.
    let selected_manifest = admit_user_session_response_during_publication(
        runtime,
        &session,
        &token,
        client.sync_root_manifest(&token, &selected).await,
    )
    .map_err(user_error)?;
    // The scoped manifest is the last authority observation before a local
    // root becomes active. Preserve a narrowed role/generation instead of
    // materializing the possibly older discovery snapshot.
    let selected = selected_manifest.root;
    let roots = vec![selected.clone()];

    if !runtime.auth_offboarding.may_publish(pairing_generation) {
        return Err(
            "This stopped, because you signed in again or are removing this server.".to_string(),
        );
    }
    runtime
        .require_captured_setup_session_during_publication(&session, &token)
        .map_err(user_error)?;

    let id = manager.id_for_runtime(runtime).ok_or_else(|| {
        "This server is not in the app any more. Open Servers and try again.".to_string()
    })?;
    let admission = manager.admission.lock().await;
    if current.pair_count() == 0 {
        manager
            .validate_local_folder(&id, &base)
            .map_err(user_error)?;
    } else {
        manager
            .validate_add_root_folder(&id, &base)
            .map_err(user_error)?;
    }
    let mut candidate = current;
    let materialized = materialize_discovered_roots(
        &mut candidate,
        &roots,
        Some(base),
        &session,
        client.normalized_url(),
        true,
    )
    .map_err(user_error)?;
    let selected_pair_id = candidate
        .pairs()
        .find(|pair| {
            pair.workspace_id == selected.workspace_id
                && pair.remote_root_id == selected.root_file_id
        })
        .map(sync_pair_id)
        .ok_or_else(|| {
            user_error(DesktopError::InvalidState(
                "selected root was not materialized".to_string(),
            ))
        })?;
    candidate
        .activate_pair(&selected_pair_id)
        .map_err(user_error)?;
    if let Err(error) = runtime.store.save(&candidate) {
        materialized.take_back(candidate.sync_root_base.as_deref());
        return Err(user_error(error));
    }
    operation
        .publish_persisted_state(candidate.clone())
        .map_err(user_error)?;
    drop(materialized);
    invalidate_pending_confirmation(runtime);
    operation.finish_state(candidate);
    drop(admission);
    drop(_auth_publication);
    update_tray(app, runtime);
    start_polling(app, runtime);
    if !manager.may_sync(runtime) {
        return Ok(runtime.view());
    }
    // The page waits for this answer, and the sync can take hours.
    let (app, added) = (app.clone(), Arc::clone(runtime));
    tauri::async_runtime::spawn(async move {
        let _ = sync_now_impl(&app, &added).await;
    });
    Ok(runtime.view())
}

#[tauri::command]
pub(super) async fn add_root(
    app: AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
    workspace_id: String,
    remote_root_id: Option<String>,
    sync_root_id: String,
) -> Result<DesktopView, String> {
    manager.ensure_mutation_allowed().map_err(user_error)?;
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(user_error)?;
    let base = runtime
        .coordinator
        .snapshot()
        .sync_root_base
        .ok_or_else(|| "Finish adding this server first. Then add more locations.".to_string())?;
    start_pair_impl(
        &app,
        &runtime,
        &manager,
        workspace_id,
        remote_root_id,
        sync_root_id,
        base.to_string_lossy().into_owned(),
    )
    .await
}

pub(crate) async fn replace_folder_impl(
    app: &AppHandle,
    runtime: &Arc<Runtime>,
    manager: &ConnectionManager,
    local_root: String,
) -> Result<DesktopView, String> {
    manager.ensure_mutation_allowed().map_err(user_error)?;
    runtime
        .require_candidate_recovery_complete()
        .map_err(user_error)?;
    runtime
        .ensure_disconnect_cleanup_complete()
        .map_err(user_error)?;
    let was_polling = runtime.polling_enabled.load(Ordering::Acquire);
    stop_polling(runtime);
    let result = replace_folder_transaction(app, runtime, manager, local_root).await;
    if was_polling || result.is_ok() {
        start_polling(app, runtime);
    }
    result
}

async fn replace_folder_transaction(
    app: &AppHandle,
    runtime: &Arc<Runtime>,
    manager: &ConnectionManager,
    local_root: String,
) -> Result<DesktopView, String> {
    let mut stop_request = tokio::time::timeout(
        Duration::from_secs(30),
        crate::application::request_disconnect_after_sync(runtime),
    )
    .await
    .map_err(|_| {
        "This server is still finishing its sync, so the folder was not changed. Try again in a moment."
            .to_string()
    })?
    .map_err(user_error)?;
    let generation = runtime.auth_offboarding.admit_login().map_err(user_error)?;
    let _publication = runtime.auth_publication.lock().await;
    let mut operation = stop_request
        .try_begin()
        .map_err(user_error)?
        .ok_or_else(|| "This server started to sync again, so the folder was not changed. Try again in a moment.".to_string())?;
    manager
        .ensure_folder_may_change(runtime)
        .await
        .map_err(user_error)?;
    let current = runtime.coordinator.snapshot();
    let selected_pair = current.pair.clone().ok_or_else(|| {
        "Connect this server to Drive content before changing its folder.".to_string()
    })?;
    let session = runtime.current_session().map_err(user_error)?;
    let bearer = runtime.current_token(&session).map_err(user_error)?;
    let client = DriveHttpClient::new(&session.server_url).map_err(user_error)?;
    let (discovered, _) = crate::application::root_discovery::discover_for_sync_refresh(
        runtime, &session, &bearer, &client, &current,
    )
    .await
    .map_err(user_error)?;
    let mut roots = Vec::new();
    let mut histories = HashMap::new();
    for pair in current.pairs() {
        let root = discovered
            .iter()
            .find(|root| {
                root.workspace_id == pair.workspace_id && root.root_file_id == pair.remote_root_id
            })
            .or_else(|| {
                current
                    .sync_root_for_pair(pair)
                    .map(|metadata| &metadata.root)
            })
            .ok_or_else(|| {
                "Recheck this server's Drive content before changing its folder.".to_string()
            })?;
        let selected = admit_user_session_response_during_publication(
            runtime,
            &session,
            &bearer,
            client
                .revalidate_selected_sync_root(
                    &bearer,
                    &root.id,
                    &pair.workspace_id,
                    pair.remote_root_id.as_deref(),
                )
                .await,
        )
        .map_err(user_error)?;
        let manifest = admit_user_session_response_during_publication(
            runtime,
            &session,
            &bearer,
            client.sync_root_manifest(&bearer, &selected).await,
        )
        .map_err(user_error)?;
        let activity = if pair == &selected_pair {
            current.activity.clone()
        } else {
            current
                .inactive_pairs
                .iter()
                .find(|profile| profile.pair == *pair)
                .map(|profile| profile.activity.clone())
                .unwrap_or_default()
        };
        histories.insert(
            (pair.workspace_id.clone(), pair.remote_root_id.clone()),
            activity,
        );
        roots.push(manifest.root);
    }
    if !runtime.auth_offboarding.may_publish(generation) {
        return Err("The folder change was canceled by a newer sign-in or removal.".to_string());
    }
    runtime
        .require_captured_setup_session_during_publication(&session, &bearer)
        .map_err(user_error)?;
    let base = PathBuf::from(local_root.trim());
    ensure_only_leftovers(&base).map_err(user_error)?;
    let id = manager.id_for_runtime(runtime).ok_or_else(|| {
        "This server is not in the app any more. Open Servers and try again.".to_string()
    })?;
    let _admission = manager.admission.lock().await;
    manager
        .validate_local_folder(&id, &base)
        .map_err(user_error)?;
    let mut candidate = current.clone();
    candidate.pair = None;
    candidate.inactive_pairs.clear();
    candidate.sync_roots.clear();
    candidate.sync_root_base = None;
    candidate.sync_cycle_resume_pair_id = None;
    candidate.baseline.clear();
    candidate.change_cursor = 0;
    candidate.reviews.clear();
    candidate.activity.clear();
    candidate.last_successful_sync = None;
    candidate.last_error = None;
    let materialized = materialize_discovered_roots(
        &mut candidate,
        &roots,
        Some(base),
        &session,
        client.normalized_url(),
        false,
    )
    .map_err(user_error)?;
    let selected_id = candidate
        .pairs()
        .find(|pair| {
            pair.workspace_id == selected_pair.workspace_id
                && pair.remote_root_id == selected_pair.remote_root_id
        })
        .map(sync_pair_id)
        .ok_or_else(|| {
            "The saved Drive content could not be configured in the new folder.".to_string()
        });
    let selected_id = match selected_id {
        Ok(id) => id,
        Err(error) => {
            materialized.take_back(candidate.sync_root_base.as_deref());
            return Err(error);
        }
    };
    if let Err(error) = candidate.activate_pair(&selected_id) {
        materialized.take_back(candidate.sync_root_base.as_deref());
        return Err(user_error(error));
    }
    if let Some(pair) = candidate.pair.as_ref() {
        candidate.activity = histories
            .remove(&(pair.workspace_id.clone(), pair.remote_root_id.clone()))
            .unwrap_or_default();
    }
    for profile in &mut candidate.inactive_pairs {
        profile.activity = histories
            .remove(&(
                profile.pair.workspace_id.clone(),
                profile.pair.remote_root_id.clone(),
            ))
            .unwrap_or_default();
    }
    // Its handles would keep the folders from being removed again.
    let created = materialized.into_created();
    use_new_folder(
        &runtime.store,
        &mut operation,
        &current,
        candidate,
        &created,
    )
    .map_err(user_error)?;
    runtime.local_usage_cache.invalidate();
    invalidate_pending_confirmation(runtime);
    update_tray(app, runtime);
    Ok(runtime.view())
}

/// The lifecycle reservation keeps the in-memory old binding intact until the complete
/// candidate has reached the protected state store. Only then the old folder loses what
/// the app made in it. The files of the person stay there.
pub(super) fn use_new_folder(
    store: &StateStore,
    operation: &mut LifecycleOperation,
    old: &DesktopState,
    candidate: DesktopState,
    created: &[SyncPair],
) -> CoreResult<()> {
    if let Err(error) = store.save(&candidate) {
        rollback_created_markers(created, candidate.sync_root_base.as_deref());
        return Err(error);
    }
    operation.finish_state(candidate);
    for location in DisconnectMarkerCleanup::for_locations(old) {
        disconnect_cleanup::clean_disconnected_folder(&location);
    }
    Ok(())
}

/// Mutate a detached candidate state only. Callers save it atomically before
/// publishing it to the coordinator. Newly written markers are returned for
/// exact rollback if that save fails; existing orphan-identical markers are
/// intentionally left for the corresponding retry.
struct MaterializedRoots {
    created_markers: Vec<SyncPair>,
    _directory_pins: Vec<Vec<fs::File>>,
    _root_guards: Vec<pair_root_identity::PairRootGuard>,
}

impl MaterializedRoots {
    /// Without the handles, which keep the folders from being removed.
    fn into_created(self) -> Vec<SyncPair> {
        self.created_markers
    }

    fn take_back(self, base: Option<&Path>) {
        rollback_created_markers(&self.into_created(), base);
    }
}

/// One new location, with what holds its folder.
struct NewLocation {
    state: DesktopState,
    pair: SyncPair,
    disposition: PairMarkerDisposition,
    directory_pins: Vec<fs::File>,
    root_guard: pair_root_identity::PairRootGuard,
}

fn make_location(
    state: &DesktopState,
    root: &SyncRoot,
    base: &Path,
    relative_path: &Path,
    session: &SessionIdentity,
    normalized_server_url: &str,
) -> CoreResult<NewLocation> {
    let directory_pins = ensure_local_directory_pinned(base, relative_path)?;
    let local_root = base.join(relative_path);
    let root_guard = guard_configured_pair_roots(state, &local_root)?;
    let pair = SyncPair {
        server_url: normalized_server_url.to_string(),
        account_email: session.email.clone(),
        workspace_id: root.workspace_id.clone(),
        workspace_name: root.label.clone(),
        remote_root_id: root.root_file_id.clone(),
        remote_root_name: root.root_file_id.as_ref().map(|_| root.label.clone()),
        local_root: local_root.clone(),
        local_root_identity: Some(root_guard.required_identity.clone()),
    };
    let mut state = state.clone();
    state.configure_pair(pair.clone())?;
    state.record_sync_root(&pair, root.clone())?;
    let marker = PairMarker::from(&pair);
    let disposition = root_guard.write_or_recognize_marker(&local_root, &marker)?;
    Ok(NewLocation {
        state,
        pair,
        disposition,
        directory_pins,
        root_guard,
    })
}

fn materialize_discovered_roots(
    state: &mut DesktopState,
    discovered: &[SyncRoot],
    requested_base: Option<PathBuf>,
    session: &SessionIdentity,
    normalized_server_url: &str,
    selected_only: bool,
) -> CoreResult<MaterializedRoots> {
    let roots = converge_sync_roots(discovered)?;
    let mut working = state.clone();
    let base = choose_root_base(&mut working, requested_base)?;
    adopt_legacy_pairs(&mut working, &roots)?;
    if selected_only {
        working.record_selected_sync_root(&roots[0])?;
    } else {
        working.reconcile_sync_roots(&roots, Utc::now())?;
    }
    let locations = if selected_only {
        vec![shellx_drive_desktop_core::plan_selected_root_location(
            &working,
            &roots[0],
            base.as_deref().ok_or_else(|| DesktopError::NeedsSetup)?,
        )?]
    } else {
        // A pre-role-aware retained pair has no authoritative local container.
        // Discovery can still mark or repair old roots, but it cannot invent a path
        // for a new server authority.
        let base = base.as_deref();
        let planned = base.map(|base| plan_local_root_locations(&working, &roots, base));
        planned.transpose()?.unwrap_or_default()
    };
    let mut materialized = MaterializedRoots {
        created_markers: Vec::new(),
        _directory_pins: Vec::new(),
        _root_guards: Vec::new(),
    };
    for location in locations {
        let root = roots
            .iter()
            .find(|root| root.id == location.root_id)
            .expect("location plan returned its root")
            .clone();
        if working.pairs().any(|pair| {
            pair.workspace_id == root.workspace_id && pair.remote_root_id == root.root_file_id
        }) {
            continue;
        }
        let Some(base) = base.as_deref() else {
            continue;
        };
        let path = &location.relative_path;
        let made = make_location(&working, &root, base, path, session, normalized_server_url);
        let made = match made {
            Ok(made) => made,
            Err(error) => {
                remove_empty_folders(&base.join(path), base);
                materialized.take_back(Some(base));
                return Err(error);
            }
        };
        if made.disposition == PairMarkerDisposition::Created {
            materialized.created_markers.push(made.pair);
        }
        materialized._directory_pins.push(made.directory_pins);
        materialized._root_guards.push(made.root_guard);
        working = made.state;
    }
    *state = working;
    Ok(materialized)
}

fn choose_root_base(
    state: &mut DesktopState,
    requested_base: Option<PathBuf>,
) -> CoreResult<Option<PathBuf>> {
    match (&state.sync_root_base, requested_base) {
        (Some(current), Some(requested)) if current != &requested => Err(DesktopError::InvalidState(
            "all authorized Drive roots use the existing local Drive folder; choose that folder or disconnect before selecting another"
                .to_string(),
        )),
        (Some(current), _) => Ok(Some(current.clone())),
        (None, Some(requested)) => {
            if state.pair_count() != 0 {
                return Err(DesktopError::InvalidState(
                    "a retained legacy Drive location has no role-aware local root container; re-pair it before adding shared roots"
                        .to_string(),
                ));
            }
            // The caller holds the folder admission, and no other server uses it.
            remove_leftovers(&requested)?;
            state.sync_root_base = Some(requested.clone());
            Ok(Some(requested))
        }
        (None, None) => Ok(None),
    }
}

fn adopt_legacy_pairs(state: &mut DesktopState, roots: &[SyncRoot]) -> CoreResult<()> {
    let pairs = state.pairs().cloned().collect::<Vec<_>>();
    for pair in pairs {
        if state.sync_root_for_pair(&pair).is_some() {
            continue;
        }
        if let Some(root) = roots.iter().find(|root| {
            root.workspace_id == pair.workspace_id && root.root_file_id == pair.remote_root_id
        }) {
            state.record_sync_root(&pair, root.clone())?;
        }
    }
    Ok(())
}

/// These locations could not be saved, so everything that was made for them goes again.
/// Otherwise the folder that the person chose would not be empty at the next try.
fn rollback_created_markers(created: &[SyncPair], base: Option<&Path>) {
    for pair in created.iter().rev() {
        let _ = pair_marker::remove(&pair.local_root, &PairMarker::from(pair));
        if let Some(base) = base {
            remove_empty_folders(&pair.local_root, base);
        }
    }
}
