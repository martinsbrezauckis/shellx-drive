//! The words of the tray and of the notifications, the same on all three systems
//! and the same as in the window (`ui-state.mjs`).

use super::connections::{ConnectionView, ConnectionsView};

pub(crate) fn status_label(connection: &ConnectionView) -> &'static str {
    if connection.view.disconnect_cleanup_pending {
        return "Removing";
    }
    label(connection.view.status)
}

fn label(status: &str) -> &'static str {
    match status {
        "needs_setup" => "Needs setup",
        "needs_reconnect" => "Needs sign-in",
        "synced" => "Synced",
        "syncing" => "Syncing",
        "paused" => "Paused",
        "offline" => "Offline",
        "needs_review" => "Needs review",
        _ => "Error",
    }
}

/// What the tray says about all servers together.
pub(crate) fn summary(view: &ConnectionsView) -> String {
    match view.connections.as_slice() {
        [] => "ShellX Drive".to_string(),
        [only] => format!("ShellX Drive — {}", status_label(only)),
        many => {
            let labels: Vec<_> = many.iter().map(status_label).collect();
            format!("ShellX Drive — {}", together(&labels))
        }
    }
}

fn together(labels: &[&str]) -> String {
    let with = |wanted: &[&str]| labels.iter().filter(|label| wanted.contains(label)).count();
    let all = labels.len();
    // What is paused does not go on, so it is not among the synced ones.
    let paused = match with(&["Paused"]) {
        0 => String::new(),
        count => format!(", {count} of {all} servers paused"),
    };
    match all - with(&["Synced", "Syncing", "Paused"]) {
        0 if with(&["Syncing"]) > 0 => format!("Syncing{paused}"),
        0 if with(&["Paused"]) == all => "Paused".to_string(),
        0 => format!("Synced{paused}"),
        1 => format!("1 of {all} servers needs attention"),
        count => format!("{count} of {all} servers need attention"),
    }
}

/// With questions open the status does not tell of an error. The notification does,
/// because the error may be the only thing that is new.
pub(crate) fn notification(status: &str, questions: usize, error: bool) -> String {
    let start = match error {
        true => "A server needs your attention, and there",
        false => "There",
    };
    match (status, questions) {
        ("needs_review", 1) => format!("{start} is 1 question about your files."),
        ("needs_review", count) => format!("{start} are {count} questions about your files."),
        _ => "A server needs your attention. Open ShellX Drive to see why.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_servers_are_summed_up_in_one_plain_line() {
        for (labels, expected) in [
            (["Synced", "Synced", "Synced"], "Synced"),
            (
                ["Synced", "Syncing", "Paused"],
                "Syncing, 1 of 3 servers paused",
            ),
            (["Paused", "Paused", "Paused"], "Paused"),
            (
                ["Paused", "Synced", "Synced"],
                "Synced, 1 of 3 servers paused",
            ),
            (
                ["Paused", "Synced", "Paused"],
                "Synced, 2 of 3 servers paused",
            ),
            (
                ["Paused", "Synced", "Offline"],
                "1 of 3 servers needs attention",
            ),
            (
                ["Synced", "Offline", "Syncing"],
                "1 of 3 servers needs attention",
            ),
            (
                ["Removing", "Needs sign-in", "Synced"],
                "2 of 3 servers need attention",
            ),
        ] {
            assert_eq!(together(&labels), expected);
        }
    }

    #[test]
    fn a_notification_counts_the_questions() {
        assert_eq!(
            notification("needs_review", 1, false),
            "There is 1 question about your files."
        );
        assert_eq!(
            notification("needs_review", 4, false),
            "There are 4 questions about your files."
        );
        assert!(notification("error", 0, true).contains("Open ShellX Drive"));
        // The same number a second time would tell nothing new.
        assert_eq!(
            notification("needs_review", 4, true),
            "A server needs your attention, and there are 4 questions about your files."
        );
    }
}
