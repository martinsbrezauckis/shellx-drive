//! The app without its window. Closing the window does not stop the sync, and a
//! start at login shows only the icon. Only Quit ends the app.
//!
//! The rule is the same on all three systems. The platform modules only know
//! whether the icon has a place and how a second start reaches the running app.

use std::{
    ffi::OsString,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::Duration,
};

use shellx_drive_desktop_core::{private_state_directory, DesktopUpdateRestartReadback};
use tauri::{AppHandle, Manager, WebviewWindow, WebviewWindowBuilder, Window, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use super::{sign_in_watch, window_place, ConnectionManager};

/// The one argument of a login entry. Versions up to 0.1.17 refuse it and end.
pub(crate) const STARTED_AT_LOGIN: &str = "--started-at-login";

/// Exists once the person has seen the note. It is a file of its own, because
/// older versions refuse to start with a setting that they do not know.
const NOTE_FILE: &str = "background-note-v1";
/// A note that stands this long was on the screen, also without a click on OK.
const NOTE_SEEN: Duration = Duration::from_secs(2);
const NOTE_TITLE: &str = "ShellX Drive keeps syncing";
#[cfg(target_os = "windows")]
const NOTE: &str = "Your files go on syncing. To open or quit ShellX Drive, use its icon next to the clock. If you do not see it there, click the small arrow (^) first.";
#[cfg(target_os = "macos")]
const NOTE: &str = "Your files go on syncing. To open or quit ShellX Drive, use its icon in the menu bar at the top of the screen.";
#[cfg(target_os = "linux")]
const NOTE: &str = "Your files go on syncing. To open or quit ShellX Drive, use its icon in the top bar or the panel of your desktop.";

const QUIT_TITLE: &str = "Quit ShellX Drive?";
const QUIT_STOPS_SYNC: &str = "This desktop has no place for the icon of ShellX Drive, so it cannot go on without its window. If you quit, your files do not sync until you open ShellX Drive again.";
const QUIT_STOPS_UPDATE: &str =
    "An update is being installed. If you quit now, it is not installed.";

static NOTE_GIVEN: AtomicBool = AtomicBool::new(false);
static OPEN_QUESTIONS: AtomicUsize = AtomicUsize::new(0);

/// Exactly this one word. Everything else is refused as before.
pub(crate) fn is_login_start(mut arguments: impl Iterator<Item = OsString>) -> bool {
    arguments
        .next()
        .is_some_and(|word| word == STARTED_AT_LOGIN)
        && arguments.next().is_none()
}

/// Who started the app.
#[derive(Clone, Copy, Default)]
pub(crate) struct Start {
    pub(crate) at_login: bool,
    /// The app restarted for an update that the person started.
    pub(crate) updated_by_person: bool,
    /// The app restarted for an update that an agent started.
    pub(crate) updated_by_agent: bool,
}

impl Start {
    pub(crate) fn note_update(&mut self, readback: &DesktopUpdateRestartReadback) {
        self.updated_by_person |= readback.is_update_of_person();
        self.updated_by_agent |= readback.is_update_of_agent();
    }

    /// Without a server there is nothing to do in the background, and the
    /// window shows how to add one.
    fn shows_window(self, server_connected: bool) -> bool {
        let quiet = (self.at_login && !self.updated_by_person) || self.updated_by_agent;
        !quiet || !server_connected
    }
}

#[derive(Debug, Eq, PartialEq)]
enum OnClose {
    Stay,
    End,
    Hide,
    Ask,
}

/// The app never runs without anything on the screen that shows it.
fn on_close(
    question_open: bool,
    has_work: bool,
    icon_has_a_place: impl FnOnce() -> bool,
) -> OnClose {
    if question_open {
        OnClose::Stay
    } else if !has_work {
        OnClose::End
    } else if icon_has_a_place() {
        OnClose::Hide
    } else {
        OnClose::Ask
    }
}

/// Held while a window of the system waits for an answer. It belongs to the
/// window of the app, which therefore stays as long.
pub(crate) struct OpenQuestion(());

impl OpenQuestion {
    /// The X may have hidden the window just before, and a question below a hidden
    /// window cannot be seen. The main thread handles the X and this in turn.
    pub(crate) fn new(app: &AppHandle) -> Self {
        let question = Self::counted();
        let app = app.clone();
        let _ = app.clone().run_on_main_thread(move || {
            if !is_on_screen(&app) {
                show_window(&app);
            }
        });
        question
    }

    fn counted() -> Self {
        OPEN_QUESTIONS.fetch_add(1, Ordering::AcqRel);
        Self(())
    }

    fn any() -> bool {
        OPEN_QUESTIONS.load(Ordering::Acquire) > 0
    }
}

impl Drop for OpenQuestion {
    fn drop(&mut self) {
        OPEN_QUESTIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

/// Visible and not minimized. What nobody knows counts as on the screen: on
/// Wayland no program hears that its window is minimized.
pub(super) fn is_on_screen(app: &AppHandle) -> bool {
    main_window(app).is_some_and(|window| {
        window.is_visible().unwrap_or(true) && !window.is_minimized().unwrap_or(false)
    })
}

pub(crate) fn create_window(app: &AppHandle, start: Start) -> tauri::Result<()> {
    let visible = start.shows_window(app.state::<ConnectionManager>().has_connected_server());
    let config = &app.config().app.windows[0];
    let window = WebviewWindowBuilder::from_config(app, config)?
        .visible(visible)
        .focused(visible)
        .build()?;
    crate::platform::prepare_window(&window);
    window_place::keep_on_screen(&window);
    if !visible {
        rest_page(&window, true);
    }
    sign_in_watch::start(app, !visible);
    Ok(())
}

/// Show the window, from wherever it is: hidden, minimized or behind others.
pub(crate) fn show_window(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(window) = main_window(&handle) {
            crate::platform::before_show(&window);
            rest_page(&window, false);
            let _ = window.unminimize();
            window_place::keep_on_screen(&window);
            let _ = window.show();
            // On a screen with another scaling it has another size now.
            window_place::keep_on_screen(&window);
            let _ = window.set_focus();
        }
    });
}

fn hide_window(window: &WebviewWindow) {
    let _ = window.hide();
    rest_page(window, true);
}

/// A page rests while nobody can see it. WebKit notices by itself that its
/// window is hidden; WebView2 has to be told.
fn rest_page(_window: &WebviewWindow, _rests: bool) {
    #[cfg(target_os = "windows")]
    {
        let page: &tauri::Webview = _window.as_ref();
        let _ = if _rests { page.hide() } else { page.show() };
    }
}

pub(crate) fn on_window_event(window: &Window, event: &WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = event else {
        return;
    };
    let app = window.app_handle();
    let Some(window) = main_window(app) else {
        return;
    };
    let manager = app.state::<ConnectionManager>();
    let syncs = manager.has_connected_server();
    let updates = manager.update_is_running();
    let decision = on_close(
        OpenQuestion::any(),
        syncs || updates,
        crate::platform::icon_has_a_place,
    );
    if decision == OnClose::End {
        return;
    }
    api.prevent_close();
    if decision == OnClose::Stay {
        return;
    }
    if decision == OnClose::Ask {
        ask_to_quit(&window, updates);
        return;
    }
    hide_window(&window);
    if syncs {
        give_note_once(app);
    }
}

fn ask_to_quit(window: &WebviewWindow, updates: bool) {
    let app = window.app_handle().clone();
    let question = OpenQuestion::new(&app);
    window
        .dialog()
        .message(if updates {
            QUIT_STOPS_UPDATE
        } else {
            QUIT_STOPS_SYNC
        })
        .parent(window)
        .title(QUIT_TITLE)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Quit".to_string(),
            "Keep open".to_string(),
        ))
        .show(move |quits| {
            drop(question);
            if quits {
                app.exit(0);
            }
        });
}

/// Quit in the menu of the icon. Only an update that is being installed asks.
pub(super) fn quit(app: &AppHandle) {
    let updates = app.state::<ConnectionManager>().update_is_running();
    match main_window(app).filter(|_| updates) {
        Some(_) if OpenQuestion::any() => show_window(app),
        Some(window) => ask_to_quit(&window, true),
        None => app.exit(0),
    }
}

/// The first time on this computer account, say that the app goes on and where
/// its icon is. The note has no owner and nothing waits for its answer.
fn give_note_once(app: &AppHandle) {
    let Ok(folder) = private_state_directory() else {
        return;
    };
    if note_was_seen(&folder) || NOTE_GIVEN.swap(true, Ordering::AcqRel) {
        return;
    }
    let (closed, answer) = std::sync::mpsc::channel();
    app.dialog()
        .message(NOTE)
        .title(NOTE_TITLE)
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::Ok)
        .show(move |_| {
            let _ = closed.send(());
        });
    std::thread::spawn(move || remember_seen_note(&folder, &answer, NOTE_SEEN));
}

fn note_was_seen(folder: &Path) -> bool {
    folder.join(NOTE_FILE).symlink_metadata().is_ok()
}

/// A note that never came to the screen, or only while the computer was shutting
/// down, is given again the next time.
fn remember_seen_note(folder: &Path, answer: &Receiver<()>, seen: Duration) {
    if answer.recv_timeout(seen) != Err(RecvTimeoutError::Disconnected) {
        // Made new: nothing that is there is followed or emptied.
        let _ = std::fs::File::create_new(folder.join(NOTE_FILE));
    }
}

#[cfg(test)]
#[path = "background/tests.rs"]
mod tests;
