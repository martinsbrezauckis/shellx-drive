//! The answer that a person has given to a question.

use std::path::Path;

use shellx_drive_desktop_core::{
    answer_question, with_read_budget_for_answer, KnownFiles, PairMarker, SyncPair, SyncRun,
};

use super::{recovery::recovery_destination, *};
use crate::application::{
    review::answers::ReviewExecution, sync_terminal::session::admit_user_session_response,
};

pub(in crate::application) async fn execute_review(
    runtime: &Runtime,
    run: &mut SyncRun,
    item: &ReviewItem,
    decision: ReviewDecision,
) -> CoreResult<ReviewExecution> {
    let pair = run.state().pair.clone().ok_or(DesktopError::NeedsSetup)?;
    if decision == ReviewDecision::RemoveRetainedRoot {
        return move_retained_root(pair);
    }
    let session = runtime.current_session()?;
    let bearer = runtime.current_token(&session)?;
    let location = pair.local_root.clone();
    let answered = async {
        // Also for an answer that only Drive carries out: the question is about this
        // folder.
        let here = HeldLocation::hold(&pair, run.known_files())?;
        answer_question(run, &here, &session.server_url, &bearer, item, decision).await?;
        Ok(ReviewExecution::Recheck)
    };
    let answered = with_read_budget_for_answer(&location, &item.relative_path, answered).await;
    admit_user_session_response(runtime, &session, &bearer, answered).await
}

/// The folder goes as a whole. A link in it goes along and is not followed. That
/// needs nothing from Drive.
fn move_retained_root(pair: SyncPair) -> CoreResult<ReviewExecution> {
    let here = HeldLocation::hold(&pair, KnownFiles::default())?;
    let name = pair.local_root.file_name().ok_or_else(|| {
        DesktopError::UnsafePath("the paired Drive root has no local leaf".to_string())
    })?;
    let recovery = recovery_destination(&pair, "retained-root", Some(Path::new(name)))?;
    let marker = PairMarker::from(&pair);
    here.guard()
        .move_complete_root_to_recovery(&marker, &recovery, || Ok(()))?;
    Ok(ReviewExecution::RetainedRootMoved {
        pair: Box::new(pair),
        recovery,
    })
}
