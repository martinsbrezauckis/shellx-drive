//! What waits in a pass, and the one rule for everything that depends on it.
//!
//! One question, one open file or one item that Drive refuses never stops the
//! rest of its location. An action runs beside it only when it is right however
//! that ends, so it waits when it touches a waiting place: the item itself, what
//! is in it, and whatever would take its name. Another item may leave such a
//! place, which can only help. An action that waits is not done, and neither are
//! the actions that count on it.

use super::*;

/// A path the way Windows and macOS compare it.
#[derive(Clone, Debug)]
pub(super) struct Name {
    key: Vec<String>,
    pub path: PathBuf,
}

impl Name {
    pub fn of(path: &Path) -> Self {
        Self {
            key: crate::place_key(path),
            path: path.to_path_buf(),
        }
    }
}

impl Ord for Name {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key.cmp(&other.key)
    }
}
impl PartialOrd for Name {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}
impl Eq for Name {}

/// The places that wait in this pass, on either side.
#[derive(Clone, Debug, Default)]
pub struct Waiting {
    places: BTreeSet<Name>,
    /// The places of actions that were planned and not done, and the folders
    /// around them. What was to come there is not there, and such a folder is not
    /// as planned, so it cannot move.
    undone: BTreeSet<Name>,
    around: BTreeSet<Name>,
    /// Where folders that wait were before somebody moved them here. Their saved
    /// entry has that name, so a new item under it could not be recorded.
    saved: BTreeSet<Name>,
}

fn is_in(places: &BTreeSet<Name>, path: &Path) -> bool {
    let mut around = path.ancestors();
    !places.is_empty() && around.any(|path| places.contains(&Name::of(path)))
}

impl Waiting {
    /// The whole location waits.
    pub(crate) fn add_everything(&mut self) {
        self.add(PathBuf::new());
    }

    pub(crate) fn add(&mut self, place: PathBuf) {
        self.places.insert(Name::of(&place));
    }

    pub(super) fn add_saved(&mut self, place: PathBuf) {
        self.saved.insert(Name::of(&place));
    }

    /// Whether this path is a waiting place or in one.
    pub(crate) fn holds(&self, path: &Path) -> bool {
        is_in(&self.places, path) || is_in(&self.undone, path)
    }

    /// Whether this action waits. Then so does what comes after it and counts on
    /// it.
    pub(crate) fn leaves_out(&mut self, action: &SyncAction, known: &Known) -> bool {
        let waits = match action {
            // The Drive version goes beside a file that waits for exactly this.
            SyncAction::WriteRemoteConflictCopy { .. } => false,
            SyncAction::MoveLocal { from, to, .. } | SyncAction::MoveRemote { from, to, .. } => {
                let around = |path: &Path| self.around.contains(&Name::of(path));
                let folder = from.parent();
                self.holds(to)
                    || folder.is_some_and(|folder| is_in(&self.undone, folder))
                    || action.moves_a_folder() && (around(from) || around(to))
            }
            _ => {
                let new = action.brings_a_new_item() && is_in(&self.saved, action.item());
                new || action.touches(known).iter().any(|path| self.holds(path))
            }
        };
        if waits {
            self.leave_out(action, known);
        }
        waits
    }

    /// This action did not run, or did not do what was planned.
    pub(crate) fn leave_out(&mut self, action: &SyncAction, known: &Known) {
        for path in action.touches(known) {
            let around = path.ancestors().skip(1);
            let around = around.filter(|path| !path.as_os_str().is_empty());
            self.around.extend(around.map(Name::of));
            self.undone.insert(Name::of(&path));
        }
    }
}

type Known = BTreeMap<String, BaselineEntry>;

impl SyncAction {
    /// Every place whose content or name this action changes.
    fn touches(&self, known: &Known) -> Vec<PathBuf> {
        match self {
            Self::MoveLocal { from, to, .. } | Self::MoveRemote { from, to, .. } => {
                vec![from.clone(), to.clone()]
            }
            // A file that comes to the place of another one, because the two took
            // each other's names. Its own place gets a new body as well.
            Self::Download {
                remote_id,
                relative_path,
                precondition: DownloadPrecondition::ExactLocal { .. },
                ..
            } => {
                let own = known.get(remote_id).map(|saved| &saved.relative_path);
                let own = own.filter(|own| *own != relative_path);
                let place = std::iter::once(relative_path);
                place.chain(own).cloned().collect()
            }
            _ => vec![self.item().to_path_buf()],
        }
    }

    fn brings_a_new_item(&self) -> bool {
        matches!(
            self,
            Self::EnsureLocalDirectory { .. }
                | Self::UploadNew { .. }
                | Self::Download {
                    precondition: DownloadPrecondition::Absent,
                    ..
                }
        )
    }

    fn moves_a_folder(&self) -> bool {
        matches!(
            self,
            Self::MoveLocal {
                folder_precondition: Some(_),
                ..
            } | Self::MoveRemote {
                folder_precondition: Some(_),
                ..
            }
        )
    }
}
