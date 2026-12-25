//! What the window needs on Linux: its size, its way to the front, its title bar.

use std::cell::Cell;

use gdkx11::{functions::x11_get_server_time, X11Window};
use gtk::{gdk, prelude::*};

use crate::application::window_place::side;

thread_local! {
    static FITTED_TO: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
}

/// Keep the whole window inside the free area of its screen.
///
/// Wayland tells how large a screen is, but not what its bars take, and GTK does
/// not always count the title bar. A fifth of the height is enough for both,
/// down to 540 lines (1080 at 200 percent). Only a screen of another size asks
/// for it, so a window that the person made taller stays as it is. The desktop
/// itself places the window.
pub(crate) fn keep_on_screen(window: &gtk::ApplicationWindow) {
    let display = window.display();
    let surface = window.window();
    let screen = surface
        .as_ref()
        .and_then(|surface| display.monitor_at_window(surface))
        .or_else(|| display.primary_monitor())
        .or_else(|| display.monitor(0));
    let (Some(screen), false) = (screen, window.is_maximized()) else {
        return;
    };
    let free = screen.workarea();
    let (width, height) = window.size();
    if display.backend().is_wayland() {
        let size = (free.width(), free.height());
        if FITTED_TO.replace(size) != size {
            window.resize(width.min(size.0), height.min(size.1 / 5 * 4));
        }
        return;
    }
    let outer = surface.map_or_else(
        || gdk::Rectangle::new(free.x(), free.y(), width, height),
        |surface| surface.frame_extents(),
    );
    let (x, new_width) = side(outer.x(), outer.width(), free.x(), free.width());
    let (y, new_height) = side(outer.y(), outer.height(), free.y(), free.height());
    if (new_width, new_height) != (outer.width(), outer.height()) {
        window.resize(
            width - (outer.width() - new_width),
            height - (outer.height() - new_height),
        );
    }
    if (x, y) != (outer.x(), outer.y()) {
        window.move_(x, y);
    }
}

/// A window that a menu or a second start asks for has to come to the front.
///
/// Wayland gives an open window the front only with a permission that a menu of
/// an icon does not pass on, and does not tell a program that its window is
/// minimized. A window that comes up new gets the front, so take it away first.
/// X11 compares the last input in the window with the last one elsewhere, and
/// asking for the window is an input that it does not see.
pub(crate) fn may_come_to_the_front(window: &gtk::ApplicationWindow) {
    if window.display().backend().is_wayland() {
        if window.is_visible() && !window.is_active() {
            window.hide();
        }
    } else if let Some(Ok(surface)) = window.window().map(|it| it.downcast::<X11Window>()) {
        surface.set_user_time(x11_get_server_time(&surface));
    }
}

/// For tao 0.35.3. On Wayland it puts the title bar into a box that lies above
/// the buttons in it. Once the window was hidden, or was made without being
/// shown, that box keeps every click: nothing closes, minimizes or maximizes the
/// window any more. Below the buttons the box still moves the window.
pub(crate) fn repair_title_bar(window: &gtk::ApplicationWindow) {
    let bar = window.titlebar();
    if let Some(bar) = bar.and_then(|bar| bar.downcast::<gtk::EventBox>().ok()) {
        bar.set_above_child(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `repair_title_bar` is for this version. After another one is taken in, start
    /// the app on GNOME (Wayland) without that call: close the window, open it from
    /// the icon, and press its X, minimize and maximize. When they work, the repair
    /// can go. When it stays, write the new version here and in its comment.
    #[test]
    fn the_title_bar_repair_is_for_this_version_of_tao() {
        let lock = include_str!("../../../../Cargo.lock");
        assert!(lock.contains("name = \"tao\"\nversion = \"0.35.3\"\n"));
    }

    /// GTK itself: `cargo test -- --ignored title_bar` on a desktop or below xvfb-run.
    #[test]
    #[ignore = "needs a display"]
    fn the_box_of_the_title_bar_goes_below_its_buttons() {
        gtk::init().unwrap();
        let window = gtk::ApplicationWindow::builder().build();
        repair_title_bar(&window);
        let bar = gtk::EventBox::new();
        bar.set_above_child(true);
        bar.add(&gtk::HeaderBar::new());
        window.set_titlebar(Some(&bar));
        repair_title_bar(&window);
        assert!(!bar.is_above_child());
    }
}
