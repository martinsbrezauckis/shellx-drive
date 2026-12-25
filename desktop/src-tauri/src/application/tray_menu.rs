//! The icon of the app and its menu, the same on all three systems.
//!
//! The menu stays the same object while only states change, and just the texts
//! that are different are written into it. A new menu closes or empties one that
//! the person has open, and the states change at every sync.

use std::sync::Mutex;

use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, Wry,
};

use super::{
    background,
    connections::{ConnectionManager, ConnectionsView},
    tray_text,
};

const ICON: &str = "drive-tray";
const SERVER: &str = "connection:";

/// What the menu says, line by line.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Texts {
    summary: String,
    /// The ID of each server and its line.
    servers: Vec<(String, String)>,
}

impl Texts {
    fn of(view: &ConnectionsView) -> Self {
        let line = |connection: &super::connections::ConnectionView| {
            format!(
                "{} — {}",
                connection.name,
                tray_text::status_label(connection)
            )
        };
        Self {
            summary: tray_text::summary(view),
            servers: view
                .connections
                .iter()
                .map(|connection| (connection.id.clone(), line(connection)))
                .collect(),
        }
    }

    fn has_same_lines(&self, other: &Self) -> bool {
        let ids = |texts: &Self| {
            let ids = texts.servers.iter().map(|(id, _)| id.clone());
            ids.collect::<Vec<_>>()
        };
        ids(self) == ids(other)
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Change {
    /// Write these lines of servers, and the summary if it is different.
    Lines {
        summary: bool,
        servers: Vec<usize>,
    },
    NewMenu,
}

fn change(shown: &Texts, wanted: &Texts) -> Change {
    if !shown.has_same_lines(wanted) {
        return Change::NewMenu;
    }
    let lines = shown.servers.iter().zip(&wanted.servers).enumerate();
    Change::Lines {
        summary: shown.summary != wanted.summary,
        servers: lines
            .filter(|(_, (shown, wanted))| shown.1 != wanted.1)
            .map(|(index, _)| index)
            .collect(),
    }
}

/// The menu that hangs on the icon now. Only the main thread touches it, so what
/// it remembers is what the person sees.
struct ShownMenu {
    texts: Texts,
    summary: MenuItem<Wry>,
    servers: Vec<MenuItem<Wry>>,
}

struct TrayMenu(Mutex<ShownMenu>);

fn build(app: &AppHandle, texts: Texts) -> tauri::Result<(Menu<Wry>, ShownMenu)> {
    let summary = MenuItem::with_id(app, "status", &texts.summary, false, None::<&str>)?;
    let show = MenuItem::with_id(app, "show", "Open ShellX Drive", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&summary, &show])?;
    let mut servers = Vec::with_capacity(texts.servers.len());
    for (id, line) in &texts.servers {
        let item = MenuItem::with_id(app, format!("{SERVER}{id}"), line, true, None::<&str>)?;
        menu.append(&item)?;
        servers.push(item);
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?)?;
    Ok((
        menu,
        ShownMenu {
            texts,
            summary,
            servers,
        },
    ))
}

pub(crate) fn create(app: &AppHandle) -> tauri::Result<()> {
    let texts = Texts::of(&app.state::<ConnectionManager>().view());
    let tooltip = texts.summary.clone();
    let (menu, shown) = build(app, texts)?;
    app.manage(TrayMenu(Mutex::new(shown)));
    let icon = app
        .default_window_icon()
        .cloned()
        .expect("ShellX Drive tray icon is bundled");
    TrayIconBuilder::with_id(ICON)
        .menu(&menu)
        .icon(icon)
        .tooltip(tooltip)
        .show_menu_on_left_click(false)
        .build(app)?;
    Ok(())
}

pub(crate) fn update(app: &AppHandle) {
    let wanted = Texts::of(&app.state::<ConnectionManager>().view());
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let _ = show_texts(&handle, wanted);
    });
}

fn show_texts(app: &AppHandle, wanted: Texts) -> tauri::Result<()> {
    let (Some(state), Some(icon)) = (app.try_state::<TrayMenu>(), app.tray_by_id(ICON)) else {
        return Ok(());
    };
    let mut shown = state.0.lock().expect("tray menu lock");
    match change(&shown.texts, &wanted) {
        Change::NewMenu => {
            icon.set_tooltip(Some(&wanted.summary))?;
            let (menu, new) = build(app, wanted)?;
            icon.set_menu(Some(menu))?;
            *shown = new;
        }
        Change::Lines { summary, servers } => {
            if summary {
                icon.set_tooltip(Some(&wanted.summary))?;
                shown.summary.set_text(&wanted.summary)?;
            }
            for index in servers {
                shown.servers[index].set_text(&wanted.servers[index].1)?;
            }
            shown.texts = wanted;
        }
    }
    Ok(())
}

pub(crate) fn on_menu_event(app: &AppHandle, event: tauri::menu::MenuEvent) {
    match event.id().as_ref() {
        "quit" => background::quit(app),
        "show" => background::show_window(app),
        id => {
            let Some(id) = id.strip_prefix(SERVER) else {
                return;
            };
            if app.state::<ConnectionManager>().resolve(Some(id)).is_ok() {
                open_server(app, id);
            }
        }
    }
}

/// The window with the page of this server. A form that is open stays instead.
pub(super) fn open_server(app: &AppHandle, id: &str) {
    background::show_window(app);
    let _ = app.emit_to("main", "shellx-drive-open-connection", id.to_string());
}

pub(crate) fn on_icon_event(app: &AppHandle, event: TrayIconEvent) {
    if matches!(
        event,
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        }
    ) {
        background::show_window(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(summary: &str, servers: &[(&str, &str)]) -> Texts {
        let own = |(id, line): &(&str, &str)| (id.to_string(), line.to_string());
        Texts {
            summary: summary.to_string(),
            servers: servers.iter().map(own).collect(),
        }
    }

    #[test]
    fn states_change_only_their_own_lines_and_never_the_menu() {
        let shown = texts("Synced", &[("a", "Home — Synced"), ("b", "Work — Synced")]);
        assert_eq!(
            change(&shown, &shown),
            Change::Lines {
                summary: false,
                servers: vec![]
            }
        );
        let syncing = texts(
            "Syncing",
            &[("a", "Home — Synced"), ("b", "Work — Syncing")],
        );
        assert_eq!(
            change(&shown, &syncing),
            Change::Lines {
                summary: true,
                servers: vec![1]
            }
        );
        let renamed = texts("Synced", &[("a", "Mine — Synced"), ("b", "Work — Synced")]);
        assert_eq!(
            change(&shown, &renamed),
            Change::Lines {
                summary: false,
                servers: vec![0]
            }
        );
    }

    #[test]
    fn another_list_of_servers_needs_a_new_menu() {
        let shown = texts("Synced", &[("a", "Home — Synced"), ("b", "Work — Synced")]);
        for other in [
            &[("a", "Home — Synced")][..],
            &[],
            &[("b", "Work — Synced"), ("a", "Home — Synced")],
            &[
                ("a", "Home — Synced"),
                ("b", "Work — Synced"),
                ("c", "New — Syncing"),
            ],
        ] {
            assert_eq!(change(&shown, &texts("Synced", other)), Change::NewMenu);
        }
    }
}
