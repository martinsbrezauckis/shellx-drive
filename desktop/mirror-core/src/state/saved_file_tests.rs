use super::*;

/// How often `step` runs and how long it waits together, when it always fails
/// with this error.
fn always(windows: bool, code: i32) -> (usize, Duration) {
    let (mut steps, mut waited) = (0, Duration::ZERO);
    let ended = repeat(
        windows,
        |time| waited += time,
        || -> io::Result<()> {
            steps += 1;
            Err(io::Error::from_raw_os_error(code))
        },
    );
    assert_eq!(ended.unwrap_err().raw_os_error(), Some(code));
    (steps, waited)
}

/// The state is saved while the coordinator is locked, so the waits have an end.
#[test]
fn a_held_file_is_tried_again_for_a_short_time() {
    for code in [5, 32, 33] {
        let (steps, waited) = always(true, code);
        assert!(steps > 2, "{code}: {steps}");
        assert!(waited >= Duration::from_millis(200), "{code}: {waited:?}");
        assert!(waited <= Duration::from_millis(300), "{code}: {waited:?}");
    }
}

/// Not found, no path, disk full, a wrong name. And on the other systems the same
/// numbers mean something else.
#[test]
fn no_other_error_is_tried_again() {
    for code in [2, 3, 112, 123] {
        assert_eq!(always(true, code), (1, Duration::ZERO), "{code}");
    }
    for code in [5, 13, 28, 32, 33] {
        assert_eq!(always(false, code), (1, Duration::ZERO), "{code}");
    }
}

#[test]
fn it_goes_on_as_soon_as_the_file_is_free() {
    let (mut steps, mut waits) = (0, 0);
    let ended = repeat(
        true,
        |_| waits += 1,
        || {
            steps += 1;
            match steps {
                1 => Err(io::Error::from_raw_os_error(32)),
                2 => Err(io::Error::from_raw_os_error(5)),
                _ => Ok("free"),
            }
        },
    );
    assert_eq!(ended.unwrap(), "free");
    assert_eq!((steps, waits), (3, 2));
}

/// Another handle on the file, as a scanner or a backup program has it. It may let
/// others read (1), do everything (7) or nothing (0).
#[cfg(windows)]
pub(crate) fn hold(path: &Path, share: u32) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt as _;
    let mut options = fs::OpenOptions::new();
    options.read(true).share_mode(share).open(path).unwrap()
}

#[cfg(windows)]
pub(crate) fn let_go_soon(held: fs::File) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        drop(held);
    })
}

#[cfg(windows)]
#[test]
fn a_file_that_is_held_for_a_moment_is_replaced() {
    for share in [0, 1, 7] {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("state.json");
        replace_file(&path, b"before", true).unwrap();
        let person = let_go_soon(hold(&path, share));
        replace_file(&path, b"after", true).unwrap();
        person.join().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"after", "{share}");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }
}

#[cfg(windows)]
#[test]
fn a_file_that_stays_held_is_an_error_and_stays_whole() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("state.json");
    replace_file(&path, b"before", true).unwrap();
    let held = hold(&path, 1);
    let error = replace_file(&path, b"after", true).unwrap_err();
    assert!(matches!(&error, DesktopError::Io(error) if error.raw_os_error() == Some(5)));
    drop(held);
    assert_eq!(fs::read(&path).unwrap(), b"before");
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
}
