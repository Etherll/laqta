#![allow(clippy::unwrap_used)]

//! Scripted-input tests for the Region session. A poll runs the session until it waits for input.
//! The test sends input and polls again, and the session finishes. A script that never finishes
//! fails its assertion instead of hanging.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex};

use futures_lite::future::{block_on, poll_once};
use laqta_domain::capture::{CaptureOptions, FullScreenLayout, RegionCaptureOptions, RegionMouseAction};
use laqta_domain::region::{
    Button, HoverTarget, KeyMods, RegionCommand, RegionConfig, RegionInput, RegionKey, RegionState, SelectionAction, TargetKind,
    TextCommand,
};
use laqta_domain::{Bitmap, Frame, Monitor, MonitorId, PhysRect, PixelFormat};
use laqta_ports::fakes::{ClipboardBehaviour, FakeClipboard, FakeHoverSource, FakeMonitors, FakeOverlay, InlineSpawner};
use laqta_ports::{AppError, BoxFuture, HoverSource, Ocr, OcrLine, OcrResult, PortError, RegionView, TextLayer};

use super::{Selection, crop_frames, pixel_at, pixel_in_frames, view};
use crate::dispatcher::Ports;

/// The left monitor's pixel as the frame holds it (BGRA), and as the composed image holds it (RGBA).
const LEFT_BGRA: [u8; 4] = [10, 20, 30, 255];
const LEFT: [u8; 4] = [30, 20, 10, 255];
const RIGHT_BGRA: [u8; 4] = [40, 50, 60, 255];
const RIGHT: [u8; 4] = [60, 50, 40, 255];
const CLEAR: [u8; 4] = [0, 0, 0, 0];

/// Runs `body` in a 2-thread compute pool, because compose checks that it runs inside one (ADR 024).
fn in_pool<R: Send>(body: impl FnOnce() -> R + Send) -> R {
    rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap().install(body)
}

fn frame(x: i32, bgra: [u8; 4]) -> Frame {
    frame_sized(x, 4, bgra)
}

/// A square monitor `side` px wide at `x`, all one pixel.
fn frame_sized(x: i32, side: u32, bgra: [u8; 4]) -> Frame {
    let pixels: Vec<u8> = std::iter::repeat_n(bgra, (side * side) as usize).flatten().collect();
    Frame {
        monitor: Monitor {
            id: MonitorId(format!("monitor-{x}")),
            name: format!("Monitor {x}"),
            rect: PhysRect { x, y: 0, width: side, height: side },
            scale: 1.0,
            primary: x == 0,
        },
        image: Bitmap::new(side, side, PixelFormat::Bgra8, pixels.into()).unwrap(),
    }
}

/// Two 4x4 monitors side by side: an 8x4 desktop.
fn two_frames() -> Vec<Frame> {
    vec![frame(0, LEFT_BGRA), frame(4, RIGHT_BGRA)]
}

/// Two 20x20 monitors side by side: a 40x20 desktop. A held selection's handles reach 8 px past its
/// edges, so a test that presses twice on the desktop needs more room than `two_frames` gives.
fn big_frames() -> Vec<Frame> {
    vec![frame_sized(0, 20, LEFT_BGRA), frame_sized(20, 20, RIGHT_BGRA)]
}

fn options() -> RegionCaptureOptions {
    // The monitors are 4 px wide. The default minimum of 5 would turn every drag into a click. Most tests
    // end the session with the drag; the selected-mode tests turn the tools back on.
    RegionCaptureOptions { min_size: 2, show_tools_after_select: false, ..RegionCaptureOptions::default() }
}

/// The whole capture options around these region options, for the entry points that take both.
fn capture(region: &RegionCaptureOptions) -> CaptureOptions {
    CaptureOptions { region: region.clone(), ..CaptureOptions::default() }
}

async fn select(
    ports: &Ports,
    frames: Vec<Frame>,
    in_use: Option<&MonitorId>,
    options: &RegionCaptureOptions,
) -> Result<Selection, AppError> {
    super::select(ports, frames, in_use, &capture(options)).await
}

async fn pick(
    ports: &Ports,
    frames: Vec<Frame>,
    in_use: Option<&MonitorId>,
    options: &RegionCaptureOptions,
) -> Result<Selection, AppError> {
    super::pick(ports, frames, in_use, &capture(options)).await
}

async fn pick_to_record(
    ports: &Ports,
    frames: Vec<Frame>,
    in_use: Option<&MonitorId>,
    options: &RegionCaptureOptions,
) -> Result<Selection, AppError> {
    super::pick_to_record(ports, frames, in_use, &capture(options)).await
}

async fn pick_color(
    ports: &Ports,
    frames: Vec<Frame>,
    in_use: Option<&MonitorId>,
    options: &RegionCaptureOptions,
) -> Result<Selection, AppError> {
    super::pick_color(ports, frames, in_use, &capture(options)).await
}

async fn read_text(
    ports: &Ports,
    frames: Vec<Frame>,
    in_use: Option<&MonitorId>,
    options: &RegionCaptureOptions,
) -> Result<Option<Selection>, AppError> {
    super::read_text(ports, frames, in_use, &capture(options)).await
}

fn test_ports(overlay: Arc<FakeOverlay>, hover: Arc<dyn HoverSource>) -> Ports {
    Ports { overlay, hover, ..Ports::fakes() }
}

/// Polls the session once. Returns its result if it finished.
fn step<F: Future>(session: Pin<&mut F>) -> Option<F::Output> {
    block_on(poll_once(session))
}

fn pixel(image: &Bitmap, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * image.width() + x) * 4) as usize;
    image.pixels()[i..i + 4].try_into().unwrap()
}

fn pixels(image: &Bitmap) -> Vec<[u8; 4]> {
    image.pixels().as_chunks::<4>().0.to_vec()
}

fn drag(overlay: &FakeOverlay, from: (i32, i32), to: (i32, i32)) {
    overlay.send(RegionInput::PointerDown { x: from.0, y: from.1, button: Button::Left });
    overlay.send(RegionInput::PointerMove { x: to.0, y: to.1 });
    overlay.send(RegionInput::PointerUp { x: to.0, y: to.1, button: Button::Left });
}

fn click(overlay: &FakeOverlay, at: (i32, i32)) {
    overlay.send(RegionInput::PointerDown { x: at.0, y: at.1, button: Button::Left });
    overlay.send(RegionInput::PointerUp { x: at.0, y: at.1, button: Button::Left });
}

fn press(overlay: &FakeOverlay, key: RegionKey) {
    overlay.send(RegionInput::Key { key, mods: KeyMods::default() });
}

fn window_target(rect: PhysRect, title: &str) -> HoverTarget {
    HoverTarget { handle: 0, rect, title: title.to_owned(), process: "notes.exe".to_owned(), kind: TargetKind::Window }
}

/// A hover source that records how many overlay views existed when the targets were asked for.
#[derive(Debug)]
struct ProbeHover {
    overlay: Arc<FakeOverlay>,
    targets: Vec<HoverTarget>,
    views_when_asked: Mutex<Option<usize>>,
}

impl HoverSource for ProbeHover {
    fn targets(&self) -> BoxFuture<'_, Result<Vec<HoverTarget>, PortError>> {
        *self.views_when_asked.lock().unwrap() = Some(self.overlay.views.lock().unwrap().len());
        let targets = self.targets.clone();
        Box::pin(async move { Ok::<_, PortError>(targets) })
    }

    fn active_window(&self) -> BoxFuture<'_, Result<Option<HoverTarget>, PortError>> {
        Box::pin(async { Ok::<_, PortError>(None) })
    }
}

fn probe(overlay: &Arc<FakeOverlay>, targets: Vec<HoverTarget>) -> Arc<ProbeHover> {
    Arc::new(ProbeHover { overlay: overlay.clone(), targets, views_when_asked: Mutex::new(None) })
}

#[test]
fn drag_on_the_second_monitor_crops_the_second_frame() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = options();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        assert!(overlay.is_open());

        drag(&overlay, (5, 1), (6, 2));
        let selection = step(session.as_mut()).expect("the drag confirms").unwrap();

        assert_eq!(selection.rects, vec![PhysRect { x: 5, y: 1, width: 2, height: 2 }]);
        assert_eq!(selection.target, None);
        assert_eq!((selection.image.width(), selection.image.height()), (2, 2));
        assert_eq!(pixels(&selection.image), vec![RIGHT; 4]);
        assert_eq!(selection.action, SelectionAction::Default);
        assert!(!overlay.is_open());
    });
}

#[test]
fn click_on_a_window_target_returns_that_window() {
    in_pool(|| {
        let target = window_target(PhysRect { x: 2, y: 0, width: 4, height: 4 }, "Notes");
        let overlay = Arc::new(FakeOverlay::default());
        let hover = Arc::new(FakeHoverSource::new(vec![target.clone()]));
        let ports = test_ports(overlay.clone(), hover);
        let opts = options();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        click(&overlay, (3, 1));
        let selection = step(session.as_mut()).expect("the click confirms").unwrap();

        assert_eq!(selection.rects, vec![target.rect]);
        assert_eq!(selection.target, Some(target));
        assert_eq!((selection.image.width(), selection.image.height()), (4, 4));
        // The window spans x 2..6: its left half is the left monitor, its right half the right one.
        assert_eq!(pixel(&selection.image, 0, 0), LEFT);
        assert_eq!(pixel(&selection.image, 2, 0), RIGHT);
    });
}

#[test]
fn escape_cancels_the_selection() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = options();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        press(&overlay, RegionKey::Escape);

        assert!(matches!(step(session.as_mut()), Some(Err(AppError::Cancelled))));
        assert!(!overlay.is_open());
    });
}

#[test]
fn multi_region_enter_keeps_both_rects_with_a_transparent_gap() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let options = RegionCaptureOptions { multi_region: true, ..options() };
        let mut session = pin!(select(&ports, big_frames(), None, &options));
        assert!(step(session.as_mut()).is_none());

        // The first region's handles reach x 8 at most, so the second press at x 22 draws a new one.
        drag(&overlay, (0, 0), (1, 3));
        drag(&overlay, (22, 0), (23, 3));
        assert!(step(session.as_mut()).is_none());
        press(&overlay, RegionKey::Enter);
        let selection = step(session.as_mut()).expect("Enter confirms").unwrap();

        assert_eq!(selection.rects, vec![PhysRect { x: 0, y: 0, width: 2, height: 4 }, PhysRect { x: 22, y: 0, width: 2, height: 4 }]);
        assert_eq!(selection.target, None);
        assert_eq!((selection.image.width(), selection.image.height()), (24, 4));
        assert_eq!(pixel(&selection.image, 0, 0), LEFT);
        assert_eq!(pixel(&selection.image, 1, 3), LEFT);
        assert_eq!(pixel(&selection.image, 2, 0), CLEAR);
        assert_eq!(pixel(&selection.image, 21, 3), CLEAR);
        assert_eq!(pixel(&selection.image, 22, 0), RIGHT);
        assert_eq!(pixel(&selection.image, 23, 3), RIGHT);
    });
}

#[test]
fn a_picker_ignores_multi_region_and_confirms_on_the_drag() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let options = RegionCaptureOptions { multi_region: true, ..options() };
        let mut session = pin!(pick(&ports, two_frames(), None, &options));
        assert!(step(session.as_mut()).is_none());

        drag(&overlay, (5, 1), (6, 2));
        let selection = step(session.as_mut()).expect("the drag confirms").unwrap();

        assert_eq!(selection.rects, vec![PhysRect { x: 5, y: 1, width: 2, height: 2 }]);
        assert!(!overlay.is_open());
    });
}

#[test]
fn the_colour_picker_ignores_multi_region_and_confirms_on_the_click() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let options = RegionCaptureOptions { multi_region: true, ..options() };
        let mut session = pin!(pick_color(&ports, two_frames(), None, &options));
        assert!(step(session.as_mut()).is_none());

        click(&overlay, (5, 1));
        let selection = step(session.as_mut()).expect("the click confirms").unwrap();

        assert_eq!(selection.rects, vec![PhysRect { x: 5, y: 1, width: 1, height: 1 }]);
        assert!(!overlay.is_open());
    });
}

#[test]
fn unsupported_hover_source_still_allows_a_drag() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = options();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        drag(&overlay, (0, 0), (2, 3));
        let selection = step(session.as_mut()).expect("the drag confirms").unwrap();

        assert_eq!(selection.rects, vec![PhysRect { x: 0, y: 0, width: 3, height: 4 }]);
        assert_eq!(selection.target, None);
    });
}

#[test]
fn overlay_show_error_is_returned_before_targets_are_asked_for() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        *overlay.fail_show.lock().unwrap() = Some(PortError::Failed("no display".to_owned()));
        let hover = probe(&overlay, Vec::new());
        let ports = test_ports(overlay.clone(), hover.clone());
        let opts = options();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));

        match step(session.as_mut()) {
            Some(Err(AppError::Io(message))) => assert_eq!(message, "no display"),
            other => panic!("expected the show error, got {other:?}"),
        }
        assert_eq!(*hover.views_when_asked.lock().unwrap(), None);
    });
}

#[test]
fn the_first_view_is_shown_before_the_targets_load() {
    in_pool(|| {
        // The target covers the cursor's starting point, the centre of the 8x4 desktop.
        let target = window_target(PhysRect { x: 2, y: 0, width: 4, height: 4 }, "Notes");
        let overlay = Arc::new(FakeOverlay::default());
        let hover = probe(&overlay, vec![target.clone()]);
        let ports = test_ports(overlay.clone(), hover.clone());
        let opts = options();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        assert_eq!(*hover.views_when_asked.lock().unwrap(), Some(1), "the overlay is shown before the targets are asked for");
        let views: Vec<RegionView> = overlay.views.lock().unwrap().clone();
        assert_eq!(views.len(), 2, "the shown view, then one update when the targets arrive");
        assert_eq!(views[0].hovered, None);
        assert_eq!(views[1].hovered, Some(target));

        press(&overlay, RegionKey::Escape);
        assert!(matches!(step(session.as_mut()), Some(Err(AppError::Cancelled))));
    });
}

#[test]
fn moves_repaint_the_overlay() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = options();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        overlay.send(RegionInput::PointerMove { x: 1, y: 1 });
        overlay.send(RegionInput::PointerMove { x: 2, y: 1 });
        assert!(step(session.as_mut()).is_none());

        let views: Vec<RegionView> = overlay.views.lock().unwrap().clone();
        assert_eq!(views.len(), 3, "the shown view, then one per move");
        assert_eq!(views[2].cursor, (2, 1));
        assert_eq!(views[2].bounds, PhysRect { x: 0, y: 0, width: 8, height: 4 });

        press(&overlay, RegionKey::Escape);
        assert!(matches!(step(session.as_mut()), Some(Err(AppError::Cancelled))));
    });
}

#[test]
fn view_carries_the_magnifier_and_info_text_only_when_enabled() {
    let bounds = PhysRect { x: 0, y: 0, width: 8, height: 4 };
    let state = RegionState::new(RegionConfig {
        bounds,
        start: None,
        multi_region: false,
        confirm_on_select: true,
        pick_point: false,
        snap_to_targets: true,
        min_size: 2,
        magnifier_pixels: 3,
        info_text: options().info_text,
        handle_size: laqta_domain::region::HANDLE_SIZE,
        monitor_scales: Vec::new(),
        grab_size: laqta_domain::region::HANDLE_SIZE * 2,
        right_click: RegionMouseAction::RemoveShapeOrCancel,
        middle_click: RegionMouseAction::CancelCapture,
        mode_bar: true,
    });

    let on = view(&state, bounds, &options(), [1, 2, 3]);
    assert_eq!(on.bounds, bounds);
    assert_eq!(on.cursor, (4, 2));
    assert_eq!(on.magnifier, Some(PhysRect { x: 3, y: 1, width: 3, height: 3 }));
    assert_eq!(on.info_text.as_deref(), Some("X: 4 Y: 2\nR: 1 G: 2 B: 3\nHex: 010203"));

    let off = RegionCaptureOptions { show_magnifier: false, show_info: false, ..options() };
    let quiet = view(&state, bounds, &off, [1, 2, 3]);
    assert_eq!(quiet.magnifier, None);
    assert_eq!(quiet.info_text, None);
}

#[test]
fn a_second_session_while_one_is_open_is_busy_and_the_first_still_confirms() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let options = options();
        let mut first = pin!(select(&ports, two_frames(), None, &options));
        assert!(step(first.as_mut()).is_none());

        let mut second = pin!(select(&ports, two_frames(), None, &options));
        let refused = step(second.as_mut()).expect("a second session answers at once");
        assert!(matches!(refused, Err(AppError::Busy)), "{refused:?}");
        assert!(overlay.is_open(), "the open session keeps its overlay");

        drag(&overlay, (5, 1), (6, 2));
        let selection = step(first.as_mut()).expect("the drag confirms").unwrap();
        assert_eq!(selection.rects, vec![PhysRect { x: 5, y: 1, width: 2, height: 2 }]);

        // The place is free again once the first session has ended.
        let mut third = pin!(select(&ports, two_frames(), None, &options));
        assert!(step(third.as_mut()).is_none());
    });
}

#[test]
fn a_custom_area_outside_every_monitor_is_an_error_not_a_one_pixel_image() {
    in_pool(|| {
        let ports = test_ports(Arc::new(FakeOverlay::default()), Arc::new(FakeHoverSource::unsupported()));
        let away = vec![PhysRect { x: 5000, y: 5000, width: 10, height: 10 }];

        let error = block_on(crop_frames(&ports, two_frames(), away, None)).unwrap_err();

        assert!(matches!(&error, AppError::Io(why) if why.contains("outside every screen")), "{error:?}");
        // One rect on a monitor is enough.
        let partly = vec![PhysRect { x: 6, y: 0, width: 100, height: 100 }];
        assert!(block_on(crop_frames(&ports, two_frames(), partly, None)).is_ok());
    });
}

#[test]
fn a_multi_region_crop_runs_on_the_compute_pool() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let spawner = Arc::new(InlineSpawner::default());
        let mut ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        ports.spawner = spawner.clone();
        let options = RegionCaptureOptions { multi_region: true, ..options() };
        let mut session = pin!(select(&ports, big_frames(), None, &options));
        assert!(step(session.as_mut()).is_none());
        drag(&overlay, (0, 0), (1, 3));
        drag(&overlay, (22, 0), (23, 3));
        assert!(step(session.as_mut()).is_none());
        let before = *spawner.compute_calls.lock().unwrap();

        press(&overlay, RegionKey::Enter);
        let selection = step(session.as_mut()).expect("Enter confirms").unwrap();

        assert_eq!(selection.rects.len(), 2);
        assert!(*spawner.compute_calls.lock().unwrap() > before, "the crop went through the spawner");
    });
}

#[test]
fn crop_frames_clears_the_gap_between_two_rects() {
    in_pool(|| {
        let ports = test_ports(Arc::new(FakeOverlay::default()), Arc::new(FakeHoverSource::unsupported()));
        let rects = vec![PhysRect { x: 0, y: 0, width: 2, height: 4 }, PhysRect { x: 6, y: 0, width: 2, height: 4 }];

        let selection = block_on(crop_frames(&ports, two_frames(), rects.clone(), None)).unwrap();

        assert_eq!(selection.rects, rects);
        assert_eq!((selection.image.width(), selection.image.height()), (8, 4));
        assert_eq!(pixel(&selection.image, 0, 0), LEFT);
        assert_eq!(pixel(&selection.image, 2, 0), CLEAR);
        assert_eq!(pixel(&selection.image, 6, 0), RIGHT);
    });
}

/// A monitor at (`x`, `y`) in its own pixels, `width` by `height` px at `scale`.
fn scaled_monitor(x: i32, y: i32, width: u32, height: u32, scale: f32) -> Monitor {
    Monitor {
        id: MonitorId(format!("monitor-{x}")),
        name: format!("Monitor {x}"),
        rect: PhysRect { x, y, width, height },
        scale,
        primary: x == 0,
    }
}

/// A frame of `scaled_monitor` filled with one BGRA colour.
fn scaled_frame(x: i32, y: i32, width: u32, height: u32, scale: f32, bgra: [u8; 4]) -> Frame {
    let pixels: Vec<u8> = std::iter::repeat_n(bgra, (width * height) as usize).flatten().collect();
    Frame {
        monitor: scaled_monitor(x, y, width, height, scale),
        image: Bitmap::new(width, height, PixelFormat::Bgra8, pixels.into()).unwrap(),
    }
}

/// The mixed-scale example in miniature: a 16x9 monitor at scale 1, then a 32x18 one at scale 2 with a gap of 16 px.
fn gap_frames() -> Vec<Frame> {
    vec![scaled_frame(0, 0, 16, 9, 1.0, LEFT_BGRA), scaled_frame(32, 0, 32, 18, 2.0, RIGHT_BGRA)]
}

/// The monitor list for `gap_frames`: each monitor's logical rect and its room at the largest scale.
fn gap_layouts() -> Vec<laqta_ports::MonitorLayout> {
    vec![
        laqta_ports::MonitorLayout {
            monitor: scaled_monitor(0, 0, 16, 9, 1.0),
            logical: laqta_ports::LogicalRect { x: 0.0, y: 0.0, width: 16.0, height: 9.0 },
            room: PhysRect { x: 0, y: 0, width: 32, height: 18 },
        },
        laqta_ports::MonitorLayout {
            monitor: scaled_monitor(32, 0, 32, 18, 2.0),
            logical: laqta_ports::LogicalRect { x: 16.0, y: 0.0, width: 16.0, height: 9.0 },
            room: PhysRect { x: 32, y: 0, width: 32, height: 18 },
        },
    ]
}

/// Ports whose monitor list reads `list`, for the tests of a full-screen capture.
fn ports_listing(overlay: Arc<FakeOverlay>, list: Vec<laqta_ports::MonitorLayout>) -> Ports {
    let monitors = FakeMonitors::default();
    *monitors.list.lock().unwrap() = Ok(list);
    Ports { overlay, hover: Arc::new(FakeHoverSource::unsupported()), monitors: Arc::new(monitors), ..Ports::fakes() }
}

#[test]
fn a_region_across_the_gap_between_monitors_of_different_scales_is_transparent_in_the_gap() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = options();
        let mut session = pin!(select(&ports, gap_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        drag(&overlay, (8, 4), (39, 11));
        let selection = step(session.as_mut()).expect("the drag confirms").unwrap();

        assert_eq!(selection.rects, vec![PhysRect { x: 8, y: 4, width: 32, height: 8 }]);
        assert_eq!((selection.image.width(), selection.image.height()), (32, 8));
        assert_eq!(pixel(&selection.image, 0, 0), LEFT, "the first monitor");
        assert_eq!(pixel(&selection.image, 8, 0), CLEAR, "the gap between the monitors");
        assert_eq!(pixel(&selection.image, 4, 6), CLEAR, "below the first monitor");
        assert_eq!(pixel(&selection.image, 24, 0), RIGHT, "the second monitor");
    });
}

#[test]
fn crop_frames_single_rect_on_the_second_monitor() {
    in_pool(|| {
        let ports = test_ports(Arc::new(FakeOverlay::default()), Arc::new(FakeHoverSource::unsupported()));
        let rects = vec![PhysRect { x: 4, y: 0, width: 4, height: 4 }];

        let selection = block_on(crop_frames(&ports, two_frames(), rects, None)).unwrap();

        assert_eq!((selection.image.width(), selection.image.height()), (4, 4));
        assert_eq!(pixels(&selection.image), vec![RIGHT; 16]);
    });
}

#[test]
fn select_future_is_send() {
    fn assert_send<T: Send>(_: &T) {}
    let ports = test_ports(Arc::new(FakeOverlay::default()), Arc::new(FakeHoverSource::unsupported()));
    let opts = options();
    let session = select(&ports, two_frames(), None, &opts);
    assert_send(&session);
}

#[test]
fn right_click_with_the_fullscreen_action_returns_the_whole_desktop() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = RegionCaptureOptions { right_click: RegionMouseAction::CaptureFullscreen, ..options() };
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        overlay.send(RegionInput::PointerDown { x: 1, y: 1, button: Button::Right });
        let selection = step(session.as_mut()).expect("the right click confirms").unwrap();

        assert_eq!(selection.rects, vec![PhysRect { x: 0, y: 0, width: 8, height: 4 }]);
        assert_eq!(selection.target, None);
        assert_eq!((selection.image.width(), selection.image.height()), (8, 4));
        assert_eq!(pixel(&selection.image, 0, 0), LEFT);
        assert_eq!(pixel(&selection.image, 7, 3), RIGHT);
        assert!(!overlay.is_open());
    });
}

/// Middle-clicks at `at` with the active-monitor action, and returns the selection.
fn middle_click_selection(at: (i32, i32)) -> Selection {
    in_pool(move || {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = RegionCaptureOptions { middle_click: RegionMouseAction::CaptureActiveMonitor, ..options() };
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        overlay.send(RegionInput::PointerDown { x: at.0, y: at.1, button: Button::Middle });
        step(session.as_mut()).expect("the middle click confirms").unwrap()
    })
}

#[test]
fn middle_click_with_the_active_monitor_action_returns_the_monitor_under_the_cursor() {
    let right = middle_click_selection((6, 1));
    assert_eq!(right.rects, vec![PhysRect { x: 4, y: 0, width: 4, height: 4 }]);
    assert_eq!(right.target, None);
    assert_eq!((right.image.width(), right.image.height()), (4, 4));
    assert_eq!(pixels(&right.image), vec![RIGHT; 16]);

    let left = middle_click_selection((1, 1));
    assert_eq!(left.rects, vec![PhysRect { x: 0, y: 0, width: 4, height: 4 }]);
    assert_eq!(pixels(&left.image), vec![LEFT; 16]);
}

#[test]
fn the_first_views_pixel_matches_the_composite_everywhere() {
    in_pool(|| {
        // Side by side, and overlapping (the later frame paints on top).
        for (frames, width) in [(two_frames(), 8), (vec![frame(0, LEFT_BGRA), frame(2, RIGHT_BGRA)], 6)] {
            let bounds = PhysRect { x: 0, y: 0, width, height: 4 };
            let composed = laqta_imaging::compose_monitors(&frames);
            for y in -1..=4 {
                for x in -1..=width as i32 {
                    assert_eq!(pixel_in_frames(&frames, (x, y)), pixel_at(&composed, bounds, (x, y)), "at ({x}, {y})");
                }
            }
        }
    });
}

/// Options for a session that keeps the dragged region selected, with the capture tools beside it.
fn selecting() -> RegionCaptureOptions {
    RegionCaptureOptions { show_tools_after_select: true, ..options() }
}

/// How many views the overlay was given with a selection image.
fn views_with_an_image(overlay: &FakeOverlay) -> usize {
    overlay.views.lock().unwrap().iter().filter(|v| v.selection_image.is_some()).count()
}

/// A 2x2 image no desktop pixel matches.
fn annotated_crop() -> Bitmap {
    Bitmap::new(2, 2, PixelFormat::Rgba8, [1, 2, 3, 255].repeat(4).into()).unwrap()
}

#[test]
fn a_dragged_region_stays_selected_until_finish_and_carries_the_action() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = selecting();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        drag(&overlay, (5, 1), (6, 2));
        assert!(step(session.as_mut()).is_none(), "the drag only selects the region");
        assert!(overlay.is_open());
        let shown = overlay.last_view().unwrap();
        assert_eq!(shown.selected, Some(PhysRect { x: 5, y: 1, width: 2, height: 2 }));
        assert!(shown.tools_visible);
        let image = shown.selection_image.expect("the overlay gets the selection's pixels");
        assert_eq!((image.width(), image.height()), (2, 2));
        assert_eq!(pixels(&image), vec![RIGHT; 4]);

        overlay.send(RegionInput::Command(RegionCommand::Finish(SelectionAction::Copy)));
        let selection = step(session.as_mut()).expect("Finish confirms").unwrap();

        assert_eq!(selection.action, SelectionAction::Copy);
        assert_eq!(selection.rects, vec![PhysRect { x: 5, y: 1, width: 2, height: 2 }]);
        assert_eq!(pixels(&selection.image), vec![RIGHT; 4]);
        assert!(!overlay.is_open());
    });
}

#[test]
fn enter_on_a_selected_region_confirms_it_with_the_default_action() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = selecting();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        drag(&overlay, (5, 1), (6, 2));
        press(&overlay, RegionKey::Enter);
        let selection = step(session.as_mut()).expect("Enter confirms").unwrap();

        assert_eq!(selection.action, SelectionAction::Default);
        assert_eq!(selection.rects, vec![PhysRect { x: 5, y: 1, width: 2, height: 2 }]);
    });
}

#[test]
fn cancel_after_selecting_closes_the_overlay() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = selecting();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        drag(&overlay, (5, 1), (6, 2));
        overlay.send(RegionInput::Command(RegionCommand::Cancel));

        assert!(matches!(step(session.as_mut()), Some(Err(AppError::Cancelled))));
        assert!(!overlay.is_open());
    });
}

#[test]
fn an_annotated_crop_replaces_the_plain_crop() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = selecting();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        drag(&overlay, (5, 1), (6, 2));
        assert!(step(session.as_mut()).is_none());
        let views_before = overlay.views.lock().unwrap().len();
        overlay.send(RegionInput::Annotated(annotated_crop()));
        assert!(step(session.as_mut()).is_none());
        assert_eq!(overlay.views.lock().unwrap().len(), views_before, "the annotated crop needs no repaint");

        overlay.send(RegionInput::Command(RegionCommand::Finish(SelectionAction::Save)));
        let selection = step(session.as_mut()).expect("Finish confirms").unwrap();

        assert_eq!(selection.action, SelectionAction::Save);
        assert_eq!(selection.rects, vec![PhysRect { x: 5, y: 1, width: 2, height: 2 }], "the rect is still the selected one");
        assert_eq!(pixels(&selection.image), pixels(&annotated_crop()));
    });
}

#[test]
fn the_latest_annotated_crop_wins() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = selecting();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        let newer = Bitmap::new(2, 2, PixelFormat::Rgba8, [9, 8, 7, 255].repeat(4).into()).unwrap();
        drag(&overlay, (5, 1), (6, 2));
        overlay.send(RegionInput::Annotated(annotated_crop()));
        overlay.send(RegionInput::Annotated(newer.clone()));
        press(&overlay, RegionKey::Enter);
        let selection = step(session.as_mut()).expect("Enter confirms").unwrap();

        assert_eq!(pixels(&selection.image), pixels(&newer));
    });
}

#[test]
fn an_annotated_crop_is_dropped_when_the_selection_changes() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = selecting();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        drag(&overlay, (4, 1), (5, 2));
        overlay.send(RegionInput::Annotated(annotated_crop()));
        press(&overlay, RegionKey::Right);
        press(&overlay, RegionKey::Enter);
        let selection = step(session.as_mut()).expect("Enter confirms").unwrap();

        assert_eq!(selection.rects, vec![PhysRect { x: 5, y: 1, width: 2, height: 2 }], "the nudge moved the selection");
        assert_eq!(pixels(&selection.image), vec![RIGHT; 4], "the crop of the moved selection, not the stale annotated one");
    });
}

#[test]
fn an_annotated_crop_does_not_change_a_session_that_ends_without_a_selection() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = selecting();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        overlay.send(RegionInput::Annotated(annotated_crop()));
        overlay.send(RegionInput::Command(RegionCommand::Fullscreen));
        let selection = step(session.as_mut()).expect("Fullscreen confirms").unwrap();

        assert_eq!((selection.image.width(), selection.image.height()), (8, 4), "a fullscreen capture is not the annotated crop");
        assert_eq!(selection.action, SelectionAction::Default);
    });
}

#[test]
fn the_overlay_fullscreen_command_joins_monitors_of_different_scales_like_print_screen() {
    // The same three images that the Capture entire screen action saves in the dispatcher tests.
    let cases = [
        (FullScreenLayout::MatchSizes, (64, 18), LEFT),
        (FullScreenLayout::KeepPositions, (64, 18), CLEAR),
        (FullScreenLayout::SideBySide, (48, 18), RIGHT),
    ];
    in_pool(|| {
        for (layout, size, at_20_5) in cases {
            let overlay = Arc::new(FakeOverlay::default());
            let ports = ports_listing(overlay.clone(), gap_layouts());
            let opts = CaptureOptions { region: options(), full_screen_layout: layout, ..CaptureOptions::default() };
            let mut session = pin!(super::select(&ports, gap_frames(), None, &opts));
            assert!(step(session.as_mut()).is_none());

            overlay.send(RegionInput::Command(RegionCommand::Fullscreen));
            let selection = step(session.as_mut()).expect("Fullscreen confirms").unwrap();

            assert_eq!((selection.image.width(), selection.image.height()), size, "{layout:?}");
            assert_eq!(pixel(&selection.image, 20, 5), at_20_5, "{layout:?}");
        }
    });
}

#[test]
fn the_selection_image_is_sent_once_per_distinct_selected_rect() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = selecting();
        let mut session = pin!(select(&ports, big_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        assert_eq!(views_with_an_image(&overlay), 0, "nothing is selected yet");

        // The press and the drag move are mid-gesture; the release selects.
        drag(&overlay, (24, 1), (25, 2));
        assert!(step(session.as_mut()).is_none());
        assert_eq!(views_with_an_image(&overlay), 1);

        // Moving the pointer and toggling the tools change the view but not the selection.
        overlay.send(RegionInput::PointerMove { x: 24, y: 1 });
        press(&overlay, RegionKey::Space);
        overlay.send(RegionInput::PointerMove { x: 25, y: 2 });
        assert!(step(session.as_mut()).is_none());
        assert_eq!(views_with_an_image(&overlay), 1, "the overlay keeps the image it was given");
        let quiet = overlay.last_view().unwrap();
        assert_eq!(quiet.selected, Some(PhysRect { x: 24, y: 1, width: 2, height: 2 }));
        assert!(quiet.selection_image.is_none());
        assert!(!quiet.tools_visible);

        // A nudge is a new selection, and so is the one after it.
        press(&overlay, RegionKey::Right);
        assert!(step(session.as_mut()).is_none());
        assert_eq!(views_with_an_image(&overlay), 2);
        let moved = overlay.last_view().unwrap();
        assert_eq!(moved.selected, Some(PhysRect { x: 25, y: 1, width: 2, height: 2 }));
        assert_eq!(pixels(&moved.selection_image.expect("a new rect gets a new image")), vec![RIGHT; 4]);

        // Drawing a new region on the other monitor: no image mid-gesture, one when it is released.
        overlay.send(RegionInput::PointerDown { x: 0, y: 15, button: Button::Left });
        overlay.send(RegionInput::PointerMove { x: 1, y: 16 });
        assert!(step(session.as_mut()).is_none());
        assert_eq!(views_with_an_image(&overlay), 2);
        assert_eq!(overlay.last_view().unwrap().selected, None, "the selection is not held while drawing");
        overlay.send(RegionInput::PointerUp { x: 1, y: 16, button: Button::Left });
        assert!(step(session.as_mut()).is_none());
        assert_eq!(views_with_an_image(&overlay), 3);
        assert_eq!(pixels(&overlay.last_view().unwrap().selection_image.unwrap()), vec![LEFT; 4]);

        press(&overlay, RegionKey::Escape);
        assert!(matches!(step(session.as_mut()), Some(Err(AppError::Cancelled))));
    });
}

#[test]
fn a_move_of_the_held_selection_sends_one_image_after_release() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = selecting();
        let mut session = pin!(select(&ports, big_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        drag(&overlay, (0, 0), (19, 19));
        assert!(step(session.as_mut()).is_none());
        assert_eq!(views_with_an_image(&overlay), 1);

        // The press is inside the selection, clear of its handles, so it moves the selection.
        overlay.send(RegionInput::PointerDown { x: 9, y: 9, button: Button::Left });
        overlay.send(RegionInput::PointerMove { x: 12, y: 9 });
        assert!(step(session.as_mut()).is_none());
        assert_eq!(views_with_an_image(&overlay), 1, "no image while the selection moves");

        overlay.send(RegionInput::PointerUp { x: 12, y: 9, button: Button::Left });
        assert!(step(session.as_mut()).is_none());
        assert_eq!(views_with_an_image(&overlay), 2, "one image for the rect the move ended on");
        let moved = overlay.last_view().unwrap();
        assert_eq!(moved.selected, Some(PhysRect { x: 3, y: 0, width: 20, height: 20 }));
        let image = moved.selection_image.expect("the moved rect gets its image");
        assert_eq!((image.width(), image.height()), (20, 20));
        assert_eq!(pixel(&image, 0, 0), LEFT);
        assert_eq!(pixel(&image, 19, 19), RIGHT);

        press(&overlay, RegionKey::Escape);
        assert!(matches!(step(session.as_mut()), Some(Err(AppError::Cancelled))));
    });
}

#[test]
fn a_click_outside_a_held_selection_keeps_it_and_sends_no_crop() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = selecting();
        let mut session = pin!(select(&ports, big_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        drag(&overlay, (0, 0), (19, 19));
        assert!(step(session.as_mut()).is_none());
        let images = views_with_an_image(&overlay);

        // Clear of the held selection's handles, so the click draws nothing and the selection stays.
        click(&overlay, (30, 15));
        assert!(step(session.as_mut()).is_none());
        assert_eq!(views_with_an_image(&overlay), images, "no crop for the click");
        assert_eq!(overlay.last_view().unwrap().selected, Some(PhysRect { x: 0, y: 0, width: 20, height: 20 }));

        press(&overlay, RegionKey::Escape);
        assert!(matches!(step(session.as_mut()), Some(Err(AppError::Cancelled))));
    });
}

#[test]
fn a_session_that_confirms_on_select_never_sends_a_selection_image() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = options();
        let mut session = pin!(select(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        overlay.send(RegionInput::PointerDown { x: 5, y: 1, button: Button::Left });
        overlay.send(RegionInput::PointerMove { x: 6, y: 2 });
        assert!(step(session.as_mut()).is_none());
        assert_eq!(overlay.last_view().unwrap().selected, None);
        overlay.send(RegionInput::PointerUp { x: 6, y: 2, button: Button::Left });
        assert!(step(session.as_mut()).is_some());

        assert_eq!(views_with_an_image(&overlay), 0);
    });
}

#[test]
fn view_carries_the_selection_and_the_tools() {
    let bounds = PhysRect { x: 0, y: 0, width: 8, height: 4 };
    let mut state = RegionState::new(RegionConfig {
        bounds,
        start: None,
        multi_region: false,
        confirm_on_select: false,
        pick_point: false,
        snap_to_targets: true,
        min_size: 2,
        magnifier_pixels: 3,
        info_text: options().info_text,
        handle_size: laqta_domain::region::HANDLE_SIZE,
        monitor_scales: Vec::new(),
        grab_size: laqta_domain::region::HANDLE_SIZE * 2,
        right_click: RegionMouseAction::RemoveShapeOrCancel,
        middle_click: RegionMouseAction::CancelCapture,
        mode_bar: true,
    });

    let idle = view(&state, bounds, &selecting(), [0; 3]);
    assert_eq!(idle.selected, None);
    assert!(idle.tools_visible, "the tools start shown");

    state.handle(RegionInput::PointerDown { x: 1, y: 1, button: Button::Left });
    state.handle(RegionInput::PointerMove { x: 2, y: 2 });
    state.handle(RegionInput::PointerUp { x: 2, y: 2, button: Button::Left });
    state.handle(RegionInput::Key { key: RegionKey::Space, mods: KeyMods::default() });

    let held = view(&state, bounds, &selecting(), [0; 3]);
    assert_eq!(held.selected, Some(PhysRect { x: 1, y: 1, width: 2, height: 2 }));
    assert!(!held.tools_visible);
    assert!(held.selection_image.is_none(), "the session adds the crop, not the view builder");
}

/// A 400x300 monitor showing a window with a dark 100 px sidebar beside a light content area.
fn sidebar_frame() -> Frame {
    let (w, h) = (400u32, 300u32);
    let pixels: Vec<u8> = (0..w * h).flat_map(|i| if i % w < 100 { [40, 40, 40, 255] } else { [220, 220, 220, 255] }).collect();
    Frame {
        monitor: Monitor {
            id: MonitorId("m".to_owned()),
            name: "M".to_owned(),
            rect: PhysRect { x: 0, y: 0, width: w, height: h },
            scale: 1.0,
            primary: true,
        },
        image: Bitmap::new(w, h, PixelFormat::Bgra8, pixels.into()).unwrap(),
    }
}

fn click_in_sidebar(opts: RegionCaptureOptions) -> Selection {
    in_pool(|| {
        let window = window_target(PhysRect { x: 0, y: 0, width: 400, height: 300 }, "Chat");
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::new(vec![window])));
        let mut session = pin!(select(&ports, vec![sidebar_frame()], None, &opts));
        assert!(step(session.as_mut()).is_none());
        // A second poll runs the region analysis, which waits for the composed desktop.
        assert!(step(session.as_mut()).is_none());
        click(&overlay, (50, 150));
        step(session.as_mut()).expect("the click confirms").unwrap()
    })
}

#[test]
fn a_click_inside_a_window_takes_the_region_under_it() {
    let selection = click_in_sidebar(options());
    let target = selection.target.unwrap();
    assert_eq!(target.kind, TargetKind::Element);
    assert_eq!(target.process, "notes.exe", "a region carries its window's identity");
    let r = selection.rects[0];
    assert!(r.x <= 50 && r.right() > 50 && r.width <= 110 && r.height > 250, "the sidebar, not the window: {r:?}");
}

#[test]
fn region_detection_can_be_turned_off() {
    let selection = click_in_sidebar(RegionCaptureOptions { detect_regions: false, ..options() });
    assert_eq!(selection.rects, vec![PhysRect { x: 0, y: 0, width: 400, height: 300 }]);
}

/// The fakes a text test looks at afterwards.
struct TextRig {
    overlay: Arc<FakeOverlay>,
    ocr: Arc<laqta_ports::fakes::FakeOcr>,
    clipboard: Arc<FakeClipboard>,
    tools: Arc<laqta_ports::fakes::FakeToolHost>,
    ports: Ports,
}

/// Ports whose recogniser reads "hello" and "world".
fn text_rig() -> TextRig {
    let overlay = Arc::new(FakeOverlay::default());
    let ocr = Arc::new(laqta_ports::fakes::FakeOcr::default());
    ocr.result.lock().unwrap().lines = vec![text_line("hello"), text_line("world")];
    let clipboard = Arc::new(FakeClipboard::new(ClipboardBehaviour::Succeed));
    let tools = Arc::new(laqta_ports::fakes::FakeToolHost::default());
    let mut ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
    ports.ocr = ocr.clone();
    ports.clipboard = clipboard.clone();
    ports.tools = tools.clone();
    TextRig { overlay, ocr, clipboard, tools, ports }
}

fn text_line(text: &str) -> OcrLine {
    OcrLine {
        rect: PhysRect { x: 0, y: 0, width: 2, height: 1 },
        text: text.to_owned(),
        confidence: 0.9,
        words: Vec::new(),
        vertical: false,
    }
}

fn ask(overlay: &FakeOverlay, command: TextCommand) {
    overlay.send(RegionInput::Text(command));
}

/// The text of the lines the overlay was last told to show, and whether they were copied.
fn shown_text(overlay: &FakeOverlay) -> Option<(String, bool)> {
    match overlay.last_view().unwrap().text {
        Some(TextLayer::Read { result, copied, .. }) => Some((result.text(), copied)),
        _ => None,
    }
}

/// A recogniser that answers each call when the test sends its result, in the order of the calls.
#[derive(Default)]
struct GatedOcr {
    answers: Mutex<std::collections::VecDeque<futures_channel::oneshot::Receiver<Result<OcrResult, PortError>>>>,
    calls: Mutex<usize>,
}

impl GatedOcr {
    /// Queues one answer; the test sends it through the returned sender.
    fn gate(&self) -> futures_channel::oneshot::Sender<Result<OcrResult, PortError>> {
        let (tx, rx) = futures_channel::oneshot::channel();
        self.answers.lock().unwrap().push_back(rx);
        tx
    }
}

impl Ocr for GatedOcr {
    fn recognize(&self, _image: Bitmap, _language: String) -> BoxFuture<'_, Result<OcrResult, PortError>> {
        *self.calls.lock().unwrap() += 1;
        let answer = self.answers.lock().unwrap().pop_front().expect("an answer was queued for this call");
        Box::pin(async move { answer.await.unwrap_or(Err(PortError::Cancelled)) })
    }
    fn languages(&self) -> Vec<String> {
        Vec::new()
    }
}

#[test]
fn the_text_button_reads_the_selection_in_place_and_copies_all_of_it() {
    in_pool(|| {
        let rig = text_rig();
        let opts = selecting();
        let mut session = pin!(select(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());

        drag(&rig.overlay, (5, 1), (6, 2));
        assert!(step(session.as_mut()).is_none());
        assert!(rig.overlay.last_view().unwrap().text.is_none(), "nothing is read until the user asks");
        assert!(rig.ocr.seen.lock().unwrap().is_empty());

        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none(), "reading does not end the session");
        assert!(rig.overlay.is_open());
        assert_eq!(shown_text(&rig.overlay), Some(("hello\nworld".to_owned(), true)));
        assert_eq!(rig.ocr.seen.lock().unwrap().as_slice(), &[(2, 2)], "the recogniser gets the selection's crop");
        assert_eq!(rig.clipboard.texts.lock().unwrap().as_slice(), &["hello\nworld".to_owned()]);
        let shown = rig.overlay.last_view().unwrap();
        assert_eq!(shown.selected, Some(PhysRect { x: 5, y: 1, width: 2, height: 2 }));
        assert!(!shown.text_only);

        // The same text stays on every later view, so the overlay keeps the words the user picked.
        rig.overlay.send(RegionInput::PointerMove { x: 1, y: 1 });
        assert!(step(session.as_mut()).is_none());
        assert_eq!(shown_text(&rig.overlay), Some(("hello\nworld".to_owned(), true)));
        assert_eq!(rig.ocr.seen.lock().unwrap().len(), 1, "a pointer move reads nothing again");

        ask(&rig.overlay, TextCommand::Copy("world".to_owned()));
        assert!(step(session.as_mut()).is_none());
        assert_eq!(rig.clipboard.texts.lock().unwrap().last().map(String::as_str), Some("world"));
    });
}

#[test]
fn closing_the_text_goes_back_to_the_selection_which_can_still_be_captured() {
    in_pool(|| {
        let rig = text_rig();
        let opts = selecting();
        let mut session = pin!(select(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        drag(&rig.overlay, (5, 1), (6, 2));
        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none());

        ask(&rig.overlay, TextCommand::Close);
        assert!(step(session.as_mut()).is_none());
        let shown = rig.overlay.last_view().unwrap();
        assert!(shown.text.is_none());
        assert_eq!(shown.selected, Some(PhysRect { x: 5, y: 1, width: 2, height: 2 }), "the selection is still there");

        // The text no longer follows the selection: a new one is not read.
        drag(&rig.overlay, (0, 0), (2, 2));
        assert!(step(session.as_mut()).is_none());
        assert!(rig.overlay.last_view().unwrap().text.is_none());
        assert_eq!(rig.ocr.seen.lock().unwrap().len(), 1);

        rig.overlay.send(RegionInput::Command(RegionCommand::Finish(SelectionAction::Save)));
        let selection = step(session.as_mut()).expect("Finish confirms").unwrap();
        assert_eq!(selection.action, SelectionAction::Save);
    });
}

#[test]
fn the_text_follows_the_selection() {
    in_pool(|| {
        let rig = text_rig();
        let opts = selecting();
        let mut session = pin!(select(&rig.ports, big_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        drag(&rig.overlay, (5, 1), (6, 2));
        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none());

        // While the new region is drawn there is no selection, so the old text goes with it. The press
        // is clear of the held selection's handles.
        rig.overlay.send(RegionInput::PointerDown { x: 30, y: 15, button: Button::Left });
        rig.overlay.send(RegionInput::PointerMove { x: 32, y: 18 });
        assert!(step(session.as_mut()).is_none());
        assert!(rig.overlay.last_view().unwrap().text.is_none());

        rig.overlay.send(RegionInput::PointerUp { x: 32, y: 18, button: Button::Left });
        assert!(step(session.as_mut()).is_none());
        assert_eq!(shown_text(&rig.overlay), Some(("hello\nworld".to_owned(), true)));
        assert_eq!(rig.ocr.seen.lock().unwrap().as_slice(), &[(2, 2), (3, 4)], "the new selection was read");
        // The view that brings the new crop already says its text is being read.
        let views = rig.overlay.views.lock().unwrap();
        let with_crop = views.iter().rev().find(|v| v.selection_image.is_some()).unwrap();
        assert_eq!(with_crop.text, Some(TextLayer::Reading));
    });
}

#[test]
fn a_slow_recogniser_shows_reading_and_escape_does_not_wait_for_it() {
    in_pool(|| {
        let mut rig = text_rig();
        let slow = Arc::new(GatedOcr::default());
        let _answer = slow.gate();
        rig.ports.ocr = slow.clone();
        let opts = selecting();
        let mut session = pin!(select(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        drag(&rig.overlay, (5, 1), (6, 2));
        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none());
        assert_eq!(rig.overlay.last_view().unwrap().text, Some(TextLayer::Reading));
        // Asking again while it reads starts nothing new.
        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none());
        assert_eq!(*slow.calls.lock().unwrap(), 1);

        press(&rig.overlay, RegionKey::Escape);
        assert!(matches!(step(session.as_mut()), Some(Err(AppError::Cancelled))));
        assert!(!rig.overlay.is_open());
        assert!(rig.clipboard.texts.lock().unwrap().is_empty());
    });
}

#[test]
fn an_answer_for_a_selection_that_is_gone_is_dropped() {
    in_pool(|| {
        let mut rig = text_rig();
        let slow = Arc::new(GatedOcr::default());
        let (first, second) = (slow.gate(), slow.gate());
        rig.ports.ocr = slow.clone();
        let opts = selecting();
        let mut session = pin!(select(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        drag(&rig.overlay, (5, 1), (6, 2));
        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none());

        drag(&rig.overlay, (0, 0), (2, 2));
        assert!(step(session.as_mut()).is_none());
        assert_eq!(*slow.calls.lock().unwrap(), 1, "the new selection waits for the read already running");
        first.send(Ok(OcrResult { lines: vec![text_line("old")] })).unwrap();
        assert!(step(session.as_mut()).is_none());
        assert_eq!(rig.overlay.last_view().unwrap().text, Some(TextLayer::Reading));
        assert_eq!(*slow.calls.lock().unwrap(), 2, "the new selection is read once the old read is done");

        second.send(Ok(OcrResult { lines: vec![text_line("new")] })).unwrap();
        assert!(step(session.as_mut()).is_none());
        assert_eq!(shown_text(&rig.overlay), Some(("new".to_owned(), true)));
        assert_eq!(rig.clipboard.texts.lock().unwrap().as_slice(), &["new".to_owned()]);
    });
}

#[test]
fn a_recogniser_that_is_not_ready_ends_the_selection_as_copy_text() {
    in_pool(|| {
        let rig = text_rig();
        rig.ocr.not_ready.store(true, std::sync::atomic::Ordering::SeqCst);
        let opts = selecting();
        let mut session = pin!(select(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        drag(&rig.overlay, (5, 1), (6, 2));

        ask(&rig.overlay, TextCommand::Read);
        let selection = step(session.as_mut()).expect("the capture's own text step takes over").unwrap();

        assert_eq!(selection.action, SelectionAction::CopyText);
        assert!(!rig.overlay.is_open());
        assert!(rig.ocr.seen.lock().unwrap().is_empty(), "nothing is read under the overlay");
    });
}

#[test]
fn a_failed_read_and_an_empty_one_are_shown_and_copy_nothing() {
    in_pool(|| {
        let rig = text_rig();
        *rig.ocr.error.lock().unwrap() = Some(PortError::Failed("no model".into()));
        let opts = selecting();
        let mut session = pin!(select(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        drag(&rig.overlay, (5, 1), (6, 2));
        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none(), "a failure leaves the session open");
        assert!(matches!(rig.overlay.last_view().unwrap().text, Some(TextLayer::Failed(message)) if message.contains("no model")));
        // There is nothing to open in the text window.
        ask(&rig.overlay, TextCommand::OpenWindow);
        assert!(step(session.as_mut()).is_none());

        *rig.ocr.error.lock().unwrap() = None;
        rig.ocr.result.lock().unwrap().lines.clear();
        drag(&rig.overlay, (0, 0), (2, 2));
        assert!(step(session.as_mut()).is_none());
        assert_eq!(shown_text(&rig.overlay), Some((String::new(), false)));
        assert!(rig.clipboard.texts.lock().unwrap().is_empty());
        assert!(rig.tools.ocr.lock().unwrap().is_empty());
    });
}

#[test]
fn a_copy_the_clipboard_refuses_is_told_back_to_the_overlay() {
    in_pool(|| {
        let mut rig = text_rig();
        rig.ports.clipboard = Arc::new(FakeClipboard::new(ClipboardBehaviour::Fail));
        let opts = selecting();
        let mut session = pin!(select(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        drag(&rig.overlay, (5, 1), (6, 2));
        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none());
        let copy_failed = |overlay: &FakeOverlay| match overlay.last_view().unwrap().text {
            Some(TextLayer::Read { copy_failed, .. }) => copy_failed,
            other => panic!("the text is shown, not {other:?}"),
        };
        assert!(!copy_failed(&rig.overlay), "nothing was copied by hand yet");

        ask(&rig.overlay, TextCommand::Copy("hello".to_owned()));
        assert!(step(session.as_mut()).is_none());
        assert!(copy_failed(&rig.overlay));
    });
}

#[test]
fn changes_during_a_read_start_one_read_of_the_last_selection() {
    in_pool(|| {
        let mut rig = text_rig();
        let slow = Arc::new(GatedOcr::default());
        let (first, second) = (slow.gate(), slow.gate());
        rig.ports.ocr = slow.clone();
        let opts = selecting();
        let mut session = pin!(select(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        drag(&rig.overlay, (5, 1), (6, 2));
        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none());

        // A held arrow key moves the selection many times while the first read runs.
        for _ in 0..5 {
            press(&rig.overlay, RegionKey::Left);
            assert!(step(session.as_mut()).is_none());
        }
        assert_eq!(*slow.calls.lock().unwrap(), 1, "no read starts while one is running");

        first.send(Ok(OcrResult { lines: vec![text_line("old")] })).unwrap();
        assert!(step(session.as_mut()).is_none());
        assert_eq!(*slow.calls.lock().unwrap(), 2);
        assert_eq!(rig.overlay.last_view().unwrap().text, Some(TextLayer::Reading));
        assert!(rig.clipboard.texts.lock().unwrap().is_empty(), "the old answer is not copied");

        second.send(Ok(OcrResult { lines: vec![text_line("new")] })).unwrap();
        assert!(step(session.as_mut()).is_none());
        assert_eq!(shown_text(&rig.overlay), Some(("new".to_owned(), true)));
        assert_eq!(*slow.calls.lock().unwrap(), 2);
    });
}

#[test]
fn closing_the_text_while_it_reads_and_reading_again_waits_for_that_read() {
    in_pool(|| {
        let mut rig = text_rig();
        let slow = Arc::new(GatedOcr::default());
        let (first, second) = (slow.gate(), slow.gate());
        rig.ports.ocr = slow.clone();
        let opts = selecting();
        let mut session = pin!(select(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        drag(&rig.overlay, (5, 1), (6, 2));
        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none());
        ask(&rig.overlay, TextCommand::Close);
        assert!(step(session.as_mut()).is_none());
        assert!(rig.overlay.last_view().unwrap().text.is_none());
        ask(&rig.overlay, TextCommand::Read);
        assert!(step(session.as_mut()).is_none());
        assert_eq!(*slow.calls.lock().unwrap(), 1);

        first.send(Ok(OcrResult { lines: vec![text_line("old")] })).unwrap();
        assert!(step(session.as_mut()).is_none());
        assert_eq!(*slow.calls.lock().unwrap(), 2);
        second.send(Ok(OcrResult { lines: vec![text_line("new")] })).unwrap();
        assert!(step(session.as_mut()).is_none());
        assert_eq!(shown_text(&rig.overlay), Some(("new".to_owned(), true)));
    });
}

#[test]
fn an_area_to_record_is_named_in_every_view_and_others_are_not() {
    in_pool(|| {
        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let opts = options();
        let mut session = pin!(pick_to_record(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        assert!(overlay.shown.lock().unwrap().as_ref().unwrap().1.records);
        overlay.send(RegionInput::PointerMove { x: 3, y: 2 });
        assert!(step(session.as_mut()).is_none());
        assert!(overlay.last_view().unwrap().records, "a later view still says it records");
        drag(&overlay, (5, 1), (6, 2));
        assert!(step(session.as_mut()).expect("the drag confirms").is_ok());

        let overlay = Arc::new(FakeOverlay::default());
        let ports = test_ports(overlay.clone(), Arc::new(FakeHoverSource::unsupported()));
        let mut session = pin!(pick(&ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        assert!(!overlay.shown.lock().unwrap().as_ref().unwrap().1.records);
    });
}

#[test]
fn a_text_session_reads_each_selection_and_ends_when_closed() {
    in_pool(|| {
        let rig = text_rig();
        // The user's own settings must not get in the way: no toolbar, no mode bar, one region.
        let opts = RegionCaptureOptions { multi_region: true, show_mode_bar: true, ..options() };
        let mut session = pin!(read_text(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        let first = rig.overlay.shown.lock().unwrap().as_ref().unwrap().1.clone();
        assert!(first.text_only && !first.mode_bar);

        drag(&rig.overlay, (5, 1), (6, 2));
        assert!(step(session.as_mut()).is_none(), "the selection is read, not confirmed");
        assert_eq!(shown_text(&rig.overlay), Some(("hello\nworld".to_owned(), true)));
        assert!(rig.overlay.last_view().unwrap().text_only);

        drag(&rig.overlay, (0, 0), (2, 2));
        assert!(step(session.as_mut()).is_none());
        assert_eq!(rig.ocr.seen.lock().unwrap().len(), 2);

        ask(&rig.overlay, TextCommand::Close);
        assert!(matches!(step(session.as_mut()), Some(Err(AppError::Cancelled))));
        assert!(!rig.overlay.is_open());
    });
}

#[test]
fn the_text_window_takes_what_was_read_and_ends_the_session() {
    in_pool(|| {
        let rig = text_rig();
        let opts = options();
        let mut session = pin!(read_text(&rig.ports, two_frames(), None, &opts));
        assert!(step(session.as_mut()).is_none());
        drag(&rig.overlay, (5, 1), (6, 2));
        assert!(step(session.as_mut()).is_none());

        ask(&rig.overlay, TextCommand::OpenWindow);
        assert!(matches!(step(session.as_mut()), Some(Err(AppError::Cancelled))));

        assert!(!rig.overlay.is_open());
        let shown = rig.tools.ocr.lock().unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].0, (2, 2), "the window gets the selection's crop");
        assert_eq!(shown[0].1.text(), "hello\nworld");
    });
}
