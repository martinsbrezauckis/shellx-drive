use super::*;
use crate::application::review::answers::answer_review;

pub(crate) async fn choose_review_action_impl(
    app: &AppHandle,
    runtime: &Runtime,
    review_id: String,
    action: shellx_drive_desktop_core::ReviewAction,
    confirmation_id: String,
) -> Result<DesktopView, String> {
    let manager = app.state::<ConnectionManager>();
    let refresh = roots::refresh_authorized_roots(runtime);
    let answered = answer_review(
        runtime,
        &manager,
        &review_id,
        action,
        &confirmation_id,
        refresh,
    )
    .await?;
    settle(app, runtime, answered)
}
