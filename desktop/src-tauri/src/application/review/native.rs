//! Native confirmation binds a current review witness before executor admission.

use std::future::Future;

use shellx_drive_desktop_core::{
    resolve_review_decision, sync_pair_id, ReviewAction, ReviewDecision,
};
use tauri::WebviewWindow;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use super::{ensure_review_confirmation_pair, Runtime};

pub(super) fn native_review_prompt(
    runtime: &Runtime,
    review_id: &str,
    action: ReviewAction,
    confirmation_id: &str,
) -> Result<String, String> {
    runtime
        .require_candidate_recovery_complete()
        .map_err(|error| error.to_string())?;
    let (pair_id, fingerprint) = {
        let pending = runtime
            .pending_review_confirmation
            .lock()
            .expect("review confirmation lock");
        let pending = pending
            .as_ref()
            .ok_or_else(|| "That review action is no longer pending confirmation.".to_string())?;
        (pending.pair_id.clone(), pending.fingerprint.clone())
    };
    ensure_review_confirmation_pair(
        runtime,
        &pair_id,
        review_id,
        action,
        confirmation_id,
        &fingerprint,
    )
    .map_err(|error| error.to_string())?;
    let state = runtime.coordinator.snapshot();
    let pair = state
        .pair
        .as_ref()
        .ok_or_else(|| "The selected Drive location changed. Recheck this review.".to_string())?;
    if sync_pair_id(pair) != pair_id {
        return Err("The selected Drive location changed. Recheck this review.".to_string());
    }
    let item = state
        .reviews
        .iter()
        .find(|item| item.id == review_id)
        .ok_or_else(|| "That review item is no longer pending.".to_string())?;
    let thing = if item.is_directory { "folder" } else { "file" };
    let action_copy = match resolve_review_decision(item, action)
        .map_err(|error| error.to_string())?
    {
        ReviewDecision::TrashRemote => format!("Move this {thing} to Drive trash"),
        ReviewDecision::RestoreLocal => format!("Restore this {thing} to the local Drive folder"),
        ReviewDecision::RecoverLocal => "Move this local copy to recovery".to_string(),
        ReviewDecision::RestoreRemote => format!("Restore this {thing} to Drive"),
        ReviewDecision::RemoveRetainedRoot => {
            "Move this retained local Drive root to recovery and remove its pairing".to_string()
        }
    };
    let root_name = pair
        .remote_root_name
        .as_deref()
        .unwrap_or(&pair.workspace_name);
    Ok(format!(
        "{action_copy}?\n\nDrive location: {}\nItem: {}\nAffected descendants: {}\n\nThis requires confirmation in the native desktop dialog.",
        shown_name(root_name),
        shown_name(&item.relative_path.to_string_lossy()),
        item.descendant_count
    ))
}

/// Escape what could add a line to the question or reorder its text, and leave
/// everything else, such as backslashes and accents, as it is.
fn shown_name(name: &str) -> String {
    let mut shown = String::with_capacity(name.len() + 2);
    shown.push('"');
    for character in name.chars() {
        let hidden = character.is_control()
            || matches!(character, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        if hidden {
            shown.extend(character.escape_default());
        } else {
            shown.push(character);
        }
    }
    shown.push('"');
    shown
}

pub(super) async fn show_native_review_dialog(window: &WebviewWindow, prompt: String) -> bool {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // Without an owner the dialog can lie behind the app, which then looks frozen.
    window
        .dialog()
        .message(prompt)
        .parent(window)
        .title("Confirm ShellX Drive review action")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Confirm action".to_string(),
            "Cancel".to_string(),
        ))
        .show(move |confirmed| {
            let _ = sender.send(confirmed);
        });
    receiver.await.unwrap_or(false)
}

pub(super) async fn execute_after_native_choice<T, F, Fut>(
    confirmed: bool,
    execute: F,
) -> Result<T, String>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    if !confirmed {
        return Err("Native confirmation was cancelled; no review action was applied.".to_string());
    }
    execute().await
}
