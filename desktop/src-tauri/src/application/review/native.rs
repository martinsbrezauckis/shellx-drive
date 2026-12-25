//! Native confirmation binds a current review witness before executor admission.

use std::future::Future;

use shellx_drive_desktop_core::{
    resolve_review_decision, sync_pair_id, ReviewAction, ReviewDecision,
};
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use super::{ensure_review_confirmation_pair, present_error, Runtime};

pub(super) fn native_review_prompt(
    runtime: &Runtime,
    review_id: &str,
    action: ReviewAction,
    confirmation_id: &str,
) -> Result<String, String> {
    runtime
        .require_candidate_recovery_complete()
        .map_err(present_error)?;
    let (pair_id, fingerprint) = {
        let pending = runtime
            .pending_review_confirmation
            .lock()
            .expect("review confirmation lock");
        let pending = pending
            .as_ref()
            .ok_or_else(|| super::NOT_OPEN.to_string())?;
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
    .map_err(present_error)?;
    let state = runtime.coordinator.snapshot();
    let pair = state
        .pair
        .as_ref()
        .ok_or_else(|| super::OTHER_LOCATION_OPEN.to_string())?;
    if sync_pair_id(pair) != pair_id {
        return Err(super::OTHER_LOCATION_OPEN.to_string());
    }
    let item = state
        .reviews
        .iter()
        .find(|item| item.id == review_id)
        .ok_or_else(|| super::NOT_OPEN.to_string())?;
    let thing = if item.is_directory { "folder" } else { "file" };
    let decision = resolve_review_decision(item, action).map_err(present_error)?;
    let action_copy = match decision {
        ReviewDecision::TrashRemote => format!("Move this {thing} to Drive trash"),
        ReviewDecision::RestoreLocal => format!("Restore this {thing} to the local Drive folder"),
        ReviewDecision::RecoverLocal => {
            format!("Move the local copy of this {thing} to recovery")
        }
        ReviewDecision::RestoreRemote => format!("Restore this {thing} to Drive"),
        ReviewDecision::RemoveRetainedRoot => {
            "Move the local folder of this location to recovery and remove the location from this app"
                .to_string()
        }
    };
    let root_name = pair
        .remote_root_name
        .as_deref()
        .unwrap_or(&pair.workspace_name);
    if decision == ReviewDecision::RemoveRetainedRoot {
        return Ok(format!(
            "{action_copy}?\n\nLocation: {}\nFolder: {}\n\nThis affects the folder and everything in it.",
            shown_name(root_name),
            shown_name(&pair.local_root.to_string_lossy()),
        ));
    }
    // The page asks the same in ui-state.mjs, with the same words.
    let affected = match (item.is_directory, item.descendant_count) {
        (false, _) => "this file".to_string(),
        (true, 0) => "this empty folder".to_string(),
        (true, 1) => "this folder and 1 item in it".to_string(),
        (true, items) => format!("this folder and {items} items in it"),
    };
    let label = if item.is_directory { "Folder" } else { "File" };
    Ok(format!(
        "{action_copy}?\n\nLocation: {}\n{label}: {}\n\nThis affects {affected}.",
        shown_name(root_name),
        shown_name(&item.relative_path.to_string_lossy()),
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
    let _question = crate::application::background::OpenQuestion::new(window.app_handle());
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // Without an owner the dialog can lie behind the app, which then looks frozen.
    window
        .dialog()
        .message(prompt)
        .parent(window)
        .title("ShellX Drive: confirm your answer")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Yes".to_string(),
            "Cancel".to_string(),
        ))
        .show(move |confirmed| {
            let _ = sender.send(confirmed);
        });
    receiver.await.unwrap_or(false)
}

/// Nothing after Cancel, which is an answer and no error.
pub(super) async fn execute_after_native_choice<T, F, Fut>(
    confirmed: bool,
    execute: F,
) -> Result<Option<T>, String>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    if !confirmed {
        return Ok(None);
    }
    execute().await.map(Some)
}
