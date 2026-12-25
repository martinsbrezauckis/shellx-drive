//! The same stories with an app that does not read every file in every pass.
//!
//! The rule is the real one, `KnownFiles`; the disk and both clocks are a model. People
//! play every trick on it: a write that leaves no trace at all, an old time put back, a
//! clock that jumps. A change may arrive late then, at most a day. No body is lost, and
//! none goes over one that nobody has seen.

use std::time::{Duration, Instant};

use super::open_questions::tell;
use super::*;
use crate::known_files::{FileStamp, KnownFiles, Looks, Moment, Next, ReadPerPass};

const SECOND: i128 = 1_000_000_000;
const DAY: u64 = 24 * 60 * 60;

/// How much one pass reads.
pub(super) type Rules = ReadPerPass;

pub(super) struct Remembered {
    known: KnownFiles,
    rules: Rules,
    now: Moment,
    /// Of the file with each body that a look has seen.
    stamps: BTreeMap<u32, FileStamp>,
    files: u32,
    looks: Option<Looks>,
    left: BTreeSet<u32>,
}

impl Remembered {
    pub(super) fn new(rules: Rules) -> Self {
        let now = Moment {
            running: Instant::now(),
            clock: 1_800_000_000 * SECOND,
        };
        Self {
            known: KnownFiles::default(),
            rules,
            now,
            stamps: BTreeMap::new(),
            files: 0,
            looks: None,
            left: BTreeSet::new(),
        }
    }

    /// The files stay as they are, and the app knows nothing of them.
    pub(super) fn after_a_start(&self) -> Self {
        let new = Self {
            now: self.now,
            stamps: self.stamps.clone(),
            files: self.files,
            ..Self::new(self.rules)
        };
        new.known.set_now(new.now);
        new
    }

    fn passes(&mut self, seconds: u64) {
        self.now.running += Duration::from_secs(seconds);
        self.set_clock(i128::from(seconds));
    }

    fn set_clock(&mut self, seconds: i128) {
        self.now.clock += seconds * SECOND;
        self.known.set_now(self.now);
    }

    fn stamp(&mut self, body: u32) -> FileStamp {
        let time = self.now.clock / (2 * SECOND) * (2 * SECOND);
        let new = || {
            let mut number = [0; 16];
            self.files += 1;
            number[..4].copy_from_slice(&self.files.to_ne_bytes());
            FileStamp {
                id: (1, number),
                // A pass may read so many files, whatever their size.
                size: 1,
                written: time,
                changed: time,
                journal: 0,
            }
        };
        self.stamps.entry(body).or_insert_with(new).clone()
    }

    /// Whatever is known of it.
    fn read(&mut self, body: u32) {
        let stamp = self.stamp(body);
        let reading = self.known.begin(stamp.clone());
        let hash = body.to_string();
        self.known.end(reading, &hash, stamp.size);
    }

    /// What the app takes for the content of the files in this listing.
    fn look(&mut self, scan: &mut LocalTreeInspection) {
        let mut looks = self.looks.take().expect("a pass has begun");
        self.left.clear();
        scan.entries.retain_mut(|entry| {
            let Some(hash) = &entry.content_hash else {
                return true;
            };
            let body = hash.parse().unwrap();
            let stamp = self.stamp(body);
            match looks.next(stamp.clone(), u64::MAX) {
                Next::Read(reading) => {
                    looks.end_reading(reading, hash, stamp.size);
                }
                Next::Known(known, _) => {
                    entry.size_bytes = size_of(known.parse().unwrap());
                    entry.content_hash = Some(known);
                }
                Next::Later => {
                    self.left.insert(body);
                    scan.issues.push(LocalPathIssue {
                        path: entry.relative_path.clone(),
                        reason: "it is not read yet".to_string(),
                        kind: LocalIssueKind::NotRead,
                        is_file: true,
                        size_bytes: Some(entry.size_bytes),
                        content_hash: None,
                    });
                    return false;
                }
            }
            true
        });
        looks.end(true);
        self.looks = Some(looks);
    }
}

impl World {
    pub(super) fn first_look(&mut self) -> LocalTreeInspection {
        let mut scan = self.scan();
        if let Some(files) = &mut self.remembered {
            files.passes(20);
            files.looks = Some(Looks::new(&files.known, files.rules));
            files.look(&mut scan);
        }
        scan
    }

    pub(super) fn last_look(&mut self) -> LocalTreeInspection {
        let mut scan = self.scan();
        if let Some(files) = &mut self.remembered {
            files.looks.as_mut().unwrap().begin_last();
            files.look(&mut scan);
        }
        scan
    }

    /// What is known of the files, for a look that reads nothing it need not read.
    pub(super) fn known_scan(&mut self) -> LocalTreeInspection {
        let mut scan = self.scan();
        if let Some(files) = &mut self.remembered {
            let before = (files.looks.take(), files.left.clone());
            let all = ReadPerPass {
                new: u64::MAX,
                again: 0,
            };
            files.looks = Some(Looks::new(&files.known, all));
            files.look(&mut scan);
            (files.looks, files.left) = before;
        }
        scan
    }

    pub(super) fn is_left(&self, body: u32) -> bool {
        let files = self.remembered.as_ref();
        files.is_some_and(|files| files.left.contains(&body))
    }

    pub(super) fn reads_all_in(&mut self, item: &Path) {
        let bodies = self.subtree(item).into_iter();
        let bodies = bodies.filter_map(|(_, node)| match node {
            Node::File(body) => Some(body),
            Node::Folder(_) => None,
        });
        let bodies = bodies.collect::<Vec<_>>();
        if let Some(files) = &mut self.remembered {
            bodies.into_iter().for_each(|body| files.read(body));
        }
    }

    /// A step reads its file itself, and is not done when that is not as planned.
    pub(super) fn reads_what_it_needs(&mut self, action: &SyncAction) -> bool {
        if self.remembered.is_none() {
            return true;
        }
        let (place, planned) = match action {
            SyncAction::Download {
                relative_path: place,
                precondition:
                    DownloadPrecondition::ExactLocal {
                        content_hash: Some(hash),
                        ..
                    },
                ..
            }
            | SyncAction::MoveLocal {
                from: place,
                precondition:
                    DownloadPrecondition::ExactLocal {
                        content_hash: Some(hash),
                        ..
                    },
                folder_precondition: None,
                ..
            } => (place, hash.clone()),
            SyncAction::MoveRemote {
                remote_id,
                to: place,
                folder_precondition: None,
                ..
            } => match self.drive[remote_id].file {
                Some(body) => (place, body.to_string()),
                None => return true,
            },
            SyncAction::UploadNew {
                relative_path: place,
                local,
                is_directory: false,
            }
            | SyncAction::UploadExisting {
                relative_path: place,
                local,
                ..
            } => (place, local.content_hash.clone().unwrap()),
            _ => return true,
        };
        self.reads_all_in(place);
        self.body_at(place).map(|body| body.to_string()) == Some(planned)
    }

    /// And after it so many passes that every file was read again.
    pub(super) fn a_day_passes(&mut self) {
        if self.remembered.is_some() {
            self.time_passes(DAY);
            for _ in 0..self.here.len() + 2 {
                self.pass();
            }
        }
    }

    /// Give the file another content, and nothing on the disk tells about it.
    fn write_unseen(&mut self, path: &str) {
        let before = self.body_at(Path::new(path));
        self.write_here(path);
        self.keep_stamp(path, before, |_| {});
    }

    fn keep_stamp(&mut self, path: &str, before: Option<u32>, change: impl Fn(&mut FileStamp)) {
        let (Some(before), Some(now)) = (before, self.body_at(Path::new(path))) else {
            return;
        };
        if let Some(files) = &mut self.remembered {
            let mut stamp = files.stamp(before);
            files.stamps.remove(&before);
            change(&mut stamp);
            files.stamps.insert(now, stamp);
        }
    }
}

const TRICKS: &[Change] = &[
    ("x is written through memory", |w| w.write_unseen("a/x")),
    ("y is written through memory", |w| w.write_unseen("a/y")),
    ("z is written through memory", |w| w.write_unseen("a/sub/z")),
    ("top is written through memory", |w| w.write_unseen("top")),
    ("x is written and gets its old time back", |w| {
        let before = w.body_at(Path::new("a/x"));
        w.write_here("a/x");
        let now = w.remembered.as_ref().map_or(0, |files| files.now.clock);
        w.keep_stamp("a/x", before, |stamp| stamp.changed = now);
    }),
    ("x is written through memory and renamed", |w| {
        w.write_unseen("a/x");
        w.rename_here("a/x", "a/mine");
    }),
    ("x is written through memory and edited in Drive", |w| {
        w.write_unseen("a/x");
        w.edit_row("x");
    }),
    ("top is written through memory and renamed in Drive", |w| {
        w.write_unseen("top");
        w.name_row("t", "topmost");
    }),
    (
        "z is written through memory and sub deleted in Drive",
        |w| {
            w.write_unseen("a/sub/z");
            w.trash_row("S");
        },
    ),
    ("minutes pass", |w| w.time_passes(200)),
    ("half a day passes", |w| w.time_passes(DAY / 2)),
    ("the clock goes back by ten hours", |w| {
        w.clock_jumps(-36_000)
    }),
    ("the clock goes on by a month", |w| w.clock_jumps(2_600_000)),
];

impl World {
    fn time_passes(&mut self, seconds: u64) {
        if let Some(files) = &mut self.remembered {
            files.passes(seconds);
        }
    }

    fn clock_jumps(&mut self, seconds: i128) {
        if let Some(files) = &mut self.remembered {
            files.set_clock(seconds);
        }
    }
}

const NO_LIMIT: Rules = ReadPerPass {
    new: u64::MAX,
    again: u64::MAX,
};
/// The location is far bigger than what a pass reads.
const IN_PARTS: Rules = ReadPerPass { new: 2, again: 1 };

/// A write that nothing tells about, and Drive has another version of the same file.
/// The step reads the file, is not done, and the next pass knows both.
#[test]
fn a_change_that_nobody_noticed_is_never_overwritten() {
    for rules in [NO_LIMIT, IN_PARTS] {
        for in_drive in [
            "x edited",
            "x renamed and edited",
            "x moved out",
            "a renamed",
        ] {
            let mut world = World::synced();
            world.remembered = Some(Remembered::new(rules));
            for _ in 0..12 {
                world.pass();
            }
            world.change(&[&("unseen", |w| w.write_unseen("a/x"))]);
            let mine = world.body_at(Path::new("a/x")).unwrap();
            let known = world.known_scan().entries;
            let hash = mine.to_string();
            let sees = |entry: &LocalEntry| entry.content_hash.as_ref() == Some(&hash);
            assert!(!known.iter().any(sees), "the trick does not work");
            let in_drive = IN_DRIVE.iter().find(|(name, _)| *name == in_drive);
            world.change(&[in_drive.unwrap()]);
            world.settle();
            assert!(world.here.values().any(|node| *node == Node::File(mine)));
            world.a_day_passes();
            world.settle();
            world.check();
        }
    }
}

#[test]
fn stories_with_files_that_are_not_read_in_every_pass() {
    let changes = [IN_DRIVE, HERE, TRICKS, TRICKS].concat();
    let count = std::env::var("KNOWN_FILES_STORIES").ok();
    let count = count.and_then(|count| count.parse().ok()).unwrap_or(100);
    let from = std::env::var("KNOWN_FILES_FROM").ok();
    let from = from.and_then(|from| from.parse().ok()).unwrap_or(1);
    for seed in from..from + count {
        for rules in [NO_LIMIT, IN_PARTS] {
            tell(seed, &changes, 5, Some(rules));
        }
    }
}
