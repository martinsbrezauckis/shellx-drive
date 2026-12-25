//! Tauri commands that are independent of filesystem publication.
//!
//! These commands compile with every desktop-shell target. They deliberately
//! stop at the platform-services boundary: pairing, sync execution, review
//! execution, and disconnect cleanup remain native-adapter work.

use serde::Serialize;
use shellx_drive_desktop_core::{DesktopError, DriveHttpClient, Result as CoreResult};
use tauri::{Manager, State};
use tauri_plugin_dialog::DialogExt;

use super::{ConnectionManager, DesktopView, Runtime};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ServerReply {
    normalized_url: String,
    setup_required: bool,
}

/// Validate the current signed-in server through the same bounded HTTP client
/// used by the Settings screen. It accepts no remote-supplied URL.
pub(crate) async fn validate_current_server(runtime: &Runtime) -> CoreResult<ServerReply> {
    runtime.ensure_disconnect_cleanup_complete()?;
    runtime.require_candidate_recovery_complete()?;
    let session = runtime.current_session()?;
    let client = DriveHttpClient::new(&session.server_url)?;
    let validation = client.validate_server().await?;
    Ok(ServerReply {
        normalized_url: validation.normalized_url,
        setup_required: validation.setup_required,
    })
}

#[tauri::command]
pub(crate) fn get_desktop_view(
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
) -> Result<DesktopView, String> {
    Ok(manager
        .resolve(connection_id.as_deref())
        .map_err(present_error)?
        .view())
}

#[tauri::command]
pub(crate) async fn validate_server(
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
    server_url: String,
) -> Result<ServerReply, String> {
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(present_error)?;
    runtime
        .ensure_disconnect_cleanup_complete()
        .map_err(present_error)?;
    let client = DriveHttpClient::new(&server_url).map_err(present_error)?;
    let validation = client.validate_server().await.map_err(present_error)?;
    Ok(ServerReply {
        normalized_url: validation.normalized_url,
        setup_required: validation.setup_required,
    })
}

#[tauri::command]
pub(crate) async fn pick_local_root(window: tauri::WebviewWindow) -> Option<String> {
    let _question = super::background::OpenQuestion::new(window.app_handle());
    await_folder_choice(|complete| {
        // Without an owner the picker can lie behind the app, which then looks frozen.
        // The library ignores it on Linux, where the desktop keeps the picker in front.
        let picker = window.dialog().file().set_parent(&window);
        picker.pick_folder(move |folder| {
            complete(
                folder
                    .and_then(|folder| folder.into_path().ok())
                    .map(|folder| folder.display().to_string()),
            );
        });
    })
    .await
}

/// Wait for the dialog plugin's non-blocking completion callback on a worker.
///
/// The plugin schedules its GTK/AppKit/Win32 picker on Tauri's main thread.
/// A synchronous command must not wait there for that callback.
async fn await_folder_choice(
    start: impl FnOnce(Box<dyn FnOnce(Option<String>) + Send>),
) -> Option<String> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    start(Box::new(move |choice| {
        let _ = sender.send(choice);
    }));
    tauri::async_runtime::spawn_blocking(move || receiver.recv().ok().flatten())
        .await
        .ok()
        .flatten()
}

#[tauri::command]
pub(crate) async fn set_launch_at_login(
    manager: State<'_, ConnectionManager>,
    enabled: bool,
) -> Result<DesktopView, String> {
    let runtime = manager.app_service_runtime();
    let saved = super::connection_commands::persist_launch_preference(&manager, enabled)
        .map_err(present_error)?;
    let mut view = runtime.view();
    view.launch_at_login = saved.preferences.launch_at_login;
    Ok(view)
}

#[tauri::command]
pub(crate) fn open_local_folder(
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
) -> Result<DesktopView, String> {
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(present_error)?;
    if let Some(base) = runtime.coordinator.snapshot().sync_root_base {
        runtime
            .platform
            .open_local_root(&base)
            .map_err(present_error)?;
        return Ok(runtime.view());
    }
    let pair = runtime
        .coordinator
        .snapshot()
        .pair
        .ok_or_else(|| "Add a server and choose a location first.".to_string())?;
    runtime
        .platform
        .open_local_root(&pair.local_root)
        .map_err(present_error)?;
    Ok(runtime.view())
}

#[tauri::command]
pub(crate) fn open_drive(
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
) -> Result<DesktopView, String> {
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(present_error)?;
    let pair = runtime
        .coordinator
        .snapshot()
        .pair
        .ok_or_else(|| "Add a server and choose a location first.".to_string())?;
    runtime
        .platform
        .open_drive_url(&pair.server_url)
        .map_err(present_error)?;
    Ok(runtime.view())
}

/// Repair the login entry at every start, for example after the app was moved.
/// On the first start the person has not chosen anything yet.
pub(crate) fn restore_launch_at_login(manager: &ConnectionManager) {
    let preferences = manager.preferences();
    if !preferences.initialized {
        return;
    }
    let runtime = manager.app_service_runtime();
    if let Err(error) = set_login_entry(&runtime, preferences.launch_at_login) {
        runtime.coordinator.record_error(present_error(error));
        let _ = runtime.save();
    }
}

pub(crate) fn set_login_entry(runtime: &Runtime, enabled: bool) -> CoreResult<()> {
    let result = runtime.platform.set_launch_at_login(enabled);
    result.map_err(|error| match error {
        DesktopError::InvalidState(_) | DesktopError::UnsafePath(_) => error,
        error => DesktopError::InvalidState(format!("launch at login failed: {error}")),
    })
}

/// Every error that a person sees in the window comes through here. The window
/// gets the text for people, and the technical one goes to the log.
pub(crate) fn present_error(error: DesktopError) -> String {
    let text = error.for_person();
    let technical = error.to_string();
    if technical != text {
        eprintln!("ShellX Drive: {technical}");
    }
    text
}

/// Why a sign-in did not work. When another server here has this account already,
/// the window offers to open that one, by its ID.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SignInError {
    message: String,
    existing_connection_id: Option<String>,
}

impl From<DesktopError> for SignInError {
    fn from(error: DesktopError) -> Self {
        let existing_connection_id = match &error {
            DesktopError::AccountAlreadyHere { connection_id, .. } => Some(connection_id.clone()),
            _ => None,
        };
        Self {
            message: present_error(error),
            existing_connection_id,
        }
    }
}

impl From<String> for SignInError {
    fn from(message: String) -> Self {
        Self {
            message,
            existing_connection_id: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::Path,
        sync::{Arc, Mutex},
    };

    use shellx_drive_desktop_core::{
        CredentialStore, DesktopState, FakeCredentialStore, StateStore,
    };

    use super::*;
    use crate::application::connection_commands::persist_launch_preference;

    struct TestPlatform {
        credentials: FakeCredentialStore,
        autostart: Arc<Mutex<Vec<bool>>>,
    }

    impl crate::platform::PlatformServices for TestPlatform {
        fn credentials(&self) -> &dyn CredentialStore {
            &self.credentials
        }

        fn desktop_agent_credentials(&self) -> &dyn CredentialStore {
            &self.credentials
        }

        fn desktop_agent_disconnect_credentials(&self) -> &dyn CredentialStore {
            &self.credentials
        }

        fn set_launch_at_login(&self, enabled: bool) -> CoreResult<()> {
            self.autostart.lock().expect("autostart lock").push(enabled);
            Ok(())
        }

        fn open_local_root(&self, _: &Path) -> CoreResult<()> {
            Ok(())
        }

        fn open_drive_url(&self, _: &str) -> CoreResult<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_sign_in_carries_the_server_that_has_the_account_beside_its_text() {
        let error = DesktopError::AccountAlreadyHere {
            connection_id: "id-of-work".to_string(),
            name: "Work (connection other)".to_string(),
        };
        let sent = serde_json::to_value(SignInError::from(error)).unwrap();
        assert_eq!(sent["existingConnectionId"], "id-of-work");
        let text = sent["message"].as_str().unwrap();
        assert!(text.contains("Work (connection other)"), "{text}");
        assert!(!text.contains("id-of-work"), "{text}");
        let other = serde_json::to_value(SignInError::from(DesktopError::SyncPaused)).unwrap();
        assert!(other["existingConnectionId"].is_null());
    }

    #[test]
    fn launch_preference_uses_the_platform_boundary_and_persists() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let autostart = Arc::new(Mutex::new(Vec::new()));
        let runtime = Runtime::from_loaded_state(
            Box::new(TestPlatform {
                credentials: FakeCredentialStore::default(),
                autostart: Arc::clone(&autostart),
            }),
            StateStore::new(directory.path().join("state.json")),
            DesktopState::default(),
        );
        let manager = ConnectionManager::load(Arc::new(runtime), |_, _| {
            unreachable!("no saved connection")
        })
        .expect("fresh catalog");

        persist_launch_preference(&manager, false).expect("persist launch preference");

        assert_eq!(*autostart.lock().expect("autostart lock"), vec![false]);
        assert!(!manager.preferences().launch_at_login);
    }

    /// The person has not chosen anything yet: "Launch at login" is only ticked
    /// in the form, and the entry would stay when the app is removed again.
    #[test]
    fn the_first_start_makes_no_login_entry_before_the_preferences_are_saved() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let autostart = Arc::new(Mutex::new(Vec::new()));
        let runtime = Runtime::from_loaded_state(
            Box::new(TestPlatform {
                credentials: FakeCredentialStore::default(),
                autostart: Arc::clone(&autostart),
            }),
            StateStore::new(directory.path().join("state.json")),
            DesktopState::default(),
        );
        let manager = ConnectionManager::load(Arc::new(runtime), |_, _| {
            unreachable!("no saved connection")
        })
        .expect("fresh catalog");
        let made = || autostart.lock().expect("autostart lock").clone();

        restore_launch_at_login(&manager);
        assert!(manager.preferences().launch_at_login);
        assert_eq!(made(), Vec::<bool>::new());

        manager
            .save_preferences("system".to_string(), true, 20)
            .expect("save preferences");
        restore_launch_at_login(&manager);
        assert_eq!(made(), vec![true]);
    }

    #[test]
    fn folder_choice_returns_the_nonblocking_dialog_callback_value() {
        let selected = tauri::async_runtime::block_on(await_folder_choice(|complete| {
            complete(Some("/tmp/shellx-drive-folder".to_string()));
        }));

        assert_eq!(selected.as_deref(), Some("/tmp/shellx-drive-folder"));

        let cancelled = tauri::async_runtime::block_on(await_folder_choice(|complete| {
            complete(None);
        }));

        assert_eq!(cancelled, None);
    }
}
