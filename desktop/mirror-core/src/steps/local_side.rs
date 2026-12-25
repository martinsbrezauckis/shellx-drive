//! What the steps need from the disk.

use std::{fs, io};

use super::*;
use crate::{DirectoryIdentity, KnownFiles, LocalTreeInspection, OwnedStagingRoot, ReadBudget};

/// The folder of a location on this computer, held open for a pass or an answer.
/// Every system does this in its own way.
///
/// Paths begin at that folder. Nothing here follows a link, at the item or in a
/// folder above it, and nothing takes the place of an item that it was not told
/// about.
pub trait LocalSide: Sync {
    type Arrival: Arrival;
    type Build: Build;

    /// The folder of the location is still the one of the pair, with its marker.
    fn require_location(&self) -> Result<()>;

    /// What the app knows of the files in this location. Whatever reads one of them
    /// itself puts in here what it has found.
    fn known_files(&self) -> &KnownFiles;

    /// Everything in the location, or why an item of it is not listed. `check` can end
    /// it early.
    fn everything(
        &self,
        reads: &mut ReadBudget,
        check: impl FnMut() -> Result<()>,
    ) -> Result<LocalTreeInspection>;

    /// Remove what an interrupted pass has left beside the location. Drive has answered.
    fn clean_up(&self);

    /// Files that an interrupted pass has put aside and that have no place in the
    /// location any more. `tell` tells the person where one is, and returns whether
    /// that is saved. From then on the app leaves it alone.
    fn tell_what_has_no_place(&self, _tell: impl FnMut(&Path, &Path) -> bool) {}

    /// Which folder on the disk has this path.
    fn folder_identity(&self, folder: &Path) -> Result<DirectoryIdentity>;

    /// Make one folder in its parent, which has to be there.
    fn make_folder(&self, folder: &Path) -> Result<()>;

    /// One file as it is now. It is read, whatever is known of it.
    fn file(&self, file: &Path) -> Result<LocalEntry>;

    /// One folder with everything in it.
    fn everything_in(&self, folder: &Path, reads: &mut ReadBudget) -> Result<LocalTreeInspection>;

    /// What has the name of this place in its folder, also with other upper or lower
    /// case letters. `except` is an item that is about to leave the name.
    fn name_in_the_way(&self, place: &Path, except: Option<&Path>) -> Result<Option<PathBuf>>;

    /// How many bytes are free where `copy_to_send` puts the copy.
    fn free_room(&self) -> Result<u64>;

    /// A private copy of a file that is as it was planned.
    fn copy_to_send(&self, file: &Path, planned: &LocalEntry) -> Result<CopyToSend>;

    /// Rename or move an item. `check` runs when both places are open, right before
    /// the rename.
    fn move_item(
        &self,
        from: &Path,
        to: &Path,
        is_folder: bool,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()>;

    /// Begin to bring a file of this size from Drive to a place here. When the file
    /// there cannot be replaced now, that is an error before anything is sent.
    fn receive(
        &self,
        place: &Path,
        planned: &DownloadPrecondition,
        size: u64,
    ) -> Result<Self::Arrival>;

    /// Begin to build an item of so many bytes, with everything in it.
    fn build(&self, bytes: u64) -> Result<Self::Build>;

    /// Move an item out of the location to a new private place beside it, where the
    /// person finds it. `check` as in `move_item`.
    fn move_to_recovery(&self, item: &ReviewItem, check: impl FnOnce() -> Result<()>)
        -> Result<()>;

    /// Before and after each step. A test can stop the program here.
    fn between_steps(&self) {}

    /// Why a step was not done. The person hears of it only when it lasts, a test at
    /// once.
    fn step_failed(&self, _item: &Path, _error: &DesktopError) {}
}

/// The content of a file on its way from Drive, in a private folder of the app.
pub trait Body: Send {
    fn write(&mut self, chunk: &[u8]) -> io::Result<()>;

    /// Everything has arrived. Returns the hash of it.
    fn complete(&mut self) -> Result<String>;
}

/// One that gets a place in the location.
pub trait Arrival: Body {
    /// Whatever takes time before it can have its place.
    fn prepare(&mut self) -> Result<()>;

    /// Give the body its place, if that is still as it was planned. `check` runs right
    /// before that. Returns where the bytes of the person are when they could not go
    /// back to their place.
    fn publish(self, check: impl FnOnce() -> Result<()>) -> Result<Option<PathBuf>>;

    fn give_up(self);
}

/// An item in a private folder that gets its place when everything in it is there.
/// Paths begin at the item, and the one of the item itself is empty.
pub trait Build: Send {
    type Body: Body;

    /// Its parent is there already.
    fn make_folder(&mut self, path: &Path) -> Result<()>;

    fn begin_file(&mut self, path: &Path, size: u64) -> Result<Self::Body>;

    /// Give the item its place, where nothing may be. `check` runs right before that.
    fn publish(
        self,
        place: &Path,
        is_folder: bool,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()>;

    fn give_up(self);
}

/// What is sent to Drive: never the file of the person itself, which can change
/// while it is read. Windows removes the private folder only when the copy is closed,
/// and another program may still look at it. Then the next pass removes it.
pub struct CopyToSend {
    pub area: OwnedStagingRoot,
    pub batch: PathBuf,
    pub file: fs::File,
    pub size_bytes: u64,
}
