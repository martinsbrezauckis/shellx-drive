//! What the app needs from a Linux desktop: a place for its icon, and a way from a
//! second start to the running app.

use std::collections::HashMap;

use gtk::{
    gio::{self, prelude::*},
    glib::{self, variant::ToVariant, Variant},
};

/// The identifier of the app. With `enableGTKAppId` GTK owns it on the session bus.
const APP_ID: &str = "com.shellx.drive.desktop";
const APP_PATH: &str = "/com/shellx/drive/desktop";
/// Not GTK's own "activate": Tauri takes that for the start of its loop, sets the
/// app up a second time and ends with an error.
const SHOW_WINDOW: &str = "show-window";
/// The desktop is asked on the main thread, so it has to answer at once.
const DESKTOP_ANSWERS_MS: i32 = 1_000;
/// The running app can still be starting on a busy computer. One that ends in
/// this time leaves the bus, which answers in its place.
const APP_ANSWERS_MS: i32 = 5_000;

fn call(
    name: &str,
    path: &str,
    interface: &str,
    method: &str,
    arguments: &Variant,
    answers_ms: i32,
) -> Result<Variant, glib::Error> {
    let none = None::<&gio::Cancellable>;
    gio::bus_get_sync(gio::BusType::Session, none)?.call_sync(
        Some(name),
        path,
        interface,
        method,
        Some(arguments),
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        answers_ms,
        none,
    )
}

/// A desktop that shows icons of apps has a registered host for them. GNOME has
/// one only with an extension, so the name of the desktop says nothing.
pub(crate) fn icon_has_a_place() -> bool {
    let watcher = "org.kde.StatusNotifierWatcher";
    call(
        watcher,
        "/StatusNotifierWatcher",
        "org.freedesktop.DBus.Properties",
        "Get",
        &(watcher, "IsStatusNotifierHostRegistered").to_variant(),
        DESKTOP_ANSWERS_MS,
    )
    .is_ok_and(|answer| says_yes(&answer))
}

fn says_yes(answer: &Variant) -> bool {
    answer.is_container()
        && answer.n_children() == 1
        && answer
            .child_value(0)
            .as_variant()
            .and_then(|value| value.get::<bool>())
            == Some(true)
}

/// Ask the running app to show its window. True only when it has answered: an
/// app that is closing does not, and one of an older version does not know this.
pub(crate) fn show_running_app() -> bool {
    let no_parameter: Vec<Variant> = Vec::new();
    let no_details: HashMap<String, Variant> = HashMap::new();
    call(
        APP_ID,
        APP_PATH,
        "org.gtk.Actions",
        "Activate",
        &(SHOW_WINDOW, no_parameter, no_details).to_variant(),
        APP_ANSWERS_MS,
    )
    .is_ok()
}

/// Has to run on the main thread, where GTK runs.
pub(crate) fn on_second_start(show_window: impl Fn() + 'static) {
    let action = gio::SimpleAction::new(SHOW_WINDOW, None);
    action.connect_activate(move |_, _| show_window());
    if let Some(app) = gio::Application::default() {
        app.add_action(&action);
    }
}

#[cfg(test)]
#[path = "desktop_session/tests.rs"]
mod tests;
