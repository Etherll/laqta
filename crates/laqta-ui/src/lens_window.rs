//! Lens: one image and everything Laqta can tell about it (ADR 035). The image sits on the left on its own
//! stage, with the text it read and the objects it found drawn over it; the findings fill in on the right as each
//! one is ready. The state and its rules are in `presenters::lens`.
//!
//! Motion follows the work, and `with_animation` skips all of it under reduced motion: a light crosses the image
//! while Lens looks, a line under the titlebar fills as sections answer, each section's content rises in when it
//! lands, the read lines appear top to bottom, and a selected object is spotlit.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_lite::StreamExt as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, BoxShadow, ClipboardItem, Context, Div, ElementId, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, RenderImage, SharedString, StatefulInteractiveElement as _, Styled,
    StyledImage as _, Transformation, Window, WindowOptions, bounce, canvas, div, ease_in_out, ease_out_quint, img, linear_color_stop,
    linear_gradient, point, prelude::FluentBuilder as _, px, relative, size,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, Icon, Root};
use laqta_app::lens::{HostedCopy, LensUpdate};
use laqta_domain::Bitmap;
use laqta_domain::lens::{SearchEngine, SearchUpload, TextEngine};
use laqta_ports::ToolKind;

use crate::assets::IconName;
use crate::presenters::lens::{self as present, EntityAction, LensState, Slot};
use crate::runtime::UiState;
use crate::theme::{icon, motion, radius, space, text};
use crate::widgets::{self, Pill};

/// The width of the findings column.
const SIDE_W: f32 = 412.;
/// The findings column's inner padding.
const SIDE_PAD: f32 = 16.;
/// A findings card: its corner, and the inset of the well inside it. The well's corner is the card's less the inset
/// and the card's 1px border, so the two curves stay parallel.
const CARD_R: f32 = 22.;
const CARD_P: f32 = 6.;
const WELL_R: f32 = CARD_R - CARD_P - 1.;
const WELL_P: f32 = 14.;
/// The width inside a well: the column, less its padding, the card's inset and borders, and the well's padding.
const INNER_W: f32 = SIDE_W - 2. * SIDE_PAD - 2. * (CARD_P + 1.) - 2. * (WELL_P + 1.);
/// The frame round the image on its stage: its corner and inset, and the image's corner inside it.
const FRAME_R: f32 = 22.;
const FRAME_P: f32 = 8.;
const IMAGE_R: f32 = FRAME_R - FRAME_P - 1.;
/// How long the status chip on the stage stays once everything has answered.
const STATUS_LINGER_MS: u64 = 1800;
/// The room around the image on its stage.
const STAGE_PAD: f32 = 40.;
/// How many lines of the text the Text section shows before "Show all … lines".
const TEXT_LINES: usize = 6;
/// How far content rises as it comes in.
const RISE: f32 = 8.;
/// Between one item and the next in a staged entrance, and the longest the last one waits.
const STAGGER_MS: u64 = 100;
const STAGGER_MAX_MS: u64 = 500;
/// One pass of the light across the image while Lens looks.
const SCAN_MS: u64 = 2400;
/// How long the progress line stays once everything has answered: it finishes filling, then fades.
const PROGRESS_LINGER_MS: u64 = 800;
/// How long a Copy button says "Copied".
const COPIED_MS: u64 = 1600;
/// The read lines appear top to bottom over this long.
const LINES_WAVE_MS: f32 = 480.;

fn ms(v: u64) -> Duration {
    Duration::from_millis(v.max(1))
}

/// When the `i`th item of a staged entrance starts.
fn stagger(i: usize) -> u64 {
    (i as u64 * STAGGER_MS).min(STAGGER_MAX_MS)
}

/// `el` fades in and rises `RISE` px into place over `dur` ms, `delay` ms after it first draws.
fn rise<E: Styled + IntoElement + 'static>(el: E, id: impl Into<ElementId>, delay: u64, dur: u64) -> AnyElement {
    el.relative()
        .with_animations(id, vec![Animation::new(ms(delay)), Animation::new(ms(dur)).with_easing(ease_out_quint())], |el, step, d| {
            let d = if step == 0 { 0. } else { d };
            el.opacity(d).top(px((1. - d) * RISE))
        })
        .into_any_element()
}

/// `el` fades in over `dur` ms, `delay` ms after it first draws.
fn fade_in<E: Styled + IntoElement + 'static>(el: E, id: impl Into<ElementId>, delay: u64, dur: u64) -> AnyElement {
    el.with_animations(id, vec![Animation::new(ms(delay)), Animation::new(ms(dur)).with_easing(ease_out_quint())], |el, step, d| {
        el.opacity(if step == 0 { 0. } else { d })
    })
    .into_any_element()
}

/// The pure black or white hairline around a picture, so its edge holds on any background.
fn picture_edge(cx: &App) -> Hsla {
    if cx.theme().is_dark() { gpui::white().opacity(0.1) } else { gpui::black().opacity(0.1) }
}

fn shadow(alpha: f32, y: f32, blur: f32, spread: f32) -> BoxShadow {
    BoxShadow {
        color: gpui::black().opacity(alpha),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(spread),
        inset: false,
    }
}

/// The icon a Copy button leads with: Check, popping in, while it says "Copied".
fn copy_glyph(copied: bool, key: &str) -> AnyElement {
    if !copied {
        return Icon::new(IconName::Copy).size(icon::SM).into_any_element();
    }
    Icon::new(IconName::Check)
        .size(icon::SM)
        .with_animation(
            SharedString::from(format!("lens-copied-{key}")),
            Animation::new(ms(motion::SLOW)).with_easing(ease_out_quint()),
            |icon, d| {
                let s = 0.25 + 0.75 * d;
                icon.transform(Transformation::scale(size(s, s)))
            },
        )
        .into_any_element()
}

/// A ring of dots with a light running round it: Lens is thinking. Under reduced motion the ring holds still.
fn orb(id: impl Into<ElementId>, diameter: f32, color: Hsla) -> AnyElement {
    const DOTS: usize = 10;
    let dot = (diameter / 6.).clamp(2., 3.5);
    let r = diameter / 2. - dot / 2.;
    div()
        .relative()
        .flex_none()
        .size(px(diameter))
        .with_animation(id, Animation::new(ms(1100)).repeat(), move |mut el, d| {
            for k in 0..DOTS {
                let at = k as f32 / DOTS as f32;
                let a = at * TAU - FRAC_PI_2;
                // 0 at the lit dot, growing behind it.
                let behind = (d - at).rem_euclid(1.);
                let alpha = 0.16 + 0.84 * (1. - behind).powi(3);
                let (x, y) = (diameter / 2. + r * a.cos() - dot / 2., diameter / 2. + r * a.sin() - dot / 2.);
                el = el.child(div().absolute().left(px(x)).top(px(y)).size(px(dot)).rounded(radius::PILL).bg(color.opacity(alpha)));
            }
            el
        })
        .into_any_element()
}

/// `a` to `b`, `t` of the way, through RGB so the hue never swings the long way round.
fn lerp_color(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b): (gpui::Rgba, gpui::Rgba) = (a.into(), b.into());
    gpui::Rgba { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: a.a + (b.a - a.a) * t }.into()
}

/// A field of dots behind the image, fading out towards the stage's edges.
fn dot_grid(color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            const STEP: f32 = 22.;
            const DOT: f32 = 1.6;
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let (mx, my) = (w / 2., h / 2.);
            let reach = (mx * mx + my * my).sqrt().max(1.);
            let mut y = (h % STEP) / 2.;
            while y < h {
                let mut x = (w % STEP) / 2.;
                while x < w {
                    let near = 1. - 0.8 * (((x - mx).powi(2) + (y - my).powi(2)).sqrt() / reach).powi(2);
                    if near > 0.02 {
                        let at = point(bounds.origin.x + px(x), bounds.origin.y + px(y));
                        window.paint_quad(gpui::fill(gpui::Bounds::new(at, size(px(DOT), px(DOT))), color.opacity(color.a * near)));
                    }
                    x += STEP;
                }
                y += STEP;
            }
        },
    )
    .absolute()
    .inset_0()
}

/// A raised surface: a soft gradient, a hairline ring, a highlight along its top edge, and a shadow under it.
fn raised(el: Div, cx: &App) -> Div {
    let t = cx.theme();
    let ring = crate::theme::extra(cx).ring;
    if t.is_dark() {
        el.border_1()
            .border_color(ring)
            .bg(linear_gradient(
                180.,
                linear_color_stop(t.foreground.opacity(0.055), 0.),
                linear_color_stop(t.foreground.opacity(0.025), 1.),
            ))
            .shadow(vec![inset_shadow(gpui::white().opacity(0.05), 1., 0.), shadow(0.35, 10., 30., -10.)])
    } else {
        el.border_1().border_color(ring).bg(gpui::white()).shadow(vec![shadow(0.05, 1., 2., 0.), shadow(0.06, 10., 30., -10.)])
    }
}

/// A recessed well inside a raised surface.
fn sunken(el: Div, cx: &App) -> Div {
    let t = cx.theme();
    let ring = crate::theme::extra(cx).ring;
    let (bg, inner) = if t.is_dark() { (gpui::black().opacity(0.24), 0.3) } else { (t.foreground.opacity(0.028), 0.04) };
    el.border_1().border_color(ring).bg(bg).shadow(vec![inset_shadow(gpui::black().opacity(inner), 1., 2.)])
}

fn inset_shadow(color: Hsla, y: f32, blur: f32) -> BoxShadow {
    BoxShadow { color, offset: point(px(0.), px(y)), blur_radius: px(blur), spread_radius: px(0.), inset: true }
}

/// What a findings card shows above its well.
struct Head {
    key: &'static str,
    glyph: IconName,
    title: &'static str,
    /// A count, on the right, once the section has answered.
    meta: Option<String>,
    busy: bool,
    /// What the well shows now ("wait", "ready", "failed"…): its content rises in each time this changes.
    phase: &'static str,
    /// The card's place in the column, for the staged first appearance.
    order: usize,
}

/// A findings card: the head, a well holding `body`, and `foot` under the well.
fn card(head: Head, body: AnyElement, foot: Option<AnyElement>, cx: &App) -> AnyElement {
    let t = cx.theme();
    let muted = t.muted_foreground;
    let glyph: AnyElement = if head.busy {
        orb(SharedString::from(format!("lens-{}-orb", head.key)), 16., muted)
    } else {
        Icon::new(head.glyph)
            .size(icon::MD)
            .with_animation(
                SharedString::from(format!("lens-{}-icon-{}", head.key, head.phase)),
                Animation::new(ms(motion::SLOW)).with_easing(ease_out_quint()),
                |icon, d| {
                    let s = 0.25 + 0.75 * d;
                    icon.transform(Transformation::scale(size(s, s)))
                },
            )
            .into_any_element()
    };
    // The glyph and the meta line up with the well's content below them.
    let top = div()
        .flex()
        .items_center()
        .gap(space::S2)
        .h(px(40.))
        .px(px(WELL_P + 1.))
        .child(div().flex().flex_none().text_color(muted).child(glyph))
        .child(
            div().flex_1().min_w_0().font_family(text::HEADING_FONT).font_weight(FontWeight::MEDIUM).text_size(text::ROW).child(head.title),
        )
        .children(head.meta.filter(|_| !head.busy).map(|m| div().text_size(text::CAPTION).text_color(muted).child(m)));
    let well = sunken(div().rounded(px(WELL_R)).p(px(WELL_P)), cx).child(rise(
        div().child(body),
        SharedString::from(format!("lens-{}-{}", head.key, head.phase)),
        0,
        motion::SLOW,
    ));
    let el = raised(div().flex().flex_col().p(px(CARD_P)).rounded(px(CARD_R)), cx)
        .child(top)
        .child(well)
        .children(foot.map(|f| div().px(px(4.)).pt(px(10.)).pb(px(4.)).child(f)));
    rise(el, ("lens-card", head.order), stagger(head.order), 400)
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Grey bars where a section's content will be, breathing together while it waits. `bars` are (width as a part of
/// the column, height).
fn skeleton(key: &'static str, bars: &[(f32, f32)], cx: &App) -> AnyElement {
    let fill = cx.theme().foreground.opacity(0.07);
    let mut col = div().flex().flex_col().gap(space::S2);
    for &(w, h) in bars {
        col = col.child(div().w(relative(w)).h(px(h)).rounded(if h > 16. { radius::MD } else { radius::PILL }).bg(fill));
    }
    col.with_animation(
        SharedString::from(format!("lens-{key}-wait")),
        Animation::new(ms(1600)).repeat_synced().with_easing(bounce(ease_in_out)),
        |el, d| el.opacity(1. - 0.5 * d),
    )
    .into_any_element()
}

/// A swatch's colour as GPUI draws it, and the ink that reads on it.
fn swatch_colors(c: laqta_domain::color::Rgba) -> (Hsla, Hsla) {
    let fill: Hsla = gpui::rgb((u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)).into();
    // Relative luminance, roughly: light swatches take dark ink.
    let lum = (0.2126 * f32::from(c.r) + 0.7152 * f32::from(c.g) + 0.0722 * f32::from(c.b)) / 255.;
    let ink = if lum > 0.6 { gpui::black().opacity(0.75) } else { gpui::white().opacity(0.92) };
    (fill, ink)
}

/// Opens a Lens window on `image` and starts looking at it. `source` is the file it came from, if any, so that
/// file is not listed as a similar capture of itself.
pub(crate) fn open(image: Bitmap, source: Option<PathBuf>, cx: &mut App) {
    crate::theme::ensure_fonts(cx);
    let options = WindowOptions {
        window_bounds: Some(crate::chrome::centered(1120., 720., cx)),
        titlebar: Some(crate::chrome::titlebar("Lens")),
        window_decorations: crate::chrome::decorations(),
        app_owns_titlebar_drag: true,
        app_id: Some(crate::APP_ID.into()),
        window_min_size: Some(size(px(760.), px(480.))),
        focus: true,
        ..Default::default()
    };
    let preview = crate::gpu_image::render_image(&image);
    let services = cx.global::<UiState>().services.clone();
    let settings = services.app.settings().lens.clone();
    if let Err(e) = cx.open_window(options, move |window, cx| {
        crate::runtime::dismiss_on_escape(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let view = cx.new(|cx: &mut Context<LensWindow>| {
            // A copy left on the image host is public until deleted and no history entry records it: once the window
            // is gone, a toast for each keeps the way to delete it.
            cx.on_release(|this: &mut LensWindow, cx| {
                for copy in this.hosted.drain(..) {
                    crate::toast::show(hosted_toast(copy), cx);
                }
            })
            .detach();
            // The sections arrive on another thread, one message each, and are applied here in order.
            let (tx, mut rx) = futures_channel::mpsc::unbounded::<LensUpdate>();
            let on: Arc<dyn Fn(LensUpdate) + Send + Sync> = Arc::new(move |update| {
                let _ = tx.unbounded_send(update);
            });
            // Kept, not detached: closing the window drops it, which stops the sections still running.
            let work = cx.background_spawn(services.app.lens(image.clone(), source.clone(), on));
            cx.spawn(async move |this, cx| {
                while let Some(update) = rx.next().await {
                    let gone = this
                        .update(cx, |this, cx| {
                            let finished = matches!(update, LensUpdate::Finished);
                            this.state.apply(update);
                            if finished {
                                this.finished_at = Some(Instant::now());
                                // One more frame once the progress line and the scan have faded, to take them away.
                                this.repaint_after(PROGRESS_LINGER_MS + 50, cx);
                                this.repaint_after(STATUS_LINGER_MS + 50, cx);
                            }
                            cx.notify();
                        })
                        .is_err();
                    if gone {
                        break;
                    }
                }
            })
            .detach();
            LensWindow {
                _work: work,
                focus,
                image,
                preview,
                state: LensState::new(settings.identify_objects),
                default_engine: settings.default_engine,
                searching: None,
                notice: None,
                hosted: Vec::new(),
                copied: None,
                hovered: None,
                finished_at: None,
                text_hovered: false,
            }
        });
        cx.new(|cx| Root::new(view, window, cx))
    }) {
        tracing::warn!("lens window failed: {e:#}");
    }
}

/// What one of the Text section's buttons does.
type TextAction = Box<dyn Fn(&mut LensWindow, &mut Context<LensWindow>)>;

struct LensWindow {
    /// The running Lens sections; dropped with the window.
    _work: gpui::Task<()>,
    focus: gpui::FocusHandle,
    image: Bitmap,
    preview: Option<Arc<RenderImage>>,
    state: LensState,
    default_engine: SearchEngine,
    /// The engine an upload is on its way to.
    searching: Option<SearchEngine>,
    /// The last thing a button did, for the footer.
    notice: Option<String>,
    /// The last copy a search left on the user's image host: public until deleted, so the footer offers that.
    hosted: Vec<HostedCopy>,
    /// The Copy button that last copied, and when: it says "Copied" for a moment.
    copied: Option<(SharedString, Instant)>,
    /// The object under the pointer, on the image or in the Objects list: its box lights up.
    hovered: Option<usize>,
    /// When the last section answered.
    finished_at: Option<Instant>,
    /// The Text card is under the pointer: the read lines are outlined on the image.
    text_hovered: bool,
}

impl LensWindow {
    /// Draws the window again in `delay` ms, for a state that ends with time rather than an event.
    fn repaint_after(&self, delay: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ms(delay)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn copy(&mut self, value: String, what: &str, key: SharedString, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(value));
        self.notice = Some(format!("Copied {what}"));
        self.copied = Some((key, Instant::now()));
        self.repaint_after(COPIED_MS + 20, cx);
        cx.notify();
    }

    fn is_copied(&self, key: &str) -> bool {
        self.copied.as_ref().is_some_and(|(k, at)| k.as_ref() == key && at.elapsed() < ms(COPIED_MS))
    }

    fn hover_object(&mut self, index: usize, on: bool, cx: &mut Context<Self>) {
        let next = if on {
            Some(index)
        } else if self.hovered == Some(index) {
            None
        } else {
            self.hovered
        };
        if next != self.hovered {
            self.hovered = next;
            cx.notify();
        }
    }

    fn open_url(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Err(e) = cx.global::<UiState>().services.shell.open_url(url) {
            self.notice = Some(crate::presenters::notice::failure_line("Couldn't open it", &e.to_string()));
            cx.notify();
        }
    }

    fn text_search(&mut self, text: String, engine: TextEngine, cx: &mut Context<Self>) {
        let app = cx.global::<UiState>().services.app.clone();
        if let Err(e) = app.lens_text_search(&text, engine) {
            self.notice = Some(crate::presenters::notice::failure_line("Couldn't open the search", &crate::presenters::notice::reason(&e)));
            cx.notify();
        }
    }

    /// Uploads the image to `engine` and opens its result page.
    fn search(&mut self, engine: SearchEngine, cx: &mut Context<Self>) {
        if self.searching.is_some() {
            return;
        }
        self.searching = Some(engine);
        self.notice = Some(format!("Sending the image to {}…", engine.label()));
        cx.notify();
        let app = cx.global::<UiState>().services.app.clone();
        let work = cx.background_spawn(app.lens_search(self.image.clone(), engine));
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let hosted = result.as_ref().ok().and_then(|found| found.hosted.clone());
            let gone = this
                .update(cx, |this, cx| {
                    this.searching = None;
                    this.notice = Some(match result {
                        Ok(found) => match found.hosted {
                            Some(copy) => {
                                let line = if found.opened {
                                    format!("Opened {}. A copy of the image is on {}", engine.label(), copy.host)
                                } else {
                                    format!("Couldn't open {} in the browser. A copy of the image is on {}", engine.label(), copy.host)
                                };
                                this.hosted.push(copy);
                                line
                            }
                            None => format!("Opened {} in the browser", engine.label()),
                        },
                        Err(e) => crate::presenters::notice::failure_line(
                            &format!("Couldn't search {}", engine.label()),
                            &crate::presenters::notice::reason(&e),
                        ),
                    });
                    cx.notify();
                })
                .is_err();
            // The window closed while the upload ran. The copy is public and no history entry records it, so a toast
            // keeps the way to delete it.
            if gone && let Some(copy) = hosted {
                cx.update(|cx| crate::toast::show(hosted_toast(copy), cx));
            }
        })
        .detach();
    }

    /// A new Lens window on the selected object's box.
    fn lens_selected(&mut self, cx: &mut Context<Self>) {
        let Some(rect) = self.state.selected_object().and_then(|o| present::object_rect(o, self.image.width(), self.image.height())) else {
            return;
        };
        open(laqta_imaging::crop(&self.image, rect), None, cx);
    }

    fn open_text_window(&mut self, cx: &mut Context<Self>) {
        let result = crate::text_window::TextResult {
            title: "Lens text".into(),
            image: Some(self.image.clone()),
            text: self.state.text(),
            copied: false,
        };
        crate::text_window::open(result, cx);
    }

    /// A small Copy pill that says "Copied" for a moment after a click.
    fn copy_pill(
        &self,
        key: impl Into<SharedString>,
        value: String,
        what: &'static str,
        kind: Pill,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let key: SharedString = key.into();
        let copied = self.is_copied(&key);
        let id = SharedString::from(format!("lens-copy-{key}"));
        widgets::pill_lead(
            id,
            copy_glyph(copied, &key),
            if copied { "Copied" } else { "Copy" },
            kind,
            true,
            Ok(()),
            cx.listener(move |this, _, _, cx| this.copy(value.clone(), what, key.clone(), cx)),
            cx,
        )
    }

    // ── The stage ──────────────────────────────────────────────────────────────────────────────

    /// The image in its frame, fitted into `(w, h)`, with the text lines and object boxes over it.
    fn stage(&self, w: f32, h: f32, cx: &mut Context<Self>) -> AnyElement {
        let (iw, ih) = (self.image.width().max(1) as f32, self.image.height().max(1) as f32);
        // Never blown up past 2×: a small crop stays sharp enough to read.
        let scale = ((w - 2. * FRAME_P) / iw).min((h - 2. * FRAME_P) / ih).clamp(0.01, 2.0);
        let (dw, dh) = (iw * scale, ih * scale);
        let (primary, on_primary) = (cx.theme().primary, cx.theme().primary_foreground);
        let info = crate::theme::extra(cx).info;
        let still = cx.reduce_motion();
        let image_r = px(IMAGE_R);

        let mut picture = div().relative().w(px(dw)).h(px(dh)).flex_none();
        if let Some(preview) = self.preview.clone() {
            picture = picture.child(img(preview).size_full().rounded(image_r).object_fit(gpui::ObjectFit::Fill));
        }

        // Where the text was read: a faint box per line, appearing top to bottom.
        if let Slot::Ready(result) = &self.state.text {
            for (i, line) in result.lines.iter().enumerate() {
                let r = line.rect;
                let delay = ((r.y as f32 / ih).clamp(0., 1.) * LINES_WAVE_MS) as u64;
                // Faint at rest, so the picture stays readable; outlined while the Text card is under the pointer.
                let el = div()
                    .absolute()
                    .left(px(r.x as f32 * scale - 2.))
                    .top(px(r.y as f32 * scale - 1.))
                    .w(px(r.width as f32 * scale + 4.))
                    .h(px(r.height as f32 * scale + 2.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(info.opacity(if self.text_hovered { 0.6 } else { 0. }))
                    .bg(info.opacity(if self.text_hovered { 0.16 } else { 0.07 }));
                picture = picture.child(fade_in(el, ("lens-line", i), delay, 260));
            }
        }

        // The work in progress: a band of light crosses the picture. It fades out once everything has answered.
        let working = !still && (!self.state.finished || self.finished_at.is_some_and(|at| at.elapsed() < ms(motion::SLOW + 50)));
        if working {
            let sweep = div().absolute().inset_0().child(Self::sweep(dw, dh));
            picture = picture.child(if self.state.finished { fade_out(sweep, "lens-scan-out") } else { sweep.into_any_element() });
        }

        // The objects. A selected one is spotlit: the rest of the picture dims around its box.
        if let Slot::Ready(objects) = &self.state.objects {
            if let Some(i) = self.state.selected
                && let Some([bx, by, bw, bh]) = objects.get(i).and_then(|o| o.bbox)
            {
                let (l, t, r, b) = (bx * dw, by * dh, ((bx + bw) * dw).min(dw), ((by + bh) * dh).min(dh));
                let shade = gpui::black().opacity(0.55);
                let part =
                    |x: f32, y: f32, w: f32, h: f32| div().absolute().left(px(x)).top(px(y)).w(px(w.max(0.))).h(px(h.max(0.))).bg(shade);
                let spot = div()
                    .absolute()
                    .inset_0()
                    .child(part(0., 0., dw, t).rounded_t(image_r))
                    .child(part(0., b, dw, dh - b).rounded_b(image_r))
                    .child(part(0., t, l, b - t))
                    .child(part(r, t, dw - r, b - t));
                picture = picture.child(fade_in(spot, ("lens-spot", i), 0, motion::BASE));
            }
            for (i, object) in objects.iter().enumerate() {
                let Some([bx, by, bw, bh]) = object.bbox else { continue };
                let selected = self.state.selected == Some(i);
                let lit = selected || self.hovered == Some(i);
                let color = if selected { primary } else { gpui::white().opacity(if lit { 1. } else { 0.75 }) };
                let mut boxed = div()
                    .id(("lens-object-box", i))
                    .absolute()
                    .left(px(bx * dw - 1.))
                    .top(px(by * dh - 1.))
                    .w(px(bw * dw + 2.))
                    .h(px(bh * dh + 2.))
                    // A dark hairline outside the coloured edge, so a box holds on a white picture too.
                    .rounded(px(9.))
                    .border_1()
                    .border_color(gpui::black().opacity(if lit { 0.45 } else { 0.3 }))
                    .cursor_pointer()
                    // A halo round the selected box: rings, since a shadow under a see-through box would tint the object.
                    .when(selected, |d| {
                        let ring = |out: f32, alpha: f32| {
                            div()
                                .absolute()
                                .top(px(-out))
                                .left(px(-out))
                                .right(px(-out))
                                .bottom(px(-out))
                                .rounded(px(9. + out))
                                .border_2()
                                .border_color(primary.opacity(alpha))
                        };
                        d.child(ring(4., 0.35)).child(ring(8., 0.14))
                    })
                    .child(
                        div()
                            .size_full()
                            .rounded(radius::SM)
                            .border_2()
                            .border_color(color)
                            .when(lit && !selected, |d| d.bg(gpui::white().opacity(0.08))),
                    )
                    .on_hover(cx.listener(move |this, on: &bool, _, cx| this.hover_object(i, *on, cx)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.toggle_object(i);
                        cx.notify();
                    }));
                if selected {
                    let tag = div()
                        .absolute()
                        .top(px(-30.))
                        .left(px(-1.))
                        .h(px(22.))
                        .px(space::S2)
                        .flex()
                        .items_center()
                        .rounded(radius::PILL)
                        .bg(primary)
                        .text_color(on_primary)
                        .text_size(text::CAPTION)
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .shadow(vec![shadow(0.25, 2., 8., 0.)])
                        .child(object.label.clone());
                    boxed = boxed.child(fade_in(tag, ("lens-object-tag", i), 0, motion::BASE));
                }
                picture = picture.child(fade_in(boxed, ("lens-object-in", i), stagger(i), motion::SLOW));
            }
        }

        // The picture's own edge, over everything drawn on it.
        picture = picture.child(div().absolute().inset_0().rounded(image_r).border_1().border_color(picture_edge(cx)));

        let frame = raised(div().relative().flex_none().p(px(FRAME_P)).rounded(px(FRAME_R)), cx).child(picture);
        rise(frame, "lens-stage-in", 0, 450)
    }

    /// The band of light that crosses a `w` × `h` picture, left to right, again and again.
    fn sweep(w: f32, h: f32) -> gpui::AnimationElement<Div> {
        let band = (w * 0.35).clamp(48., 320.);
        let (clear, lit) = (gpui::white().opacity(0.), gpui::white().opacity(0.16));
        let half = |from: Hsla, to: Hsla| {
            div().w(px(band)).h_full().bg(linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.)))
        };
        let light = div()
            .absolute()
            .top_0()
            .h_full()
            .flex()
            .child(half(clear, lit))
            .child(div().w(px(1.)).h_full().bg(gpui::white().opacity(0.4)))
            .child(half(lit, clear))
            .with_animation("lens-scan", Animation::new(ms(SCAN_MS)).repeat().with_easing(ease_in_out), move |el, d| {
                el.left(px(-2. * band + d * (w + 2. * band)))
            });
        div().absolute().left_0().top_0().w(px(w)).h(px(h)).rounded(px(IMAGE_R)).overflow_hidden().child(light).with_animation(
            "lens-scan-in",
            Animation::new(ms(600)),
            |el, d| el.opacity(d),
        )
    }

    /// The chip over the stage that says Lens is at work, and how far along: "Looking at the image… 2 of 5". It says
    /// "Done" once everything has answered, then fades.
    fn status_chip(&self, cx: &App) -> Option<AnyElement> {
        if self.finished_at.is_some_and(|at| at.elapsed() >= ms(STATUS_LINGER_MS)) {
            return None;
        }
        let t = cx.theme();
        let x = crate::theme::extra(cx);
        let (done, asked) = self.state.progress();
        let glass = if t.is_dark() { gpui::black().opacity(0.55) } else { gpui::white().opacity(0.82) };
        let mut chip = div()
            .flex()
            .items_center()
            .gap(space::S2)
            .h(px(32.))
            .pl(px(10.))
            .pr(px(14.))
            .rounded(radius::PILL)
            .bg(glass)
            .border_1()
            .border_color(x.ring)
            .shadow(vec![shadow(0.25, 8., 24., -8.)])
            .text_size(text::SMALL)
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap();
        chip = if self.state.finished {
            chip.child(div().flex().text_color(x.success).child(copy_glyph(true, "status"))).child(self.state.status())
        } else {
            chip.child(orb("lens-status-orb", 14., t.foreground.opacity(0.85)))
                .child(self.state.status())
                .child(div().text_color(t.muted_foreground).child(format!("{done} of {asked}")))
        };
        let chip: AnyElement = if self.state.finished {
            chip.with_animations(
                "lens-status-out",
                vec![Animation::new(ms(STATUS_LINGER_MS - motion::SLOW - 50)), Animation::new(ms(motion::SLOW))],
                |el, step, d| el.opacity(if step == 0 { 1. } else { 1. - d }),
            )
            .into_any_element()
        } else {
            chip.into_any_element()
        };
        Some(
            div()
                .absolute()
                .top(space::S5)
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(rise(div().child(chip), "lens-status-in", 250, motion::SLOW))
                .into_any_element(),
        )
    }

    /// The line under the titlebar that fills as the sections answer, then fades.
    fn progress_line(&self, cx: &App) -> Option<AnyElement> {
        if self.finished_at.is_some_and(|at| at.elapsed() >= ms(PROGRESS_LINGER_MS)) {
            return None;
        }
        let (done, asked) = self.state.progress();
        let asked = asked.max(1) as f32;
        let (from, to) = (done.saturating_sub(1) as f32 / asked, done as f32 / asked);
        let primary = cx.theme().primary;
        let fill = div()
            .h_full()
            .rounded_r(radius::PILL)
            .bg(linear_gradient(90., linear_color_stop(primary.opacity(0.2), 0.), linear_color_stop(primary, 1.)))
            .shadow(vec![BoxShadow {
                color: primary.opacity(0.6),
                offset: point(px(0.), px(0.)),
                blur_radius: px(8.),
                spread_radius: px(0.),
                inset: false,
            }])
            .with_animation(("lens-progress", done), Animation::new(ms(400)).with_easing(ease_out_quint()), move |el, d| {
                el.w(relative(from + (to - from) * d))
            });
        let track = div().absolute().top_0().left_0().right_0().h(px(2.)).child(fill);
        Some(if self.state.finished {
            track
                .with_animations("lens-progress-out", vec![Animation::new(ms(400)), Animation::new(ms(motion::SLOW))], |el, step, d| {
                    el.opacity(if step == 0 { 1. } else { 1. - d })
                })
                .into_any_element()
        } else {
            track.into_any_element()
        })
    }

    // ── The findings ───────────────────────────────────────────────────────────────────────────

    /// A section's well while it waits, fails, or has nothing: the phase name and what to draw.
    fn waiting<T>(slot: &Slot<T>, key: &'static str, bars: &[(f32, f32)], cx: &App) -> Option<(&'static str, AnyElement)> {
        match slot {
            Slot::Pending => Some(("wait", skeleton(key, bars, cx))),
            Slot::Failed(m) => Some(("failed", widgets::muted(m.clone(), cx).line_height(relative(1.45)).into_any_element())),
            Slot::Hidden => Some(("hidden", div().into_any_element())),
            Slot::Ready(_) => None,
        }
    }

    fn search_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut engines: Vec<SearchEngine> = vec![self.default_engine];
        engines.extend(SearchEngine::ALL.into_iter().filter(|e| *e != self.default_engine));
        let t = cx.theme();
        let (muted, fg, primary, on_primary) = (t.muted_foreground, t.foreground, t.primary, t.primary_foreground);
        let ring = crate::theme::extra(cx).ring;
        let mut others = div().flex().flex_wrap().gap(space::S2);
        let mut first = None;
        for (i, engine) in engines.into_iter().enumerate() {
            let busy = self.searching == Some(engine);
            // One search at a time: the others wait, and say so.
            let enabled = match self.searching {
                Some(other) if other != engine => Err(SharedString::from(format!("Waiting for {}", other.label()))),
                _ => Ok(()),
            };
            let id = SharedString::from(format!("lens-engine-{}", engine.id()));
            let on_click = cx.listener(move |this, _, _, cx| this.search(engine, cx));
            if i == 0 {
                let lead = if busy {
                    orb("lens-engine-orb", 16., on_primary)
                } else {
                    Icon::new(IconName::ScanSearch).size(icon::MD).into_any_element()
                };
                let label = if busy { format!("Searching {}…", engine.label()) } else { format!("Search {}", engine.label()) };
                first = Some(
                    widgets::pill_lead(id, lead, label, Pill::Primary, false, enabled, on_click, cx)
                        .w_full()
                        .h(px(40.))
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(lerp_color(primary, gpui::white(), 0.14), 0.),
                            linear_color_stop(primary, 1.),
                        ))
                        .shadow(vec![
                            inset_shadow(gpui::white().opacity(0.3), 1., 0.),
                            BoxShadow {
                                color: primary.opacity(0.35),
                                offset: point(px(0.), px(6.)),
                                blur_radius: px(20.),
                                spread_radius: px(-6.),
                                inset: false,
                            },
                        ]),
                );
            } else {
                let chip = if busy {
                    widgets::pill_lead(id, orb(("lens-engine-orb", i), 12., fg), engine.label(), Pill::Default, true, enabled, on_click, cx)
                } else {
                    widgets::pill_with(id, engine.label(), Pill::Default, true, enabled, on_click, cx)
                };
                others = others.child(chip.flex_grow(1.).flex_basis(relative(0.3)).border_color(ring).bg(fg.opacity(0.04)));
            }
        }
        // Read now, not when the window opened: a search reads the setting when it starts, and the note has to match.
        let upload = cx.global::<UiState>().services.app.settings().lens.upload;
        let note = match upload {
            SearchUpload::Direct => "TinEye gets a link to this image on your image host. The other sites are sent the image itself.",
            SearchUpload::ViaDestination => "Uploads this image to your image host, then opens the site you pick with its link.",
        };
        let body = div().flex().flex_col().gap(space::S3).children(first).child(others).into_any_element();
        let foot = div().px(px(6.)).text_size(text::CAPTION).text_color(muted).line_height(relative(1.45)).child(note).into_any_element();
        let head = Head {
            key: "search",
            glyph: IconName::Globe,
            title: "Search the web",
            meta: None,
            busy: self.searching.is_some(),
            phase: "ready",
            order: 0,
        };
        card(head, body, Some(foot), cx)
    }

    fn text_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut meta = None;
        let mut foot = None;
        let (phase, body) = match Self::waiting(&self.state.text, "text", &[(1., 10.), (0.86, 10.), (0.62, 10.)], cx) {
            Some(w) => w,
            None => {
                let text = self.state.text();
                if text.trim().is_empty() {
                    ("empty", widgets::muted("No text in this image.", cx).into_any_element())
                } else {
                    let lines: Vec<&str> = text.lines().collect();
                    meta = Some(count(lines.len(), "line", "lines"));
                    let more = lines.len().saturating_sub(TEXT_LINES);
                    let shown = lines.iter().take(TEXT_LINES).copied().collect::<Vec<_>>().join("\n");
                    let (t2, t3, t4) = (text.clone(), text.clone(), text.clone());
                    let copy = self.copy_pill("text", text.clone(), "the text", Pill::Default, cx);
                    // Plain ghost links, like the actions on each found value, so all four fit on one line.
                    let tool = |id: &'static str, label: &'static str, on: TextAction| {
                        widgets::pill(id, label, Pill::Ghost, true, cx.listener(move |this, _, _, cx| on(this, cx)), cx)
                    };
                    foot = Some(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(space::S1)
                            .child(copy)
                            .child(tool(
                                "lens-text-search",
                                "Search",
                                Box::new(move |this, cx| this.text_search(t2.clone(), TextEngine::Web, cx)),
                            ))
                            .child(tool(
                                "lens-text-translate",
                                "Translate",
                                Box::new(move |this, cx| this.text_search(t3.clone(), TextEngine::Translate, cx)),
                            ))
                            .child(tool(
                                "lens-text-wikipedia",
                                "Wikipedia",
                                Box::new(move |this, cx| this.text_search(t4.clone(), TextEngine::Wikipedia, cx)),
                            ))
                            .into_any_element(),
                    );
                    let body = div()
                        .flex()
                        .flex_col()
                        .gap(space::S2)
                        .child(div().text_size(text::SMALL).line_height(relative(1.6)).whitespace_normal().child(shown))
                        // The rest of the text is a click away, in the text window.
                        .when(more > 0, |d| {
                            d.child(
                                widgets::pill(
                                    "lens-text-window",
                                    format!("Show all {} lines", lines.len()),
                                    Pill::Ghost,
                                    true,
                                    cx.listener(|this, _, _, cx| this.open_text_window(cx)),
                                    cx,
                                )
                                .self_start()
                                .ml(-space::S3)
                                .text_color(muted),
                            )
                        });
                    ("ready", body.into_any_element())
                }
            }
        };
        let head =
            Head { key: "text", glyph: IconName::ScanText, title: "Text", meta, busy: self.state.text.is_pending(), phase, order: 1 };
        card(head, body, foot, cx)
    }

    /// One found value: what kind it is, the value, and what can be done with it.
    fn finding_row(kind: &'static str, value: String, actions: Div, cx: &App) -> Div {
        let t = cx.theme();
        let wash = crate::theme::extra(cx).wash;
        div()
            .flex()
            .items_center()
            .gap(space::S3)
            .min_h(px(38.))
            .pl(space::S2)
            .rounded(px(10.))
            .hover(move |s| s.bg(wash))
            .child(div().w(px(64.)).flex_none().whitespace_nowrap().text_size(text::CAPTION).text_color(t.muted_foreground).child(kind))
            .child(div().flex_1().min_w_0().truncate().text_size(text::SMALL).child(value))
            .child(actions.flex_none())
    }

    fn entities_section(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.state.entities.is_empty() {
            return None;
        }
        let mut list = div().flex().flex_col().mx(-space::S2).my(-space::S1);
        for (i, entity) in self.state.entities.iter().enumerate() {
            let value = entity.normalized.clone();
            let mut actions = div().flex().gap(space::S1);
            match present::entity_action(entity) {
                Some(EntityAction::Open { label, url }) => {
                    actions = actions.child(widgets::pill(
                        SharedString::from(format!("lens-entity-open-{i}")),
                        label,
                        Pill::Ghost,
                        true,
                        cx.listener(move |this, _, _, cx| {
                            this.open_url(&url, cx);
                        }),
                        cx,
                    ));
                }
                Some(EntityAction::Search) => {
                    let q = value.clone();
                    actions = actions.child(widgets::pill(
                        SharedString::from(format!("lens-entity-search-{i}")),
                        "Search",
                        Pill::Ghost,
                        true,
                        cx.listener(move |this, _, _, cx| this.text_search(q.clone(), TextEngine::Web, cx)),
                        cx,
                    ));
                }
                None => {}
            }
            let label = present::entity_label(entity.kind);
            actions = actions.child(self.copy_pill(format!("entity-{i}"), value.clone(), label, Pill::Ghost, cx));
            list = list.child(rise(Self::finding_row(label, value, actions, cx), ("lens-entity-in", i), stagger(i), motion::SLOW));
        }
        let n = self.state.entities.len();
        let head = Head {
            key: "entities",
            glyph: IconName::Tag,
            title: "Found in the text",
            meta: Some(n.to_string()),
            busy: false,
            phase: "ready",
            order: 2,
        };
        Some(card(head, list.into_any_element(), None, cx))
    }

    fn codes_section(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (phase, body, n): (&'static str, AnyElement, Option<usize>) = match &self.state.codes {
            Slot::Ready(codes) if !codes.is_empty() => {
                let mut list = div().flex().flex_col().mx(-space::S2).my(-space::S1);
                for (i, code) in codes.iter().enumerate() {
                    let url = code.clone();
                    let is_link = present::is_web_link(code);
                    let mut actions = div().flex().gap(space::S1);
                    if is_link {
                        actions = actions.child(widgets::pill(
                            SharedString::from(format!("lens-code-open-{i}")),
                            "Open",
                            Pill::Ghost,
                            true,
                            cx.listener(move |this, _, _, cx| {
                                this.open_url(&url, cx);
                            }),
                            cx,
                        ));
                    }
                    actions = actions.child(self.copy_pill(format!("code-{i}"), code.clone(), "the code", Pill::Ghost, cx));
                    let kind = if is_link { "Link" } else { "Code" };
                    list =
                        list.child(rise(Self::finding_row(kind, code.clone(), actions, cx), ("lens-code-in", i), stagger(i), motion::SLOW));
                }
                ("ready", list.into_any_element(), Some(codes.len()))
            }
            Slot::Failed(m) => ("failed", widgets::muted(m.clone(), cx).into_any_element(), None),
            // No codes is the common case: the section only shows when there is something in it.
            _ => return None,
        };
        let head = Head {
            key: "codes",
            glyph: IconName::QrCode,
            title: "QR codes and barcodes",
            meta: n.map(|n| n.to_string()),
            busy: false,
            phase,
            order: 3,
        };
        Some(card(head, body, None, cx))
    }

    fn objects_section(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if matches!(self.state.objects, Slot::Hidden) {
            return None;
        }
        let mut meta = None;
        let mut foot = None;
        let (phase, body) = match Self::waiting(&self.state.objects, "objects", &[(0.3, 28.), (0.42, 28.)], cx) {
            Some(w) => w,
            None => match &self.state.objects {
                Slot::Ready(objects) if !objects.is_empty() => {
                    meta = Some(objects.len().to_string());
                    let mut row = div().flex().flex_wrap().gap(space::S2);
                    for (i, object) in objects.iter().enumerate() {
                        let kind = if self.state.selected == Some(i) { Pill::Primary } else { Pill::Default };
                        let chip = widgets::pill(
                            SharedString::from(format!("lens-object-{i}")),
                            present::object_label(object),
                            kind,
                            true,
                            cx.listener(move |this, _, _, cx| {
                                this.state.toggle_object(i);
                                cx.notify();
                            }),
                            cx,
                        )
                        .on_hover(cx.listener(move |this, on: &bool, _, cx| this.hover_object(i, *on, cx)));
                        row = row.child(rise(chip, ("lens-object-chip", i), stagger(i), motion::SLOW));
                    }
                    if let Some(object) = self.state.selected_object() {
                        foot = Some(
                            div()
                                .flex()
                                .child(widgets::pill_lead(
                                    "lens-object-again",
                                    Icon::new(IconName::Focus).size(icon::SM),
                                    format!("Lens the {}", object.label),
                                    Pill::Default,
                                    true,
                                    Ok(()),
                                    cx.listener(|this, _, _, cx| this.lens_selected(cx)),
                                    cx,
                                ))
                                .into_any_element(),
                        );
                    }
                    ("ready", row.into_any_element())
                }
                _ => ("empty", widgets::muted("The analyzer named no objects.", cx).into_any_element()),
            },
        };
        let head =
            Head { key: "objects", glyph: IconName::Boxes, title: "Objects", meta, busy: self.state.objects.is_pending(), phase, order: 4 };
        Some(card(head, body, foot, cx))
    }

    fn palette_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut meta = None;
        let (phase, body) = match Self::waiting(&self.state.palette, "palette", &[(1., 44.), (0.7, 10.)], cx) {
            Some(w) => w,
            None => match &self.state.palette {
                Slot::Ready(swatches) if !swatches.is_empty() => {
                    meta = Some(swatches.len().to_string());
                    ("ready", self.palette_body(swatches, cx))
                }
                _ => ("empty", widgets::muted("The image is transparent, so it has no colours.", cx).into_any_element()),
            },
        };
        let head = Head {
            key: "palette",
            glyph: IconName::Palette,
            title: "Colours",
            meta,
            busy: self.state.palette.is_pending(),
            phase,
            order: 5,
        };
        card(head, body, None, cx)
    }

    /// The strip, each colour as wide as its share of the image and drawn in from the left, and a chip per colour.
    fn palette_body(&self, swatches: &[laqta_domain::lens::Swatch], cx: &mut Context<Self>) -> AnyElement {
        let wash = crate::theme::extra(cx).wash;
        let ring = crate::theme::extra(cx).ring;
        let inner = INNER_W;
        let total: f32 = swatches.iter().map(|s| s.share.max(0.)).sum::<f32>().max(f32::EPSILON);
        let mut strip = div().flex().h(px(48.)).w(px(inner)).overflow_hidden();
        let last = swatches.len() - 1;
        // Every band is at least as wide as the strip's corner, so a rare colour still shows and the end bands
        // still round; the rest of the width goes by share.
        const BAND_MIN: f32 = 12.;
        let spare = (inner - BAND_MIN * swatches.len() as f32).max(0.);
        for (i, swatch) in swatches.iter().enumerate() {
            let (fill, ink) = swatch_colors(swatch.color);
            let hex = present::hex(swatch.color);
            let width = BAND_MIN + swatch.share.max(0.) / total * spare;
            let copied = self.is_copied(&format!("swatch-{i}"));
            let band = div()
                .id(("lens-band", i))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(fill)
                .text_color(ink)
                .text_size(text::CAPTION)
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .map(|d| if i == last { d.flex_1() } else { d.flex_none().w(px(width)) })
                .when(i == 0, |d| d.rounded_l(px(10.)))
                .when(i == last, |d| d.rounded_r(px(10.)))
                .when(copied, |d| d.child(copy_glyph(true, &format!("band-{i}"))))
                .when(!copied && width >= 64., |d| d.child(present::share(swatch)))
                .on_click(cx.listener(move |this, _, _, cx| this.copy(hex.clone(), "the colour", format!("swatch-{i}").into(), cx)));
            strip = strip.child(band);
        }
        // A hairline and a glint round the strip, so a colour close to the well's still shows its edge.
        let strip =
            strip.relative().child(div().absolute().inset_0().rounded(px(10.)).border_1().border_color(ring).shadow(vec![inset_shadow(
                gpui::white().opacity(0.18),
                1.,
                0.,
            )]));
        let strip =
            strip.with_animation("lens-strip-in", Animation::new(ms(700)).with_easing(ease_out_quint()), move |el, d| el.w(px(inner * d)));
        let mut tiles = div().flex().flex_wrap().gap(space::S1).mx(-space::S2).mb(-space::S1);
        for (i, swatch) in swatches.iter().enumerate() {
            let (fill, ink) = swatch_colors(swatch.color);
            let hex = present::hex(swatch.color);
            let copied = hex.clone();
            let key = format!("swatch-{i}");
            let done = self.is_copied(&key);
            let tile = div()
                .id(SharedString::from(format!("lens-swatch-{i}")))
                .flex()
                .items_center()
                .gap(space::S2)
                .h(px(32.))
                .pl(px(5.))
                .pr(space::S3)
                .rounded(radius::PILL)
                .border_1()
                .border_color(gpui::transparent_black())
                .hover(move |s| s.bg(wash))
                .child(
                    div()
                        .size(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(radius::PILL)
                        .border_1()
                        .border_color(ring)
                        .bg(fill)
                        .text_color(ink)
                        .shadow(vec![inset_shadow(gpui::white().opacity(0.25), 1., 0.), shadow(0.2, 1., 3., 0.)])
                        .when(done, |d| d.child(copy_glyph(true, &format!("tile-{i}")))),
                )
                .child(div().text_size(text::SMALL).font_weight(FontWeight::MEDIUM).child(hex));
            tiles = tiles.child(rise(
                widgets::clickable(
                    tile,
                    cx.listener(move |this, _, _, cx| this.copy(copied.clone(), "the colour", key.clone().into(), cx)),
                    cx,
                ),
                ("lens-swatch-in", i),
                250 + stagger(i).min(300),
                motion::SLOW,
            ));
        }
        div().flex().flex_col().gap(space::S3).child(strip).child(tiles).into_any_element()
    }

    fn similar_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut meta = None;
        let (phase, body) = match Self::waiting(&self.state.similar, "similar", &[(1., 72.)], cx) {
            Some(w) => w,
            None => match &self.state.similar {
                Slot::Ready(entries) if !entries.is_empty() => {
                    meta = Some(entries.len().to_string());
                    let x = crate::theme::extra(cx);
                    let edge = picture_edge(cx);
                    let gap = f32::from(space::S2);
                    let tile_w = ((INNER_W - 2. * gap) / 3.).floor();
                    let tile_h = (tile_w * 0.7).round();
                    let mut grid = div().flex().flex_wrap().gap(space::S2);
                    for (i, entry) in entries.iter().enumerate() {
                        let path = entry.path.clone();
                        // The shared card-thumbnail cache: a small decode, not the whole screenshot per tile.
                        let thumbnail = crate::thumbnails::get(&entry.path, cx);
                        let tile = div()
                            .id(SharedString::from(format!("lens-similar-{i}")))
                            .flex()
                            .flex_col()
                            .gap(space::S1)
                            .w(px(tile_w))
                            .rounded(px(12.))
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .h(px(tile_h))
                                    .rounded(px(10.))
                                    .bg(x.stage)
                                    .hover(|s| s.shadow(vec![shadow(0.3, 8., 20., -6.)]))
                                    .children(thumbnail.map(|t| img(t).size_full().rounded(px(10.)).object_fit(gpui::ObjectFit::Cover)))
                                    .child(div().absolute().inset_0().rounded(px(10.)).border_1().border_color(edge)),
                            )
                            .child(widgets::muted(present::likeness(entry.distance), cx).px(space::S1));
                        let tile = widgets::clickable(
                            tile,
                            move |_, _, cx| crate::tools_window::open(ToolKind::ImageViewer, vec![path.clone()], cx),
                            cx,
                        );
                        grid = grid.child(rise(tile, ("lens-similar-in", i), stagger(i), motion::SLOW));
                    }
                    ("ready", grid.into_any_element())
                }
                _ => ("empty", widgets::muted("Nothing like it in your history.", cx).into_any_element()),
            },
        };
        let head = Head {
            key: "similar",
            glyph: IconName::Images,
            title: "Similar captures",
            meta,
            busy: self.state.similar.is_pending(),
            phase,
            order: 6,
        };
        card(head, body, None, cx)
    }
}

/// The toast for a copy a search left on the image host after its Lens window closed: a click deletes it, or copies its
/// link when the host gives no deletion link.
fn hosted_toast(copy: HostedCopy) -> laqta_ports::Toast {
    use laqta_domain::workflow::{ToastClickAction, ToastOptions};
    let (body, url, click) = match copy.deletion_url {
        Some(delete) => ("Click to delete it.", delete, ToastClickAction::OpenUrl),
        None => ("Click to copy its link.", copy.url, ToastClickAction::CopyUrl),
    };
    laqta_ports::Toast {
        title: format!("A copy of the image is on {}", copy.host),
        body: body.to_owned(),
        image: None,
        path: None,
        url: Some(url),
        options: ToastOptions { duration_ms: 15_000, left_click: click, middle_click: ToastClickAction::None, ..ToastOptions::default() },
    }
}

/// `el` fading out over the slow duration, from the moment it first draws with this id.
fn fade_out<E: Styled + IntoElement + 'static>(el: E, id: &'static str) -> AnyElement {
    el.with_animation(id, Animation::new(ms(motion::SLOW)).with_easing(ease_out_quint()), |el, d| el.opacity(1. - d)).into_any_element()
}

impl Render for LensWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let stage_bg = crate::theme::extra(cx).stage;
        let dots = cx.theme().foreground.opacity(if cx.theme().is_dark() { 0.26 } else { 0.28 });
        let vp = window.viewport_size();
        let title_h = crate::chrome::title_bar_height(window);
        // The footer is one pill tall plus its padding.
        let stage_w = (f32::from(vp.width) - SIDE_W - 2. * STAGE_PAD).max(120.);
        let stage_h = (f32::from(vp.height) - title_h - 64. - 2. * STAGE_PAD).max(120.);
        let stage = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(stage_bg)
            .child(dot_grid(dots))
            .border_r_1()
            .border_color(border)
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .child(self.stage(stage_w, stage_h, cx))
            .children(self.status_chip(cx));

        let mut side = div().flex().flex_col().gap(space::S4).p(px(SIDE_PAD)).pb(space::S8);
        let text_card = div()
            .id("lens-text-card")
            .on_hover(cx.listener(|this, on: &bool, _, cx| {
                if this.text_hovered != *on {
                    this.text_hovered = *on;
                    cx.notify();
                }
            }))
            .child(self.text_section(cx));
        side = side.child(self.search_section(cx)).child(text_card);
        side = side.children(self.entities_section(cx)).children(self.codes_section(cx)).children(self.objects_section(cx));
        side = side.child(self.palette_section(cx)).child(self.similar_section(cx));
        let sidebar = div().id("lens-side").w(px(SIDE_W)).flex_none().h_full().overflow_y_scrollbar().child(side);

        let body = div().relative().flex_1().min_h_0().flex().flex_row().child(stage).child(sidebar).children(self.progress_line(cx));

        let summary = self.state.summary();
        let note: Option<SharedString> = self.notice.clone().map(Into::into);
        let mut actions = Vec::new();
        if !summary.is_empty() {
            let label = if self.is_copied("all") { "Copied" } else { "Copy all" };
            actions.push(widgets::FooterAction::new(
                "lens-copy-all",
                label,
                Pill::Primary,
                cx.listener(move |this, _, _, cx| this.copy(summary.clone(), "everything", "all".into(), cx)),
            ));
        }
        // Every search through the image host leaves its own public copy, so each one keeps its way out.
        let (deletable, linked): (Vec<&HostedCopy>, Vec<&HostedCopy>) = self.hosted.iter().partition(|copy| copy.deletion_url.is_some());
        if !linked.is_empty() {
            let links = linked.iter().map(|copy| copy.url.as_str()).collect::<Vec<_>>().join("\n");
            actions.insert(
                0,
                widgets::FooterAction::new(
                    "lens-hosted-link",
                    present::copy_links_label(linked.len()),
                    Pill::Default,
                    cx.listener(move |this, _, _, cx| this.copy(links.clone(), "the link", "link".into(), cx)),
                ),
            );
        }
        if !deletable.is_empty() {
            let pages: Vec<String> = deletable.iter().filter_map(|copy| copy.deletion_url.clone()).collect();
            actions.insert(
                0,
                widgets::FooterAction::new(
                    "lens-hosted-delete",
                    present::delete_copies_label(pages.len()),
                    Pill::Default,
                    // The links stay after a click: the host's page still asks to confirm, and a page closed
                    // unconfirmed must leave a way back. A second click reopens them.
                    cx.listener(move |this, _, _, cx| {
                        for page in &pages {
                            this.open_url(page, cx);
                        }
                    }),
                ),
            );
        }
        let footer = widgets::footer(note, actions, cx).flex_none();

        widgets::tab_keys(crate::chrome::rounded(widgets::page(cx), window), &self.focus)
            .child(crate::chrome::TitleBar::new().title("Lens").flat())
            .child(body)
            .child(footer)
    }
}
