//! A second start asks the running app for its window. The app shows it itself,
//! because only it can wake the page in the window.

use std::{
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, WAIT_OBJECT_0},
    System::Threading::{
        CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE,
    },
    UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId},
};

/// Known only in this Windows session, where the window of the app is, too.
const SHOW_WINDOW: &str = "Local\\com.shellx.drive.desktop.show-window";
const MAIN_WINDOW_TITLE: &str = "ShellX Drive Desktop";

/// `false` when no app of this session listens (yet).
pub(super) fn show_running_app() -> bool {
    allow_the_running_app_to_take_the_front();
    signal(SHOW_WINDOW)
}

pub(super) fn on_second_start(show_window: impl Fn() + Send + 'static) {
    *LISTENER.lock().expect("second start lock") = Listener::new(SHOW_WINDOW, show_window);
}

/// An app that is closing shows no window any more. Without an answer a new start
/// waits until this one has ended, and then runs itself.
pub(super) fn stop_listening() {
    let listener = LISTENER.lock().expect("second start lock").take();
    if let Some(listener) = listener {
        listener.end();
    }
}

fn signal(name: &str) -> bool {
    let name = wide(name);
    // SAFETY: the name ends with a zero, and the handle is closed once.
    unsafe {
        let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if event.is_null() {
            return false;
        }
        let signalled = SetEvent(event) != 0;
        CloseHandle(event);
        signalled
    }
}

static LISTENER: Mutex<Option<Listener>> = Mutex::new(None);

struct Listener {
    event: isize,
    ends: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Listener {
    fn new(name: &str, asked: impl Fn() + Send + 'static) -> Option<Self> {
        let name = wide(name);
        // SAFETY: the name ends with a zero.
        let event = unsafe { CreateEventW(ptr::null(), 0, 0, name.as_ptr()) } as isize;
        let ends = Arc::new(AtomicBool::new(false));
        let ending = Arc::clone(&ends);
        (event != 0).then(|| Self {
            event,
            ends,
            thread: std::thread::spawn(move || {
                // SAFETY: `end` closes the event only after this thread has ended.
                while unsafe { WaitForSingleObject(event as _, INFINITE) } == WAIT_OBJECT_0
                    && !ending.load(Ordering::Acquire)
                {
                    asked();
                }
            }),
        })
    }

    fn end(self) {
        self.ends.store(true, Ordering::Release);
        // SAFETY: the event is open until here, whatever wakes the thread first.
        unsafe { SetEvent(self.event as _) };
        let _ = self.thread.join();
        // SAFETY: nobody uses the event any more.
        unsafe { CloseHandle(self.event as _) };
    }
}

/// The person started this second program, so Windows lets it take the front,
/// and it can hand that on.
fn allow_the_running_app_to_take_the_front() {
    let title = wide(MAIN_WINDOW_TITLE);
    let mut process = 0;
    // SAFETY: the title ends with a zero, and Windows checks the window.
    unsafe {
        let window = FindWindowW(ptr::null(), title.as_ptr());
        if !window.is_null() && GetWindowThreadProcessId(window, &mut process) != 0 {
            AllowSetForegroundWindow(process);
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value).encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn a_running_app_hears_every_second_start_until_it_closes() {
        let name = format!(
            "Local\\com.shellx.drive.desktop.test-{}",
            std::process::id()
        );
        assert!(!signal(&name));
        let (asked, heard) = mpsc::channel();
        let listener = Listener::new(&name, move || asked.send(()).unwrap()).unwrap();
        for _ in 0..3 {
            assert!(signal(&name));
            heard.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        assert!(heard.recv_timeout(Duration::from_millis(200)).is_err());
        listener.end();
        assert!(!signal(&name));
        assert!(heard.try_recv().is_err(), "ending is no second start");
    }
}
