//! The whole window stays inside the free area of its screen, also after a
//! screen was unplugged or its scaling changed while the window was hidden.
//! Otherwise the buttons at its lower edge lie behind the taskbar, and the
//! corner that makes it smaller is out of reach.

/// A side of the window: where it starts and how long it is.
pub(crate) fn side(start: i32, length: i32, free_start: i32, free_length: i32) -> (i32, i32) {
    let length = length.min(free_length);
    let last_start = free_start + free_length - length;
    (start.min(last_start).max(free_start), length)
}

#[cfg(target_os = "linux")]
pub(super) fn keep_on_screen(window: &tauri::WebviewWindow) {
    if let Ok(window) = window.gtk_window() {
        crate::platform::unix::gtk_window::keep_on_screen(&window);
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn keep_on_screen(window: &tauri::WebviewWindow) {
    if window.is_maximized().unwrap_or(false) || window.is_fullscreen().unwrap_or(false) {
        return;
    }
    let known = |screen: tauri::Result<Option<tauri::Monitor>>| screen.ok().flatten();
    let screen = known(window.current_monitor()).or_else(|| known(window.primary_monitor()));
    let (Some(screen), Ok(inner), Ok(outer), Ok(position)) = (
        screen,
        window.inner_size(),
        window.outer_size(),
        window.outer_position(),
    ) else {
        return;
    };
    let free = screen.work_area();
    let (outer_width, outer_height) = (outer.width as i32, outer.height as i32);
    // Windows counts a border into the window that nobody sees: left, right and
    // below. A window at the edge of the screen has it outside of the screen.
    let border = (outer_width - inner.width as i32) / 2;
    let free_width = free.size.width as i32 + 2 * border;
    let free_height = free.size.height as i32 + border;
    let (x, width) = side(
        position.x,
        outer_width,
        free.position.x - border,
        free_width,
    );
    let (y, height) = side(position.y, outer_height, free.position.y, free_height);
    // The smallest size must fit, too, or the window cannot become this small.
    let scaling = screen.scale_factor();
    let smallest = |wanted: Option<f64>, frame: i32, free: i32| {
        ((wanted.unwrap_or(0.0) * scaling) as i32).min(free - frame)
    };
    let config = &tauri::Manager::config(window).app.windows[0];
    let _ = window.set_min_size(Some(tauri::PhysicalSize::new(
        smallest(
            config.min_width,
            outer_width - inner.width as i32,
            free_width,
        ),
        smallest(
            config.min_height,
            outer_height - inner.height as i32,
            free_height,
        ),
    )));
    if (width, height) != (outer_width, outer_height) {
        // The frame around the page keeps its size.
        let _ = window.set_size(tauri::PhysicalSize::new(
            inner.width as i32 - (outer_width - width),
            inner.height as i32 - (outer_height - height),
        ));
    }
    if (x, y) != (position.x, position.y) {
        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_that_fits_stays_where_it_is() {
        assert_eq!(side(100, 620, 0, 1280), (100, 620));
        assert_eq!(side(0, 1280, 0, 1280), (0, 1280));
    }

    /// 1920 x 1080 at 150 percent with a taskbar, measured with 0.1.17.
    #[test]
    fn a_window_that_is_too_tall_gets_the_free_height() {
        assert_eq!(side(39, 1100, 0, 1008), (0, 1008));
        assert_eq!(side(200, 900, 0, 1008), (108, 900));
    }

    #[test]
    fn a_window_of_a_screen_that_is_gone_comes_back() {
        // Right of, left of and above the screen that is left.
        assert_eq!(side(2500, 620, 0, 1920), (1300, 620));
        assert_eq!(side(-1800, 620, 0, 1920), (0, 620));
        // A screen left of the main one has its own area.
        assert_eq!(side(-300, 620, -1920, 1920), (-620, 620));
        // The free area begins below a bar at the top.
        assert_eq!(side(0, 700, 32, 1048), (32, 700));
    }
}
