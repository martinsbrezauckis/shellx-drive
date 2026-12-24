use tokio::task::JoinHandle;

use super::AppState;

/// Free the content of versions that saves dropped at the version limit.
pub(super) fn free_content(state: &AppState) -> JoinHandle<()> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        match crate::routes::files::free_dropped_version_content(&state) {
            Ok(0) => {}
            Ok(versions) => tracing::info!(versions, "freed content of dropped file versions"),
            Err(error) => {
                tracing::warn!(%error, "could not free content of dropped file versions")
            }
        }
    })
}
