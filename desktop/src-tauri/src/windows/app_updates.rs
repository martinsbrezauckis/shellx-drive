//! Signed desktop-client updater commands shared by Windows and Linux shells.

use tauri::{ipc::Channel, AppHandle, State};

use crate::application::{
    update_service::{present_update_error, DesktopUpdateEvent, DesktopUpdateInfo},
    Runtime,
};

pub(super) use crate::application::update_service::DesktopUpdateService as PendingDesktopUpdate;

#[tauri::command]
pub(super) async fn check_desktop_update(
    app: AppHandle,
    service: State<'_, PendingDesktopUpdate>,
) -> Result<Option<DesktopUpdateInfo>, String> {
    service.check(&app).await.map_err(present_update_error)
}

#[tauri::command]
pub(super) async fn install_desktop_update(
    app: AppHandle,
    runtime: State<'_, std::sync::Arc<Runtime>>,
    service: State<'_, PendingDesktopUpdate>,
    candidate_id: String,
    events: Channel<DesktopUpdateEvent>,
) -> Result<(), String> {
    service
        .install(&app, &runtime, &candidate_id, |event| {
            let _ = events.send(event);
        })
        .await
        .map_err(present_update_error)
}
