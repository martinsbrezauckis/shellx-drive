//! Windows startup, tray, notification, and Tauri application shell.

use super::app_updates::PendingDesktopUpdate;
use super::*;
use crate::application::{background, tray_menu, tray_text};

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

pub(super) fn user_error(error: DesktopError) -> String {
    crate::application::commands::present_error(error)
}

pub(super) fn run_from_args() -> i32 {
    let mut args = std::env::args_os();
    let _executable = args.next();
    let first_arg = args.next();
    let uninstall_cleanup =
        first_arg.as_deref() == Some(std::ffi::OsStr::new("--uninstall-cleanup"));
    if uninstall_cleanup && args.next().is_some() {
        eprintln!("ShellX Drive Desktop uninstall cleanup accepts no additional arguments.");
        return 2;
    }
    let at_login = background::is_login_start(std::env::args_os().skip(1));
    if !uninstall_cleanup && first_arg.is_some() && !at_login {
        eprintln!("ShellX Drive Desktop does not accept command-line arguments on Windows.");
        return 2;
    }
    let mut answered = false;
    let lease = if uninstall_cleanup {
        instance_lock::DesktopInstanceLease::acquire()
    } else {
        instance_lock::DesktopInstanceLease::acquire_at_start(|| {
            answered = !at_login && second_start::show_running_app();
            answered
        })
    };
    let instance_lease = match lease {
        Ok(Some(lease)) => lease,
        Ok(None) if uninstall_cleanup => {
            eprintln!("ShellX Drive Desktop must be closed before uninstall cleanup.");
            return 1;
        }
        Ok(None) if answered || at_login => return 0,
        Ok(None) => {
            eprintln!(
                "ShellX Drive Desktop is already running in another Windows session. Close it there before continuing."
            );
            return 1;
        }
        Err(error) => {
            eprintln!("ShellX Drive Desktop could not acquire its process lease: {error}");
            return 1;
        }
    };
    if uninstall_cleanup {
        // The NSIS hook can remove the app only after interactive Disconnect
        // has finished. This flag cannot read credentials or retire sessions.
        return if uninstall_offboarding::verify_disconnected_and_remove_startup().is_ok() {
            0
        } else {
            eprintln!("Open ShellX Drive and choose Remove server for each server, then retry uninstall. Synced files and saved sign-ins were kept.");
            1
        };
    }

    run(instance_lease, at_login)
}

fn run(_instance_lease: instance_lock::DesktopInstanceLease, at_login: bool) -> i32 {
    let runtime = match Runtime::new() {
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
    // A pending-candidate slot can represent a write that completed just
    // before a provider error or process crash. Reconcile it before allowing
    // automatic sync to use any canonical credential.
    let mut start = background::Start {
        at_login,
        ..Default::default()
    };
    for runtime in manager.all_runtimes() {
        match crate::application::update_service::reconcile_desktop_update_restart(&runtime) {
            Ok(readback) => start.note_update(&readback),
            Err(error) => eprintln!("ShellX Drive Desktop could not reconcile a connection's pending update restart: {error}"),
        }
        runtime.set_candidate_recovery_pending(true);
        // An interrupted Disconnect owns the exact candidate and canonical slots
        // already captured in its durable cleanup journal. Startup recovery must
        // not promote or remove one of those slots outside that journal.
        let disconnect_cleanup_pending = runtime
            .coordinator
            .snapshot()
            .has_pending_disconnect_cleanup();
        if !disconnect_cleanup_pending
            && recover_staged_candidates_before_polling(&runtime).is_err()
        {
            runtime
                .coordinator
                .record_error(CANDIDATE_RECOVERY_PAUSED_ERROR);
            let _ = runtime.save();
        }
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(runtime)
        .manage(manager)
        .manage(PendingDesktopUpdate::default())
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
            login_password,
            continue_login,
            super::super::root_discovery::list_workspaces,
            super::super::root_discovery::list_workspace_page,
            super::super::commands::pick_local_root,
            root_sync::start_pair,
            root_sync::add_root,
            pair_selection::select_pair,
            sync_runtime::sync_now,
            sync_runtime::recheck_reviews,
            set_paused,
            super::super::commands::set_launch_at_login,
            crate::application::sign_in_watch::sign_in_notice_shown,
            super::super::commands::open_local_folder,
            super::super::commands::open_drive,
            disconnect,
            super::super::review::prepare_review_action,
            super::super::review::choose_review_action,
            app_updates::check_desktop_update,
            app_updates::install_desktop_update,
        ])
        .setup(move |app| {
            let handle = app.handle();
            background::create_window(handle, start)?;
            let running = handle.clone();
            second_start::on_second_start(move || background::show_window(&running));
            let manager = handle.state::<ConnectionManager>();
            tray_menu::create(handle)?;
            for connection_runtime in manager.all_runtimes() {
                if connection_runtime.coordinator.snapshot().pair.is_some()
                    && manager.may_sync(&connection_runtime)
                {
                    super::super::desktop_agent::start_polling(handle, &connection_runtime);
                }
                if !connection_runtime.candidate_recovery_pending()
                    && connection_runtime.coordinator.snapshot().pair.is_some()
                    && manager.may_sync(&connection_runtime)
                {
                    start_polling(handle, &connection_runtime);
                    // Startup is an authority boundary too: refresh roots now
                    // rather than leaving a revoked retained tree eligible for
                    // the poll interval. The poller remains the periodic path.
                    let startup = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let runtime = connection_runtime;
                        let state = runtime.coordinator.snapshot();
                        let result = if state.reviews.is_empty() {
                            sync_now_impl(&startup, &runtime).await
                        } else {
                            recheck_reviews_impl(&startup, &runtime).await
                        };
                        if let Err(error) = result {
                            eprintln!(
                                "ShellX Drive startup root refresh did not complete: {error}"
                            );
                        }
                    });
                }
            }
            super::super::desktop_agent::resume_agent_disconnect_completion(handle);
            if start.updated_by_person {
                crate::application::update_service::show_after_update(handle);
            }
            Ok(())
        })
        .on_window_event(background::on_window_event)
        .on_menu_event(tray_menu::on_menu_event)
        .on_tray_icon_event(tray_menu::on_icon_event)
        .build(tauri::generate_context!())
        .expect("Tauri desktop shell failed")
        .run(|_, event| {
            use tauri::RunEvent::{Exit, ExitRequested};
            if matches!(event, ExitRequested { .. } | Exit) {
                second_start::stop_listening();
            }
        });
    0
}
