//! Looks at a real folder, with a clock that the test can set.

use std::{collections::BTreeMap, fs::File, path::Path, time::UNIX_EPOCH};

use super::*;
use crate::{
    inspect_local_subtree, inspect_local_tree, inspect_local_tree_with_budget, DesktopError,
    LocalIssueKind, LocalTreeInspection, ReadBudget,
};

#[path = "known_files_tests/measured.rs"]
mod measured;

const MINUTE: i64 = 60;
const NO_LIMIT: ReadPerPass = ReadPerPass {
    new: u64::MAX,
    again: u64::MAX,
};

struct Place {
    folder: tempfile::TempDir,
    known: KnownFiles,
    start: Moment,
}

impl Place {
    /// These files, each with its name in it.
    fn with(files: &[&str]) -> Self {
        let place = Self {
            folder: tempfile::tempdir().unwrap(),
            known: KnownFiles::default(),
            start: Moment::now(),
        };
        for file in files {
            let path = place.at(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, file).unwrap();
        }
        place.disk_clock_moves();
        place
    }

    /// The minutes in these tests are only pretended. Without a real pause the disk can
    /// give two writes the same time: Windows did that 198 times in 200, and never when a
    /// millisecond lay between them.
    fn disk_clock_moves(&self) {
        std::thread::sleep(Duration::from_millis(20));
    }

    fn at(&self, path: &str) -> PathBuf {
        self.folder.path().join(path)
    }

    /// So many seconds after the files were made, by both clocks.
    fn later(&self, seconds: i64) {
        self.clocks(seconds, seconds);
    }

    fn clocks(&self, running: i64, clock: i64) {
        self.known.set_now(Moment {
            running: self.start.running + Duration::from_secs(running as u64),
            clock: self.start.clock + i128::from(clock) * 1_000_000_000,
        });
    }

    fn pass(&self) -> Pass<'_> {
        self.pass_with(NO_LIMIT)
    }

    fn pass_with(&self, per_pass: ReadPerPass) -> Pass<'_> {
        let looks = Looks::new(&self.known, per_pass);
        Pass {
            place: self,
            reads: ReadBudget::with_looks(looks),
        }
    }

    /// The first look of a pass, and how much it has read.
    fn look(&self) -> (LocalTreeInspection, u64) {
        self.pass().look()
    }

    /// The look has to tell the truth.
    fn read_by_a_look(&self) -> u64 {
        let (found, read) = self.look();
        assert_eq!(found, inspect_local_tree(self.folder.path()).unwrap());
        read
    }

    /// Everything in it was there for some time, and the app has read it.
    fn known(files: &[&str]) -> Self {
        let place = Self::with(files);
        place.later(2 * MINUTE);
        place.look();
        assert_eq!(place.read_by_a_look(), 0);
        place
    }
}

struct Pass<'a> {
    place: &'a Place,
    reads: ReadBudget,
}

impl Pass<'_> {
    fn look(&mut self) -> (LocalTreeInspection, u64) {
        let before = self.reads.remaining();
        let found = inspect_local_tree_with_budget(self.place.folder.path(), &mut self.reads);
        (found.unwrap(), before - self.reads.remaining())
    }

    fn last_look(&mut self) -> (LocalTreeInspection, u64) {
        self.reads.begin_last_look();
        self.look()
    }
}

fn set_written(path: &Path, seconds: u64) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
        .unwrap();
}

#[test]
fn a_file_is_read_once_and_again_when_it_has_changed() {
    let place = Place::with(&["one", "folder/two", "folder/three"]);
    place.later(2 * MINUTE);
    let mut pass = place.pass();
    assert_eq!(pass.look().1, 25);
    assert_eq!(pass.last_look().1, 0, "the look at the end of the pass");
    assert_eq!(place.read_by_a_look(), 0);
    fs::write(place.at("one"), "One and more").unwrap();
    assert_eq!(place.read_by_a_look(), 12);
}

#[test]
fn a_file_counts_when_it_had_rested_for_a_minute() {
    let place = Place::with(&["one"]);
    for seconds in [0, 30, 59] {
        place.later(seconds);
        let mut pass = place.pass();
        assert_eq!((pass.look().1, pass.last_look().1), (3, 3), "{seconds}");
    }
    place.later(MINUTE + 1);
    assert_eq!(place.read_by_a_look(), 3);
    assert_eq!(place.read_by_a_look(), 0);
}

/// On a disk that says something wrong about one of them, the others still tell.
#[test]
fn all_that_the_system_says_has_to_be_the_same() {
    let changes: [fn(&mut FileStamp); 6] = [
        |stamp| stamp.id.0 += 1,
        |stamp| stamp.id.1[15] += 1,
        |stamp| stamp.size += 1,
        |stamp| stamp.written -= 1,
        |stamp| stamp.changed += 1,
        |stamp| stamp.journal += 1,
    ];
    let known = KnownFiles::default();
    let stamp = FileStamp {
        id: (1, [1; 16]),
        size: 1,
        written: 1,
        changed: 1,
        journal: 0,
    };
    assert!(known.end(known.begin(stamp.clone()), "hash", 1));
    for change in changes {
        let mut other = stamp.clone();
        change(&mut other);
        assert_eq!(known.content(&other), None, "{other:?}");
        assert_eq!(known.content(&stamp), Some(("hash".to_string(), false)));
    }
}

#[test]
fn a_change_with_the_same_size_and_the_old_time_is_seen() {
    let place = Place::known(&["one"]);
    let written = fs::metadata(place.at("one")).unwrap().modified().unwrap();
    fs::write(place.at("one"), "two").unwrap();
    let file = File::options().write(true).open(place.at("one")).unwrap();
    file.set_modified(written).unwrap();
    drop(file);
    assert_eq!(place.read_by_a_look(), 3);
}

#[test]
fn another_file_with_the_same_time_that_takes_the_name_is_seen() {
    let place = Place::with(&["one", "beside"]);
    fs::write(place.at("beside"), "two").unwrap();
    for file in ["one", "beside"] {
        set_written(&place.at(file), 1_000_000_000);
    }
    place.later(2 * MINUTE);
    place.look();
    fs::rename(place.at("beside"), place.at("one")).unwrap();
    // Linux gives a renamed file a new time as well, so it is read once more.
    let read = place.read_by_a_look();
    assert!(read == 0 || read == 3, "{read}");
}

#[test]
fn a_renamed_folder_is_not_read_again() {
    let place = Place::known(&["folder/one", "folder/two"]);
    fs::rename(place.at("folder"), place.at("Folder with another name")).unwrap();
    assert_eq!(place.read_by_a_look(), 0);
}

/// The first letter of a file, in the memory of this program.
/// The program keeps the file open as long as it has it there.
struct FirstLetter(*mut u8, File);

#[cfg(unix)]
impl FirstLetter {
    fn of(path: &Path) -> Self {
        use std::os::fd::AsRawFd;
        let mut file = File::options();
        let file = file.read(true).write(true).open(path).unwrap();
        let (rights, kind) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED);
        let fd = file.as_raw_fd();
        let at = unsafe { libc::mmap(std::ptr::null_mut(), 1, rights, kind, fd, 0) };
        assert_ne!(at, libc::MAP_FAILED);
        Self(at.cast(), file)
    }

    fn flush(&self) {
        assert_eq!(unsafe { libc::msync(self.0.cast(), 1, libc::MS_SYNC) }, 0);
        self.1.sync_all().unwrap();
    }

    fn let_go(&self) {
        unsafe { libc::munmap(self.0.cast(), 1) };
    }
}

#[cfg(windows)]
impl FirstLetter {
    fn of(path: &Path) -> Self {
        use std::{ffi::c_void, os::windows::io::AsRawHandle, ptr::null_mut};
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateFileMappingW(
                file: *mut c_void,
                rights: *mut c_void,
                protect: u32,
                size_high: u32,
                size_low: u32,
                name: *const u16,
            ) -> *mut c_void;
            fn MapViewOfFile(
                mapping: *mut c_void,
                access: u32,
                from_high: u32,
                from_low: u32,
                size: usize,
            ) -> *mut c_void;
            fn CloseHandle(handle: *mut c_void) -> i32;
        }
        const PAGE_READWRITE: u32 = 4;
        const FILE_MAP_WRITE: u32 = 2;
        let mut file = File::options();
        let file = file.read(true).write(true).open(path).unwrap();
        let (handle, none) = (file.as_raw_handle(), null_mut());
        let mapping = unsafe { CreateFileMappingW(handle, none, PAGE_READWRITE, 0, 0, null_mut()) };
        assert!(!mapping.is_null());
        let at = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, 0) };
        assert!(!at.is_null());
        // The view keeps the file.
        unsafe { CloseHandle(mapping) };
        Self(at.cast(), file)
    }

    fn flush(&self) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn FlushViewOfFile(at: *const u8, size: usize) -> i32;
        }
        assert_ne!(unsafe { FlushViewOfFile(self.0, 0) }, 0);
        self.1.sync_all().unwrap();
    }

    fn let_go(&self) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn UnmapViewOfFile(at: *mut u8) -> i32;
        }
        unsafe { UnmapViewOfFile(self.0) };
    }
}

impl FirstLetter {
    fn write(&self, letter: u8) {
        unsafe { self.0.write_volatile(letter) };
    }
}

impl Drop for FirstLetter {
    fn drop(&mut self) {
        self.let_go();
    }
}

/// Linux gives the file a new time for the first write into it, and none for the second
/// one. The rule for that is the minute. What the other systems do is their own matter.
#[cfg(target_os = "linux")]
#[test]
fn a_write_through_memory_into_a_young_file_is_seen() {
    let place = Place::with(&["one"]);
    let letter = FirstLetter::of(&place.at("one"));
    letter.write(b'1');
    place.later(30);
    place.look();
    letter.write(b'2');
    assert_eq!(place.read_by_a_look(), 3);
}

/// Here the minute has not really passed, so Linux gives no new time. Other disks can do
/// that at any time.
fn changed_unseen() -> (Place, FirstLetter) {
    let place = Place::with(&["one", "folder/two"]);
    let letter = FirstLetter::of(&place.at("one"));
    letter.write(b'1');
    place.later(2 * MINUTE);
    place.look();
    letter.write(b'2');
    let found = place.look().0;
    let unseen = found != inspect_local_tree(place.folder.path()).unwrap();
    println!("a write through memory is seen at once: {}", !unseen);
    assert!(unseen || !cfg!(target_os = "linux"));
    (place, letter)
}

#[test]
fn a_change_that_nothing_tells_about_is_seen_after_a_day() {
    let day = 24 * 60 * MINUTE;
    // The computer runs all day, or sleeps for most of it, or its clock is put back.
    for (running, clock) in [(day, day), (MINUTE, day), (MINUTE, -day), (day, 0)] {
        let (place, _letter) = changed_unseen();
        place.clocks(2 * MINUTE + running, 2 * MINUTE + clock);
        assert_eq!(place.read_by_a_look(), 13, "{running} {clock}");
        // A network drive can bring the new time a little later, and then a minute counts
        // from there. And NTFS can bring a new number when it writes to the disk.
        place.clocks(3 * MINUTE + running, 3 * MINUTE + clock);
        let mut looks = (0..5).map(|_| place.read_by_a_look());
        assert!(looks.any(|read| read == 0), "{running} {clock}");
    }
}

/// NTFS gives such a write no new time, but a new number in the journal of the disk after
/// the program has let go of the file.
#[cfg(windows)]
#[test]
fn a_write_through_memory_is_seen_when_the_program_lets_go() {
    let (place, letter) = changed_unseen();
    drop(letter);
    if place.stamp("one").journal == 0 {
        println!("NOT TESTED: this disk has no journal");
        return;
    }
    // Windows does this when it finds the time for it.
    for file in ["one", "folder/two"] {
        let file = File::options().write(true).open(place.at(file));
        file.unwrap().sync_all().unwrap();
    }
    assert_eq!(place.read_by_a_look(), 3, "and not the other file");
}

/// Windows promises the right time only when such a program has closed the file.
#[test]
fn a_write_into_a_file_that_stays_open_is_seen_when_it_is_closed() {
    for text in ["2", "2ne and more"] {
        let place = Place::with(&["one"]);
        let mut file = File::options();
        let mut open = file.read(true).write(true).open(place.at("one")).unwrap();
        place.later(2 * MINUTE);
        place.look();
        open.write_all(text.as_bytes()).unwrap();
        let read = place.look().1;
        println!("a write into an open file is seen at once: {}", read > 0);
        drop(open);
        place.read_by_a_look();
    }
}

/// A step that is about to change something reads the file, and what it finds is known.
/// Otherwise the next pass would plan the same step again.
#[test]
fn what_a_step_reads_is_known_from_then_on() {
    for copies in [false, true] {
        let (place, _letter) = changed_unseen();
        let mut file = File::open(place.at("one")).unwrap();
        let mut copy = Vec::new();
        let read = match copies {
            true => place.known.read_and_copy(&mut file, &mut copy, 10),
            false => place.known.read(&mut file, 10),
        };
        assert_eq!(read.unwrap(), hash_reader_bounded(&b"2ne"[..], 3).unwrap());
        assert!(!copies || copy == b"2ne");
        assert_eq!(place.read_by_a_look(), 0);
    }
}

/// Before a folder is moved it is enough to know what is in it. What a person has
/// decided about is read.
#[test]
fn a_folder_is_read_for_an_answer_and_not_for_a_move() {
    let place = Place::known(&["folder/one", "folder/two"]);
    let read = |mut reads: ReadBudget| {
        let folder = Path::new("folder");
        let found = inspect_local_subtree(place.folder.path(), folder, &mut reads).unwrap();
        assert_eq!((found.entries.len(), found.issues.len()), (3, 0));
        u64::MAX - reads.remaining()
    };
    assert_eq!(read(ReadBudget::for_a_move(&place.known)), 0);
    assert_eq!(read(ReadBudget::for_everything(&place.known)), 20);

    let (place, _letter) = changed_unseen();
    let mut reads = ReadBudget::for_everything(&place.known);
    let found = inspect_local_subtree(place.folder.path(), Path::new("one"), &mut reads);
    let now = hash_reader_bounded(&b"2ne"[..], 3).unwrap().0;
    assert_eq!(found.unwrap().entries[0].content_hash, Some(now));
    assert_eq!(place.read_by_a_look(), 0, "and that is known now");
}

/// The clock of the computer was wrong when they were written, or it is wrong now.
#[test]
fn files_from_the_future_count_when_the_app_has_seen_them_for_a_minute() {
    let place = Place::with(&["one"]);
    let hour = 60 * MINUTE;
    for running in [0, 30, 59] {
        place.clocks(running, running - hour);
        assert_eq!(place.read_by_a_look(), 3, "{running}");
    }
    place.clocks(MINUTE, MINUTE - hour);
    assert_eq!(place.read_by_a_look(), 3);
    assert_eq!(place.read_by_a_look(), 0);
}

#[test]
fn what_is_a_day_old_is_read_again_in_parts() {
    let files = ["a", "b", "c", "d", "e"];
    let place = Place::known(&files);
    place.later(25 * 60 * MINUTE);
    let per_pass = ReadPerPass { new: 0, again: 2 };
    for expected in [2, 2, 1, 0] {
        let mut pass = place.pass_with(per_pass);
        let (found, read) = pass.look();
        assert_eq!((found.entries.len(), found.issues.len()), (5, 0));
        assert_eq!((read, pass.last_look().1), (expected, 0));
        assert!(!pass.reads.goes_on(), "that is no reason to hurry");
    }
}

/// Of a location with more than one pass may read, each pass reads the next part. The
/// look at its end does not go on with that: it would find changes where nobody has
/// changed anything.
#[test]
fn a_big_location_is_read_in_parts() {
    let place = Place::with(&["a", "b", "c", "d", "e"]);
    place.later(2 * MINUTE);
    let per_pass = ReadPerPass { new: 2, again: 0 };
    let mut listed = Vec::new();
    for (count, goes_on) in [(2, true), (4, true), (5, false)] {
        let mut pass = place.pass_with(per_pass);
        let (found, read) = pass.look();
        assert!(read <= 2);
        assert_eq!(
            (found.entries.len(), found.issues.len()),
            (count, 5 - count)
        );
        let unread = |issue: &crate::LocalPathIssue| {
            issue.kind == LocalIssueKind::NotRead && issue.is_file && !issue.needs_a_person()
        };
        assert!(found.issues.iter().all(unread), "{:?}", found.issues);
        assert!(listed.iter().all(|entry| found.entries.contains(entry)));
        // What the pass itself has brought is read at its end.
        fs::write(place.at("new"), "n").unwrap();
        let (last, read) = pass.last_look();
        assert_eq!((last.entries.len(), read), (count + 1, 1));
        assert_eq!(last.issues, found.issues);
        assert_eq!(pass.reads.goes_on(), goes_on);
        fs::remove_file(place.at("new")).unwrap();
        listed = found.entries;
    }
}

impl Place {
    fn stamp(&self, file: &str) -> FileStamp {
        FileStamp::of(&File::open(self.at(file)).unwrap()).unwrap()
    }
}

/// Two of the first six fill the room, and all six change before each pass. They have to
/// take turns with the seventh, not only with each other. It is the same when a pass has
/// so little room because other locations have used up what the cycle had.
#[test]
fn files_that_change_all_the_time_leave_room_for_a_quiet_one() {
    let files = ["1", "2", "3", "4", "5", "6", "quiet"];
    let of_the_pass: fn(&KnownFiles) -> ReadBudget =
        |known| ReadBudget::with_looks(Looks::new(known, ReadPerPass { new: 5, again: 0 }));
    let of_the_cycle: fn(&KnownFiles) -> ReadBudget = |known| {
        let mut reads = ReadBudget::new(5);
        reads.begin_pass(known);
        reads
    };
    for room in [of_the_pass, of_the_cycle] {
        let place = Place::with(&files);
        let mut pass = 0;
        let mut quiet_was_read = || {
            pass += 1;
            place.later(2 * MINUTE * pass);
            for busy in &files[..6] {
                fs::write(place.at(busy), [b'a' + pass as u8; 2]).unwrap();
            }
            let mut reads = room(&place.known);
            let mut read = Vec::new();
            for is_last in [false, true] {
                if is_last {
                    reads.begin_last_look();
                }
                for file in files {
                    match reads.next(&File::open(place.at(file)).unwrap()).unwrap() {
                        Next::Read(reading) => {
                            let size = reading.stamp().size;
                            reads.end_reading(reading, "hash", size);
                            read.push(file);
                        }
                        Next::Known(..) => read.push(file),
                        Next::Later => {}
                    }
                }
                reads.end_look(true);
            }
            read.contains(&"quiet")
        };
        let first = (1..=7).find(|_| quiet_was_read());
        assert!(first.is_some(), "it never gets its turn");
        assert!(quiet_was_read(), "it is known now and needs no room");
    }
}

/// The room for the daily reading is as large as one of the two files, and the reading
/// of the first one fails each time, as when another program has locked it.
#[test]
fn a_file_that_cannot_be_read_does_not_hold_up_the_daily_reading() {
    let place = Place::known(&["one", "two"]);
    let day = 24 * 60 * MINUTE;
    place.later(3 * MINUTE + day);
    let mut read = 0;
    for _ in 0..3 {
        let mut looks = Looks::new(&place.known, ReadPerPass { new: 9, again: 3 });
        // It was read to its end, and only there it failed.
        let _ = looks.next(place.stamp("one"), u64::MAX);
        if let Next::Read(reading) = looks.next(place.stamp("two"), u64::MAX) {
            looks.end_reading(reading, "new", 3);
            read += 1;
        }
        looks.end(true);
    }
    assert_eq!(read, 1);
}

/// The cycle can run out of room in the middle of a file. That was not its turn.
#[test]
fn a_file_that_the_cycle_has_no_room_for_keeps_its_place() {
    let place = Place::with(&["one", "two"]);
    let room = |new| Looks::new(&place.known, ReadPerPass { new, again: 0 });
    let is_left = |next| assert!(matches!(next, Next::Later));
    is_left(room(0).next(place.stamp("two"), u64::MAX));
    is_left(room(0).next(place.stamp("one"), u64::MAX));
    let mut looks = room(9);
    let Next::Read(reading) = looks.next(place.stamp("two"), u64::MAX) else {
        panic!("there is room for it");
    };
    assert!(looks.leave(&reading));
    let order = ["two", "one"].map(|file| (place.stamp(file).id, 3));
    assert_eq!(place.known.waiting(false), order);
}

/// The clock was a day ahead for a moment. No room is kept for a file that needs none.
#[test]
fn a_file_that_is_not_due_any_more_does_not_wait() {
    let place = Place::known(&["one"]);
    let no_room = ReadPerPass { new: 0, again: 0 };
    place.clocks(3 * MINUTE, 25 * 60 * MINUTE);
    place.pass_with(no_room).look();
    assert_eq!(place.known.waiting(true).len(), 1);
    place.clocks(4 * MINUTE, 4 * MINUTE);
    place.pass_with(no_room).look();
    assert!(place.known.waiting(true).is_empty());
}

/// What a failed reading has not read is for the others in the same pass.
#[test]
fn a_failed_reading_gives_its_room_back() {
    for day in [0, 24 * 60 * MINUTE] {
        let place = Place::known(&["one", "two"]);
        place.later(3 * MINUTE + day);
        if day == 0 {
            fs::write(place.at("one"), "1st").unwrap();
            fs::write(place.at("two"), "2nd").unwrap();
        }
        let mut looks = Looks::new(&place.known, ReadPerPass { new: 3, again: 3 });
        let Next::Read(reading) = looks.next(place.stamp("one"), u64::MAX) else {
            panic!("there is room for it");
        };
        looks.failed(&reading, 3);
        let two = looks.next(place.stamp("two"), u64::MAX);
        assert!(matches!(two, Next::Read(_)), "{day}");
    }
}

/// The same with a real file, a part of which another program has locked.
#[cfg(windows)]
#[test]
fn a_locked_file_does_not_hold_up_the_daily_reading() {
    let place = Place::known(&["one", "two"]);
    let locked = File::open(place.at("one")).unwrap();
    locked.lock().unwrap();
    place.later(3 * MINUTE + 24 * 60 * MINUTE);
    let room = ReadPerPass { new: 9, again: 3 };
    let (found, read) = place.pass_with(room).look();
    assert_eq!(found.issues[0].kind, LocalIssueKind::Open);
    assert_eq!((found.issues.len(), read), (1, 3));
    drop(locked);
    assert_eq!(place.pass_with(room).look().1, 3);
    assert_eq!(place.pass_with(room).look().1, 0);
}

/// Files that change before each look, files that cannot be read, days that go by: none
/// waits for more passes than there are files.
#[test]
fn each_file_has_its_turn() {
    const FILES: usize = 8;
    let mut longest = 0;
    for seed in 1..=500 {
        let mut random = Disk::new(seed);
        let changes: [bool; FILES] = std::array::from_fn(|_| random.next(2) == 0);
        let fails: [bool; FILES] = std::array::from_fn(|_| random.next(4) == 0);
        let mut stamps: [FileStamp; FILES] = std::array::from_fn(|number| FileStamp {
            id: (1, [number as u8 + 1; 16]),
            size: 1 + random.next(5),
            written: 1,
            changed: 1,
            journal: 0,
        });
        let room = ReadPerPass {
            new: 5 + random.next(4),
            again: 5,
        };
        // A disk lists its files in the same order each time.
        let first = random.next(FILES as u64) as usize;
        let mut waited = [0; FILES];
        for _ in 0..60 {
            let seconds = [120, 120, 120, 90_000][random.next(4) as usize];
            random.passes(seconds);
            let mut looks = Looks::new(&random.known, room);
            let mut had_no_turn = [true; FILES];
            for is_last in [false, true] {
                if is_last {
                    looks.begin_last();
                }
                for file in (first..FILES).chain(0..first) {
                    if changes[file] {
                        stamps[file].changed = random.now.clock;
                    }
                    let next = looks.next(stamps[file].clone(), u64::MAX);
                    // Asking the memory in any other way would count as a look at the file.
                    let waits = {
                        let files = random.known.files();
                        files.known[&stamps[file].id].waits_since.is_some()
                    };
                    match next {
                        Next::Read(reading) => {
                            let size = reading.stamp().size;
                            if fails[file] {
                                looks.failed(&reading, random.next(size + 1));
                            } else {
                                looks.end_reading(reading, "hash", size);
                            }
                            had_no_turn[file] = false;
                        }
                        Next::Known(..) if !waits => had_no_turn[file] = false,
                        Next::Known(..) | Next::Later => {}
                    }
                }
                looks.end(true);
            }
            for file in 0..FILES {
                waited[file] = if had_no_turn[file] {
                    waited[file] + 1
                } else {
                    0
                };
                longest = longest.max(waited[file]);
                assert!(waited[file] < FILES, "story {seed}: file {file}");
            }
        }
    }
    assert!(
        longest > 2,
        "the files have to wait for something: {longest}"
    );
}

/// Files that do not come to rest cannot be known, so a pass that begins at once would
/// only read the same ones again.
#[test]
fn young_files_are_no_reason_to_go_on_at_once() {
    let place = Place::with(&["a", "b", "c"]);
    let mut pass = place.pass_with(ReadPerPass { new: 2, again: 0 });
    assert_eq!(pass.look().0.issues.len(), 1);
    assert!(!pass.reads.goes_on());
}

/// The cycle has read enough for all its locations together. That is no error.
#[test]
fn what_the_cycle_has_no_room_for_is_left() {
    let place = Place::with(&["a", "b", "c"]);
    place.later(2 * MINUTE);
    for (count, with_new) in [(2, 2), (3, 4)] {
        let mut reads = ReadBudget::new_cycle(2);
        reads.begin_pass(&place.known);
        let found = inspect_local_tree_with_budget(place.folder.path(), &mut reads).unwrap();
        assert_eq!(found.entries.len(), count);
        // What the pass itself has brought needs room too.
        fs::write(place.at("new"), "n").unwrap();
        reads.begin_last_look();
        let last = inspect_local_tree_with_budget(place.folder.path(), &mut reads).unwrap();
        assert_eq!(last.entries.len(), with_new);
        assert_eq!(reads.goes_on(), count == 2);
        fs::remove_file(place.at("new")).unwrap();
    }
}

#[tokio::test]
async fn what_the_steps_of_the_cycle_have_read_counts_too() {
    let place = Place::with(&["a", "b", "c"]);
    place.later(2 * MINUTE);
    crate::with_cycle_read_budget(2, async {
        let mut reads = ReadBudget::new_cycle(u64::MAX);
        reads.begin_pass(&place.known);
        let found = inspect_local_tree_with_budget(place.folder.path(), &mut reads).unwrap();
        assert_eq!((found.entries.len(), found.issues.len()), (2, 1));
        assert!(reads.goes_on());

        // A step cannot wait for the next pass.
        let mut reads = ReadBudget::for_a_move(&place.known);
        let unread = &found.issues[0].path;
        let found = inspect_local_subtree(place.folder.path(), unread, &mut reads);
        assert!(matches!(
            found,
            Err(DesktopError::SyncCycleBudgetExceeded(_))
        ));
    })
    .await;
}

/// Without a memory everything has to fit into one look, as before.
#[test]
fn a_look_without_a_memory_reads_everything_or_fails() {
    let place = Place::with(&["a", "b", "c"]);
    let look = |bytes| {
        let mut reads = ReadBudget::new_cycle(bytes);
        inspect_local_tree_with_budget(place.folder.path(), &mut reads)
    };
    assert_eq!(look(3).unwrap().entries.len(), 3);
    assert!(matches!(
        look(2),
        Err(DesktopError::SyncCycleBudgetExceeded(_))
    ));
}

#[test]
fn a_file_that_is_written_while_it_is_read_is_read_again() {
    let place = Place::with(&["one"]);
    let text = |letter| vec![letter; 3 * crate::bounded_io::BUFFER_BYTES];
    fs::write(place.at("one"), text(b'a')).unwrap();
    place.disk_clock_moves();
    place.later(2 * MINUTE);
    let mut pass = place.pass();
    let mut checks = 0;
    crate::inspect_local_tree_with_budget_and_cancellation(
        place.folder.path(),
        &mut pass.reads,
        || {
            checks += 1;
            if checks == 4 {
                fs::write(place.at("one"), text(b'b')).unwrap();
            }
            Ok(())
        },
    )
    .unwrap();
    assert!(checks > 4);
    assert_ne!(place.read_by_a_look(), 0);
}

#[test]
fn a_file_that_is_gone_is_forgotten() {
    let place = Place::known(&["one", "folder/two", "folder/three"]);
    assert_eq!(place.known.len(), 3);
    fs::remove_dir_all(place.at("folder")).unwrap();
    // A look at one item says nothing about the others.
    let mut reads = ReadBudget::for_a_move(&place.known);
    inspect_local_subtree(place.folder.path(), Path::new("one"), &mut reads).unwrap();
    assert_eq!(place.known.len(), 3);
    place.look();
    assert_eq!(place.known.len(), 1);
}

/// A look that ends early does not tell what is gone. The memory must not grow with each
/// of them, and a person who stops the app for a moment must not pay for it with
/// reading everything again.
#[test]
fn looks_that_end_early_do_not_fill_the_memory() {
    let place = Place::known(&["one", "two", "three"]);
    let stopped = |place: &Place| {
        let mut pass = place.pass();
        let mut checks = 0;
        let stop = || {
            checks += 1;
            (checks < 3)
                .then_some(())
                .ok_or(DesktopError::SyncCancelledForDisconnect)
        };
        let folder = place.folder.path();
        let look = crate::inspect_local_tree_with_budget_and_cancellation;
        look(folder, &mut pass.reads, stop).unwrap_err();
    };
    stopped(&place);
    assert_eq!(place.known.len(), 3);
    assert_eq!(place.read_by_a_look(), 0);

    let most = crate::LocalScanLimits::default().max_entries as u128;
    for number in 0..most {
        let stamp = FileStamp {
            id: (0, number.to_ne_bytes()),
            size: 1,
            written: 1,
            changed: 1,
            journal: 0,
        };
        place.known.begin(stamp);
    }
    stopped(&place);
    assert!(place.known.len() <= 3, "{}", place.known.len());
}

/// Random files, times and tricks, on a model of a disk. What the app takes for the
/// content of a file is what it was at some time in the last day, and it is exactly
/// what it is now unless a write left no trace.
#[test]
fn random_writes_are_seen_at_once_or_after_a_day() {
    let stories = std::env::var("KNOWN_FILES_STORIES").ok();
    let stories = stories
        .and_then(|count| count.parse().ok())
        .unwrap_or(1_000);
    let (mut unseen, mut again) = (0, 0);
    for seed in 1..=stories {
        let mut disk = Disk::new(seed);
        for _ in 0..60 {
            disk.happens();
            unseen += usize::from(disk.look());
        }
        again += disk.reads_again;
    }
    // The story is worth something only when both of them happen.
    assert!(unseen > 0 && again > 0, "{unseen} {again}");
}

struct OnDisk {
    stamp: FileStamp,
    content: u32,
    /// The first write without a trace since it was read.
    hidden: Option<i128>,
}

struct Disk {
    random: u64,
    known: KnownFiles,
    now: Moment,
    /// Time by a clock that nobody sets.
    true_time: i128,
    files: BTreeMap<u8, OnDisk>,
    contents: u32,
    numbers: u8,
    reads_again: usize,
}

const SECOND: i128 = 1_000_000_000;

impl Disk {
    fn new(seed: u64) -> Self {
        Self {
            random: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
            known: KnownFiles::default(),
            now: Moment {
                running: Instant::now(),
                clock: 1_800_000_000 * SECOND,
            },
            true_time: 0,
            files: BTreeMap::new(),
            contents: 0,
            numbers: 0,
            reads_again: 0,
        }
    }

    fn next(&mut self, below: u64) -> u64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random % below
    }

    fn passes(&mut self, seconds: u64) {
        self.now.running += Duration::from_secs(seconds);
        self.now.clock += i128::from(seconds) * SECOND;
        self.true_time += i128::from(seconds) * SECOND;
        self.known.set_now(self.now);
    }

    /// A disk with times of two seconds, like some network drives.
    fn time(&self) -> i128 {
        self.now.clock / (2 * SECOND) * (2 * SECOND)
    }

    fn happens(&mut self) {
        let seconds = [0, 1, 20, 61, 3_000, 40_000][self.next(6) as usize];
        self.passes(seconds);
        let name = self.next(3) as u8;
        self.contents += 1;
        let content = self.contents;
        let time = self.time();
        let what = self.next(9);
        let Some(file) = self.files.get_mut(&name) else {
            self.numbers += 1;
            let mut number = [0; 16];
            number[0] = self.numbers;
            let stamp = FileStamp {
                id: (1, number),
                size: self.next(3),
                written: time,
                changed: time,
                journal: 0,
            };
            let file = OnDisk {
                stamp,
                content,
                hidden: None,
            };
            self.files.insert(name, file);
            return;
        };
        match what {
            // Written, perhaps with the same size, and perhaps with the old time.
            0 | 1 => {
                (file.stamp.written, file.stamp.changed) = (time, time);
                (file.content, file.hidden) = (content, None);
            }
            2 => {
                file.stamp.changed = time;
                (file.content, file.hidden) = (content, None);
            }
            // Through memory: no trace at all.
            3 => {
                file.hidden.get_or_insert(self.true_time);
                file.content = content;
            }
            // Deleted. The next file with this name is another one.
            4 => {
                self.files.remove(&name);
            }
            // The clock is set.
            5 => {
                let hours = i128::from(self.next(200)) - 100;
                self.now.clock += hours * 3_600 * SECOND;
                self.known.set_now(self.now);
            }
            _ => {}
        }
    }

    /// Returns whether it took an old content for the one of now.
    fn look(&mut self) -> bool {
        let mut looks = Looks::new(&self.known, NO_LIMIT);
        let mut old = false;
        for file in self.files.values_mut() {
            let was_known = self.known.content(&file.stamp).is_some();
            match looks.next(file.stamp.clone(), u64::MAX) {
                Next::Read(reading) => {
                    let hash = file.content.to_string();
                    let size = file.stamp.size;
                    self.known.end(reading, &hash, size);
                    file.hidden = None;
                    self.reads_again += usize::from(was_known);
                }
                Next::Known(hash, _) if hash != file.content.to_string() => {
                    // Two writes in the same two seconds look like one, and the look in
                    // between is no witness because the file had not rested.
                    let since = file.hidden.expect("a change that left a trace");
                    let day = 24 * 3_600 * SECOND;
                    assert!(self.true_time - since < day, "unseen for more than a day");
                    old = true;
                }
                Next::Known(..) => {}
                Next::Later => panic!("there is no limit"),
            }
        }
        looks.end(true);
        old
    }
}
