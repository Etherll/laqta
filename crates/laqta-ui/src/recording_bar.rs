//! The recording bar: elapsed time, mute switches for the sound, pause/resume, stop, discard and settings, and
//! marks at the corners of the recorded area. Shown on `RecordingStarted`, closed on `RecordingStopped`/`RecordingFailed`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, IntoElement, ParentElement as _, Render, Styled as _, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, point, px, size,
};
use gpui_component::{ActiveTheme as _, Root};

use crate::assets::IconName;
use crate::theme::{radius, text};
use crate::widgets::{self, Pill};
use laqta_domain::geometry::PhysRect;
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

/// Physical desktop pixels → logical pixels on a display with this scale. The platform's own
/// mapping wins where it has one (`UiServices::logical_rect`).
fn logical(r: PhysRect, scale: f32, cx: &App) -> Bounds<gpui::Pixels> {
    let mapped = cx.try_global::<UiState>().and_then(|state| state.services.logical_rect.as_ref()).and_then(|map| map(r));
    logical_from(r, scale, mapped)
}

fn logical_from(r: PhysRect, scale: f32, mapped: Option<[f32; 4]>) -> Bounds<gpui::Pixels> {
    let [x, y, width, height] = mapped.unwrap_or([r.x as f32 / scale, r.y as f32 / scale, r.width as f32 / scale, r.height as f32 / scale]);
    Bounds { origin: point(px(x), px(y)), size: size(px(width), px(height)) }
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
    // Centred on the area about to be recorded, so it shows on that area's monitor.
    let a = logical(area, open_scale(cx), cx);
    let side = size(px(160.), px(160.));
    let at = Bounds {
        origin: point(a.origin.x + (a.size.width - side.width) / 2.0, a.origin.y + (a.size.height - side.height) / 2.0),
        size: side,
    };
    let display = crate::placement::display_at(cx, a).map(|d| d.id());
    let place = if is_wayland() { Place::Center } else { Place::At(at) };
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

/// The scale of a window that is already open: the best first guess for a new window's display.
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

/// The bar's place off the recorded area. `scale` as in `bar_bounds`; on Wayland the compositor's own
/// layout is used instead, as GPUI's displays are off where an output is scaled.
fn outside(area: PhysRect, width: f32, scale: f32, cx: &App) -> Spot {
    use crate::presenters::monitor_placement::{Rect, bar_outside, home_screen, wayland_scale};
    let as_rect = |b: Bounds<gpui::Pixels>| Rect {
        x: f32::from(b.origin.x),
        y: f32::from(b.origin.y),
        w: f32::from(b.size.width),
        h: f32::from(b.size.height),
    };
    let displays = cx.displays();
    // Each display's whole and free part.
    let (a, scale, screens) = if is_wayland() {
        let outputs = cx.global::<UiState>().services.wayland_outputs.as_ref().map(|read| read()).unwrap_or_default();
        let id = |uuid| displays.iter().find(|d| d.uuid().is_ok_and(|u| u.as_u128() == uuid)).map(|d| d.id());
        // One GPUI has no display for (just plugged in) cannot take the bar.
        let screens: Vec<_> = outputs.iter().filter_map(|o| Some((id(o.display)?, o.bounds(), o.bounds()))).collect();
        let scale = wayland_scale(&outputs);
        (as_rect(logical_from(area, scale, None)), scale, screens)
    } else {
        let screens = displays.iter().map(|d| (d.id(), as_rect(d.bounds()), as_rect(d.visible_bounds()))).collect();
        (as_rect(logical(area, scale, cx)), scale, screens)
    };
    let whole: Vec<Rect> = screens.iter().map(|s| s.1).collect();
    let Some(home) = home_screen(a, &whole) else { return Spot::Unknown };
    let others: Vec<usize> = (0..screens.len()).filter(|i| *i != home).collect();
    let free: Vec<Rect> = others.iter().map(|i| screens[*i].2).collect();
    // Room for the frame too: the bar then is off the area whether or not it gets one.
    let (frame, gap) = if is_wayland() { (2.0 * WAYLAND_FRAME, 4.0) } else { (0.0, 8.0) };
    let bar = (width + frame, BAR_SIZE.1 + frame);
    let Some((other, spot)) = bar_outside(a, bar, gap, BAR_MARGIN, screens[home].2, &free) else { return Spot::NoRoom { scale } };
    let (display, bounds, _) = screens[other.map_or(home, |i| others[i])];
    // A layer surface is placed from its display's origin.
    let spot = if is_wayland() { Rect { x: spot.x - bounds.x, y: spot.y - bounds.y, ..spot } } else { spot };
    Spot::Off { place: Place::At(crate::placement::bounds(spot)), display, elsewhere: other.is_some(), scale }
}

/// Opens the bar for `state`, in place of any bar already open.
fn open_bar(mut state: Bar, cx: &mut App) {
    if let Some(old) = cx.global_mut::<UiState>().recording.bar.take() {
        let _ = old.update(cx, |_, window, _| window.remove_window());
    }
    // A new bar starts with Discard unarmed: the timer that would disarm it belonged to the old one.
    state.discard_armed = None;
    let bar = size(px(state.width()), px(BAR_SIZE.1));
    let spot = if state.excluded { Spot::Unknown } else { outside(state.area, state.width(), state.placed_scale, cx) };
    // Elsewhere than on Wayland the scale is only known from the bar's first render, which checks this.
    if is_wayland()
        && state.hide_in_video
        && let Spot::NoRoom { scale } = spot
    {
        if state.border {
            place_border(state, scale, cx);
        }
        return;
    }
    let inside = if is_wayland() { Place::BottomCenter } else { Place::At(bar_bounds(state.area, state.placed_scale, bar, cx)) };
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
    let display = off_display.or_else(|| crate::placement::display_at(cx, logical(state.area, state.placed_scale, cx)).map(|d| d.id()));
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

/// Windows and X11: the bar under the area, above it when that is off the screen's work area (the
/// part clear of the taskbar), else inside its bottom edge. `scale` turns the physical area into
/// the logical pixels of its display.
fn bar_bounds(area: PhysRect, scale: f32, bar: gpui::Size<gpui::Pixels>, cx: &App) -> Bounds<gpui::Pixels> {
    let a = logical(area, scale, cx);
    let center = point(a.origin.x + a.size.width / 2.0, a.origin.y + a.size.height / 2.0);
    let display = cx.displays().into_iter().find(|d| d.bounds().contains(&center)).or_else(|| crate::placement::main_display(cx));
    let screen = display.map(|d| d.visible_bounds()).unwrap_or(a);
    let bottom = screen.origin.y + screen.size.height;
    let below = a.origin.y + a.size.height + px(8.0);
    let above = a.origin.y - bar.height - px(8.0);
    let y = if below + bar.height <= bottom {
        below
    } else if above >= screen.origin.y {
        above
    } else {
        (a.origin.y + a.size.height).min(bottom) - bar.height - px(8.0)
    };
    // As far from the screen's sides as from the area.
    let left = screen.origin.x + px(8.0);
    let right = (screen.origin.x + screen.size.width - bar.width - px(8.0)).max(left);
    Bounds { origin: point(a.origin.x.clamp(left, right), y), size: bar }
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
    use crate::presenters::monitor_placement::{Rect, Side, home_screen, recording_corners, wayland_scale};
    let as_rect = |b: Bounds<gpui::Pixels>| Rect {
        x: f32::from(b.origin.x),
        y: f32::from(b.origin.y),
        w: f32::from(b.size.width),
        h: f32::from(b.size.height),
    };
    // On Wayland the area and screens come from the compositor's own layout, as for the bar: GPUI's
    // displays are off where an output is scaled. A mark is placed on the output holding the area,
    // relative to its origin, and cannot reach another output. Elsewhere marks are in desktop
    // coordinates (negative on a monitor left of or above the primary one), each on the display it
    // lies on.
    let (area, origin, screens, wayland_display) = if is_wayland() {
        let displays = cx.displays();
        let outputs = cx.global::<UiState>().services.wayland_outputs.as_ref().map(|read| read()).unwrap_or_default();
        let area = as_rect(logical_from(bar.area, wayland_scale(&outputs), None));
        let bounds: Vec<Rect> = outputs.iter().map(|o| o.bounds()).collect();
        let Some(home) = home_screen(area, &bounds) else { return };
        let display = displays.iter().find(|d| d.uuid().is_ok_and(|u| u.as_u128() == outputs[home].display)).map(|d| d.id());
        let screen = bounds[home];
        (area, (screen.x, screen.y), vec![screen], display)
    } else {
        let screens = cx.displays().iter().map(|d| as_rect(d.bounds())).collect();
        (as_rect(logical(bar.area, scale, cx)), (0.0, 0.0), screens, None)
    };
    let t = FRAME_THICKNESS;
    // Windows makes no window shorter than a title bar and rounds a narrow one up by a pixel.
    let (tall, slack) = if cfg!(windows) { (TALL_STRIP - t, 1.0) } else { (0.0, 0.0) };
    let mut strips = Vec::new();
    for strip in recording_corners(area, t, FRAME_GAP, FRAME_ARM, tall, slack, &screens) {
        let r = strip.rect;
        let b = Bounds { origin: point(px(r.x - origin.0), px(r.y - origin.1)), size: size(px(r.w), px(r.h)) };
        let view = MarkArm { corner: strip.corner, across: matches!(strip.side, Side::Top | Side::Bottom), line: strip.line, thickness: t };
        // `popup_on` finds the display a mark lies on where none is given.
        if let Ok(handle) = crate::popup::open(popup_on(Place::At(b), b.size, wayland_display, cx), cx, |window, cx| {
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
        // Not on Wayland, where the place does not come from this scale.
        if !is_wayland() && (scale - self.placed_scale).abs() > 0.01 && self.moves < 2 {
            let again = Bar { border_scale: None, placed_scale: scale, moves: self.moves + 1, ..*self };
            // Only while the recording still has its bar: a stop before the deferred run closed it.
            cx.defer(move |cx| {
                if cx.global::<UiState>().recording.bar.is_some() {
                    open_bar(again, cx);
                }
            });
        } else if self.hide_in_video
            && !is_wayland()
            && !self.excluded
            && matches!(outside(self.area, self.width(), scale, cx), Spot::NoRoom { .. })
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
    fn a_rect_is_divided_by_its_scale_unless_the_platform_maps_it() {
        let rect = PhysRect { x: 3024, y: 100, width: 800, height: 600 };
        let plain = logical_from(rect, 2.0, None);
        assert_eq!((plain.origin.x, plain.origin.y, plain.size.width, plain.size.height), (px(1512.), px(50.), px(400.), px(300.)));
        // macOS, a 1x display to the right of a Retina one: the origin is not the rect over its scale.
        let mapped = logical_from(rect, 1.0, Some([1512., 100., 800., 600.]));
        assert_eq!((mapped.origin.x, mapped.size.width), (px(1512.), px(800.)));
    }
}
