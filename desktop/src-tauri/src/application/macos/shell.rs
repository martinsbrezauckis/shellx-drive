//! macOS Tauri shell and tray projection.

use std::{ffi::OsStr, sync::Arc};

use tauri::{Manager, State};
use tauri_plugin_notification::NotificationExt;

use crate::{
    application::{background, tray_menu, tray_text, update_service},
    platform::unix::instance::UnixDesktopInstanceLease,
};

use super::*;

mod navigation;
mod tray_sync;

pub(super) fn run_from_args() -> i32 {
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
        eprintln!("ShellX Drive Desktop does not accept command-line arguments on macOS.");
        return 2;
    }
    // Finder and the Dock tell the running app themselves that it is wanted.
    let lease = match UnixDesktopInstanceLease::acquire_at_start(|| false) {
        Ok(Some(lease)) => lease,
        Ok(None) => return 0,
        Err(error) => {
            eprintln!("ShellX Drive Desktop could not acquire its macOS process lease: {error}");
            return 1;
        }
    };
    run(lease, at_login)
}

fn run(_lease: UnixDesktopInstanceLease, at_login: bool) -> i32 {
    let _no_app_nap = crate::platform::unix::app_nap::keep_away();
    let runtime = match Runtime::load_macos() {
        Ok(runtime) => Arc::new(runtime),
        Err(error) => {
            eprintln!("ShellX Drive Desktop could not load its non-secret state: {error}");
            return 1;
        }
    };
    let manager = match ConnectionManager::load(Arc::clone(&runtime), Runtime::load_connection) {
        Ok(manager) => manager,
        Err(error) => {
            eprintln!("ShellX Drive Desktop could not load its server connections: {error}");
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
            Err(error) => eprintln!("ShellX Drive Desktop could not reconcile a connection's pending update restart: {error}"),
        }
        if !connection
            .coordinator
            .snapshot()
            .has_pending_disconnect_cleanup()
        {
            candidate_recovery::recover_at_startup(&connection);
        }
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(runtime)
        .manage(manager)
        .manage(updates::PendingDesktopUpdate::default())
        .invoke_handler(tauri::generate_handler![
            super::super::commands::get_desktop_view,
            super::super::connection_commands::get_connections_view,
            super::super::connection_commands::begin_connection,
            super::super::connection_commands::complete_connection,
            super::super::connection_commands::save_connection,
            super::super::connection_commands::save_app_preferences,
            super::super::connection_commands::cancel_login,
            super::super::connection_commands::cancel_connection,
            super::super::connection_commands::remove_connection,
            super::super::connection_commands::replace_connection_folder,
            super::super::desktop_agent::set_desktop_agent_control,
            super::super::commands::validate_server,
            auth::login_password,
            auth::continue_login,
            super::super::root_discovery::list_workspaces,
            super::super::root_discovery::list_workspace_page,
            super::super::commands::pick_local_root,
            pairing::start_pair,
            super::add_root::add_root,
            pairing::select_pair,
            sync::sync_now,
            sync::recheck_reviews,
            set_paused,
            super::super::commands::set_launch_at_login,
            crate::application::sign_in_watch::sign_in_notice_shown,
            super::super::commands::open_local_folder,
            super::super::commands::open_drive,
            offboarding::disconnect,
            super::super::review::prepare_review_action,
            super::super::review::choose_review_action,
            updates::check_desktop_update,
            updates::install_desktop_update,
        ])
        .setup(move |app| {
            let handle = app.handle();
            background::create_window(handle, start)?;
            let manager = handle.state::<ConnectionManager>();
            tray_menu::create(handle)?;
            for connection in manager.all_runtimes() {
                if connection.coordinator.snapshot().pair.is_some() && manager.may_sync(&connection)
                {
                    super::super::desktop_agent::start_polling(handle, &connection);
                }
                if manager.may_sync(&connection)
                    && !connection.candidate_recovery_pending()
                    && connection.coordinator.snapshot().pair.is_some()
                {
                    sync::start_polling(handle, &connection);
                    let startup = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let runtime = connection;
                        let _ = sync::sync_now_impl(&startup, &runtime).await;
                    });
                }
            }
            super::super::desktop_agent::resume_agent_disconnect_completion(handle);
            if start.updated_by_person {
                update_service::show_after_update(handle);
            }
            Ok(())
        })
        .on_window_event(background::on_window_event)
        .on_menu_event(tray_menu::on_menu_event)
        .on_tray_icon_event(tray_menu::on_icon_event)
        .build(tauri::generate_context!())
        .expect("Tauri desktop shell failed")
        .run(|app, event| {
            // The Dock, Finder and `open` ask the running app for its window.
            if let tauri::RunEvent::Reopen { .. } = event {
                background::show_window(app);
            }
        });
    0
}

#[tauri::command]
async fn set_paused(
    app: tauri::AppHandle,
    manager: State<'_, ConnectionManager>,
    connection_id: Option<String>,
    paused: bool,
) -> Result<DesktopView, String> {
    manager.ensure_mutation_allowed().map_err(macos_error)?;
    let runtime = manager
        .resolve(connection_id.as_deref())
        .map_err(macos_error)?;
    lifecycle::persist_paused_state(&runtime, paused)
        .await
        .map_err(macos_error)?;
    update_tray(&app, &runtime);
    Ok(runtime.view())
}

pub(crate) fn update_tray(app: &tauri::AppHandle, _runtime: &Runtime) {
    tray_menu::update(app);
}

pub(super) fn notify_actionable(
    app: &tauri::AppHandle,
    runtime: &Runtime,
    error_is_persistent: bool,
) {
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
