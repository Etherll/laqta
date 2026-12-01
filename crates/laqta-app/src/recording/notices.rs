//! What the user is told when a recording is not made the way the settings ask.

/// Step names of `TaskEvent::StepFailed`; the task list shows "<step> failed: <reason>". A
/// toast shows the title and the reason on one line, so a reason is short.
pub(super) const ENCODER_STEP: &str = "hardware encoding";
pub(super) const ENCODER_TITLE: &str = "Hardware encoding";
pub(super) const ENCODER_FALLBACK: &str = "It doesn't work here, so the processor is used.";
pub(super) const FIT_STEP: &str = "fit to size";
pub(super) const FIT_TITLE: &str = "Fit to a target size";
pub(super) const FIT_IMPOSSIBLE: &str = "Too long for that size. Kept as recorded.";
pub(super) const FIT_STILL_OVER: &str = "Still over that size. Kept as recorded.";
pub(super) const FIT_ERROR: &str = "Making it smaller failed. Kept as recorded.";
