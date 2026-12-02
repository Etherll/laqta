//! The prompt window closes when nobody waits for its answer any more (a recording stopped while it
//! asked), and stays open while somebody does.

use futures_channel::oneshot;
use gpui::TestAppContext;
use laqta_ports::PortError;

use super::{QueuedSpawner, install, services};
use crate::prompt_window::{Answer, PromptKind, open};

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

#[gpui::test]
fn enter_answers_a_text_prompt_and_escape_cancels_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    install(cx, services(QueuedSpawner::default(), dir.path()));
    cx.update(crate::runtime::window_keys);
    let ask = |cx: &mut TestAppContext, keys: &str| {
        let (reply, mut answer) = oneshot::channel();
        cx.update(|cx| open("Upload URL".into(), PromptKind::Text { default: String::new() }, reply, cx));
        cx.run_until_parked();
        let window = cx.windows()[0];
        window.update(cx, |_, window, _| window.activate_window()).unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(window, keys);
        cx.run_until_parked();
        assert!(cx.windows().is_empty(), "{keys} closes it");
        answer.try_recv().unwrap().unwrap()
    };
    assert!(matches!(ask(cx, "a b enter"), Ok(Answer::Text(text)) if text == "ab"));
    assert!(matches!(ask(cx, "a escape"), Err(PortError::Cancelled)));
}

#[gpui::test]
fn tab_reaches_the_buttons_of_a_question(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    install(cx, services(QueuedSpawner::default(), dir.path()));
    let ask = |cx: &mut TestAppContext, keys: &str| {
        let (reply, mut answer) = oneshot::channel();
        cx.update(|cx| open("Import".into(), PromptKind::Confirm { text: "Import it?".into() }, reply, cx));
        cx.run_until_parked();
        let window = cx.windows()[0];
        window.update(cx, |_, window, _| window.activate_window()).unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(window, keys);
        // A button answers when the key comes up.
        let keystroke = gpui::Keystroke::parse("enter").unwrap();
        gpui::VisualTestContext::from_window(window, cx).simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
        answer.try_recv().unwrap().unwrap()
    };
    assert!(matches!(ask(cx, "tab enter"), Ok(Answer::Bool(false))));
    assert!(matches!(ask(cx, "tab tab enter"), Ok(Answer::Bool(true))));
}
