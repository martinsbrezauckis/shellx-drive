//! What a disk tells about writes, measured with the real clock. The rule in `known_files`
//! rests on it. These tests assert nothing, because each disk may do it in its own way:
//! run them with `when_a --ignored --nocapture`, and TMPDIR or TEMP on the disk in question.

use super::*;

/// Tells what the disk with the folder for temporary files does when such a write comes
/// after a real minute. Some programs hold the file for 90 seconds more, others let go of
/// it at once. Nobody asks about some of the files for five minutes, and then a few times:
/// it can be the first question that lets a disk see to it.
#[ignore = "takes seven minutes and only measures"]
#[test]
fn when_a_write_through_memory_is_seen() {
    let place = Place::with(&[]);
    let mut files = Vec::new();
    for (kind, size) in [("small", 3), ("large", 100_000)] {
        for program in [
            "holds it",
            "lets go",
            "flushes, holds it",
            "flushes, lets go",
        ] {
            for asked in ["asked", "not asked"] {
                let path = place.at(&format!("{kind}, {program}, {asked}"));
                fs::write(&path, vec![b'0'; size]).unwrap();
                let letter = FirstLetter::of(&path);
                letter.write(b'1');
                files.push((path, Some(letter)));
            }
        }
    }
    std::thread::sleep(REST + Duration::from_secs(10));
    let is = |path: &Path, what: &str| path.to_string_lossy().contains(what);
    let before = files.iter().map(|(path, _)| stamp_of(path));
    let before = before.collect::<Vec<_>>();
    for (path, letter) in &mut files {
        let program = letter.as_ref().unwrap();
        program.write(b'2');
        if is(path, "flushes") {
            program.flush();
        }
        if is(path, "lets go") {
            *letter = None;
        }
    }
    let written = Instant::now();
    let mut seen = vec![[None; 3]; files.len()];
    let polls = [
        0, 1, 2, 5, 10, 20, 30, 60, 89, 90, 91, 95, 120, 180, 300, 301, 305, 320,
    ];
    for seconds in polls {
        std::thread::sleep(Duration::from_secs(seconds).saturating_sub(written.elapsed()));
        if seconds == 90 {
            files.iter_mut().for_each(|(_, letter)| *letter = None);
        }
        for (number, (path, _)) in files.iter().enumerate() {
            if is(path, "not asked") && seconds < 300 {
                continue;
            }
            let (now, before) = (stamp_of(path), &before[number]);
            let differs = [
                now.written != before.written,
                now.changed != before.changed,
                now.journal != before.journal,
            ];
            for (seen, differs) in seen[number].iter_mut().zip(differs) {
                *seen = seen.or(differs.then_some(seconds));
            }
        }
    }
    for ((path, _), seen) in files.iter().zip(seen) {
        let when = |seconds: Option<u64>| seconds.map_or("never".into(), |s| format!("{s} s"));
        println!(
            "{}: time of writing {}, time of change {}, journal {}",
            path.file_name().unwrap().to_string_lossy(),
            when(seen[0]),
            when(seen[1]),
            when(seen[2]),
        );
    }
}

/// A program that writes one letter into a file, so that its size stays the same. What it
/// does before the app reads the file, and what it does after that.
struct Writer {
    name: &'static str,
    before: fn(&Path) -> Option<File>,
    after: fn(Option<File>, &Path) -> File,
}

fn first_letter(file: &mut File, letter: &[u8; 1]) {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(letter).unwrap();
}

fn opened(path: &Path) -> File {
    let mut file = File::options();
    file.read(true).write(true).open(path).unwrap()
}

const WRITERS: [Writer; 5] = [
    Writer {
        name: "opens it after the app has read it",
        before: |_| None,
        after: |_, path| {
            let mut file = opened(path);
            first_letter(&mut file, b"2");
            file
        },
    },
    Writer {
        name: "opened it before the app read it",
        before: |path| Some(opened(path)),
        after: |file, _| {
            let mut file = file.unwrap();
            first_letter(&mut file, b"2");
            file
        },
    },
    Writer {
        name: "opened it before, and had written into it already",
        before: |path| {
            let mut file = opened(path);
            first_letter(&mut file, b"1");
            Some(file)
        },
        after: |file, _| {
            let mut file = file.unwrap();
            first_letter(&mut file, b"2");
            file
        },
    },
    Writer {
        name: "sets the time of writing back after its write",
        before: |_| None,
        after: |_, path| {
            let mut file = opened(path);
            let written = file.metadata().unwrap().modified().unwrap();
            first_letter(&mut file, b"2");
            file.set_modified(written).unwrap();
            file
        },
    },
    Writer {
        name: "opened it before, and had set the time of writing itself",
        before: |path| {
            let mut file = opened(path);
            first_letter(&mut file, b"1");
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
                .unwrap();
            Some(file)
        },
        after: |file, _| {
            let mut file = file.unwrap();
            first_letter(&mut file, b"2");
            file
        },
    },
];

struct Watched {
    group: String,
    path: PathBuf,
    ask_while_open: bool,
    open: Option<File>,
    before: Option<FileStamp>,
    /// When each value was another one for the first time.
    size: Option<String>,
    written: Option<String>,
    changed: Option<String>,
    journal: Option<String>,
}

impl Watched {
    fn ask(&mut self, when: &str) {
        let (now, before) = (stamp_of(&self.path), self.before.as_ref().unwrap());
        let when = || Some(when.to_string());
        if now.size != before.size && self.size.is_none() {
            self.size = when();
        }
        if now.written != before.written && self.written.is_none() {
            self.written = when();
        }
        if now.changed != before.changed && self.changed.is_none() {
            self.changed = when();
        }
        if now.journal != before.journal && self.journal.is_none() {
            self.journal = when();
        }
    }
}

fn stamp_of(path: &Path) -> FileStamp {
    FileStamp::of(&File::open(path).unwrap()).unwrap()
}

/// Files for which the app takes an old content for the one of now, by their groups.
fn taken_for_old(place: &Place) -> BTreeMap<String, usize> {
    let found = place.look().0.entries;
    let truth = inspect_local_tree(place.folder.path()).unwrap().entries;
    assert_eq!(found.len(), truth.len());
    let mut old = BTreeMap::new();
    for (found, truth) in found.iter().zip(&truth).filter(|(a, b)| a != b) {
        assert_eq!(found.relative_path, truth.relative_path);
        let group = found.relative_path.parent().unwrap().to_string_lossy();
        *old.entry(group.to_string()).or_default() += 1;
    }
    old
}

/// Tells how this disk shows ordinary writes, with the real clock and a real minute of
/// rest. It asserts nothing, because another disk may do it in another way.
#[ignore = "takes three minutes and only measures"]
#[test]
fn when_an_ordinary_write_is_seen() {
    const TIMES: usize = 20;
    let rest = REST + Duration::from_secs(2);
    let place = Place::with(&[]);
    let mut files = Vec::new();
    let mut names = BTreeMap::new();
    for (number, writer) in WRITERS.iter().enumerate() {
        for (kind, size) in [("small", 3), ("large", 100_000)] {
            for ask_while_open in [true, false] {
                let asked = if ask_while_open { "asked" } else { "closed" };
                let group = format!("{number} {kind} {asked}");
                names.insert(group.clone(), writer.name);
                fs::create_dir(place.at(&group)).unwrap();
                for file in 0..TIMES {
                    let path = place.at(&format!("{group}/{file:02}"));
                    fs::write(&path, vec![b'0'; size]).unwrap();
                    files.push(Watched {
                        group: group.clone(),
                        open: (writer.before)(&path),
                        path,
                        ask_while_open,
                        before: None,
                        size: None,
                        written: None,
                        changed: None,
                        journal: None,
                    });
                }
            }
        }
    }
    println!("the journal gives {:?}", stamp_of(&files[0].path).journal);
    fs::create_dir(place.at("twice")).unwrap();
    let twice = (0..2 * TIMES).map(|file| place.at(&format!("twice/{file:02}")));
    let twice = twice.collect::<Vec<_>>();
    for path in &twice {
        fs::write(path, "000").unwrap();
    }

    std::thread::sleep(rest);
    place.look();
    println!(
        "the app knows them: it reads {} bytes again",
        place.look().1
    );
    for file in &mut files {
        file.before = Some(stamp_of(&file.path));
    }
    for file in &mut files {
        let number = file.group[..1].parse::<usize>().unwrap();
        file.open = Some((WRITERS[number].after)(file.open.take(), &file.path));
    }
    let mut asks = |open: bool, waits: &[u64]| {
        let begun = Instant::now();
        for wait in waits {
            std::thread::sleep(Duration::from_millis(*wait).saturating_sub(begun.elapsed()));
            let when = if open { "open" } else { "closed" };
            let when = format!("{when} {wait} ms");
            for file in files.iter_mut().filter(|file| !open || file.ask_while_open) {
                file.ask(&when);
            }
        }
        if open {
            files.iter_mut().for_each(|file| file.open = None);
        }
    };
    asks(true, &[0, 10, 100, 1_000, 5_000, 30_000]);
    asks(false, &[0, 10, 100, 1_000, 10_000]);
    let old = taken_for_old(&place);
    for (group, name) in &names {
        let of = files.iter().filter(|file| file.group == *group);
        let count = |value: fn(&Watched) -> &Option<String>| {
            let mut count = BTreeMap::<&str, usize>::new();
            for file in of.clone() {
                *count
                    .entry(value(file).as_deref().unwrap_or("never"))
                    .or_default() += 1;
            }
            format!("{count:?}")
        };
        println!("{group}: a program {name}");
        println!("    size {}", count(|file| &file.size));
        println!("    time of writing {}", count(|file| &file.written));
        println!("    time of change {}", count(|file| &file.changed));
        println!("    journal {}", count(|file| &file.journal));
        println!("    the app is wrong {}", old.get(group).unwrap_or(&0));
    }

    // Two writes, and the app begins to read the file between them.
    let (mut same, mut counted) = (0, 0);
    for path in &twice {
        fs::write(path, "111").unwrap();
        let stamp = stamp_of(path);
        let reading = place.known.begin(stamp.clone());
        let hash = hash_reader_bounded(File::open(path).unwrap(), 9).unwrap().0;
        std::thread::sleep(Duration::from_millis(3));
        fs::write(path, "222").unwrap();
        same += usize::from(stamp_of(path) == stamp);
        counted += usize::from(place.known.end(reading, &hash, 3));
    }
    let wrong = |old: BTreeMap<String, usize>| old.get("twice").copied().unwrap_or(0);
    println!(
        "written twice within 3 ms, {} times: the same stamp {same}, the first content \
         counts {counted}, the app is wrong {}",
        twice.len(),
        wrong(taken_for_old(&place))
    );
    std::thread::sleep(rest);
    println!(
        "    after a minute the app is wrong {}",
        wrong(taken_for_old(&place))
    );
    println!("    and in the next look {}", wrong(taken_for_old(&place)));

    // The same without a minute of rest: how close two writes must be to look like one.
    let path = place.at("close");
    for (pause, times) in [(0, 200), (1, 200), (2, 200), (5, 100), (10, 100), (20, 50)] {
        let mut same = 0;
        for _ in 0..times {
            fs::write(&path, "one").unwrap();
            let mut file = opened(&path);
            std::thread::sleep(Duration::from_millis(pause));
            let before = stamp_of(&path);
            first_letter(&mut file, b"2");
            drop(file);
            same += usize::from(stamp_of(&path) == before);
        }
        println!("two writes, {pause} ms between them, {times} times: the same stamp {same}");
    }
}
