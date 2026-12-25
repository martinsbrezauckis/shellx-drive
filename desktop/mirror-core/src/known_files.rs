//! What is in the files of a location, as far as the app knows it without reading them.
//!
//! A pass looks at every file of its location twice. A file that is as it was when the
//! app read it has the content that it had then, so its hash is used again. `FileStamp`
//! is what tells that it is as it was. Two rules make up for what it cannot tell:
//!
//! - A program can write into a file through memory. Linux gives such a file a new time
//!   with the first write, and the next one only after it has brought that page to the
//!   disk, about half a minute later. So a hash counts only when the file had not changed
//!   for a minute before it was read.
//! - Other disks show such a write only after the program has let go of the file: APFS
//!   with a new time, NTFS with a new number in its journal, and not always at once. A
//!   program can hold a file for days, a network drive or a disk in memory need not show
//!   anything, and the server of a network drive can have any clock. So after a day a file
//!   is read again.
//!
//! What still slips through is a change that arrives late. It is never lost: before a
//! step replaces, moves or sends a file, it reads that file itself, and what it finds is
//! known here from then on.
//!
//! All this is as old as the running app and is saved nowhere.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime},
};

use crate::{
    bounded_io::copy_and_hash_reader_bounded, hash_reader_bounded, LocalScanLimits, Result,
};

/// So long a file must not have changed before it is read.
const REST: Duration = Duration::from_secs(60);
/// After this time a file is read again.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The disk, and the number that the file has on it. A renamed file keeps both.
type FileId = (u64, [u8; 16]);

/// What the system says about an opened file. A write changes at least one of these.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileStamp {
    pub id: FileId,
    pub size: u64,
    /// In nanoseconds since 1970. Any program can set the first one back. The second one
    /// notices that: no program can set it on Linux and macOS, and on Windows only one
    /// that does it on purpose.
    pub written: i128,
    pub changed: i128,
    /// The number of its last change in the journal of an NTFS disk, or 0 where there is
    /// none. A write through memory changes only this, and only after the program has let
    /// go of the file.
    pub journal: i64,
}

impl FileStamp {
    /// Nothing when the disk does not say all of it. Then the file is read every time.
    #[cfg(unix)]
    pub fn of(file: &fs::File) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;

        let file = file.metadata().ok()?;
        let time = |seconds: i64, more: i64| i128::from(seconds) * 1_000_000_000 + i128::from(more);
        let mut number = [0; 16];
        number[..8].copy_from_slice(&file.ino().to_ne_bytes());
        let stamp = Self {
            id: (file.dev(), number),
            size: file.len(),
            written: time(file.mtime(), file.mtime_nsec()),
            changed: time(file.ctime(), file.ctime_nsec()),
            journal: 0,
        };
        (file.ino() != 0 && stamp.changed != 0).then_some(stamp)
    }

    #[cfg(windows)]
    pub fn of(file: &fs::File) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FileBasicInfo, FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx,
            FILE_BASIC_INFO, FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS, FILE_STANDARD_INFO,
        };

        fn ask<T: Default>(file: &fs::File, what: FILE_INFO_BY_HANDLE_CLASS) -> Option<T> {
            let mut answer = T::default();
            let size = std::mem::size_of::<T>() as u32;
            let to = (&raw mut answer).cast();
            let done =
                unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), what, to, size) };
            (done != 0).then_some(answer)
        }
        let id: FILE_ID_INFO = ask(file, FileIdInfo)?;
        let times: FILE_BASIC_INFO = ask(file, FileBasicInfo)?;
        let size: FILE_STANDARD_INFO = ask(file, FileStandardInfo)?;
        // Tenths of a microsecond since 1601.
        let time = |time: i64| (i128::from(time) - 116_444_736_000_000_000) * 100;
        let stamp = Self {
            id: (id.VolumeSerialNumber, id.FileId.Identifier),
            size: u64::try_from(size.EndOfFile).ok()?,
            written: time(times.LastWriteTime),
            changed: time(times.ChangeTime),
            journal: journal_number(file).unwrap_or(0),
        };
        let said = stamp.id.1 != [0; 16] && times.LastWriteTime != 0 && times.ChangeTime != 0;
        said.then_some(stamp)
    }

    #[cfg(not(any(unix, windows)))]
    pub fn of(_: &fs::File) -> Option<Self> {
        None
    }
}

/// This only asks, so it needs no right and leaves nothing in the journal.
#[cfg(windows)]
fn journal_number(file: &fs::File) -> Option<i64> {
    use std::{mem::offset_of, os::windows::io::AsRawHandle, ptr::null_mut};
    use windows_sys::Win32::System::{
        Ioctl::{FSCTL_READ_FILE_USN_DATA, READ_FILE_USN_DATA, USN_RECORD_V2, USN_RECORD_V3},
        IO::DeviceIoControl,
    };

    let versions = READ_FILE_USN_DATA {
        MinMajorVersion: 2,
        MaxMajorVersion: 3,
    };
    // One record: its fields, all in steps of 8 bytes, and the name of the file behind them.
    let mut record = [0u64; 128];
    let mut size = 0;
    let done = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_READ_FILE_USN_DATA,
            (&raw const versions).cast(),
            std::mem::size_of_val(&versions) as u32,
            record.as_mut_ptr().cast(),
            std::mem::size_of_val(&record) as u32,
            &mut size,
            null_mut(),
        )
    };
    // The version stands behind the length, which has 4 bytes.
    let at = match (record[0] >> 32) as u16 {
        2 => offset_of!(USN_RECORD_V2, Usn),
        3 => offset_of!(USN_RECORD_V3, Usn),
        _ => return None,
    };
    (done != 0 && size as usize >= at + 8).then(|| record[at / 8] as i64)
}

/// Now, by a clock that never jumps and by the one that files get their times from.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Moment {
    pub running: Instant,
    pub clock: i128,
}

impl Moment {
    fn now() -> Self {
        let clock = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        Self {
            running: Instant::now(),
            clock: clock.map_or(0, |time| time.as_nanos() as i128),
        }
    }
}

#[derive(Debug)]
struct Known {
    stamp: FileStamp,
    /// When the app first saw the file with this stamp.
    since: Instant,
    /// The hash, and when the reading of it began.
    content: Option<(String, Moment)>,
    /// The look that saw this file last.
    look: u64,
    /// The look that had no room to read it. It keeps this place in the queue until it
    /// has its turn.
    waits_since: Option<u64>,
}

#[derive(Debug)]
struct Files {
    known: HashMap<FileId, Known>,
    look: u64,
    rest: Duration,
    #[cfg(test)]
    now: Option<Moment>,
}

/// The files of one opened location. A clone is the same memory.
#[derive(Clone, Debug)]
pub struct KnownFiles(Arc<Mutex<Files>>);

impl Default for KnownFiles {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Files {
            known: HashMap::new(),
            look: 0,
            rest: REST,
            #[cfg(test)]
            now: None,
        })))
    }
}

/// A file that is being read now.
pub(crate) struct Reading {
    stamp: FileStamp,
    begun: Moment,
    waited_since: Option<u64>,
    /// Nothing is new in it as far as the app knows. It is only time to read it again.
    again: bool,
}

impl KnownFiles {
    fn files(&self) -> MutexGuard<'_, Files> {
        self.0.lock().expect("known files lock")
    }

    /// Read an opened file from its beginning, whatever is known of it. For a step that
    /// is about to change something. Returns its hash and size.
    pub fn read(&self, file: &mut fs::File, max_bytes: u64) -> Result<(String, u64)> {
        self.reading(file, |file| hash_reader_bounded(file, max_bytes))
    }

    /// The same, and write what is read to `copy`.
    pub fn read_and_copy(
        &self,
        file: &mut fs::File,
        copy: impl Write,
        max_bytes: u64,
    ) -> Result<(String, u64)> {
        self.reading(file, |file| {
            copy_and_hash_reader_bounded(file, copy, max_bytes)
        })
    }

    fn reading(
        &self,
        file: &mut fs::File,
        read: impl FnOnce(&mut fs::File) -> Result<(String, u64)>,
    ) -> Result<(String, u64)> {
        let reading = FileStamp::of(file).map(|stamp| self.begin(stamp));
        let (hash, bytes) = read(file)?;
        if let Some(reading) = reading {
            self.end(reading, &hash, bytes);
        }
        Ok((hash, bytes))
    }

    /// For the tests with the real app, which cannot wait a minute.
    #[doc(hidden)]
    pub fn count_without_rest(&self) {
        self.files().rest = Duration::ZERO;
    }

    /// The file has its turn. Whether the reading ends well or not, it waits behind all
    /// others from now on. If not, one that can never be read would hold them all up.
    pub(crate) fn begin(&self, stamp: FileStamp) -> Reading {
        let mut files = self.files();
        let begun = files.now();
        let known = files.seen(&stamp, begun);
        Reading {
            waited_since: known.waits_since.take(),
            again: known.content.is_some(),
            stamp,
            begun,
        }
    }

    /// There was no room to read it.
    fn wait(&self, stamp: &FileStamp, since: Option<u64>) {
        let mut files = self.files();
        let (now, look) = (files.now(), files.look);
        let known = files.seen(stamp, now);
        known.waits_since = known.waits_since.or(since).or(Some(look));
    }

    pub(crate) fn some_wait(&self) -> bool {
        let files = self.files();
        let mut known = files.known.values();
        known.any(|known| known.waits_since.is_some())
    }

    /// The files that wait and their sizes, with those first that wait longest. Either
    /// the ones that the app has to read, or the ones that it only reads again.
    fn waiting(&self, again: bool) -> Vec<(FileId, u64)> {
        let files = self.files();
        let known = files.known.iter();
        let known = known.filter(|(_, known)| known.content.is_some() == again);
        let waiting = known.filter_map(|(id, known)| Some((known.waits_since?, id, known)));
        let mut waiting = waiting.collect::<Vec<_>>();
        waiting.sort_by_key(|(since, id, _)| (*since, **id));
        let sizes = waiting.into_iter();
        sizes
            .map(|(_, id, known)| (*id, known.stamp.size))
            .collect()
    }

    /// Everything was read. When somebody has written into the file meanwhile, it has
    /// another stamp now, and what is noted here is of no use. Returns whether it counts.
    pub(crate) fn end(&self, reading: Reading, hash: &str, bytes: u64) -> bool {
        let Reading { stamp, begun, .. } = reading;
        let mut files = self.files();
        let rest = files.rest;
        let Some(known) = files.known.get_mut(&stamp.id) else {
            return false;
        };
        if known.stamp != stamp || bytes != stamp.size {
            files.known.remove(&stamp.id);
            return false;
        }
        // By the time of the file, or because the app has seen it like this for so long.
        // The second one also works when the clock was wrong and the time is in the future.
        let rested = begun.clock - stamp.changed >= rest.as_nanos() as i128
            || begun.running.duration_since(known.since) >= rest;
        known.content = rested.then(|| (hash.to_string(), begun));
        rested
    }

    /// The hash of a file that is as it was, and whether it is time to read it again.
    pub(crate) fn content(&self, stamp: &FileStamp) -> Option<(String, bool)> {
        let mut files = self.files();
        let now = files.now();
        let look = files.look;
        let known = files.known.get_mut(&stamp.id)?;
        known.look = look;
        let (hash, read) = known.content.as_ref()?;
        if known.stamp != *stamp {
            return None;
        }
        // The first clock stands still while the computer sleeps, the other one jumps.
        let old = now.running.duration_since(read.running) >= DAY
            || (now.clock - read.clock).unsigned_abs() >= DAY.as_nanos();
        let hash = hash.clone();
        // The clock can also be put right again.
        if !old {
            known.waits_since = None;
        }
        Some((hash, old))
    }

    fn begin_look(&self) {
        self.files().look += 1;
    }

    /// What a look at everything did not see is not there any more. One that ended early
    /// does not tell that, and what is known stays: a person may have stopped the app for
    /// a moment. But then there must not be more of it than a location can hold.
    fn end_look(&self, saw_everything: bool) {
        let mut files = self.files();
        let look = files.look;
        if saw_everything || files.known.len() > LocalScanLimits::default().max_entries {
            files.known.retain(|_, known| known.look == look);
        }
    }

    #[cfg(test)]
    pub(crate) fn set_now(&self, now: Moment) {
        self.files().now = Some(now);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.files().known.len()
    }
}

impl Files {
    fn now(&self) -> Moment {
        #[cfg(test)]
        if let Some(now) = self.now {
            return now;
        }
        Moment::now()
    }

    /// The file is there and like this. What was known of it before counts only when it
    /// was like this then.
    fn seen(&mut self, stamp: &FileStamp, now: Moment) -> &mut Known {
        let look = self.look;
        let known = self.known.entry(stamp.id).or_insert_with(|| Known {
            stamp: stamp.clone(),
            since: now.running,
            content: None,
            look,
            waits_since: None,
        });
        known.look = look;
        if known.stamp != *stamp {
            known.stamp = stamp.clone();
            known.since = now.running;
            known.content = None;
        }
        known
    }
}

/// How much a pass reads of files that it could also leave for the next one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReadPerPass {
    /// Of files that it does not know, in each of its two looks.
    pub new: u64,
    /// Of files that it read more than a day ago.
    pub again: u64,
}

/// What a look may still read. Files that the passes before have left come first, in the
/// order in which they wait, and their part is kept for them until the look gets there.
/// So each file has its turn at some time, whatever other files do.
#[derive(Debug, Default)]
struct Room {
    free: u64,
    kept: HashMap<FileId, u64>,
}

impl Room {
    fn new(free: u64, waiting: Vec<(FileId, u64)>) -> Self {
        let mut room = Self {
            free,
            ..Self::default()
        };
        for (id, size) in waiting {
            if size <= room.free {
                room.free -= size;
                room.kept.insert(id, size);
            }
        }
        room
    }

    /// `cycle` is what the whole cycle may still read.
    fn take(&mut self, file: &FileStamp, cycle: u64) -> bool {
        self.give_back(self.kept.get(&file.id).copied().unwrap_or(0));
        self.kept.remove(&file.id);
        let fits = file.size <= self.free.min(cycle);
        if fits {
            self.free -= file.size;
        }
        fits
    }

    fn give_back(&mut self, bytes: u64) {
        self.free = self.free.saturating_add(bytes);
    }
}

/// What a look at the files of a location does with what is known of them.
#[derive(Debug)]
pub(crate) struct Looks {
    known: KnownFiles,
    /// Read every file, and only note what is in it.
    reads_all: bool,
    /// A file can be left for the next pass. Not when a step waits for the answer.
    may_leave: bool,
    per_pass: ReadPerPass,
    new: Room,
    again: Room,
    /// Files that the next pass reads.
    later: HashSet<FileId>,
    /// This pass knows a file that the one before it did not know.
    got_further: bool,
}

/// What to do with an opened file.
pub(crate) enum Next {
    /// It is as it was. Its hash and size.
    Known(String, u64),
    Read(Reading),
    /// Leave it for the next pass.
    Later,
}

impl Looks {
    pub fn new(known: &KnownFiles, per_pass: ReadPerPass) -> Self {
        known.begin_look();
        Self {
            known: known.clone(),
            reads_all: false,
            may_leave: true,
            per_pass,
            new: Room::new(per_pass.new, known.waiting(false)),
            again: Room::new(per_pass.again, known.waiting(true)),
            later: HashSet::new(),
            got_further: false,
        }
    }

    /// For a step that needs to know what is in a folder. `reads_all`: it does not trust
    /// what is known.
    pub fn for_a_step(known: &KnownFiles, reads_all: bool) -> Self {
        let no_limit = ReadPerPass {
            new: u64::MAX,
            again: 0,
        };
        Self {
            reads_all,
            may_leave: false,
            ..Self::new(known, no_limit)
        }
    }

    /// The look at the end of a pass has to read what the pass has brought. What the
    /// first look has left for the next pass stays there: it would look like a change.
    pub fn begin_last(&mut self) {
        self.known.begin_look();
        self.new = Room::new(self.per_pass.new, Vec::new());
        self.again = Room::default();
    }

    pub fn end(&self, saw_everything: bool) {
        self.known.end_look(saw_everything);
    }

    /// `room` is what the whole cycle may still read.
    pub fn next(&mut self, stamp: FileStamp, room: u64) -> Next {
        if self.reads_all {
            return Next::Read(self.known.begin(stamp));
        }
        if self.later.contains(&stamp.id) {
            // It is still there, so it keeps its place in the queue.
            self.known.wait(&stamp, None);
            return Next::Later;
        }
        match self.known.content(&stamp) {
            Some((hash, false)) => return Next::Known(hash, stamp.size),
            Some((hash, true)) if !self.again.take(&stamp, room) => {
                self.known.wait(&stamp, None);
                return Next::Known(hash, stamp.size);
            }
            None if !self.new.take(&stamp, room) => {
                self.known.wait(&stamp, None);
                self.later.insert(stamp.id);
                return Next::Later;
            }
            _ => {}
        }
        Next::Read(self.known.begin(stamp))
    }

    /// The cycle has no room left to read this file, so it had no turn. Returns whether
    /// it can wait.
    pub fn leave(&mut self, reading: &Reading) -> bool {
        if self.may_leave {
            self.known.wait(&reading.stamp, reading.waited_since);
            self.later.insert(reading.stamp.id);
        }
        self.may_leave
    }

    /// The reading has failed. The room for what it has not read is for others.
    pub fn failed(&mut self, reading: &Reading, unread: u64) {
        let room = if reading.again {
            &mut self.again
        } else {
            &mut self.new
        };
        room.give_back(unread);
    }

    pub fn end_reading(&mut self, reading: Reading, hash: &str, bytes: u64) {
        self.got_further |= self.known.end(reading, hash, bytes);
    }

    /// Whether the next pass gets further when it begins at once.
    pub fn goes_on(&self) -> bool {
        self.got_further && !self.later.is_empty()
    }
}

impl Reading {
    pub fn stamp(&self) -> &FileStamp {
        &self.stamp
    }
}

/// The memory of each location, by its ID and its folder: another folder is another
/// location.
#[derive(Default)]
pub(crate) struct KnownLocations(HashMap<String, (PathBuf, KnownFiles)>);

impl KnownLocations {
    pub fn of(&mut self, location: String, folder: PathBuf) -> KnownFiles {
        let new = || (folder.clone(), KnownFiles::default());
        let known = self.0.entry(location).or_insert_with(new);
        if known.0 != folder {
            *known = new();
        }
        known.1.clone()
    }

    pub fn keep_only(&mut self, is_there: impl Fn(&str) -> bool) {
        self.0.retain(|location, _| is_there(location));
    }
}

#[cfg(test)]
#[path = "known_files_tests.rs"]
mod tests;
