//! The recording bar: elapsed time, mute switches for the sound, pause/resume, stop, discard and settings, and
//! marks at the corners of the recorded area. Shown on `RecordingStarted`, closed on `RecordingStopped`/`RecordingFailed`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, IntoElement, ParentElement as _, Render, Styled as _, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, point, px, size,
};
use gpui_component::{ActiveTheme as _, Root};

use crate::assets::IconName;
use crate::presenters::monitor_placement::{Rect, Side, bar_outside, home_screen, recording_corners, window_rect};
use crate::theme::{radius, text};
use crate::widgets::{self, Pill};
use laqta_domain::geometry::{MonitorId, PhysRect};
use laqta_domain::record::{AudioSource, VideoCodec};
use laqta_ports::TaskEvent;

use crate::runtime::UiState;

#[derive(Default)]
pub(crate) struct RecordingWindows {
    bar: Option<AnyWindowHandle>,
    border: Vec<AnyWindowHandle>,
    countdown: Option<AnyWindowHandle>,
}

impl RecordingWindows {
    /// True when `window` is the bar, the border or the countdown.
    pub(crate) fn holds(&self, window: AnyWindowHandle) -> bool {
        self.bar == Some(window) || self.countdown == Some(window) || self.border.contains(&window)
    }
}

#[derive(Clone, Copy)]
struct Bar {
    elapsed: u32,
    paused: bool,
    /// The recorded area, and whether to draw the border around it.
    area: PhysRect,
    border: bool,
    /// Stop was pressed and the file is being written (a GIF takes a while).
    saving: bool,
    /// The scale the border was last placed at. It is placed from the bar's render, the first
    /// place the real (possibly fractional) scale is known, and again if that scale changes.
    border_scale: Option<f32>,
    /// The display scale the bar's position was worked out with, and how often it was reopened
    /// because the display it landed on has another one.
    placed_scale: f32,
    moves: u8,
    /// The bar is on another display than the area. Its scale says nothing about the area's then.
    elsewhere: bool,
    /// Show no bar where it would be in the video.
    hide_in_video: bool,
    /// The system keeps the recording windows out of the video. Asked once per recording: the answer
    /// may take a moment, and must not change under an open bar.
    excluded: bool,
    /// Where the bar was meant to open (not on Wayland), until its first render checked it.
    wanted_y: Option<gpui::Pixels>,
    /// What it records to: an animation names its format where a video says REC.
    codec: VideoCodec,
    /// Discard was pressed once, at this moment: a second press within [DISCARD_CONFIRM] throws the
    /// recording away.
    discard_armed: Option<std::time::Instant>,
    /// The microphone and the system sound: `None` where the recording has no such sound or cannot mute it, else
    /// whether it is muted. Each source the recording can mute gets a switch on the bar.
    microphone: Option<bool>,
    system_sound: Option<bool>,
}

impl Bar {
    /// The bar's width: room for its fixed controls, a mute switch per source and the settings button.
    fn width(&self) -> f32 {
        let switches = usize::from(self.microphone.is_some()) + usize::from(self.system_sound.is_some());
        BAR_SIZE.0 + ICON_SLOT * (switches + 1) as f32
    }
}

/// How long Discard waits for its confirming press, and how soon that press may come (a
/// double-click is not a confirmation).
const DISCARD_CONFIRM: std::time::Duration = std::time::Duration::from_secs(3);
const DISCARD_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(400);

struct Countdown {
    seconds: u32,
}

/// Whether a window's own scale places the recording windows. Only on X11: GPUI has one display for all
/// its monitors. Elsewhere the `Monitors` port says where each monitor is.
fn by_window_scale() -> bool {
    cfg!(target_os = "linux") && !is_wayland()
}

/// Whether windows are placed from the corner of their display, and not on the desktop.
fn from_display_corner() -> bool {
    cfg!(target_os = "macos") || is_wayland()
}

/// A screen a recording window can go on, in logical pixels.
#[derive(Clone, Copy)]
struct Site {
    display: gpui::DisplayId,
    whole: Rect,
    /// The part clear of a taskbar or the Dock.
    free: Rect,
    scale: f32,
}

impl Site {
    /// The place of `rect` when its window opens on this screen's display.
    fn at(&self, rect: Rect) -> Place {
        let (x, y) = if from_display_corner() { (self.whole.x, self.whole.y) } else { (0.0, 0.0) };
        Place::At(crate::placement::bounds(Rect { x: rect.x - x, y: rect.y - y, ..rect }))
    }
}

/// The recorded area among the screens, in logical pixels.
struct Stage {
    /// The area, cut to the screen it is on where the `Monitors` port places it.
    area: Rect,
    sites: Vec<Site>,
    /// The screen that holds the area, as an index in `sites`.
    home: usize,
}

impl Stage {
    fn home(&self) -> Site {
        self.sites[self.home]
    }
}

/// Where the area lies. `scale` is that of a window, for when the monitors cannot be read and on X11.
/// `None` when no screen holds it.
fn stage(area: PhysRect, scale: f32, cx: &App) -> Option<Stage> {
    use crate::placement::{display_of, layouts, rect};
    if !by_window_scale() {
        let layouts = layouts(cx);
        if let Some((id, area)) = window_rect(area, &layouts) {
            // One GPUI has no display for (just plugged in) cannot take a window.
            let sites: Vec<(&MonitorId, Site)> = layouts
                .iter()
                .filter_map(|layout| {
                    let display = display_of(&layout.monitor.id, cx)?;
                    let l = layout.logical;
                    let whole = Rect { x: l.x, y: l.y, w: l.width, h: l.height };
                    // GPUI has the right size of a display on Wayland only at whole scales. On macOS
                    // its displays all start at 0,0.
                    let free = if is_wayland() {
                        whole
                    } else {
                        let (bounds, visible) = (rect(display.bounds()), rect(display.visible_bounds()));
                        Rect { x: visible.x - bounds.x + whole.x, y: visible.y - bounds.y + whole.y, ..visible }
                    };
                    Some((&layout.monitor.id, Site { display: display.id(), whole, free, scale: layout.monitor.scale }))
                })
                .collect();
            let Some(home) = sites.iter().position(|(site, _)| **site == id) else {
                tracing::warn!(monitor = %id.0, "no display matches the recorded monitor, so its windows cannot be placed on it");
                return None;
            };
            return Some(Stage { area, sites: sites.into_iter().map(|(_, site)| site).collect(), home });
        }
        if is_wayland() {
            return None;
        }
    }
    let area = rect(logical(area, scale));
    let sites: Vec<Site> =
        cx.displays().iter().map(|d| Site { display: d.id(), whole: rect(d.bounds()), free: rect(d.visible_bounds()), scale }).collect();
    let whole: Vec<Rect> = sites.iter().map(|site| site.whole).collect();
    let home = home_screen(area, &whole)?;
    Some(Stage { area, sites, home })
}

/// Physical desktop pixels → logical pixels on a display with this scale.
fn logical(r: PhysRect, scale: f32) -> Bounds<gpui::Pixels> {
    Bounds {
        origin: point(px(r.x as f32 / scale), px(r.y as f32 / scale)),
        size: size(px(r.width as f32 / scale), px(r.height as f32 / scale)),
    }
}

/// Where a recording window goes.
#[derive(Clone, Copy)]
enum Place {
    /// The middle of the screen (the countdown).
    Center,
    /// Bottom middle of the screen, above the panel (the bar on Wayland).
    BottomCenter,
    /// Exact desktop bounds, in logical pixels.
    At(Bounds<gpui::Pixels>),
}

fn is_wayland() -> bool {
    cfg!(target_os = "linux")
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        && std::env::var_os("LAQTA_NO_LAYER_SHELL").is_none()
}

/// A layer-shell surface on Wayland, so the compositor neither places it nor lists it as a window;
/// elsewhere a popup at the given bounds. On the display `display` (a layer surface's margins are
/// relative to its output).
fn popup_on(place: Place, size: gpui::Size<gpui::Pixels>, display: Option<gpui::DisplayId>, cx: &App) -> WindowOptions {
    let (bounds, kind, display) = if is_wayland() {
        (Bounds { origin: point(px(0.), px(0.)), size }, layer_kind(place), display)
    } else {
        let bounds = x11_bounds(place, size, cx);
        // Without its display GPUI checks the bounds against the primary one and, when they are
        // off it, opens the window there at a default size.
        let display = display.or_else(|| crate::placement::display_at(cx, bounds).map(|d| d.id()));
        (bounds, WindowKind::PopUp, display)
    };
    WindowOptions {
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        focus: false,
        kind,
        display_id: display,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("laqta-recording".into()),
        ..Default::default()
    }
}

fn x11_bounds(place: Place, size: gpui::Size<gpui::Pixels>, cx: &App) -> Bounds<gpui::Pixels> {
    let screen = crate::placement::main_display(cx).map(|d| d.bounds()).unwrap_or_default();
    match place {
        Place::At(b) => b,
        Place::Center => Bounds {
            origin: point(
                screen.origin.x + (screen.size.width - size.width) / 2.0,
                screen.origin.y + (screen.size.height - size.height) / 2.0,
            ),
            size,
        },
        Place::BottomCenter => Bounds {
            origin: point(
                screen.origin.x + (screen.size.width - size.width) / 2.0,
                screen.origin.y + screen.size.height - size.height - px(BAR_MARGIN),
            ),
            size,
        },
    }
}

#[cfg(target_os = "linux")]
fn layer_kind(place: Place) -> WindowKind {
    use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
    let (anchor, margin) = match place {
        Place::Center => (Anchor::empty(), None),
        Place::BottomCenter => (Anchor::BOTTOM, Some((px(0.), px(0.), px(BAR_MARGIN), px(0.)))),
        Place::At(b) => (Anchor::TOP | Anchor::LEFT, Some((b.origin.y, px(0.), px(0.), b.origin.x))),
    };
    // Exact placement measures from the screen edge, not from the panels.
    let exclusive_zone = matches!(place, Place::At(_)).then(|| px(-1.));
    WindowKind::LayerShell(LayerShellOptions {
        // The surface's purpose: KWin would otherwise zoom it in like a normal window.
        namespace: "utility".into(),
        layer: Layer::Overlay,
        anchor,
        exclusive_zone,
        margin,
        keyboard_interactivity: KeyboardInteractivity::None,
        ..Default::default()
    })
}

#[cfg(not(target_os = "linux"))]
fn layer_kind(_: Place) -> WindowKind {
    WindowKind::PopUp
}

/// Space between the bar and the screen bottom or the area.
const BAR_MARGIN: f32 = 48.0;
/// The bar without its icon buttons: room for "Paused", a ten-hour clock, Resume, Stop and Discard.
const BAR_SIZE: (f32, f32) = (380.0, 44.0);
/// One icon button on the bar and the gap before it.
const ICON_SLOT: f32 = 34.0;
const ICON_BUTTON: f32 = 28.0;
/// What the window frame adds on each side of the bar on a Wayland compositor without server-side
/// decorations (gpui-component's `SHADOW_SIZE`). Known only once the bar has been drawn.
const WAYLAND_FRAME: f32 = 20.0;

fn close_all(cx: &mut App) {
    let w = std::mem::take(&mut cx.global_mut::<UiState>().recording);
    for h in w.bar.into_iter().chain(w.border).chain(w.countdown) {
        let _ = h.update(cx, |_, window, _| window.remove_window());
    }
}

/// Closes the recording windows when no recording runs, after task events were skipped.
pub(crate) fn resync(cx: &mut App) {
    if !cx.global::<UiState>().services.app.is_recording() {
        close_all(cx);
    }
}

pub(crate) fn on_event(event: &TaskEvent, cx: &mut App) {
    match event {
        TaskEvent::RecordingCountdown { seconds_left, area, .. } => countdown(*seconds_left, *area, cx),
        TaskEvent::RecordingStarted { area, show_border, hide_bar_in_video, codec, .. } => {
            start(*area, *show_border, *hide_bar_in_video, *codec, cx)
        }
        TaskEvent::RecordingFinishing { .. } => update(cx, |b| b.saving = true),
        TaskEvent::RecordingTick { elapsed_secs, .. } => update(cx, |b| b.elapsed = *elapsed_secs),
        TaskEvent::RecordingPaused { .. } => update(cx, |b| b.paused = true),
        TaskEvent::RecordingResumed { .. } => update(cx, |b| b.paused = false),
        TaskEvent::RecordingSound { sources, muted, .. } => sound(sources, muted, cx),
        TaskEvent::RecordingStopped { .. } | TaskEvent::RecordingFailed { .. } => close_all(cx),
        _ => {}
    }
}

fn countdown(seconds: u32, area: PhysRect, cx: &mut App) {
    if let Some(h) = cx.global::<UiState>().recording.countdown {
        let ok = h
            .update(cx, |root, _, cx| {
                if let Ok(view) = root.downcast::<Countdown>() {
                    view.update(cx, |c, cx| {
                        c.seconds = seconds;
                        cx.notify();
                    });
                }
            })
            .is_ok();
        if ok {
            return;
        }
    }
    // Centred on the area about to be recorded, and wholly on that area's monitor.
    let side = size(px(160.), px(160.));
    let (w, h) = (f32::from(side.width), f32::from(side.height));
    let centred = |a: Rect| Rect { x: a.x + (a.w - w) / 2.0, y: a.y + (a.h - h) / 2.0, w, h };
    let scale = open_scale(cx);
    let (place, display) = match stage(area, scale, cx) {
        Some(stage) => {
            let (at, home) = (centred(stage.area), stage.home());
            let x = at.x.min(home.whole.right() - w).max(home.whole.x);
            let y = at.y.min(home.whole.bottom() - h).max(home.whole.y);
            (home.at(Rect { x, y, ..at }), Some(home.display))
        }
        None if is_wayland() => (Place::Center, None),
        None => (Place::At(crate::placement::bounds(centred(crate::placement::rect(logical(area, scale))))), None),
    };
    if let Ok(handle) = crate::popup::open(popup_on(place, side, display, cx), cx, |window, cx| {
        exclude_from_capture(window, cx);
        // The view itself, as a toast is: a Root would draw a window frame (a square border and
        // shadow) around the round countdown on a Wayland compositor.
        cx.new(|_| Countdown { seconds })
    }) {
        cx.global_mut::<UiState>().recording.countdown = Some(handle.into());
    }
}

/// The recording's sound changed: a switch was pressed, or the encoder started and says what it can mute. A new
/// switch makes the bar wider, so it opens again at its new size.
fn sound(sources: &[AudioSource], muted: &[AudioSource], cx: &mut App) {
    let state = |source| sources.contains(&source).then(|| muted.contains(&source));
    let (microphone, system_sound) = (state(AudioSource::Microphone), state(AudioSource::System));
    let Some(bar) = current_bar(cx) else { return };
    let resized = bar.microphone.is_some() != microphone.is_some() || bar.system_sound.is_some() != system_sound.is_some();
    if resized {
        open_bar(Bar { microphone, system_sound, ..bar }, cx);
    } else {
        update(cx, |b| (b.microphone, b.system_sound) = (microphone, system_sound));
    }
}

fn update(cx: &mut App, f: impl FnOnce(&mut Bar)) {
    let Some(h) = cx.global::<UiState>().recording.bar else { return };
    let _ = h.update(cx, |root, _, cx| {
        if let Ok(root) = root.downcast::<Root>()
            && let Ok(view) = root.read(cx).view().clone().downcast::<Bar>()
        {
            view.update(cx, |b, cx| {
                f(b);
                cx.notify();
            });
        }
    });
}

/// The open bar's state, if a bar is open.
fn current_bar(cx: &mut App) -> Option<Bar> {
    let h = cx.global::<UiState>().recording.bar?;
    h.update(cx, |root, _, cx| {
        let root = root.downcast::<Root>().ok()?;
        let view = root.read(cx).view().clone().downcast::<Bar>().ok()?;
        Some(*view.read(cx))
    })
    .ok()
    .flatten()
}

/// The scale of a window that is already open. For X11, where every window has the same one, and for a pin
/// whose monitor is not known.
pub(crate) fn open_scale(cx: &mut App) -> f32 {
    cx.windows().into_iter().find_map(|w| w.update(cx, |_, window, _| window.scale_factor()).ok()).unwrap_or(1.0)
}

/// `border` and `hide_in_video` are the started task's own settings (a workflow can override the defaults).
fn start(area: PhysRect, border: bool, hide_in_video: bool, codec: VideoCodec, cx: &mut App) {
    // A second start for the same recording (its area was clipped to one monitor) replaces the bar
    // and border, so every window this recording opened is closed first. Its clock and pause carry over.
    let (elapsed, paused) = current_bar(cx).map_or((0, false), |b| (b.elapsed, b.paused));
    close_all(cx);
    let scale = open_scale(cx);
    let bar = Bar {
        elapsed,
        paused,
        area,
        border,
        saving: false,
        border_scale: None,
        placed_scale: scale,
        moves: 0,
        elsewhere: false,
        hide_in_video,
        excluded: (cx.global::<UiState>().services.excludes_from_capture)(),
        wanted_y: None,
        codec,
        discard_armed: None,
        microphone: None,
        system_sound: None,
    };
    open_bar(bar, cx);
}

/// Keeps a recording window (bar, border, countdown) out of the video where the OS can: on Windows
/// and KDE Plasma a full-screen recording would otherwise hold the bar, which then sits inside the
/// area. Elsewhere the bar is placed outside the area (`outside`), as the border always is.
/// Whether it is left out.
fn exclude_from_capture(window: &mut gpui::Window, cx: &mut App) -> bool {
    let native = cx.global::<UiState>().services.native_window.clone();
    native(window, crate::runtime::NativeWindow::ExcludeFromCapture)
}

/// Where the bar goes when it must stay off the area itself.
enum Spot {
    /// Off the area. With the scale that places the area, where it is known for sure (Wayland).
    Off { place: Place, display: gpui::DisplayId, elsewhere: bool, scale: f32 },
    /// No room anywhere: the bar would be in the video.
    NoRoom { scale: f32 },
    /// The screens cannot be told, so neither can that.
    Unknown,
}

/// The bar's place off the recorded area.
fn outside(stage: Option<&Stage>, width: f32) -> Spot {
    let Some(stage) = stage else { return Spot::Unknown };
    let home = stage.home();
    let others: Vec<Site> = stage.sites.iter().enumerate().filter(|(i, _)| *i != stage.home).map(|(_, site)| *site).collect();
    let free: Vec<Rect> = others.iter().map(|site| site.free).collect();
    // Room for the frame too: the bar then is off the area whether or not it gets one.
    let (frame, gap) = if is_wayland() { (2.0 * WAYLAND_FRAME, 4.0) } else { (0.0, 8.0) };
    let bar = (width + frame, BAR_SIZE.1 + frame);
    let Some((other, spot)) = bar_outside(stage.area, bar, gap, BAR_MARGIN, home.free, &free) else {
        return Spot::NoRoom { scale: home.scale };
    };
    let site = other.map_or(home, |i| others[i]);
    Spot::Off { place: site.at(spot), display: site.display, elsewhere: other.is_some(), scale: home.scale }
}

/// Opens the bar for `state`, in place of any bar already open.
fn open_bar(mut state: Bar, cx: &mut App) {
    if let Some(old) = cx.global_mut::<UiState>().recording.bar.take() {
        let _ = old.update(cx, |_, window, _| window.remove_window());
    }
    // A new bar starts with Discard unarmed: the timer that would disarm it belonged to the old one.
    state.discard_armed = None;
    let bar = size(px(state.width()), px(BAR_SIZE.1));
    let stage = stage(state.area, state.placed_scale, cx);
    let spot = if state.excluded { Spot::Unknown } else { outside(stage.as_ref(), state.width()) };
    // On X11 the scale is only known from the bar's first render, which checks this.
    if !by_window_scale()
        && state.hide_in_video
        && let Spot::NoRoom { scale } = spot
    {
        if state.border {
            place_border(state, scale, cx);
        }
        return;
    }
    let inside = if is_wayland() {
        Place::BottomCenter
    } else {
        bar_inside(stage.as_ref(), logical(state.area, state.placed_scale), state.width(), cx)
    };
    let (place, off_display) = match spot {
        Spot::Off { place, display, elsewhere, scale } => {
            (state.elsewhere, state.placed_scale) = (elsewhere, scale);
            (place, Some(display))
        }
        Spot::NoRoom { .. } | Spot::Unknown => {
            state.elsewhere = false;
            (inside, None)
        }
    };
    state.wanted_y = match place {
        Place::At(bounds) => Some(bounds.origin.y),
        _ => None,
    };
    // On the area's monitor (on Wayland the compositor would pick one).
    let display = off_display.or_else(|| stage.as_ref().map(|stage| stage.home().display));
    let mut left_out = false;
    if let Ok(handle) = crate::popup::open(popup_on(place, bar, display, cx), cx, |window, cx| {
        // Not asked again where it was refused: the answer may take a moment.
        left_out = state.excluded && exclude_from_capture(window, cx);
        let view = cx.new(|_| state);
        // The view is rounded: keep the root's square theme background out of the corners.
        cx.new(|cx| Root::new(view, window, cx).bg(gpui::transparent_black()))
    }) {
        cx.global_mut::<UiState>().recording.bar = Some(handle.into());
        // The system refused after all: the bar must stay off the area.
        if state.excluded && !left_out {
            state.excluded = false;
            open_bar(state, cx);
        }
    }
}

/// Not on Wayland: the bar under the area, above it when that is off the screen's work area (the part
/// clear of the taskbar), else inside its bottom edge. An area on no screen (`fallback`, in logical
/// pixels) gets its bar on the primary one.
fn bar_inside(stage: Option<&Stage>, fallback: Bounds<gpui::Pixels>, width: f32, cx: &App) -> Place {
    use crate::placement::rect;
    let (a, screen) = match stage {
        Some(stage) => (stage.area, stage.home().free),
        None => {
            let area = rect(fallback);
            (area, crate::placement::main_display(cx).map_or(area, |d| rect(d.visible_bounds())))
        }
    };
    let h = BAR_SIZE.1;
    let (below, above) = (a.bottom() + 8.0, a.y - h - 8.0);
    let y = if below + h <= screen.bottom() {
        below
    } else if above >= screen.y {
        above
    } else {
        a.bottom().min(screen.bottom()) - h - 8.0
    };
    // As far from the screen's sides as from the area.
    let left = screen.x + 8.0;
    let right = (screen.right() - width - 8.0).max(left);
    let at = Rect { x: a.x.clamp(left, right), y, w: width, h };
    stage.map_or(Place::At(crate::placement::bounds(at)), |stage| stage.home().at(at))
}

fn holds(screen: &Rect, x: f32, y: f32) -> bool {
    x >= screen.x && x < screen.right() && y >= screen.y && y < screen.bottom()
}

/// The recording frame's look: L-shaped marks at the area's corners, a gap clear of it.
const FRAME_THICKNESS: f32 = 3.0;
const FRAME_GAP: f32 = 2.0;
const FRAME_ARM: f32 = 20.0;

/// Corner marks just outside the area, so the frame never appears in the recording. Each arm of a
/// mark is its own thin window. Any frame from an earlier placement is closed first. `bar` is the
/// bar's state at `scale`.
fn place_border(bar: Bar, scale: f32, cx: &mut App) {
    for h in std::mem::take(&mut cx.global_mut::<UiState>().recording.border) {
        let _ = h.update(cx, |_, window, _| window.remove_window());
    }
    let Some(stage) = stage(bar.area, scale, cx) else { return };
    let home = stage.home();
    // The screens a mark may lie on. On Wayland it cannot leave the output it is placed from. On
    // Windows a monitor of another scale has its own logical space, where this area's place means nothing.
    let sites: Vec<Site> = if is_wayland() {
        vec![home]
    } else if cfg!(windows) {
        stage.sites.iter().copied().filter(|site| (site.scale - home.scale).abs() < 0.01).collect()
    } else {
        stage.sites.clone()
    };
    let screens: Vec<Rect> = sites.iter().map(|site| site.whole).collect();
    let t = FRAME_THICKNESS;
    // Windows makes no window shorter than a title bar and rounds a narrow one up by a pixel.
    let (tall, slack) = if cfg!(windows) { (TALL_STRIP - t, 1.0) } else { (0.0, 0.0) };
    let mut strips = Vec::new();
    for strip in recording_corners(stage.area, t, FRAME_GAP, FRAME_ARM, tall, slack, &screens) {
        let r = strip.rect;
        // Placed from the desktop, a mark opens on the display it lies on: Windows moves a window that is
        // off the display it was given.
        let on = if from_display_corner() { None } else { sites.iter().find(|site| holds(&site.whole, r.x, r.y)) };
        let site = on.copied().unwrap_or(home);
        let view = MarkArm { corner: strip.corner, across: matches!(strip.side, Side::Top | Side::Bottom), line: strip.line, thickness: t };
        let options = popup_on(site.at(r), size(px(r.w), px(r.h)), Some(site.display), cx);
        if let Ok(handle) = crate::popup::open(options, cx, |window, cx| {
            if bar.excluded {
                exclude_from_capture(window, cx);
            }
            cx.new(|_| view)
        }) {
            strips.push(handle.into());
        }
    }
    cx.global_mut::<UiState>().recording.border = strips;
    // The transparent part of a tall bottom arm can cover the bar and take its clicks, so the bar is
    // opened again, above the marks. Not a hidden bar.
    if cfg!(windows) && cx.global::<UiState>().recording.bar.is_some() {
        open_bar(bar, cx);
    }
}

/// Windows can't make a window shorter than a title bar. There the top and bottom arms are this
/// tall and transparent, and paint only the line next to the area.
const TALL_STRIP: f32 = 40.0;

/// One arm of a corner mark: a line `thickness` thick, across (top or bottom) or down (a side).
struct MarkArm {
    corner: crate::presenters::monitor_placement::Corner,
    across: bool,
    /// How far below the window's top the line starts.
    line: f32,
    thickness: f32,
}

impl Render for MarkArm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::presenters::monitor_placement::Corner;
        let (outer, end) = (px(self.thickness), px(self.thickness / 2.0));
        // The across arm rounds the mark's outer corner and its own free end; the down arm, which
        // starts under it, rounds only its free end.
        let line = div().absolute().left_0().top(px(self.line)).bg(crate::theme::extra(cx).recording);
        let line = match (self.across, self.corner) {
            (true, Corner::TopLeft) => line.rounded_tl(outer).rounded_tr(end).rounded_br(end),
            (true, Corner::TopRight) => line.rounded_tr(outer).rounded_tl(end).rounded_bl(end),
            (true, Corner::BottomLeft) => line.rounded_bl(outer).rounded_tr(end).rounded_br(end),
            (true, Corner::BottomRight) => line.rounded_br(outer).rounded_tl(end).rounded_bl(end),
            (false, Corner::TopLeft | Corner::TopRight) => line.rounded_b(end),
            (false, Corner::BottomLeft | Corner::BottomRight) => line.rounded_t(end),
        };
        let line = if self.across { line.w_full().h(px(self.thickness)) } else { line.size_full() };
        div().size_full().relative().child(line)
    }
}

impl Render for Countdown {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded(radius::PILL)
            .bg(gpui::black().opacity(0.7))
            .text_color(gpui::white())
            .font_family(text::HEADING_FONT)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_size(px(72.))
            .child(self.seconds.to_string())
    }
}

impl Render for Bar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = if self.elsewhere { self.placed_scale } else { window.scale_factor() };
        if let Some(wanted_y) = self.wanted_y.take() {
            crate::popup::observe(window, wanted_y);
        }
        // The bar landed on a display with another scale than its position assumed: place it again.
        // Only on X11: elsewhere the place does not come from this scale.
        if by_window_scale() && (scale - self.placed_scale).abs() > 0.01 && self.moves < 2 {
            let again = Bar { border_scale: None, placed_scale: scale, moves: self.moves + 1, ..*self };
            // Only while the recording still has its bar: a stop before the deferred run closed it.
            cx.defer(move |cx| {
                if cx.global::<UiState>().recording.bar.is_some() {
                    open_bar(again, cx);
                }
            });
        } else if self.hide_in_video
            && by_window_scale()
            && !self.excluded
            && matches!(outside(stage(self.area, scale, cx).as_ref(), self.width()), Spot::NoRoom { .. })
        {
            let (bar, handle) = (*self, window.window_handle());
            // Only this bar, if it is still the one: another may have replaced it by then.
            cx.defer(move |cx| {
                if cx.global::<UiState>().recording.bar != Some(handle) {
                    return;
                }
                cx.global_mut::<UiState>().recording.bar = None;
                let _ = handle.update(cx, |_, window, _| window.remove_window());
                if bar.border {
                    place_border(bar, scale, cx);
                }
            });
        } else if self.border && self.border_scale != Some(scale) {
            self.border_scale = Some(scale);
            let bar = *self;
            cx.defer(move |cx| {
                if cx.global::<UiState>().recording.bar.is_some() {
                    place_border(bar, scale, cx);
                }
            });
        }
        let app = cx.global::<UiState>().services.app.clone();
        let (a1, a2, a3) = (app.clone(), app.clone(), app.clone());
        let paused = self.paused;
        let time = crate::presenters::task_list::clock(self.elapsed);
        let t = cx.theme();
        let x = crate::theme::extra(cx);
        // Paused reads as amber plus the word, so colour is never the only cue.
        let (dot, state) = if self.saving {
            (t.muted_foreground, "Saving…")
        } else if paused {
            (x.warning, "Paused")
        } else {
            (x.recording, crate::presenters::task_list::animation_name(self.codec).unwrap_or("REC"))
        };
        let saving = self.saving;
        let armed = self.discard_armed.is_some();
        let (microphone, system_sound) = (self.microphone, self.system_sound);
        let dispatch = cx.global::<UiState>().services.dispatch.clone();
        // A mute switch: the crossed-out icon and a filled button while muted, so colour is never the only cue.
        let switch = |source: AudioSource, muted: bool, cx: &App| {
            let (id, glyph, tip) = match (source, muted) {
                (AudioSource::Microphone, false) => ("mute-mic", IconName::Mic, "Mute microphone"),
                (AudioSource::Microphone, true) => ("mute-mic", IconName::MicOff, "Unmute microphone"),
                (AudioSource::System, false) => ("mute-system", IconName::Volume2, "Mute system sound"),
                (AudioSource::System, true) => ("mute-system", IconName::VolumeX, "Unmute system sound"),
            };
            let app = app.clone();
            widgets::icon_button(id, glyph, tip, muted, move |_, _, _| app.recording_toggle_mute(source), cx)
                .size(px(ICON_BUTTON))
                .rounded(radius::PILL)
        };
        let bar = cx.entity().downgrade();
        div()
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .pl(px(14.))
            .pr(px(8.))
            .rounded(radius::PILL)
            .bg(x.card)
            .border_1()
            .border_color(x.ring)
            .font_family(text::UI_FONT)
            .text_color(t.foreground)
            .child(div().size(px(8.)).rounded(radius::PILL).bg(dot))
            .child(div().text_size(text::CAPTION).font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.muted_foreground).child(state))
            // Equal-width digits, so the clock does not jiggle as it ticks.
            .child(
                div()
                    .min_w(px(48.))
                    .text_size(text::LABEL)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .font_features(gpui::FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)])))
                    .child(time),
            )
            .when(!saving, |d| {
                d.when_some(microphone, |d, muted| d.child(switch(AudioSource::Microphone, muted, cx)))
                    .when_some(system_sound, |d, muted| d.child(switch(AudioSource::System, muted, cx)))
            })
            // Once stopped, the file is still being written: nothing left to press.
            .when(saving, |d| {
                d.child(div().min_w_0().truncate().text_size(text::CAPTION).text_color(t.muted_foreground).child("This can take a moment"))
            })
            // At the right end, so Stop and Abort stay put when Pause turns into Resume.
            .when(!saving, |d| {
                d.child(div().flex_1())
                    .child(widgets::pill(
                        "pause",
                        if paused { "Resume" } else { "Pause" },
                        Pill::Default,
                        true,
                        move |_, _, _| if paused { a1.recording_resume() } else { a1.recording_pause() },
                        cx,
                    ))
                    .child(widgets::pill("stop", "Stop", Pill::Dark, true, move |_, _, _| a2.recording_stop(), cx))
                    // Throws the recording away, so it takes a second press, in the danger colour.
                    .child(
                        widgets::pill(
                            "discard",
                            if armed { "Discard?" } else { "Discard" },
                            if armed { Pill::Danger } else { Pill::Ghost },
                            true,
                            move |_, _, cx| {
                                let _ = bar.update(cx, |bar, cx| {
                                    // A press after the confirmation window is a first press again.
                                    if let Some(at) = bar.discard_armed.filter(|at| at.elapsed() < DISCARD_CONFIRM) {
                                        if at.elapsed() >= DISCARD_DEBOUNCE {
                                            a3.recording_abort();
                                        }
                                        return;
                                    }
                                    let at = std::time::Instant::now();
                                    bar.discard_armed = Some(at);
                                    cx.notify();
                                    cx.spawn(async move |this, cx| {
                                        cx.background_executor().timer(DISCARD_CONFIRM).await;
                                        let _ = this.update(cx, |bar, cx| {
                                            if bar.discard_armed == Some(at) {
                                                bar.discard_armed = None;
                                                cx.notify();
                                            }
                                        });
                                    })
                                    .detach();
                                });
                            },
                            cx,
                        )
                        .min_w(px(80.)),
                    )
                    .child(
                        widgets::icon_button(
                            "settings",
                            IconName::Settings,
                            "Open settings",
                            false,
                            move |_, _, _| dispatch(laqta_domain::Action::OpenSettings),
                            cx,
                        )
                        .size(px(ICON_BUTTON))
                        .rounded(radius::PILL),
                    )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rect_is_divided_by_its_scale() {
        let at = logical(PhysRect { x: 3024, y: 100, width: 800, height: 600 }, 2.0);
        assert_eq!((at.origin.x, at.origin.y, at.size.width, at.size.height), (px(1512.), px(50.), px(400.), px(300.)));
    }
}
