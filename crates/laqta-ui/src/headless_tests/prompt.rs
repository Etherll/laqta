//! The prompt window closes when nobody waits for its answer any more (a recording stopped while it
//! asked), and stays open while somebody does.

use futures_channel::oneshot;
use gpui::TestAppContext;

use super::{QueuedSpawner, install, services};
use crate::prompt_window::{PromptKind, open};

#[gpui::test]
fn closes_when_its_caller_stops_waiting(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    install(cx, services(QueuedSpawner::default(), dir.path()));
    let (reply, answer) = oneshot::channel();
    cx.update(|cx| open("FFmpeg is needed".into(), PromptKind::Confirm { text: "Download it?".into() }, reply, cx));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "it stays open while the answer is awaited");

    drop(answer);
    cx.run_until_parked();
    assert!(cx.windows().is_empty(), "a question nobody asked is left on screen");
}
