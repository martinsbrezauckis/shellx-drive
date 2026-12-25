//! New files and folders, and new versions of files, on their way to Drive.

use super::*;
use crate::Look;

/// The copy that is sent may not fill the disk. As much as it takes stays free as well,
/// but not more than this, so a small file goes up from a disk that is nearly full.
const MOST_TO_LEAVE_FREE: u64 = 512 * 1024 * 1024;

fn too_little_room(size: u64, free: u64) -> Option<u64> {
    let needed = size.saturating_add(size.min(MOST_TO_LEAVE_FREE));
    needed.checked_sub(free).filter(|missing| *missing > 0)
}

/// Before anybody is asked for anything: without room only this file waits.
fn require_room<L: LocalSide>(pass: &Pass<'_, L>, file: &Path, size: u64) -> Result<()> {
    match too_little_room(size, pass.here.free_room()?) {
        None => Ok(()),
        Some(missing) => Err(DesktopError::NoRoomForCopy {
            file: file.to_path_buf(),
            disk: pass.pair.local_root.clone(),
            missing,
        }),
    }
}

pub(super) async fn upload_new<L: LocalSide>(
    pass: &Pass<'_, L>,
    folder: &TargetFolder,
    path: &Path,
    local: &LocalEntry,
    upload: CurrentUpload<'_>,
) -> Result<Done> {
    if !local.is_directory {
        require_room(pass, path, local.size_bytes)?;
    }
    pass.require_marker()?;
    let look = to_write(|current| pass.folder_in_drive(folder, path, current));
    let parent = pass.ask_drive(look).await?;
    let name = leaf(path)?;
    let workspace = &pass.pair.workspace_id;
    let (created, kind) = if local.is_directory {
        let here = pass.here.folder_identity(path)?;
        let planned = local.directory_identity.as_ref();
        if planned.is_some_and(|planned| *planned != here) {
            return Err(DesktopError::ChangedDuringSync);
        }
        pass.require_marker()?;
        let created = pass
            .client
            .create_folder(pass.token, workspace, parent.as_deref(), name);
        (created.await?, RemoteFileKind::Folder)
    } else {
        let snapshot = pass.here.copy_to_send(path, local)?;
        let parent = parent.as_deref();
        let look: &Look = &move || Box::pin(place_is_still_free(pass, folder, path));
        let upload = upload.looking_again(look);
        let (file, size) = (snapshot.file, snapshot.size_bytes);
        let created = match pass.require_marker() {
            Ok(()) => {
                pass.client
                    .send_new_file(pass.token, workspace, parent, name, file, size, &upload)
                    .await
            }
            Err(error) => {
                drop(file);
                Err(error)
            }
        };
        snapshot.area.remove_batch(&snapshot.batch).ok();
        (created?, RemoteFileKind::File)
    };
    // Whatever Drive has instead is in its next listing.
    if !created_remote_response_matches(
        &created,
        workspace,
        parent.as_deref(),
        name,
        kind,
        local.content_hash.as_deref(),
    ) {
        return Err(DesktopError::ChangedDuringSync);
    }
    let created = remote_entry(created)?;
    pass.last_listing.note(&created);
    Ok(Done::Same(created, local.clone()))
}

/// The same before the last piece of a large file, hours later perhaps. Drive refuses
/// a taken name by itself. It does not know where this folder was in the plan.
async fn place_is_still_free<L: LocalSide>(
    pass: &Pass<'_, L>,
    folder: &TargetFolder,
    path: &Path,
) -> Result<()> {
    let name = leaf(path)?;
    let is_one_name = |one: &str, other: &str| is_same_place(Path::new(one), Path::new(other));
    let look = to_write(|current| {
        let parent = pass.folder_in_drive(folder, path, current)?;
        let mut rows = current.iter().filter(|row| !row.trashed);
        match rows.any(|row| row.parent_id == parent && is_one_name(&row.name, name)) {
            true => Err(DesktopError::ChangedDuringSync),
            false => Ok(()),
        }
    });
    pass.ask_drive_now(look).await?;
    pass.require_marker()
}

/// The planned file, if Drive still has it in the known revision.
fn planned_file(id: &str, revision: i64) -> impl Fn(&Listing) -> Result<RemoteEntry> + '_ {
    to_write(move |current| {
        let mut rows = current.iter().filter(|row| !row.trashed);
        let row = rows.find(|row| {
            row.id == id && row.kind == RemoteEntryKind::File && row.revision == revision
        });
        row.cloned().ok_or(DesktopError::ChangedDuringSync)
    })
}

pub(super) async fn upload_existing<L: LocalSide>(
    pass: &Pass<'_, L>,
    remote_id: &str,
    path: &Path,
    base_revision: i64,
    local: &LocalEntry,
    upload: CurrentUpload<'_>,
) -> Result<Done> {
    require_room(pass, path, local.size_bytes)?;
    pass.require_marker()?;
    let still_there = planned_file(remote_id, base_revision);
    let source = pass.ask_drive(&still_there).await?;
    // Drive would keep a newer version and put this one beside it.
    let look: &Look = &move || {
        Box::pin(async move {
            pass.ask_drive_now(planned_file(remote_id, base_revision))
                .await?;
            pass.require_marker()
        })
    };
    let upload = upload.looking_again(look);
    let snapshot = pass.here.copy_to_send(path, local)?;
    let (file, size) = (snapshot.file, snapshot.size_bytes);
    let updated = match pass.require_marker() {
        Ok(()) => {
            pass.client
                .send_replacement(pass.token, remote_id, base_revision, file, size, &upload)
                .await
        }
        Err(error) => {
            drop(file);
            Err(error)
        }
    };
    snapshot.area.remove_batch(&snapshot.batch).ok();
    match updated? {
        ExistingFileTransfer::Updated(updated)
            if updated_remote_response_matches(
                &updated,
                remote_id,
                &pass.pair.workspace_id,
                base_revision,
                &source,
                local.content_hash.as_deref(),
                local.size_bytes,
            ) =>
        {
            let updated = remote_entry(updated)?;
            pass.last_listing.note(&updated);
            Ok(Done::Same(updated, local.clone()))
        }
        ExistingFileTransfer::UnsupportedResumableReplacement { .. } => {
            Ok(Done::Asks(unsupported_review(remote_id, path)))
        }
        // Drive has a newer version. The next plan asks about both.
        ExistingFileTransfer::Updated(_) | ExistingFileTransfer::Conflict => {
            Err(DesktopError::ChangedDuringSync)
        }
    }
}

fn unsupported_review(id: &str, path: &Path) -> ReviewItem {
    ReviewItem {
        id: format!("replacement-unsupported:{id}"),
        kind: ReviewKind::UnsupportedTransfer,
        relative_path: path.into(),
        descendant_count: 0,
        is_directory: false,
        summary: "This Drive server is too old to take a new version of this file. Nothing was changed on either side. Ask the person who runs the server to update it.".to_string(),
        actions: vec![ReviewAction::RetryWhenServerSupportsResumableReplacement],
    }
}

pub(super) fn leaf(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| DesktopError::UnsafePath("Drive path has no Unicode file name".to_string()))
}

#[cfg(test)]
#[test]
fn a_copy_leaves_room_on_the_disk_but_a_small_file_always_goes() {
    const GB: u64 = 1024 * 1024 * 1024;
    assert_eq!(too_little_room(0, 0), None);
    assert_eq!(too_little_room(1000, 2000), None);
    assert_eq!(too_little_room(1000, 1999), Some(1));
    assert_eq!(too_little_room(2 * GB, 5 * GB / 2), None);
    assert_eq!(too_little_room(2 * GB, GB), Some(3 * GB / 2));
    assert_eq!(too_little_room(u64::MAX, 0), Some(u64::MAX));
}
