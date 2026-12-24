use super::policy::sync_location_status;

#[test]
fn retained_review_stays_actionable_when_its_root_also_has_an_error() {
    assert_eq!(
        sync_location_status(1, Some("Drive returned an error"), false, false, false),
        "needs_review"
    );
}

#[test]
fn root_without_a_review_still_surfaces_its_error() {
    assert_eq!(
        sync_location_status(0, Some("Drive returned an error"), false, false, false),
        "error"
    );
}

#[test]
fn a_location_with_work_left_says_that_it_is_still_syncing() {
    let row =
        |reviews, paused, completed| sync_location_status(reviews, None, paused, completed, true);
    assert_eq!(row(0, false, false), "syncing");
    assert_eq!(row(0, false, true), "current");
    assert_eq!(row(0, true, false), "paused");
    assert_eq!(row(1, false, false), "needs_review");
}
