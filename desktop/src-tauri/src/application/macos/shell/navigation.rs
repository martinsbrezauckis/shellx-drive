//! Native-to-frontend navigation requests for the macOS shell.

use tauri::Emitter;

const OPEN_REVIEWS_EVENT: &str = "shellx-drive-open-reviews";

pub(super) fn show_reviews(app: &tauri::AppHandle) {
    crate::application::background::show_window(app);
    let _ = app.emit(OPEN_REVIEWS_EVENT, ());
}

#[cfg(test)]
mod tests {
    use super::OPEN_REVIEWS_EVENT;

    #[test]
    fn review_tray_navigation_uses_the_shared_frontend_event() {
        assert_eq!(OPEN_REVIEWS_EVENT, "shellx-drive-open-reviews");
    }
}
