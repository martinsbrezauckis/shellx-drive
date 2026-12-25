//! The folder that a step goes into.
//!
//! A step is about the items of the plan, and a path only shows them. While a pass
//! runs, somebody can put another folder at the same path, in Drive or here, and
//! that one may be shared with other people. So a step asks for the folder that the
//! plan meant, and goes on only while that one is still at the path.

use std::{collections::BTreeMap, path::Path};

use crate::{
    inspect_remote_paths, reviewed_items, BaselineEntry, DesktopError, DirectoryIdentity,
    LocalEntry, ReconcilePlan, RemoteEntry, RemoteEntryKind, Result, ReviewItem, SyncAction,
};

use super::SyncRun;

/// The folder around one item, as the plan knows it.
#[derive(Clone, Debug)]
pub struct TargetFolder {
    there: InDrive,
    /// Which folder it is on this disk, when that is known.
    here: Option<DirectoryIdentity>,
}

#[derive(Clone, Debug)]
enum InDrive {
    /// The top of the location: a folder, or a whole workspace.
    Top(Option<String>),
    Folder(String),
    /// It is new here, and Drive has not made it yet.
    NotYet,
}

impl TargetFolder {
    /// The folder of an item that a question is about, as it was last synced.
    pub fn of_reviewed(
        item: &ReviewItem,
        baseline: &BTreeMap<String, BaselineEntry>,
    ) -> Result<Self> {
        let folder = item.relative_path.parent().unwrap_or(Path::new(""));
        let items = reviewed_items(item, baseline);
        let parent = items.first().and_then(|saved| saved.parent_id.clone());
        if folder.as_os_str().is_empty() {
            return Ok(Self {
                there: InDrive::Top(parent),
                here: None,
            });
        }
        let saved = match &parent {
            Some(id) => baseline.get(id),
            // Saved by an old version.
            None => baseline
                .values()
                .find(|saved| saved.kind == "folder" && saved.relative_path == folder),
        };
        let saved = saved.filter(|saved| saved.relative_path == folder);
        let saved = saved.ok_or(DesktopError::ChangedDuringSync)?;
        Ok(Self {
            there: InDrive::Folder(saved.remote_id.clone()),
            here: saved.directory_identity.clone(),
        })
    }

    pub(super) fn identity(&self) -> Option<&DirectoryIdentity> {
        self.here.as_ref()
    }

    /// The same without a look at Drive. Nothing when Drive has not made it yet.
    pub(super) fn planned_id(&self) -> Option<Option<String>> {
        match &self.there {
            InDrive::Top(id) => Some(id.clone()),
            InDrive::Folder(id) => Some(Some(id.clone())),
            InDrive::NotYet => None,
        }
    }

    /// The ID that a request has to name, none for the top of a workspace. To be
    /// asked right before that request, with a listing that is just as new.
    pub fn id_in_drive(
        &self,
        item: &Path,
        selected_root: Option<&str>,
        current: &[RemoteEntry],
    ) -> Result<Option<String>> {
        let id = match &self.there {
            InDrive::Top(id) => return Ok(id.clone()),
            InDrive::Folder(id) => id,
            InDrive::NotYet => return Err(DesktopError::ChangedDuringSync),
        };
        let paths = inspect_remote_paths(current, selected_root)?.paths;
        match paths.get(id).map(|path| path.as_path()) == item.parent() {
            true => Ok(Some(id.clone())),
            false => Err(DesktopError::ChangedDuringSync),
        }
    }

    /// The same on this disk. `identity` looks at the folder that has the path now.
    pub fn require_here(
        &self,
        item: &Path,
        identity: impl FnOnce(&Path) -> Result<DirectoryIdentity>,
    ) -> Result<()> {
        let (Some(planned), Some(folder)) = (&self.here, item.parent()) else {
            return Ok(());
        };
        match planned.is_still(&identity(folder)?) {
            true => Ok(()),
            false => Err(DesktopError::ChangedDuringSync),
        }
    }
}

impl SyncRun {
    /// The folder that `item` goes into, on either side.
    pub fn target_folder(&self, item: &Path) -> Result<TargetFolder> {
        let folder = item
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty());
        let Some(folder) = folder else {
            return Ok(TargetFolder {
                there: InDrive::Top(self.selected_root()),
                here: None,
            });
        };
        let folder = self.items.folders.get(folder);
        folder.cloned().ok_or(DesktopError::ChangedDuringSync)
    }

    /// The folders that have the same place on both sides after this plan, and the
    /// new ones here.
    pub(super) fn note_folders(&mut self, plan: &ReconcilePlan) {
        let known = &self.state.baseline;
        let folders = plan.folders.iter().map(|(path, id)| {
            let known = known.get(id);
            let folder = TargetFolder {
                there: InDrive::Folder(id.clone()),
                here: known.and_then(|known| known.directory_identity.clone()),
            };
            (path.clone(), folder)
        });
        let new = plan.actions.iter().filter_map(|action| match action {
            SyncAction::UploadNew { local, .. } if local.is_directory => Some(local),
            _ => None,
        });
        let new = new.map(|local| {
            let folder = TargetFolder {
                there: InDrive::NotYet,
                here: local.directory_identity.clone(),
            };
            (local.relative_path.clone(), folder)
        });
        self.items.folders = folders.chain(new).collect();
    }

    /// One that this pass has made, on either side.
    pub(super) fn note_made_folder(&mut self, row: &RemoteEntry, here: &LocalEntry) {
        if row.kind == RemoteEntryKind::Folder {
            let folder = TargetFolder {
                there: InDrive::Folder(row.id.clone()),
                here: here.directory_identity.clone(),
            };
            let place = here.relative_path.clone();
            self.items.made.insert(place.clone());
            self.items.folders.insert(place, folder);
        }
    }
}
