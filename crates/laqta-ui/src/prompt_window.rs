//! The `Prompt` port's dialogs: ask for text, choose from a list, show text, confirm. Each answers
//! once over a oneshot channel; closing the window answers `Cancelled`, and a caller that stops waiting
//! closes the window.

use std::task::Poll;

use futures_channel::oneshot;
use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Window, WindowKind, WindowOptions, div, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, Root};
use laqta_ports::PortError;

use crate::widgets::{self, Pill};

pub(crate) enum PromptKind {
    Text { default: String },
    Choose { options: Vec<String> },
    Show { text: String },
    Confirm { text: String },
    AfterCapture { image: Option<std::sync::Arc<gpui::RenderImage>>, after_capture: u32, after_upload: u32 },
    BeforeUpload { file_name: String, destinations: Vec<(String, String)>, current: String },
}

pub(crate) enum Answer {
    Text(String),
    Index(usize),
    Ok,
    Bool(bool),
    Flags(u32, u32),
}

pub(crate) type Reply = oneshot::Sender<Result<Answer, PortError>>;

/// A confirm prompt tall enough for its text, so the buttons never fall off the bottom: title
/// bar 36, heading and padding 80, footer 60, and about 50 characters per 22 px line (kept on
/// the generous side: a line too many is space, a line too few hides the question).
fn confirm_height(text: &str) -> f32 {
    let lines: usize = text.lines().map(|l| l.chars().count().div_ceil(50).max(1)).sum();
    (36.0 + 80.0 + 60.0 + 22.0 * lines.max(1) as f32 + 16.0).min(520.0)
}

pub(crate) fn open(title: String, kind: PromptKind, reply: Reply, cx: &mut App) {
    let (width, height) = match &kind {
        PromptKind::Choose { options } => (460.0, 120.0 + 36.0 * options.len().min(10) as f32),
        PromptKind::Show { .. } => (460.0, 360.0),
        PromptKind::AfterCapture { .. } => (820.0, 640.0),
        PromptKind::BeforeUpload { .. } => (560.0, 420.0),
        PromptKind::Confirm { text } => (460.0, confirm_height(text)),
        _ => (460.0, 170.0),
    };
    let options = WindowOptions {
        window_bounds: Some(crate::chrome::centered(width, height, cx)),
        titlebar: Some(crate::chrome::titlebar(SharedString::from(title.clone()))),
        window_decorations: crate::chrome::decorations(),
        app_owns_titlebar_drag: true,
        kind: WindowKind::Dialog,
        focus: true,
        app_id: Some(crate::APP_ID.into()),
        ..Default::default()
    };
    let mut reply = Some(reply);
    let result = cx.open_window(options, |window, cx| {
        crate::runtime::dismiss_on_escape(window, cx);
        let view = cx.new(|cx| PromptWindow::new(title, kind, reply.take(), window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    });
    if let Err(e) = result {
        tracing::warn!("prompt window failed: {e:#}");
        if let Some(r) = reply {
            let _ = r.send(Err(PortError::Unsupported("prompt window".into())));
        }
    }
}

struct PromptWindow {
    title: String,
    kind: PromptKind,
    input: Option<Entity<InputState>>,
    reply: Option<Reply>,
    focus: gpui::FocusHandle,
}

impl PromptWindow {
    fn new(title: String, kind: PromptKind, reply: Option<Reply>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = match &kind {
            PromptKind::Text { default } => {
                let d = default.clone();
                let input = cx.new(|cx| InputState::new(window, cx).default_value(d));
                cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.answer_text(window, cx);
                    }
                })
                .detach();
                input.update(cx, |input, cx| input.focus(window, cx));
                Some(input)
            }
            _ => None,
        };
        let focus = cx.focus_handle();
        if input.is_none() {
            focus.focus(window, cx);
        }
        // The caller was dropped (a recording stopped while it asked): nobody is left to answer.
        if reply.is_some() {
            cx.spawn_in(window, async move |this, cx| {
                std::future::poll_fn(|task| {
                    this.update(cx, |this, _| this.reply.as_mut().map_or(Poll::Ready(()), |reply| reply.poll_canceled(task)))
                        .unwrap_or(Poll::Ready(()))
                })
                .await;
                let _ = this.update_in(cx, |_, window, _| window.remove_window());
            })
            .detach();
        }
        // Closing the window without answering drops this view, which cancels (see Drop).
        PromptWindow { title, kind, input, reply, focus }
    }

    fn answer_text(&mut self, window: &mut Window, cx: &App) {
        let text = self.input.as_ref().map(|i| i.read(cx).value().to_string()).unwrap_or_default();
        self.answer(Ok(Answer::Text(text)), window);
    }

    fn answer(&mut self, a: Result<Answer, PortError>, window: &mut Window) {
        if let Some(r) = self.reply.take() {
            let _ = r.send(a);
        }
        window.remove_window();
    }
}

impl Drop for PromptWindow {
    fn drop(&mut self) {
        if let Some(r) = self.reply.take() {
            let _ = r.send(Err(PortError::Cancelled));
        }
    }
}

impl Render for PromptWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // `min_h_0` lets the body shrink below its content, so a long text scrolls and the footer
        // stays on screen.
        let mut body = div()
            .id("prompt-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .flex()
            .flex_col()
            .gap(crate::theme::space::S3)
            .px(crate::theme::space::S5)
            .pt(crate::theme::space::S4)
            .pb(crate::theme::space::S3)
            .child(
                div()
                    .font_family(crate::theme::text::HEADING_FONT)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_size(crate::theme::text::HEADING)
                    .child(self.title.clone()),
            );
        let mut footer = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(crate::theme::space::S2)
            .px(crate::theme::space::S4)
            .py(crate::theme::space::S3)
            .border_t_1()
            .border_color(cx.theme().border)
            .child(div().flex_1());
        match &self.kind {
            PromptKind::Text { .. } => {
                if let Some(i) = &self.input {
                    body = body.child(Input::new(i));
                }
                footer = footer
                    .child(widgets::pill(
                        "cancel",
                        "Cancel",
                        Pill::Ghost,
                        false,
                        cx.listener(|this, _, w, _| this.answer(Err(PortError::Cancelled), w)),
                        cx,
                    ))
                    .child(widgets::pill_click("ok", "OK", Pill::Primary, cx.listener(|this, _, w, cx| this.answer_text(w, cx))));
            }
            PromptKind::Choose { options } => {
                let mut list = div().flex().flex_col().gap(px(4.));
                for (i, o) in options.iter().enumerate() {
                    list = list.child(widgets::option_row(
                        SharedString::from(format!("opt-{i}")),
                        o.clone(),
                        "",
                        false,
                        None,
                        Some(Box::new(cx.listener(move |this, _, w, _| this.answer(Ok(Answer::Index(i)), w)))),
                        cx,
                    ));
                }
                body = body.child(div().flex_1().overflow_y_scrollbar().child(list));
                footer = footer.child(widgets::pill(
                    "cancel",
                    "Cancel",
                    Pill::Ghost,
                    false,
                    cx.listener(|this, _, w, _| this.answer(Err(PortError::Cancelled), w)),
                    cx,
                ));
            }
            PromptKind::Show { text } => {
                body = body.child(
                    div()
                        .flex_1()
                        .overflow_y_scrollbar()
                        .p(px(12.))
                        .rounded(crate::theme::radius::LG)
                        .bg(cx.theme().secondary)
                        .child(text.clone()),
                );
                footer = footer.child(widgets::pill_click(
                    "ok",
                    "Close",
                    Pill::Primary,
                    cx.listener(|this, _, w, _| this.answer(Ok(Answer::Ok), w)),
                ));
            }
            PromptKind::AfterCapture { image, after_capture, after_upload } => {
                if let Some(img) = image {
                    body = body.child(
                        div().h(px(300.)).flex().justify_center().overflow_hidden().child(gpui::img(img.clone()).max_h_full().max_w_full()),
                    );
                }
                let (ac, au) = (*after_capture, *after_upload);
                let mut flags = div().flex().flex_wrap().gap(px(6.));
                for o in crate::presenters::settings::after_capture_options().into_iter().filter(|o| o.available) {
                    let bits = o.flag.bits();
                    flags = flags.child(
                        gpui_component::checkbox::Checkbox::new(SharedString::from(format!("acw-{bits}")))
                            .label(o.label)
                            .checked(ac & bits != 0)
                            .on_click(cx.listener(move |this, v: &bool, _, cx| {
                                if let PromptKind::AfterCapture { after_capture, .. } = &mut this.kind {
                                    if *v { *after_capture |= bits } else { *after_capture &= !bits }
                                }
                                cx.notify();
                            })),
                    );
                }
                let upload_bit = laqta_domain::workflow::AfterCaptureTasks::UPLOAD_IMAGE_TO_HOST.bits();
                flags = flags.child(
                    gpui_component::checkbox::Checkbox::new("acw-upload")
                        .label("Upload image to host")
                        .checked(ac & upload_bit != 0)
                        .on_click(cx.listener(move |this, v: &bool, _, cx| {
                            if let PromptKind::AfterCapture { after_capture, .. } = &mut this.kind {
                                if *v { *after_capture |= upload_bit } else { *after_capture &= !upload_bit }
                            }
                            cx.notify();
                        })),
                );
                body = body.child(flags);
                footer = footer
                    .child(widgets::pill(
                        "cancel",
                        "Cancel",
                        Pill::Ghost,
                        false,
                        cx.listener(|this, _, w, _| this.answer(Err(PortError::Cancelled), w)),
                        cx,
                    ))
                    .child(widgets::pill_click(
                        "ok",
                        "Continue",
                        Pill::Primary,
                        cx.listener(move |this, _, w, _| {
                            let r = match &this.kind {
                                PromptKind::AfterCapture { after_capture, after_upload, .. } => (*after_capture, *after_upload),
                                _ => (ac, au),
                            };
                            this.answer(Ok(Answer::Flags(r.0, r.1)), w);
                        }),
                    ));
            }
            PromptKind::BeforeUpload { file_name, destinations, current } => {
                body = body.child(widgets::muted(format!("Upload {file_name} to:"), cx));
                let mut list = div().flex().flex_col().gap(px(4.));
                for (i, (id, name)) in destinations.iter().enumerate() {
                    let id2 = id.clone();
                    list = list.child(widgets::option_row(
                        SharedString::from(format!("bu-{i}")),
                        name.clone(),
                        "",
                        id == current,
                        None,
                        Some(Box::new(cx.listener(move |this, _, _, cx| {
                            if let PromptKind::BeforeUpload { current, .. } = &mut this.kind {
                                *current = id2.clone();
                            }
                            cx.notify();
                        }))),
                        cx,
                    ));
                }
                body = body.child(div().flex_1().overflow_y_scrollbar().child(list));
                footer = footer
                    .child(widgets::pill(
                        "cancel",
                        "Cancel",
                        Pill::Ghost,
                        false,
                        cx.listener(|this, _, w, _| this.answer(Err(PortError::Cancelled), w)),
                        cx,
                    ))
                    .child(widgets::pill_click(
                        "ok",
                        "Upload",
                        Pill::Primary,
                        cx.listener(|this, _, w, _| {
                            let id = match &this.kind {
                                PromptKind::BeforeUpload { current, .. } => current.clone(),
                                _ => String::new(),
                            };
                            this.answer(Ok(Answer::Text(id)), w);
                        }),
                    ));
            }
            PromptKind::Confirm { text } => {
                body = body.child(widgets::muted(text.clone(), cx));
                footer = footer
                    .child(widgets::pill_click(
                        "no",
                        "No",
                        Pill::Ghost,
                        cx.listener(|this, _, w, _| this.answer(Ok(Answer::Bool(false)), w)),
                    ))
                    .child(widgets::pill_click(
                        "yes",
                        "Yes",
                        Pill::Primary,
                        cx.listener(|this, _, w, _| this.answer(Ok(Answer::Bool(true)), w)),
                    ));
            }
        }
        widgets::tab_keys(crate::chrome::rounded(widgets::page(cx), window), &self.focus)
            .child(crate::chrome::TitleBar::new().title(self.title.clone()).flat())
            .child(body)
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::confirm_height;

    #[test]
    fn a_confirm_prompt_grows_with_its_text() {
        let short = confirm_height("Delete this file?");
        let long = confirm_height(&"Text recognition needs ONNX Runtime and its models (about 8 MB). ".repeat(3));
        assert!(short >= 170.0, "the footer fits under one line of text");
        assert!(long >= short + 40.0, "{long} vs {short}");
        assert!(confirm_height(&"x".repeat(10_000)) <= 520.0, "very long text scrolls instead");
    }
}
