//! The after-upload window and the QR code view (after-upload tasks `ShowAfterUploadWindow`,
//! `ShowQRCode`).

use std::sync::Arc;

use gpui::{
    App, AppContext as _, ClipboardItem, Context, IntoElement, ParentElement as _, Render, RenderImage, Styled as _, Window, WindowOptions,
    div, img, px,
};
use gpui_component::{ActiveTheme as _, Root};

use crate::runtime::UiState;
use crate::widgets;

fn qr_image(url: &str) -> Option<Arc<RenderImage>> {
    let bmp = laqta_imaging::qr::qr_encode(url, 6).ok()?;
    crate::gpu_image::render_image(&bmp)
}

pub(crate) fn open(url: String, qr: bool, cx: &mut App) {
    crate::theme::ensure_fonts(cx);
    let options = WindowOptions {
        window_bounds: Some(crate::chrome::centered(520., if qr { 560. } else { 200. }, cx)),
        titlebar: Some(crate::chrome::titlebar(if qr { "QR code" } else { "Upload finished" })),
        window_decorations: crate::chrome::decorations(),
        app_owns_titlebar_drag: true,
        app_id: Some(crate::chrome::dialog_app_id()),
        focus: true,
        ..Default::default()
    };
    let result = cx.open_window(options, |window, cx| {
        crate::runtime::dismiss_on_escape(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let view = cx.new(|_| UrlWindow { focus, qr: if qr { qr_image(&url) } else { None }, wants_qr: qr, url, open_failed: false });
        cx.new(|cx| Root::new(view, window, cx))
    });
    if let Err(e) = result {
        tracing::warn!("url window failed: {e:#}");
    }
}

struct UrlWindow {
    focus: gpui::FocusHandle,
    url: String,
    /// The QR code, when one was asked for and could be made.
    qr: Option<Arc<RenderImage>>,
    /// Whether this is the QR code view, even when the code could not be made.
    wants_qr: bool,
    /// The last Open link failed: the body says so.
    open_failed: bool,
}

impl Render for UrlWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = cx.global::<UiState>().services.shell.clone();
        let (u1, u2) = (self.url.clone(), self.url.clone());
        let this = cx.entity().downgrade();
        let mut body = div().flex_1().flex().flex_col().gap(px(10.)).p(px(14.)).items_center();
        if let Some(q) = &self.qr {
            body = body.child(img(q.clone()).w(px(360.)).h(px(360.)).rounded(crate::theme::radius::LG));
        }
        // A one-line URL box is a pill, like every one-line control.
        body = body.child(
            div()
                .h(crate::theme::CONTROL_H)
                .px(px(14.))
                .flex()
                .items_center()
                .rounded(crate::theme::radius::PILL)
                .bg(cx.theme().secondary)
                .w_full()
                .child(div().truncate().text_size(crate::theme::text::LABEL).child(self.url.clone())),
        );
        let failure = |text: &'static str| div().text_size(crate::theme::text::LABEL).text_color(cx.theme().danger).child(text);
        if self.wants_qr && self.qr.is_none() {
            body = body.child(failure("Couldn't make the QR code. The link is too long."));
        }
        if self.open_failed {
            body = body.child(failure("Couldn't open the link. Copy it and open it in a browser."));
        }
        use widgets::{FooterAction, Pill};
        let footer = widgets::footer(
            None,
            vec![
                FooterAction::new("copy", "Copy link", Pill::Default, move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(u1.clone()))
                }),
                FooterAction::new("close", "Close", Pill::Ghost, |_, window, _| window.remove_window()),
                FooterAction::new("open", "Open link", Pill::Primary, move |_, _, cx| {
                    let failed = shell.open_url(&u2).inspect_err(|e| tracing::warn!("open link: {e}")).is_err();
                    let _ = this.update(cx, |view, cx| {
                        view.open_failed = failed;
                        cx.notify();
                    });
                }),
            ],
            cx,
        );
        let title = if self.wants_qr { "QR code" } else { "Upload finished" };
        widgets::tab_keys(crate::chrome::rounded(widgets::page(cx), window), &self.focus)
            .child(crate::chrome::TitleBar::new().title(title).flat())
            .child(body)
            .child(footer)
    }
}
