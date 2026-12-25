use std::{path::Path, sync::Arc};

use shellx_drive_desktop_core::{CredentialStore, DesktopState, Result as CoreResult, StateStore};

use super::{migration::*, model::*, ConnectionManager, Runtime};

impl ConnectionManager {
    pub(super) fn reconcile_catalog(&self) -> CoreResult<()> {
        let mut catalog = self.catalog.lock().expect("connection catalog lock");
        let mut candidate = catalog.clone();
        for id in self.store.profile_ids()? {
            if candidate.connections.iter().any(|profile| profile.id == id)
                || candidate.retired_ids.contains(&id)
            {
                continue;
            }
            if candidate.connections.len() >= MAX_CONNECTIONS {
                return Err(invalid("too many retained connections need recovery"));
            }
            candidate.connections.push(ConnectionProfile {
                id,
                name: "Recovered setup".to_string(),
                storage: ConnectionStorage::Profile,
                identity: None,
                interval_seconds: None,
                lifecycle: ConnectionLifecycle::Recovery,
                reserved_folders: Vec::new(),
                recovery_error: Some(
                    "Adding this server was not finished. Remove it, then add it again."
                        .to_string(),
                ),
            });
        }
        let mut runtimes = self.runtimes.write().expect("connection runtimes lock");
        let mut unavailable = self
            .unavailable
            .write()
            .expect("connection availability lock");
        for profile in &mut candidate.connections {
            let store = self.state_store(&profile.id, &profile.storage)?;
            // StateStore::load normally defaults a missing file to empty. A
            // catalog reference instead requires that exact file to exist.
            let loaded = self
                .store
                .require_state_file(&profile.id, &profile.storage)
                .and_then(|store| store.load());
            let state = match loaded {
                Ok(state) => state,
                Err(error) => {
                    eprintln!("ShellX Drive: {error}");
                    profile.lifecycle = ConnectionLifecycle::Recovery;
                    profile.recovery_error = Some(match error {
                        shellx_drive_desktop_core::DesktopError::Io(error) if error.kind() == std::io::ErrorKind::NotFound =>
                            "The saved settings of this server are missing. Close ShellX Drive and open it again.".to_string(),
                        error => error.for_person(),
                    });
                    unavailable.insert(profile.id.clone());
                    runtimes.insert(
                        profile.id.clone(),
                        blocked_runtime(
                            store,
                            profile.recovery_error.as_deref().expect("recovery error"),
                        ),
                    );
                    continue;
                }
            };
            let discovered = state_identity(&state)?;
            if profile
                .identity
                .as_ref()
                .zip(discovered.as_ref())
                .is_some_and(|(saved, actual)| {
                    saved.session().credential_key() != actual.session().credential_key()
                })
            {
                profile.lifecycle = ConnectionLifecycle::Recovery;
                profile.recovery_error = Some("The saved settings of this server belong to another account, so it does not sync.".to_string());
                unavailable.insert(profile.id.clone());
                runtimes.insert(
                    profile.id.clone(),
                    blocked_runtime(
                        store,
                        profile.recovery_error.as_deref().expect("recovery error"),
                    ),
                );
                continue;
            }
            if profile.identity.is_none() {
                profile.identity = discovered;
            }
            merge_folders(&mut profile.reserved_folders, state_folders(&state));
            if profile.lifecycle == ConnectionLifecycle::Preparing {
                profile.lifecycle = ConnectionLifecycle::Recovery;
            }
            if profile.lifecycle == ConnectionLifecycle::Recovery {
                // The settings can be read. An error saved at an earlier start may be over.
                profile.recovery_error = Some(what_is_missing(&state));
            }
            if state.has_pending_disconnect_cleanup() {
                profile.lifecycle = ConnectionLifecycle::Removing;
            } else if profile.lifecycle == ConnectionLifecycle::Active
                && state.pairs().next().is_none()
            {
                profile.lifecycle = ConnectionLifecycle::Recovery;
                profile.recovery_error = Some(what_is_missing(&state));
            }
            let runtime = if profile.storage == ConnectionStorage::Legacy {
                Arc::clone(&self.primary)
            } else {
                match (self.factory)(store, state) {
                    Ok(runtime) => Arc::new(runtime),
                    Err(_) => {
                        profile.lifecycle = ConnectionLifecycle::Recovery;
                        profile.recovery_error = Some("This server could not be opened. Close ShellX Drive and open it again.".to_string());
                        unavailable.insert(profile.id.clone());
                        let store = self.state_store(&profile.id, &profile.storage)?;
                        blocked_runtime(
                            store,
                            profile.recovery_error.as_deref().expect("recovery error"),
                        )
                    }
                }
            };
            if let Some(identity) = &profile.identity {
                runtime.set_owned_session_identity(identity.session());
            }
            runtimes.insert(profile.id.clone(), runtime);
        }
        // Only catalog metadata is migrated. No primary state save, credential
        // rename, marker rewrite, or local-content move occurs here.
        self.store.save(&candidate)?;
        *catalog = candidate;
        Ok(())
    }
}

fn what_is_missing(state: &DesktopState) -> String {
    if state.pairs().next().is_some() {
        "This server does not sync yet. Choose \u{201c}Resume setup\u{201d} to go on."
    } else {
        "This server has no local folder yet. Remove it, then add it again and choose a folder."
    }
    .to_string()
}

/// Projection-only placeholders must never execute native recovery or expose a
/// real credential provider for a missing/corrupt referenced state.
fn blocked_runtime(store: StateStore, message: &str) -> Arc<Runtime> {
    Arc::new(Runtime::from_loaded_state(
        Box::new(BlockedPlatform(BlockedCredentials)),
        store,
        DesktopState {
            last_error: Some(message.to_string()),
            ..DesktopState::default()
        },
    ))
}

struct BlockedCredentials;

impl CredentialStore for BlockedCredentials {
    fn get(&self, _: &str) -> CoreResult<Option<String>> {
        Err(invalid("saved connection state is unavailable"))
    }
    fn set(&self, _: &str, _: &str) -> CoreResult<()> {
        Err(invalid("saved connection state is unavailable"))
    }
    fn delete(&self, _: &str) -> CoreResult<()> {
        Err(invalid("saved connection state is unavailable"))
    }
}

struct BlockedPlatform(BlockedCredentials);

impl crate::platform::PlatformServices for BlockedPlatform {
    fn credentials(&self) -> &dyn CredentialStore {
        &self.0
    }
    fn desktop_agent_credentials(&self) -> &dyn CredentialStore {
        &self.0
    }
    fn desktop_agent_disconnect_credentials(&self) -> &dyn CredentialStore {
        &self.0
    }
    fn set_launch_at_login(&self, _: bool) -> CoreResult<()> {
        Err(invalid("saved connection state is unavailable"))
    }
    fn open_local_root(&self, _: &Path) -> CoreResult<()> {
        Err(invalid("saved connection state is unavailable"))
    }
    fn open_drive_url(&self, _: &str) -> CoreResult<()> {
        Err(invalid("saved connection state is unavailable"))
    }
}
