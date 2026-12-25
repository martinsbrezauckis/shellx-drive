//! Questions that nobody answers, files that stay open and items that Drive
//! keeps refusing, on the same model of both sides.
//!
//! Whatever waits, the rest of the location is brought up to date, every body
//! stays, and nobody is alarmed or asked twice. When the wait ends, both sides
//! become equal like after any other change.

use super::*;

/// Names that cannot be on every system, and two items with one name.
const ODD_IN_DRIVE: &[Change] = &[
    ("x gets a name that cannot be here", |w| {
        w.move_row("x", Some("A"), "CON")
    }),
    ("sub gets a name that cannot be here", |w| {
        w.move_row("S", Some("A"), "sub?")
    }),
    ("a gets a name that cannot be here", |w| {
        w.move_row("A", None, "a.")
    }),
    ("a new folder that cannot be here", |w| {
        w.add_row("N", None, "NUL", false);
        w.add_row("n", Some("N"), "n", true);
    }),
    ("a new file in sub that cannot be here", |w| {
        w.add_row("n", Some("S"), "n|", true)
    }),
    ("top gets the name of b in capitals", |w| {
        w.name_row("t", "B")
    }),
    ("b gets the name of a", |w| w.name_row("B", "a")),
];

/// What the scan cannot list.
const ODD_HERE: &[Change] = &[
    ("x is open", |w| w.mark("a/x", LocalIssueKind::Open)),
    ("z is open", |w| w.mark("a/sub/z", LocalIssueKind::Open)),
    ("x is being written", |w| {
        w.write_here("a/x");
        w.mark("a/x", LocalIssueKind::Changing);
    }),
    ("x is not read yet", |w| {
        w.mark("a/x", LocalIssueKind::NotRead)
    }),
    ("z is renamed and not read yet", |w| {
        w.rename_here("a/sub/z", "a/mine");
        w.mark("a/mine", LocalIssueKind::NotRead);
    }),
    ("x is renamed and open", |w| {
        w.rename_here("a/x", "a/mine");
        w.mark("a/mine", LocalIssueKind::Open);
    }),
    ("x became a link", |w| {
        w.write_here("a/x");
        w.mark("a/x", LocalIssueKind::NotAFile);
    }),
    ("a link in a", |w| {
        w.write_here("a/link");
        w.mark("a/link", LocalIssueKind::NotAFile);
    }),
    ("an open new file at the top", |w| {
        w.write_here("mine");
        w.mark("mine", LocalIssueKind::Open);
    }),
    ("nobody may read sub", |w| {
        w.shut("a/sub", LocalIssueKind::NoAccess)
    }),
    ("nobody may read a", |w| {
        w.shut("a", LocalIssueKind::NoAccess)
    }),
    ("a new folder that nobody may read", |w| {
        w.make_here("mine");
        w.write_here("mine/file");
        w.shut("mine", LocalIssueKind::NoAccess);
    }),
];

/// The same with a file that nobody can recognize any more.
const EDITED_HERE: &[Change] = &[
    ("x is renamed, edited and nobody may read it", |w| {
        w.rename_here("a/x", "a/mine");
        w.write_here("a/mine");
        w.mark("a/mine", LocalIssueKind::NoAccess);
    }),
    ("z is moved out, edited and open", |w| {
        w.rename_here("a/sub/z", "mine");
        w.write_here("mine");
        w.mark("mine", LocalIssueKind::Open);
    }),
];

/// Windows lets a program hold a whole folder.
const HELD_HERE: &[Change] = &[
    ("another program holds sub", |w| {
        w.shut("a/sub", LocalIssueKind::Open)
    }),
    ("another program holds a new folder", |w| {
        w.make_here("mine");
        w.write_here("mine/file");
        w.shut("mine", LocalIssueKind::Open);
    }),
];

/// New folders whose names a file still has in Drive. That file is in one of them.
const WRAPPED_HERE: &[Change] = &[
    ("x moved into a new folder X", |w| {
        w.wrap(&[("a/x", "a/X/x")])
    }),
    ("x and y moved into new folders Y and X", |w| {
        w.wrap(&[("a/x", "a/Y/x"), ("a/y", "a/X/y")])
    }),
    ("x moved into a new folder x", |w| {
        w.wrap(&[("a/x", "a/x/x")])
    }),
];

impl World {
    fn wrap(&mut self, moved: &[(&str, &str)]) {
        for (at, (from, _)) in moved.iter().enumerate() {
            self.rename_here(from, &format!("wrapped {at}"));
        }
        for (_, to) in moved {
            self.make_here(to.rsplit_once('/').unwrap().0);
        }
        for (at, (_, to)) in moved.iter().enumerate() {
            self.rename_here(&format!("wrapped {at}"), to);
        }
    }

    /// Give a row this name although another one has it.
    pub(super) fn name_row(&mut self, id: &str, name: &str) {
        self.changes(id);
        let row = self.drive.get_mut(id).unwrap();
        if row.live() {
            (row.name, row.revision) = (name.to_string(), row.revision + 1);
        }
    }

    fn mark(&mut self, path: &str, kind: LocalIssueKind) {
        if let Some(Node::File(body)) = self.here.get(Path::new(path)) {
            self.unread.insert(*body, kind);
        }
    }

    fn shut(&mut self, path: &str, kind: LocalIssueKind) {
        if let Some(Node::Folder(folder)) = self.here.get(Path::new(path)) {
            self.shut.insert(*folder, kind);
            self.unknown.insert(*folder);
        }
    }

    fn nothing_is_open(&mut self) {
        use LocalIssueKind::{Changing, NotRead, Open};
        let ends = |kind: &LocalIssueKind| matches!(kind, Open | Changing | NotRead);
        self.unread.retain(|_, kind| !ends(kind));
        self.shut.retain(|_, kind| !ends(kind));
    }

    pub(super) fn change(&mut self, changes: &[&Change]) {
        self.changing = true;
        for (_, change) in changes {
            change(self);
        }
        self.changing = false;
    }

    /// Passes until none does anything more. Nobody answers anything.
    fn leave_alone(&mut self) {
        let mut seen = BTreeSet::new();
        let mut open = BTreeSet::new();
        let mut quiet = 0;
        for _ in 0..16 {
            let before = (self.here.clone(), self.listing());
            let complete = self.pass();
            self.check_bodies();
            let state = self.run.snapshot();
            // Only an item that Drive keeps refusing is worth an alarm.
            if !matches!(self.refused, Some((_, Refusal::Drive))) {
                assert_eq!(state.last_error, None, "a false alarm");
            }
            let now = state.reviews.iter().map(|review| review.id.clone());
            let now = now.collect::<BTreeSet<_>>();
            assert_eq!(now.len(), state.reviews.len(), "one question twice");
            for id in now.difference(&open) {
                assert!(seen.insert(id.clone()), "asked again: {id}");
            }
            open = now;
            let same = before == (self.here.clone(), self.listing());
            quiet = if same { quiet + 1 } else { 0 };
            if quiet == 3 {
                self.check_apart_from_what_waits(complete);
                return;
            }
        }
        panic!("never quiet");
    }

    fn check_apart_from_what_waits(&mut self, complete: bool) {
        let state = self.run.snapshot();
        let written = self.scan().issues;
        let mut written = written.iter();
        let written = written.any(|issue| {
            matches!(
                issue.kind,
                LocalIssueKind::Changing | LocalIssueKind::NotRead
            )
        });
        let refused = self.is_refused();
        if !written && !refused {
            assert!(complete, "it says that work is left");
            assert!(state.last_successful_sync.is_some());
            let status = if state.reviews.is_empty() {
                SyncStatus::Synced
            } else {
                SyncStatus::NeedsReview
            };
            assert_eq!(self.run.status(true), status);
        }
        if refused {
            assert!(state.last_error.is_some(), "nobody is told");
        }
        let mut run = self.run.begin_run().unwrap();
        let (listing, local) = (self.listing(), self.scan());
        let plan = run.plan(&listing, &local, timestamp()).unwrap();
        // What is asked later depends on something that the person can see.
        let visible = !state.reviews.is_empty() || self.something_is_open();
        assert!(visible || refused || self.refused.is_some() || plan.asked_later.is_empty());
        let there = self.paths_there();
        let there = there
            .iter()
            .map(|(id, path)| (path.clone(), self.drive[id].file));
        let there = there.collect::<BTreeMap<_, _>>();
        let here = self.here.iter().map(|(path, node)| match node {
            Node::File(body) => (path.clone(), Some(*body)),
            Node::Folder(_) => (path.clone(), None),
        });
        let here = here.collect::<BTreeMap<_, _>>();
        for path in there.keys().chain(here.keys()) {
            if there.get(path) == here.get(path) || plan.waiting.holds(path) {
                continue;
            }
            let mut left = plan.actions.iter();
            assert!(
                self.refused.is_some() && left.any(|action| self.counts_on(action, path)),
                "{path:?} is left out for no reason"
            );
        }
    }

    /// Whether the refused item has something to do that cannot be done.
    fn is_refused(&self) -> bool {
        let Some((id, Refusal::Drive)) = self.refused else {
            return false;
        };
        let mut run = self.run.begin_run().unwrap();
        let plan = run.plan(&self.listing(), &self.scan(), timestamp());
        let mut actions = plan.unwrap().actions.into_iter();
        actions.any(|action| self.obstacle_of(id, &run, &action))
    }

    fn obstacle_of(&self, id: &str, run: &SyncRun, action: &SyncAction) -> bool {
        let known = run.state().baseline.get(id);
        action.remote_id() == Some(id)
            || known.is_some_and(|saved| saved.relative_path == action.item())
    }

    /// `path` waits for this action, or the action is about it.
    fn counts_on(&self, action: &SyncAction, path: &Path) -> bool {
        let places = match action {
            SyncAction::MoveLocal { from, to, .. } | SyncAction::MoveRemote { from, to, .. } => {
                vec![from.as_path(), to.as_path()]
            }
            action => vec![action.item()],
        };
        let mut places = places.into_iter();
        places.any(|place| path.starts_with(place) || place.starts_with(path))
    }
}

/// One of so many combinations is checked here, or the tests would take minutes.
/// With 1 they check all.
const ONE_OF: usize = 4;

fn some<T>(all: Vec<T>) -> impl Iterator<Item = T> {
    all.into_iter().step_by(ONE_OF)
}

/// Changes, passes while nobody answers, and then the end of every wait.
fn check_open(start: &World, changes: &[&Change], refused: Option<(&'static str, Refusal)>) {
    let mut world = start.copy();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        world.refused = refused;
        world.change(changes);
        world.leave_alone();
        world.refused = None;
        world.nothing_is_open();
        world.settle();
        world.check();
    }));
    if result.is_err() {
        let names = changes.iter().map(|(name, _)| *name).collect::<Vec<_>>();
        panic!(
            "{names:?} {refused:?}\nhere {:?}\nthere {:#?}\n{}",
            world.here,
            world.listing(),
            world.trace.join("\n")
        );
    }
}

#[test]
fn questions_that_nobody_answers_hold_only_their_own_items() {
    let start = World::synced();
    let mut all = Vec::new();
    for first in IN_DRIVE {
        for here in HERE {
            all.extend(IN_DRIVE.iter().map(|second| [first, second, here]));
            all.extend(HERE.iter().map(|second| [here, second, first]));
        }
    }
    for changes in some(all) {
        check_open(&start, &changes, None);
    }
}

#[test]
fn an_item_that_never_gets_through_holds_only_what_counts_on_it() {
    let start = World::synced();
    let mut all = Vec::new();
    for why in [Refusal::Open, Refusal::Drive] {
        for id in ["A", "B", "S", "x", "y", "z", "w", "t"] {
            for first in IN_DRIVE {
                let second = IN_DRIVE.iter().chain(HERE);
                all.extend(second.map(|second| ([first, second], (id, why))));
            }
        }
    }
    for (changes, refused) in some(all) {
        check_open(&start, &changes, Some(refused));
    }
}

/// Such an item is on its side all the same, so it never looks deleted.
#[test]
fn what_cannot_be_listed_on_one_side_waits_and_loses_nothing() {
    let start = World::synced();
    let odd_here = || {
        ODD_HERE
            .iter()
            .chain(EDITED_HERE)
            .chain(HELD_HERE)
            .chain(WRAPPED_HERE)
    };
    let odd = || ODD_IN_DRIVE.iter().chain(odd_here());
    let any = || IN_DRIVE.iter().chain(HERE).chain(odd());
    let mut all = Vec::new();
    for first in odd() {
        for second in any() {
            check_open(&start, &[first, second], None);
            check_open(&start, &[second, first], None);
            all.extend(odd().map(|third| [second, first, third]));
        }
    }
    for changes in some(all) {
        check_open(&start, &changes, None);
    }
}

/// Longer stories: changes on both sides, passes that end early, a question that
/// is answered now and then, files that are opened and closed.
#[test]
fn long_stories_end_with_everything_on_both_sides() {
    let first = [IN_DRIVE, HERE, ODD_IN_DRIVE, ODD_HERE].concat();
    let second = [&first[..], EDITED_HERE].concat();
    let third = [&second[..], HELD_HERE].concat();
    let changes = [&third[..], WRAPPED_HERE].concat();
    // Each of these found a mistake once, with the changes that there were then.
    let found = [
        532, 611, 1846, 1947, 2098, 5179, 5199, 5300, 6647, 9752, 9945, 11294, 16194, 17835, 22494,
        24863, 33995, 34139, 45549, 47367, 59906, 64870, 70284, 82703, 85100, 88075, 90750, 103480,
        112027, 124102, 164285, 167050, 265736, 269856, 1000263, 1002079, 1002934, 1005520,
        1011067, 1027847, 1045825, 1063803, 1063887, 1065538, 1073568, 1166944, 1227445, 1228799,
        2003439, 2003737, 2011780, 2035841, 2038344, 2040586, 2074796, 2136358, 2141656, 2206906,
        2333857, 2535474,
    ];
    let found = found.into_iter().map(|seed| (seed, &first));
    let found = found.chain(
        [
            109450, 149789, 172966, 274283, 1170155, 1188511, 1492830, 2054650, 2104429, 2540078,
        ]
        .map(|seed| (seed, &second)),
    );
    // In the first three a question is put off inside a folder that has to wait itself.
    let later = [1724, 8910, 19271, 176062, 1083241, 3435843, 6072350].map(|seed| (seed, &third));
    let found = found.chain(later).chain([(4219612, &changes)]);
    // They did not know a kill in the middle of a step.
    let found = found.map(|(seed, changes)| (seed, changes, 3));
    let stories = (1..=500).map(|seed| (seed, &changes, 5));
    for (seed, changes, ends) in stories.chain(found) {
        tell(seed, changes, ends, None);
    }
}

pub(super) fn tell(
    seed: u64,
    changes: &[Change],
    ends: usize,
    remembers: Option<super::known_files::Rules>,
) {
    let start = World::synced();
    {
        let mut random = u64::wrapping_mul(seed, 0x9e37_79b9_7f4a_7c15);
        let mut next = |below: usize| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random % below as u64) as usize
        };
        let mut world = start.copy();
        world.remembered = remembers.map(super::known_files::Remembered::new);
        let mut story = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for _ in 0..4 + next(5) {
                let change = &changes[next(changes.len())];
                story.push(change.0);
                world.change(&[change]);
                if ends >= 4 {
                    world.room = [None, None, None, Some(20), Some(5)][next(5)];
                }
                match next(6) {
                    0 | 1 => {
                        world.pass();
                    }
                    2 => {
                        let all = [
                            End::Killed,
                            End::Failed,
                            End::Vanished,
                            End::Torn,
                            End::Unsaved,
                        ];
                        let end = all[next(ends)];
                        world.ends_after = Some((next(4), end));
                        world.pass();
                    }
                    3 => {
                        world.pass();
                        let reviews = world.run.snapshot().reviews;
                        if !reviews.is_empty() {
                            world.changing = true;
                            world.answer(&reviews);
                            world.changing = false;
                        }
                    }
                    4 => {
                        world.unread.clear();
                        world.a_day_passes();
                        world.nothing_is_open();
                    }
                    _ => {}
                }
                world.check_bodies();
            }
            // Nothing says that a change which left no trace waits.
            world.a_day_passes();
            if next(2) == 0 {
                world.leave_alone();
            }
            world.nothing_is_open();
            world.settle();
            world.check();
        }));
        if result.is_err() {
            panic!(
                "seed {seed}: {story:?}\nhere {:?}\nthere {:#?}\n{}",
                world.here,
                world.listing(),
                world.trace.join("\n")
            );
        }
    }
}

/// Two files that took each other's names in Drive, and a pass that was killed
/// between the two downloads. The one that is not here yet must not be taken for
/// the other one, whatever happens next: its body would be lost.
#[test]
fn a_killed_exchange_of_two_files_never_uploads_one_over_the_other() {
    let all = [IN_DRIVE, HERE, ODD_IN_DRIVE].concat();
    let named = |name: &str| all.iter().find(|(at, _)| *at == name).unwrap();
    let start = World::synced();
    // The same with a file in b that has the name of one of the two.
    let mut same_name = start.copy();
    same_name.move_row("w", Some("B"), "y");
    same_name.settle();
    let moves = [
        "a renamed",
        "a moved here into b",
        "a takes the old name of b",
    ];
    let moves = moves.map(|moved| vec![named(moved), named("x and y swapped")]);
    for (start, changes) in [&start, &same_name]
        .into_iter()
        .flat_map(|start| moves.iter().map(move |changes| (start, changes)))
    {
        for steps in 1..=4 {
            for after in ["x edited", "x renamed and edited", "x moved out"] {
                let mut world = start.copy();
                world.change(changes);
                world.ends_after = Some((steps, End::Killed));
                world.pass();
                world.change(&[named(after)]);
                let mut later = world.copy();
                world.settle();
                world.check();
                later.change(&[named("a gets a name that cannot be here")]);
                later.settle();
                later.check();
            }
        }
    }
}

/// The same with a kill between the change on the disk and the note about it, also
/// when three files take each other's names, or two pairs at once. Whatever anybody
/// changes before the app starts again, no body goes up over another item's one.
#[test]
fn a_kill_in_the_middle_of_an_exchange_uploads_nothing_over_another_file() {
    let pair: fn(&mut World) = |w| {
        w.move_row("x", Some("A"), "y-");
        w.move_row("y", Some("A"), "x");
        w.move_row("x", Some("A"), "y");
    };
    let ring: fn(&mut World) = |w| {
        w.move_row("x", Some("A"), "y-");
        w.move_row("v", Some("A"), "x");
        w.move_row("y", Some("A"), "v");
        w.move_row("x", Some("A"), "y");
    };
    let two_pairs: fn(&mut World) = |w| {
        w.move_row("x", Some("A"), "y-");
        w.move_row("y", Some("A"), "x");
        w.move_row("x", Some("A"), "y");
        w.move_row("v", Some("B"), "x-");
        w.move_row("w", Some("A"), "v");
        w.move_row("v", Some("B"), "x");
    };
    let mut three = World::synced();
    let v: Change = ("v is new", |w| w.add_row("v", Some("A"), "v", true));
    three.change(&[&v]);
    three.settle();
    let all = [IN_DRIVE, HERE].concat();
    for exchange in [pair, ring, two_pairs] {
        for before in ["nothing in Drive", "a renamed", "x edited"] {
            let before = all.iter().find(|(name, _)| *name == before).unwrap();
            for steps in 0..=5 {
                for after in &all {
                    for later in [
                        "nothing in Drive",
                        "x edited",
                        "x renamed and edited",
                        "x moved out",
                    ] {
                        let later = all.iter().find(|(name, _)| *name == later).unwrap();
                        let mut world = three.copy();
                        world.change(&[before]);
                        world.changing = true;
                        exchange(&mut world);
                        world.changing = false;
                        world.ends_after = Some((steps, End::Torn));
                        world.pass();
                        world.change(&[after, later]);
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            world.settle();
                            world.check();
                        }));
                        if result.is_err() {
                            let trace = world.trace.join("\n");
                            panic!("{} {steps} {} {}\n{trace}", before.0, after.0, later.0);
                        }
                    }
                }
            }
        }
    }
}
