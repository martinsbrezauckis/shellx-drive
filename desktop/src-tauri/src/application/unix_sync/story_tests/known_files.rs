//! A program writes into a file through memory, and nothing on the disk tells about it.
//! The app takes the file for what it was. A step that would change it reads it, so
//! what is really in it is never lost, and from then on the app knows it.
//!
//! Linux gives a file a new time for the first write into a page, and none for the next
//! ones until that page is on the disk. The app waits a minute for that; in a story it
//! does not, so here it is easy to deceive.

use std::os::fd::AsRawFd;

use shellx_drive_desktop_core::hash_reader_bounded;

use super::*;

/// The first letter of a file, in the memory of this program.
pub(in crate::application::unix_sync) struct FirstLetter(*mut u8);

impl FirstLetter {
    pub(in crate::application::unix_sync) fn of(path: &Path) -> Self {
        let mut file = fs::File::options();
        let file = file.read(true).write(true).open(path).unwrap();
        let (rights, kind) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED);
        let fd = file.as_raw_fd();
        let at = unsafe { libc::mmap(std::ptr::null_mut(), 1, rights, kind, fd, 0) };
        assert_ne!(at, libc::MAP_FAILED);
        Self(at.cast())
    }

    pub(in crate::application::unix_sync) fn write(&self, letter: u8) {
        unsafe { self.0.write_volatile(letter) };
    }
}

impl Drop for FirstLetter {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.0.cast(), 1) };
    }
}

fn hash_of(body: &[u8]) -> String {
    hash_reader_bounded(body, u64::MAX).unwrap().0
}

const FILE: &str = "folder/file";

impl Story {
    /// What is in the file has changed, and the app does not know it. Returns what is
    /// in it now.
    fn deceived() -> (Self, FirstLetter, Vec<u8>) {
        let mut it = Self::new(7);
        it.app_keeps_running = true;
        it.folder_there("", "folder");
        it.write_there("folder", "file");
        it.write_there("folder", "beside");
        it.passes_until(|it| it.here().len() == 3);
        let letter = FirstLetter::of(&it.at(Path::new(FILE)));
        letter.write(b'1');
        let first = fs::read(it.at(Path::new(FILE))).unwrap();
        it.passes_until(|it| it.is_in_drive(&first));
        it.passes_until(|it| !it.state().work_left);
        letter.write(b'2');
        it.done();
        it.done();
        let mine = fs::read(it.at(Path::new(FILE))).unwrap();
        assert!(mine.starts_with(b"2ersion"));
        assert!(!it.is_in_drive(&mine), "the trick does not work any more");
        (it, letter, mine)
    }

    /// A new account of another test can cut off a pass.
    fn passes_until(&mut self, done: impl Fn(&mut Self) -> bool) {
        for _ in 0..20 {
            self.pass(Kill::Never);
            if done(self) {
                return;
            }
        }
        panic!("{}", self.log.join("\n"));
    }

    fn is_in_drive(&mut self, body: &[u8]) -> bool {
        let hash = Some(hash_of(body));
        self.listing().iter().any(|file| file.content_hash == hash)
    }

    fn is_here(&self, body: &[u8]) -> bool {
        let here = self.here().into_keys();
        let mut files = here.filter_map(|path| fs::read(self.at(&path)).ok());
        files.any(|file| file == body)
    }
}

#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_change_that_nothing_tells_about_is_not_lost_when_a_step_needs_its_file() {
    // Somebody edits the file in Drive.
    let (mut it, _letter, mine) = Story::deceived();
    it.edit_there(FILE);
    it.passes_until(|it| {
        assert!(it.is_here(&mine), "{}", it.log.join("\n"));
        !it.state().reviews.is_empty()
    });
    let question = it.state().reviews;
    assert_eq!(question.len(), 1, "both versions are there: {question:#?}");

    // Somebody renames it in Drive.
    let (mut it, _letter, mine) = Story::deceived();
    let id = it.id_there(FILE).unwrap();
    let file = it.in_drive[&id].clone();
    assert!(it.move_in_drive(&file, file.parent_id.as_deref(), "renamed"));
    it.passes_until(|it| {
        assert!(it.is_here(&mine), "{}", it.log.join("\n"));
        it.is_in_drive(&mine)
    });
    assert_eq!(fs::read(it.at(Path::new("folder/renamed"))).unwrap(), mine);

    // Somebody renames its folder in Drive. That changes no content, so the app need
    // not read what is in it, and may not know it yet.
    let (mut it, _letter, mine) = Story::deceived();
    let id = it.id_there("folder").unwrap();
    let folder = it.in_drive[&id].clone();
    assert!(it.move_in_drive(&folder, None, "renamed"));
    it.passes_until(|it| it.at(Path::new("renamed/beside")).exists());
    assert_eq!(fs::read(it.at(Path::new("renamed/file"))).unwrap(), mine);
}

#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_change_that_nothing_tells_about_stays_when_its_item_is_to_be_removed_here() {
    for item in [FILE, "folder"] {
        let (mut it, _letter, mine) = Story::deceived();
        let id = it.id_there(item).unwrap();
        it.executor
            .block_on(it.client.trash_file(&it.token, &id))
            .unwrap();
        it.passes_until(|it| it.question(item).is_some());
        let question = it.question(item).unwrap();
        let refused = it.press(&question, ReviewAction::RemoveLocalCopy);
        let refused = refused.expect("it is not what the question was about");
        assert!(refused.contains("was changed here"), "{refused}");
        assert_eq!(fs::read(it.at(Path::new(FILE))).unwrap(), mine);
        // The app knows the change now. A changed file goes back to Drive by itself; for a
        // folder the person decides again.
        it.passes_until(|it| item != FILE || it.is_in_drive(&mine));
        let log = it.log.join("\n");
        assert_eq!(it.question(item).is_none(), item == FILE, "{log}");
        assert_eq!(it.is_in_drive(&mine), item == FILE, "{log}");
        assert!(it.is_here(&mine));
    }
}
