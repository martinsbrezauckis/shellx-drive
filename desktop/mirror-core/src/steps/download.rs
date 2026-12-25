//! A body on its way from Drive.

use super::*;

/// Bring the body of a file from Drive to this place here. `source_path` is the
/// place of that file in Drive.
pub(super) async fn download_file<L: LocalSide>(
    run: &SyncRun,
    pass: &Pass<'_, L>,
    remote: &RemoteEntry,
    source_path: &Path,
    folder: &TargetFolder,
    destination: &Path,
    precondition: &DownloadPrecondition,
) -> Result<Option<ReviewItem>> {
    let size = size_of(remote)?;
    let mut arrival = pass.here.receive(destination, precondition, size)?;
    let ready = async {
        receive_body(run, pass, remote, &mut arrival).await?;
        // This can take as long as the download did, so Drive is asked after it.
        arrival.prepare()?;
        download_is_still_current(pass, remote, source_path).await
    }
    .await;
    if let Err(error) = ready {
        arrival.give_up();
        return Err(error);
    }
    let kept = arrival.publish(|| {
        pass.require_marker()?;
        pass.require_folder_here(folder, destination)
    })?;
    Ok(kept.map(|batch| replacement_review(destination, &batch)))
}

pub(super) fn size_of(remote: &RemoteEntry) -> Result<u64> {
    remote.size_bytes.ok_or_else(|| {
        DesktopError::InvalidState("Drive file is missing its byte size".to_string())
    })
}

/// It is in no place yet, and it is what the listing says. A large one can take hours,
/// so Pause, Remove server and a new sign-in do not wait for its end. The next pass
/// begins it anew.
pub(super) async fn receive_body<L: LocalSide>(
    run: &SyncRun,
    pass: &Pass<'_, L>,
    remote: &RemoteEntry,
    body: &mut impl Body,
) -> Result<()> {
    let expected_hash = remote.content_hash.as_deref().ok_or_else(|| {
        DesktopError::InvalidState("Drive file is missing its content hash".to_string())
    })?;
    let write = |chunk: &[u8]| {
        run.ensure_not_cancelled()?;
        Ok(body.write(chunk)?)
    };
    pass.client
        .download_file_chunks(pass.token, &remote.id, size_of(remote)?, write)
        .await?;
    if body.complete()? != expected_hash {
        return Err(DesktopError::ChangedDuringSync);
    }
    Ok(())
}

/// See `download_is_current`.
async fn download_is_still_current<L: LocalSide>(
    pass: &Pass<'_, L>,
    remote: &RemoteEntry,
    path: &Path,
) -> Result<()> {
    let root = pass.pair.remote_root_id.as_deref();
    let look = |listing: &Listing| match download_is_current(&listing.rows, root, remote, path) {
        true => Ok(()),
        false => Err(DesktopError::ChangedDuringSync),
    };
    pass.ask_drive(look).await
}

fn replacement_review(path: &Path, retained_batch: &Path) -> ReviewItem {
    let summary = format!(
        "A newer version came from Drive while this file was changed here. Nothing was deleted: the version from here is in \u{201c}{}\u{201d}. Compare both, keep what you need, then choose \u{201c}I have checked it\u{201d}.",
        retained_batch.display()
    );
    review_of_kept_bytes(path, summary)
}

/// See `LocalSide::tell_what_has_no_place`.
pub(super) fn kept_review(path: &Path, batch: &Path) -> ReviewItem {
    let summary = format!(
        "The app was stopped while it replaced this file with a newer version from Drive, and now its place here is gone. Nothing was deleted: the version from here is in \u{201c}{}\u{201d}. Keep what you need, then choose \u{201c}I have checked it\u{201d}.",
        batch.display()
    );
    review_of_kept_bytes(path, summary)
}

/// See `tells_where_bytes_are`.
fn review_of_kept_bytes(path: &Path, summary: String) -> ReviewItem {
    ReviewItem {
        id: format!("inbound-replacement:{}", path.display()),
        kind: ReviewKind::ContentConflict,
        relative_path: path.to_path_buf(),
        descendant_count: 0,
        is_directory: false,
        summary,
        actions: vec![ReviewAction::OpenConflictCopies],
    }
}
