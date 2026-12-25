//! A button of a question in the macOS app. What it does is the same as on Linux.

use super::*;
use crate::application::review::answers::answer_review;
use shellx_drive_desktop_core::ReviewAction;
use tauri::Manager;

pub(crate) async fn choose_review_action_impl(
    app: &tauri::AppHandle,
    runtime: &Runtime,
    review_id: String,
    action: ReviewAction,
    confirmation_id: String,
) -> Result<DesktopView, String> {
    let manager = app.state::<ConnectionManager>();
    let refresh = pairing::refresh_authorized_roots(runtime);
    let answered = answer_review(
        runtime,
        &manager,
        &review_id,
        action,
        &confirmation_id,
        refresh,
    )
    .await?;
    sync::settle_result(app, runtime, answered)
}
