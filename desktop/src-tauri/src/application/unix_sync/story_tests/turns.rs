//! Files and locations that wait for their turn to be read. A cycle may read so little
//! here that a few files which a program changes all the time are enough to use it up,
//! as large ones do in life.

use std::sync::atomic::AtomicBool;

use shellx_drive_desktop_core::sync_pair_id;

use super::*;

const SIZE: usize = 1_000;

/// A program that writes into these files again and again, until it is dropped.
struct Program {
    ends: std::sync::Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Program {
    fn writes_into(files: Vec<PathBuf>) -> Self {
        let ends = std::sync::Arc::new(AtomicBool::new(false));
        let ended = ends.clone();
        let thread = std::thread::spawn(move || {
            for round in 0.. {
                for file in &files {
                    // Windows does not let it in while the app sends the file.
                    if let Ok(mut file) = fs::File::options().write(true).open(file) {
                        std::io::Write::write_all(&mut file, &[b'a' + (round % 26) as u8]).ok();
                    }
                }
                if ended.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        Self {
            ends,
            thread: Some(thread),
        }
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.ends.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().ok();
    }
}

impl Story {
    /// Two locations of one account. This one has its turn before the other one.
    fn with_a_second_location() -> (Self, SyncPair, SyncRoot) {
        let mut it = Self::new(11);
        let admin = fs::read_to_string(setting("DRIVE_STORY_TOKEN_FILE").unwrap()).unwrap();
        let body = serde_json::json!({ "name": "second", "owner_email": it.pair.account_email });
        let made = ask(
            &it.pair.server_url,
            admin.trim(),
            "POST",
            "/workspaces",
            Some(&body.to_string()),
        );
        let mut other = it.pair.clone();
        other.workspace_id = made.unwrap()["workspace"]["id"].as_str().unwrap().into();
        other.workspace_name = "second".to_string();
        other.local_root = it.folder.path().join("second");
        fs::create_dir(&other.local_root).unwrap();
        other.local_root_identity = Some(system::identity_of(&other.local_root));
        system::mark(&other.local_root, &PairMarker::from(&other));
        let roots = it.client.discover_sync_roots(&it.token);
        let mut roots = it.executor.block_on(roots).unwrap().into_iter();
        let root = roots.find(|root| root.workspace_id == other.workspace_id);
        let mut root = root.expect("the second workspace");
        if sync_pair_id(&other) < sync_pair_id(&it.pair) {
            std::mem::swap(&mut it.pair, &mut other);
            std::mem::swap(&mut it.root, &mut root);
        }
        let mut state = DesktopState::default();
        for (pair, root) in [(&other, &root), (&it.pair, &it.root)] {
            state.configure_pair(pair.clone()).unwrap();
            state.record_sync_root(pair, root.clone()).unwrap();
        }
        it.store().save(&state).unwrap();
        (it, other, root)
    }

    fn names_below(&self, root: &SyncRoot) -> BTreeSet<String> {
        let manifest = self.client.sync_root_manifest(&self.token, root);
        let files = self.executor.block_on(manifest).unwrap().files;
        files.into_iter().map(|file| file.name).collect()
    }
}

/// Eight new files, in the order in which this disk lists them: another program has the
/// first one locked, the next six are written into all the time, and the last one is
/// quiet. A cycle may read two and a half of them. The other location has one quiet file.
///
/// Said before: the first cycle reads two files, and the other location has no room. So
/// it begins the second cycle, its file is in Drive, and there is room for one more file
/// here. Of the seven files that need room, two more are read in the third cycle and two
/// in the fourth. So the quiet file is in Drive after four cycles at the latest.
#[test]
#[ignore = "needs a server, see story_tests.rs"]
fn a_quiet_file_and_a_second_location_have_their_turn() {
    let (mut it, other, other_root) = Story::with_a_second_location();
    it.app_keeps_running = true;
    it.reads = Some(2 * SIZE as u64 + SIZE as u64 / 2);
    for number in 0..8 {
        fs::write(it.at(Path::new(&format!("{number}"))), [b'.'; SIZE]).unwrap();
    }
    fs::write(other.local_root.join("other"), [b'.'; SIZE]).unwrap();
    let listed = fs::read_dir(&it.pair.local_root).unwrap();
    let listed = listed.map(|entry| entry.unwrap().path());
    let listed = listed.filter(|path| path.file_name().unwrap().len() == 1);
    let listed = listed.collect::<Vec<_>>();
    let quiet = listed[7].file_name().unwrap().to_str().unwrap().to_string();
    let locked = system::lock(&listed[0]);
    let program = Program::writes_into(listed[1..7].to_vec());

    let mut in_drive = Vec::new();
    for _ in 0..4 {
        it.pass(Kill::Never);
        in_drive.push((
            it.names_below(&it.root).contains(&quiet),
            it.names_below(&other_root).contains("other"),
        ));
    }
    println!("after each cycle, the quiet file and the other one: {in_drive:?}");
    let log = it.log.join("\n");
    assert_eq!(in_drive[0], (false, false), "it read too much\n{log}");
    assert!(in_drive[1].1, "the other location after two cycles\n{log}");
    assert!(in_drive[3].0, "the quiet file after four cycles\n{log}");

    drop(program);
    system::unlock(locked, &listed[0]);
    for _ in 0..12 {
        it.pass(Kill::Never);
    }
    assert_eq!(it.names_below(&it.root).len(), 8);
    assert_eq!(it.here(), it.there());
    let state = it.state();
    assert_eq!((state.last_error, state.reviews), (None, Vec::new()));
}
