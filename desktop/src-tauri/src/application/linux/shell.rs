//! Linux Tauri shell, tray surface, and startup ownership.

use std::{ffi::OsStr, sync::Arc};

use shellx_drive_desktop_core::{DesktopState, Result as CoreResult, StateStore};
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::application::{
    background, commands, connection_commands, connections::ConnectionManager, review,
    root_discovery, tray_menu, tray_text, update_service, Runtime,
};

use crate::platform::unix::{desktop_session, instance::UnixDesktopInstanceLease};

use super::{app_updates, auth, candidate, disconnect, roots, sync};

pub(crate) fn run_from_args() -> i32 {
    let mut args = std::env::args_os();
    let _executable = args.next();
    let first_arg = args.next();
    if first_arg.as_deref() == Some(OsStr::new("--uninstall-cleanup")) {
        if args.next().is_some() {
            eprintln!("ShellX Drive Desktop uninstall cleanup accepts no additional arguments.");
            return 2;
        }
        return crate::application::unix_uninstall::run_uninstall_cleanup_with_lease();
    }
    let at_login = background::is_login_start(std::env::args_os().skip(1));
    if first_arg.is_some() && !at_login {
        eprintln!("ShellX Drive Desktop does not accept command-line arguments on Linux.");
        return 2;
    }
    let lease = match UnixDesktopInstanceLease::acquire_at_start(|| {
        !at_login && desktop_session::show_running_app()
    }) {
        Ok(Some(lease)) => lease,
        Ok(None) => {
            eprintln!("ShellX Drive Desktop is already running for this Linux user.");
            return 0;
        }
        Err(error) => {
            eprintln!("ShellX Drive Desktop could not acquire its process lease: {error}");
            return 1;
        }
    };
    run(lease, at_login)
}

fn run(_lease: UnixDesktopInstanceLease, at_login: bool) -> i32 {
    let runtime = match Runtime::new_linux() {
        Ok(runtime) => Arc::new(runtime),
        Err(error) => {
            eprintln!("ShellX Drive Desktop could not load its non-secret state: {error}");
            return 1;
        }
    };
    let manager = match ConnectionManager::load(Arc::clone(&runtime), Runtime::load_connection) {
        Ok(manager) => manager,
        Err(error) => {
            eprintln!("ShellX Drive Desktop could not load its connection catalog: {error}");
            return 1;
        }
    };
    crate::application::commands::restore_launch_at_login(&manager);
    let mut start = background::Start {
        at_login,
        ..Default::default()
    };
    for connection in manager.all_runtimes() {
        match update_service::reconcile_desktop_update_restart(&connection) {
            Ok(readback) => start.note_update(&readback),
            Err(error) => eprintln!(
                "ShellX Drive Desktop could not reconcile its pending update restart: {error}"
            ),
        }
        candidate::recover_at_startup(&connection);
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(runtime)
        .manage(manager)
        .manage(app_updates::PendingDesktopUpdate::default())
        .invoke_handler(tauri::generate_handler![
            commands::get_desktop_view,
            connection_commands::get_connections_view,
            connection_commands::begin_connection,
            connection_commands::complete_connection,
            connection_commands::save_connection,
            connection_commands::save_app_preferences,
            connection_commands::cancel_login,
            connection_commands::cancel_connection,
            connection_commands::remove_connection,
            connection_commands::replace_connection_folder,
            crate::application::desktop_agent::set_desktop_agent_control,
            commands::validate_server,
            auth::login_password,
            auth::continue_login,
            root_discovery::list_workspaces,
            root_discovery::list_workspace_page,
            commands::pick_local_root,
            roots::start_pair,
            super::add_root::add_root,
            roots::select_pair,
            sync::sync_now,
            sync::recheck_reviews,
            sync::set_paused,
            commands::set_launch_at_login,
            crate::application::sign_in_watch::sign_in_notice_shown,
            commands::open_local_folder,
            commands::open_drive,
            disconnect::disconnect,
            review::prepare_review_action,
            review::choose_review_action,
            app_updates::check_desktop_update,
            app_updates::install_desktop_update,
        ])
        .setup(move |app| {
            let handle = app.handle();
            background::create_window(handle, start)?;
            let running = handle.clone();
            desktop_session::on_second_start(move || background::show_window(&running));
            let manager = handle.state::<ConnectionManager>();
            tray_menu::create(handle)?;
            for connection in manager.all_runtimes() {
                if manager.may_sync(&connection)
                    && !connection.candidate_recovery_pending()
                    && connection.coordinator.snapshot().pair.is_some()
                {
                    sync::start_polling(handle, &connection);
                    let startup = handle.clone();
                    let startup_connection = Arc::clone(&connection);
                    tauri::async_runtime::spawn(async move {
                        if let Err(error) =
                            sync::sync_or_recheck(&startup, &startup_connection, false).await
                        {
                            eprintln!("ShellX Drive Linux startup sync did not complete: {error}");
                        }
                    });
                }
                crate::application::desktop_agent::start_polling(handle, &connection);
            }
            crate::application::desktop_agent::resume_agent_disconnect_completion(handle);
            if start.updated_by_person {
                update_service::show_after_update(handle);
            }
            Ok(())
        })
        .on_window_event(background::on_window_event)
        .on_menu_event(tray_menu::on_menu_event)
        .on_tray_icon_event(tray_menu::on_icon_event)
        .run(tauri::generate_context!())
        .expect("Tauri desktop shell failed");
    0
}

impl Runtime {
    pub(super) fn new_linux() -> CoreResult<Self> {
        let (store, state) = Self::load_state()?;
        Self::load_connection(store, state)
    }

    pub(crate) fn load_connection(store: StateStore, mut state: DesktopState) -> CoreResult<Self> {
        if disconnect::resume_linux_disconnect_cleanup(&store, &mut state).is_err() {
            state.last_error = Some(
                "Disconnect local cleanup remains pending; retry Disconnect to complete it."
                    .to_string(),
            );
            let _ = store.save(&state);
        }
        Ok(Self::from_loaded_state(
            Box::new(crate::platform::unix::UnixPlatformServices::default()),
            store,
            state,
        ))
    }
}

pub(crate) fn update_tray(app: &AppHandle, _runtime: &Runtime) {
    tray_menu::update(app);
}

pub(super) fn notify_actionable(app: &AppHandle, runtime: &Runtime, error_is_persistent: bool) {
    if !runtime.coordinator.should_notify(error_is_persistent) {
        return;
    }
    let view = runtime.view();
    let body = tray_text::notification(view.status, view.review_count, view.error.is_some());
    let _ = app
        .notification()
        .builder()
        .title("ShellX Drive")
        .body(&body)
        .show();
}
