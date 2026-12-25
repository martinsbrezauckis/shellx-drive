//! A server without a sign-in does not sync, and only the person can change that.
//! One worker looks at this state, whoever took the sign-in away. The page says
//! which servers it has shown on the screen; for another one the closed window
//! comes up, once until the sign-in is fine again.

use std::{
    collections::BTreeSet,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use tauri::{AppHandle, Manager};

use super::{background, tray_menu, ConnectionManager};

/// A panel, a password store and a network may need this long after a login.
const FIRST_LOOK: Duration = Duration::from_secs(30);
const NEXT_LOOK: Duration = Duration::from_secs(20);

/// Can this server sync with the sign-in that it has?
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SignIn {
    Fine,
    /// Never saved, or rejected by the server.
    Missing,
    /// Nobody can say now, or the person has stopped this server: the password
    /// store is locked, the server is paused or is being removed.
    Unknown,
}

/// The servers of which the person knows that they need a new sign-in.
static TOLD: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn told() -> MutexGuard<'static, BTreeSet<String>> {
    TOLD.lock().expect("told sign-ins lock")
}

/// The next server that the person does not know about.
fn untold(told: &mut BTreeSet<String>, servers: &[(String, SignIn)]) -> Option<String> {
    let is = |id: &String, state| servers.contains(&(id.clone(), state));
    told.retain(|id| is(id, SignIn::Missing) || is(id, SignIn::Unknown));
    let mut missing = servers.iter().filter(|(_, it)| *it == SignIn::Missing);
    missing
        .find(|(id, _)| !told.contains(id))
        .map(|(id, _)| id.clone())
}

/// In place of what was known: a server that the page no longer names is fine. A
/// page cannot always tell that its window is minimized. What it says then does
/// not count, and it says it again at its next refresh.
fn page_shows(
    told: &mut BTreeSet<String>,
    servers: Vec<String>,
    on_screen: bool,
) -> Result<(), &'static str> {
    if !on_screen {
        return Err("the window is not on the screen");
    }
    *told = servers.into_iter().collect();
    Ok(())
}

/// All servers that the page names now, also when there are none any more.
#[tauri::command]
pub(crate) fn sign_in_notice_shown(
    app: AppHandle,
    connection_ids: Vec<String>,
) -> Result<(), &'static str> {
    let on_screen = background::is_on_screen(&app);
    page_shows(&mut told(), connection_ids, on_screen)
}

/// `quiet`: the app has started without its window, so the first look also asks
/// whether the icon has a place.
pub(super) fn start(app: &AppHandle, mut quiet: bool) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_LOOK).await;
        loop {
            let app = app.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                if quiet && !crate::platform::icon_has_a_place() {
                    background::show_window(&app);
                }
                look(&app);
            })
            .await;
            quiet = false;
            tokio::time::sleep(NEXT_LOOK).await;
        }
    });
}

/// Nothing waits for this. A password store may take its time to answer.
fn look(app: &AppHandle) {
    let manager = app.state::<ConnectionManager>();
    let servers = manager.sign_ins();
    let Some(server) = untold(&mut told(), &servers) else {
        return;
    };
    // The others may have answered late, and the person was quicker.
    let still_missing = manager
        .sign_ins()
        .contains(&(server.clone(), SignIn::Missing));
    if still_missing && !background::is_on_screen(app) {
        told().insert(server.clone());
        tray_menu::open_server(app, &server);
    }
}

#[cfg(test)]
mod tests {
    use super::{SignIn::*, *};

    /// What one look finds, after what the page has said since the look before.
    #[test]
    fn a_server_stays_untold_until_the_page_or_the_window_has_shown_it() {
        let mut told = BTreeSet::new();
        let page = |ids: &[&str]| Some(ids.iter().map(|id| id.to_string()).collect::<Vec<_>>());
        for (page_shows_now, home, work, expected) in [
            (None, Fine, Fine, None),
            // Rejected in a pass, by "Add a location", or never saved: the same.
            (None, Missing, Fine, Some("home")),
            // The window was open, but with a form that hid it.
            (None, Missing, Fine, Some("home")),
            (page(&["home"]), Missing, Fine, None),
            // The store is locked for a while, or the server is paused.
            (None, Unknown, Fine, None),
            (None, Missing, Fine, None),
            (None, Missing, Missing, Some("work")),
            (page(&["home", "work"]), Missing, Missing, None),
            (None, Fine, Missing, None),
            (None, Missing, Missing, Some("home")),
            // Signed in again and rejected once more, all since the last look.
            (page(&["home", "work"]), Missing, Missing, None),
            (page(&["work"]), Missing, Missing, Some("home")),
            (page(&[]), Missing, Fine, Some("home")),
            // The person was quicker than the look.
            (None, Fine, Fine, None),
            (None, Unknown, Unknown, None),
            // What the page showed for a locked store counts as shown.
            (page(&["home"]), Unknown, Fine, None),
            (None, Missing, Fine, None),
        ] {
            let case = format!("{page_shows_now:?} {home:?} {work:?}");
            if let Some(ids) = page_shows_now {
                page_shows(&mut told, ids, true).unwrap();
            }
            let servers = [("home".to_string(), home), ("work".to_string(), work)];
            assert_eq!(untold(&mut told, &servers).as_deref(), expected, "{case}");
        }
        assert_eq!(untold(&mut told, &[]), None);
        assert!(told.is_empty(), "a server that is gone is forgotten");
    }

    /// WebView2 does not notice that its window is minimized, so the page paints
    /// on and says that it has shown the server.
    #[test]
    fn a_page_in_a_window_that_is_not_on_the_screen_has_shown_nothing() {
        let home = || vec!["home".to_string()];
        let rejected = [("home".to_string(), Missing)];
        let mut told = BTreeSet::new();
        assert!(page_shows(&mut told, home(), false).is_err());
        assert_eq!(untold(&mut told, &rejected).as_deref(), Some("home"));
        // The page says it again when the window is back.
        page_shows(&mut told, home(), true).unwrap();
        assert_eq!(untold(&mut told, &rejected), None);
        // The window went away while the list was on its way.
        assert!(page_shows(&mut told, vec![], false).is_err());
        assert_eq!(untold(&mut told, &rejected), None, "what was seen was seen");
    }
}
