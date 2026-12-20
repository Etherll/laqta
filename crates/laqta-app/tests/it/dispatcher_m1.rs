#![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::unwrap_used)]

//! Dispatcher routes: every capture mode, windows, hotkey toggle, and the routing table.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use futures_lite::future::{block_on, poll_once};
use laqta_app::{App, Dispatched, Ports};
use laqta_domain::capture::FullScreenLayout;
use laqta_domain::region::{Button, HoverTarget, KeyMods, RegionCommand, RegionInput, RegionKey, SelectionAction, TargetKind};
use laqta_domain::{Action, Bitmap, Frame, Monitor, MonitorId, PhysRect, PixelFormat, Settings};
use laqta_ports::fakes::{FakeHoverSource, FakeMonitors, FakeOverlay, FakeScreen, FakeToolHost, InlineSpawner};
use laqta_ports::{AppError, BoxFuture, Clock, Monitors, PortError, TaskEvent, ToolWindow};
use tempfile::TempDir;

struct H {
    app: Arc<App>,
    highlighter: Arc<laqta_ports::fakes::FakeHighlighter>,
    overlay: Arc<FakeOverlay>,
    tools: Arc<FakeToolHost>,
    spawner: Arc<InlineSpawner>,
    screen: Arc<FakeScreen>,
    hover: Arc<FakeHoverSource>,
    monitors: Arc<FakeMonitors>,
}

fn frame(x: i32, colour: u8) -> Frame {
    sized(x, 8, 8, colour, x == 0)
}

fn sized(x: i32, width: u32, height: u32, colour: u8, primary: bool) -> Frame {
    Frame {
        monitor: Monitor {
            id: MonitorId(format!("m{x}")),
            name: format!("M{x}"),
            rect: PhysRect { x, y: 0, width, height },
            scale: 1.0,
            primary,
        },
        image: Bitmap::new(width, height, PixelFormat::Bgra8, vec![colour; (width * height * 4) as usize].into()).unwrap(),
    }
}

fn window() -> HoverTarget {
    HoverTarget {
        handle: 0,
        rect: PhysRect { x: 9, y: 1, width: 4, height: 3 },
        title: "Notes - Editor".into(),
        process: "editor".into(),
        kind: TargetKind::Window,
    }
}

fn harness(dir: &Path, edit: impl FnOnce(&mut Settings)) -> H {
    harness_with(dir, edit, vec![frame(0, 10), frame(8, 200)])
}

fn harness_with(dir: &Path, edit: impl FnOnce(&mut Settings), frames: Vec<Frame>) -> H {
    let overlay = Arc::new(FakeOverlay::default());
    let highlighter = Arc::new(laqta_ports::fakes::FakeHighlighter::default());
    let tools = Arc::new(FakeToolHost::default());
    let spawner = Arc::new(InlineSpawner::default());
    let hover = Arc::new(FakeHoverSource::new(vec![window()]));
    *hover.active.lock().unwrap() = Some(window());
    let monitors = Arc::new(FakeMonitors::default());
    let screen = Arc::new(FakeScreen::new(frames));
    let ports = Ports {
        screen: screen.clone(),
        spawner: spawner.clone(),
        overlay: overlay.clone(),
        tools: tools.clone(),
        highlighter: highlighter.clone(),
        hover: hover.clone(),
        monitors: monitors.clone(),
        ..Ports::fakes()
    };
    let mut settings = Settings::default_for(dir.to_path_buf());
    settings.screenshots_dir = dir.to_path_buf();
    settings.defaults.capture.region.min_size = 2;
    // These tests drag a region and expect the capture at once, not a selection with tools beside it.
    settings.defaults.capture.region.show_tools_after_select = false;
    edit(&mut settings);
    H { app: App::new(ports, settings), highlighter, overlay, tools, spawner, screen, hover, monitors }
}

/// A window bitmap that is not the 4x3 crop, so a test can tell which one was saved.
fn window_bitmap(width: u32, height: u32) -> Bitmap {
    Bitmap::new(width, height, PixelFormat::Rgba8, vec![0u8; (width * height * 4) as usize].into()).unwrap()
}

/// Runs `f` inside a compute pool (imaging asserts it) and drives spawned jobs to the end.
fn run<T: Send>(h: &H, f: impl std::future::Future<Output = T> + Send) -> T {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    pool.install(|| {
        block_on(async {
            let out = f.await;
            loop {
                let jobs = h.spawner.take_spawned();
                if jobs.is_empty() {
                    break;
                }
                for j in jobs {
                    j.await;
                }
            }
            out
        })
    })
}

/// The saved PNG's size and RGBA pixels.
fn saved_rgba(dir: &Path) -> (u32, u32, Vec<u8>) {
    let month = dir.join("2026-11");
    let file = std::fs::read_dir(&month).unwrap().next().unwrap().unwrap().path();
    let mut reader = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(file).unwrap())).read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    (info.width, info.height, buf)
}

fn rgba_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    pixels[i..i + 4].try_into().unwrap()
}

/// A monitor at (`x`, `y`) in its own pixels, `width` by `height` px at `scale`, every colour channel `colour`.
fn scaled_frame(x: i32, y: i32, width: u32, height: u32, scale: f32, colour: u8) -> Frame {
    let pixels: Vec<u8> = std::iter::repeat_n([colour, colour, colour, 255], (width * height) as usize).flatten().collect();
    Frame {
        monitor: Monitor {
            id: MonitorId(format!("m{x}")),
            name: format!("M{x}"),
            rect: PhysRect { x, y, width, height },
            scale,
            primary: x == 0,
        },
        image: Bitmap::new(width, height, PixelFormat::Bgra8, pixels.into()).unwrap(),
    }
}

/// The mixed-scale example in miniature: a 16x9 monitor at scale 1, then a 32x18 one at scale 2 with a gap of 16 px.
fn mixed_scale_frames() -> Vec<Frame> {
    vec![scaled_frame(0, 0, 16, 9, 1.0, 60), scaled_frame(32, 0, 32, 18, 2.0, 200)]
}

/// The monitor list for `mixed_scale_frames`: each monitor's logical rect and its room at the largest scale.
fn mixed_scale_layouts() -> Vec<laqta_ports::MonitorLayout> {
    let frames = mixed_scale_frames();
    vec![
        laqta_ports::MonitorLayout {
            monitor: frames[0].monitor.clone(),
            logical: laqta_ports::LogicalRect { x: 0.0, y: 0.0, width: 16.0, height: 9.0 },
            room: PhysRect { x: 0, y: 0, width: 32, height: 18 },
        },
        laqta_ports::MonitorLayout {
            monitor: frames[1].monitor.clone(),
            logical: laqta_ports::LogicalRect { x: 16.0, y: 0.0, width: 16.0, height: 9.0 },
            room: PhysRect { x: 32, y: 0, width: 32, height: 18 },
        },
    ]
}

fn saved_size(dir: &Path) -> (u32, u32) {
    let month = dir.join("2026-11");
    let file = std::fs::read_dir(&month).unwrap().next().unwrap().unwrap().path();
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(file).unwrap()));
    let r = dec.read_info().unwrap();
    (r.info().width, r.info().height)
}

#[test]
fn active_window_crops_to_the_window() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    let r = run(&h, h.app.dispatch(Action::ActiveWindow, None));
    assert!(matches!(r, Ok(Dispatched::Task(_))));
    assert_eq!(saved_size(tmp.path()), (4, 3));
    // window name pattern uses the process name
    let name = std::fs::read_dir(tmp.path().join("2026-11")).unwrap().next().unwrap().unwrap().file_name();
    assert!(name.to_string_lossy().starts_with("editor_"), "{name:?}");
}

#[test]
fn transparent_active_window_saves_the_window_bitmap() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |s| s.defaults.capture.transparent_window = true);
    *h.screen.window_image.lock().unwrap() = Some(window_bitmap(6, 5));
    run(&h, h.app.dispatch(Action::ActiveWindow, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (6, 5));
    // The target's process name still names the file, so the target info reached the task.
    let name = std::fs::read_dir(tmp.path().join("2026-11")).unwrap().next().unwrap().unwrap().file_name();
    assert!(name.to_string_lossy().starts_with("editor_"), "{name:?}");
}

#[test]
fn transparent_active_window_falls_back_to_the_crop_when_unsupported() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |s| s.defaults.capture.transparent_window = true);
    run(&h, h.app.dispatch(Action::ActiveWindow, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (4, 3));
}

#[test]
fn window_bitmap_is_ignored_when_transparent_is_off() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    *h.screen.window_image.lock().unwrap() = Some(window_bitmap(6, 5));
    run(&h, h.app.dispatch(Action::ActiveWindow, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (4, 3));
}

#[test]
fn transparent_custom_window_saves_the_window_bitmap() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |s| {
        s.defaults.capture.custom_window_title = "notes".into();
        s.defaults.capture.transparent_window = true;
    });
    *h.screen.window_image.lock().unwrap() = Some(window_bitmap(6, 5));
    run(&h, h.app.dispatch(Action::CustomWindow, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (6, 5));
}

#[test]
fn active_monitor_takes_the_monitor_under_the_window() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    run(&h, h.app.dispatch(Action::ActiveMonitor, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (8, 8));
}

/// Runs the session until its overlay is open.
async fn open_overlay<T>(overlay: &FakeOverlay, session: &mut (impl std::future::Future<Output = T> + Unpin)) {
    let start = std::time::Instant::now();
    while !overlay.is_open() {
        assert!(poll_once(&mut *session).await.is_none(), "the session ended before the overlay opened");
        assert!(start.elapsed() < std::time::Duration::from_secs(20), "the overlay never opened");
    }
}

/// The pointer position the region overlay opens with. The session is then cancelled.
fn opening_cursor(h: &H) -> (i32, i32) {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    pool.install(|| {
        block_on(async {
            let mut fut = h.app.dispatch(Action::RectangleRegion, None);
            open_overlay(&h.overlay, &mut fut).await;
            let cursor = h.overlay.views.lock().unwrap()[0].cursor;
            h.overlay.send(RegionInput::Key { key: RegionKey::Escape, mods: KeyMods::default() });
            assert!(matches!(fut.await, Err(AppError::Cancelled)));
            cursor
        })
    })
}

/// Two monitors of different sizes: the primary 8x8 at x 0, and a 6x4 at x 8. The saved size tells which was taken.
fn uneven_monitors() -> Vec<Frame> {
    vec![sized(0, 8, 8, 10, true), sized(8, 6, 4, 200, false)]
}

/// Records the clock each time the monitor in use is asked.
struct AskedAt {
    clock: Arc<dyn Clock>,
    asked: Mutex<Vec<String>>,
}

impl Monitors for AskedAt {
    fn list(&self) -> Result<Vec<laqta_ports::MonitorLayout>, PortError> {
        Err(PortError::Unsupported("monitor list".into()))
    }

    fn in_use(&self) -> BoxFuture<'_, Result<MonitorId, PortError>> {
        self.asked.lock().unwrap().push(format!("{:?}", self.clock.now()));
        Box::pin(async { Ok(MonitorId("m8".into())) })
    }
}

#[test]
fn active_monitor_takes_the_focused_window_over_the_monitor_in_use() {
    let tmp = TempDir::new().unwrap();
    let h = harness_with(tmp.path(), |_| {}, uneven_monitors());
    *h.monitors.in_use.lock().unwrap() = Ok(MonitorId("m0".into()));
    run(&h, h.app.dispatch(Action::ActiveMonitor, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (6, 4));
}

#[test]
fn active_monitor_without_a_focused_window_takes_the_monitor_in_use() {
    let tmp = TempDir::new().unwrap();
    let h = harness_with(tmp.path(), |_| {}, uneven_monitors());
    *h.hover.active.lock().unwrap() = None;
    *h.monitors.in_use.lock().unwrap() = Ok(MonitorId("m8".into()));
    run(&h, h.app.dispatch(Action::ActiveMonitor, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (6, 4));
}

#[test]
fn active_monitor_without_a_focused_window_or_monitor_in_use_takes_the_primary() {
    let tmp = TempDir::new().unwrap();
    let h = harness_with(tmp.path(), |_| {}, uneven_monitors());
    *h.hover.active.lock().unwrap() = None;
    run(&h, h.app.dispatch(Action::ActiveMonitor, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (8, 8));
}

#[test]
fn active_monitor_takes_the_first_by_position_when_no_monitor_is_primary() {
    let tmp = TempDir::new().unwrap();
    // Listed with the second monitor first, so only the position picks the first one.
    let frames = vec![sized(8, 6, 4, 200, false), sized(0, 8, 8, 10, false)];
    let h = harness_with(tmp.path(), |_| {}, frames);
    *h.hover.active.lock().unwrap() = None;
    run(&h, h.app.dispatch(Action::ActiveMonitor, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (8, 8));
}

#[test]
fn active_monitor_with_a_lookup_that_never_answers_takes_the_primary() {
    let tmp = TempDir::new().unwrap();
    let h = harness_with(tmp.path(), |_| {}, uneven_monitors());
    *h.hover.active.lock().unwrap() = None;
    h.monitors.never_answers.store(true, Ordering::SeqCst);
    run(&h, h.app.dispatch(Action::ActiveMonitor, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (8, 8));
}

#[test]
fn the_monitor_in_use_is_asked_after_the_capture_delay() {
    let tmp = TempDir::new().unwrap();
    let mut ports = Ports::fakes();
    let probe = Arc::new(AskedAt { clock: ports.clock.clone(), asked: Mutex::new(Vec::new()) });
    ports.monitors = probe.clone() as Arc<dyn Monitors>;
    ports.screen = Arc::new(FakeScreen::new(vec![frame(0, 10), frame(8, 200)]));
    let mut settings = Settings::default_for(tmp.path().to_path_buf());
    settings.screenshots_dir = tmp.path().to_path_buf();
    settings.defaults.capture.delay_ms = 250;
    let before = format!("{:?}", ports.clock.now());
    let overlay = Arc::new(FakeOverlay::default());
    ports.overlay = overlay.clone();
    let app = App::new(ports, settings);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    pool.install(|| {
        block_on(async {
            app.dispatch(Action::ActiveMonitor, None).await.unwrap();
            let after_active = probe.asked.lock().unwrap().clone();
            assert_eq!(after_active.len(), 1);
            assert_ne!(after_active[0], before, "the capture delay had moved the clock when the monitor was asked");

            let mut region = app.dispatch(Action::RectangleRegion, None);
            open_overlay(&overlay, &mut region).await;
            overlay.send(RegionInput::Key { key: RegionKey::Escape, mods: KeyMods::default() });
            assert!(matches!(region.await, Err(AppError::Cancelled)));
        })
    });
    let asked = probe.asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    assert_ne!(asked[1], asked[0], "a region asks after its own delay too");
}

#[test]
fn a_region_starts_on_the_monitor_in_use() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    *h.monitors.in_use.lock().unwrap() = Ok(MonitorId("m8".into()));
    // The centre of the second monitor, at x 8 to 16 and y 0 to 8.
    assert_eq!(opening_cursor(&h), (12, 4));
}

#[test]
fn a_region_does_not_wait_for_a_monitor_lookup_that_never_answers() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    h.monitors.never_answers.store(true, Ordering::SeqCst);
    // The primary monitor's centre, since no monitor is known to be in use.
    assert_eq!(opening_cursor(&h), (4, 4));
    assert_eq!(*h.monitors.in_use_calls.lock().unwrap(), 1);
}

#[test]
fn custom_region_and_missing_custom_region() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |s| s.defaults.capture.custom_region = Some(PhysRect { x: 6, y: 2, width: 5, height: 4 }));
    run(&h, h.app.dispatch(Action::CustomRegion, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (5, 4));
    let tmp2 = TempDir::new().unwrap();
    let h2 = harness(tmp2.path(), |_| {});
    assert!(matches!(run(&h2, h2.app.dispatch(Action::CustomRegion, None)), Err(AppError::Unsupported(_))));
}

#[test]
fn custom_window_matches_title() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |s| s.defaults.capture.custom_window_title = "notes".into());
    run(&h, h.app.dispatch(Action::CustomWindow, None)).unwrap();
    assert_eq!(saved_size(tmp.path()), (4, 3));
}

#[test]
fn region_then_last_region() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    pool.install(|| {
        block_on(async {
            let mut fut = h.app.dispatch(Action::RectangleRegion, None);
            while !h.overlay.is_open() {
                assert!(poll_once(&mut fut).await.is_none());
            }
            for i in [
                RegionInput::PointerMove { x: 1, y: 1 },
                RegionInput::PointerDown { x: 1, y: 1, button: Button::Left },
                RegionInput::PointerMove { x: 6, y: 5 },
                RegionInput::PointerUp { x: 6, y: 5, button: Button::Left },
            ] {
                h.overlay.send(i);
            }
            assert!(matches!(fut.await, Ok(Dispatched::Task(_))));
        })
    });
    run(&h, async {});
    let first = saved_size(tmp.path());
    assert_eq!(first.0, first.1 + 1);
    // LastRegion reuses the rect without opening the overlay.
    let shown_before = h.overlay.views.lock().unwrap().len();
    run(&h, h.app.dispatch(Action::LastRegion, None)).unwrap();
    assert_eq!(h.overlay.views.lock().unwrap().len(), shown_before);
    assert_eq!(std::fs::read_dir(tmp.path().join("2026-11")).unwrap().count(), 2);
}

/// Opens a region session on `h`, drags (1, 1) to (6, 5) and checks the drag only selects. Then `after` plays
/// the toolbar, and the capture's task runs to the end.
fn select_then(h: &H, after: Vec<RegionInput>) -> Result<Dispatched, AppError> {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let out = pool.install(|| {
        block_on(async {
            let mut fut = h.app.dispatch(Action::RectangleRegion, None);
            while !h.overlay.is_open() {
                assert!(poll_once(&mut fut).await.is_none());
            }
            for i in [
                RegionInput::PointerMove { x: 1, y: 1 },
                RegionInput::PointerDown { x: 1, y: 1, button: Button::Left },
                RegionInput::PointerMove { x: 6, y: 5 },
                RegionInput::PointerUp { x: 6, y: 5, button: Button::Left },
            ] {
                h.overlay.send(i);
            }
            assert!(poll_once(&mut fut).await.is_none(), "the drag only selects the region");
            assert!(h.overlay.is_open());
            for i in after {
                h.overlay.send(i);
            }
            fut.await
        })
    });
    run(h, async {});
    out
}

/// The kinds of after-capture step the task reported: "saved" and "copied".
fn steps_reported(events: &mut async_broadcast::Receiver<TaskEvent>) -> Vec<&'static str> {
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            TaskEvent::Saved { .. } => seen.push("saved"),
            TaskEvent::Copied { .. } => seen.push("copied"),
            TaskEvent::Pinned { .. } => seen.push("pinned"),
            _ => {}
        }
    }
    seen
}

#[test]
fn a_selected_region_runs_only_the_steps_of_the_toolbar_action() {
    // The default steps save and copy; each action replaces them.
    for (action, expected) in [
        (SelectionAction::Copy, vec!["copied"]),
        (SelectionAction::Save, vec!["saved"]),
        (SelectionAction::Pin, vec!["pinned"]),
        (SelectionAction::Default, vec!["saved", "copied"]),
    ] {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), |s| s.defaults.capture.region.show_tools_after_select = true);
        let mut events = h.app.events();

        let out = select_then(&h, vec![RegionInput::Command(RegionCommand::Finish(action))]);

        assert!(matches!(out, Ok(Dispatched::Task(_))), "{action:?}");
        assert_eq!(steps_reported(&mut events), expected, "{action:?}");
        assert_eq!(tmp.path().join("2026-11").exists(), expected.contains(&"saved"), "{action:?}");
    }
}

#[test]
fn the_annotated_crop_is_the_captured_image() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |s| s.defaults.capture.region.show_tools_after_select = true);
    let annotated = Bitmap::new(3, 2, PixelFormat::Rgba8, vec![5u8; 24].into()).unwrap();

    select_then(&h, vec![RegionInput::Annotated(annotated), RegionInput::Command(RegionCommand::Finish(SelectionAction::Save))]).unwrap();

    assert_eq!(saved_size(tmp.path()), (3, 2), "the edited crop, not the 6 x 5 region");
}

#[test]
fn lens_on_the_toolbar_opens_the_marked_selection_in_lens_and_captures_nothing() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |s| s.defaults.capture.region.show_tools_after_select = true);
    let mut events = h.app.events();
    let annotated = Bitmap::new(3, 2, PixelFormat::Rgba8, vec![5u8; 24].into()).unwrap();

    let out = select_then(&h, vec![RegionInput::Annotated(annotated), RegionInput::Command(RegionCommand::Finish(SelectionAction::Lens))]);

    assert_eq!(out.unwrap(), Dispatched::Done);
    assert_eq!(*h.tools.lens.lock().unwrap(), vec![(3, 2, None)], "the marked crop, with no file behind it");
    assert!(steps_reported(&mut events).is_empty());
    assert!(!tmp.path().join("2026-11").exists(), "nothing is saved");
}

#[test]
fn region_cancel_is_cancelled() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let r = pool.install(|| {
        block_on(async {
            let mut fut = h.app.dispatch(Action::RectangleRegion, None);
            while !h.overlay.is_open() {
                assert!(poll_once(&mut fut).await.is_none());
            }
            h.overlay.send(RegionInput::Key { key: RegionKey::Escape, mods: KeyMods::default() });
            fut.await
        })
    });
    assert!(matches!(r, Err(AppError::Cancelled)));
}

#[test]
fn windows_open_through_the_tool_host() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    for a in [Action::OpenMainWindow, Action::OpenSettings, Action::OpenHistory, Action::OpenImageHistory] {
        assert_eq!(run(&h, h.app.dispatch(a, None)).unwrap(), Dispatched::Done);
    }
    assert_eq!(
        *h.tools.opened.lock().unwrap(),
        vec![ToolWindow::Main, ToolWindow::Settings, ToolWindow::History, ToolWindow::ImageHistory]
    );
}

#[test]
fn disable_hotkeys_toggles() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    assert_eq!(run(&h, h.app.dispatch(Action::DisableHotkeys, None)).unwrap(), Dispatched::HotkeysToggled(true));
    assert!(h.app.settings().disable_hotkeys);
    assert_eq!(run(&h, h.app.dispatch(Action::DisableHotkeys, None)).unwrap(), Dispatched::HotkeysToggled(false));
}

#[test]
fn workflow_settings_apply() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |s| {
        s.workflows[0].patch.image =
            Some(laqta_domain::workflow::ImageSettings { format: laqta_domain::ImageFormat::Bmp, ..Default::default() });
    });
    let wf = h.app.settings().workflows[0].id;
    run(&h, h.app.dispatch(Action::PrintScreen, Some(wf))).unwrap();
    let name = std::fs::read_dir(tmp.path().join("2026-11")).unwrap().next().unwrap().unwrap().file_name();
    assert!(name.to_string_lossy().ends_with(".bmp"), "{name:?}");
}

#[test]
fn print_screen_joins_monitors_of_different_scales_as_the_layout_setting_says() {
    // Pixel (20, 5) is in the first monitor's room for MatchSizes, in the gap for KeepPositions and on the
    // second monitor for SideBySide, where the gap column is removed.
    let cases = [
        (FullScreenLayout::MatchSizes, (64, 18), [60, 60, 60, 255]),
        (FullScreenLayout::KeepPositions, (64, 18), [0, 0, 0, 0]),
        (FullScreenLayout::SideBySide, (48, 18), [200, 200, 200, 255]),
    ];
    for (layout, size, at_20_5) in cases {
        let tmp = TempDir::new().unwrap();
        let h = harness_with(tmp.path(), |s| s.defaults.capture.full_screen_layout = layout, mixed_scale_frames());
        *h.monitors.list.lock().unwrap() = Ok(mixed_scale_layouts());

        run(&h, h.app.dispatch(Action::PrintScreen, None)).unwrap();

        let (width, height, pixels) = saved_rgba(tmp.path());
        assert_eq!((width, height), size, "{layout:?}");
        assert_eq!(rgba_at(&pixels, width, 20, 5), at_20_5, "{layout:?}");
    }
}

#[test]
fn a_last_region_that_was_the_full_screen_is_joined_the_same_way_again() {
    let tmp = TempDir::new().unwrap();
    let h = harness_with(tmp.path(), |_| {}, mixed_scale_frames());
    *h.monitors.list.lock().unwrap() = Ok(mixed_scale_layouts());
    run(&h, async {
        let mut fut = h.app.dispatch(Action::RectangleRegion, None);
        while !h.overlay.is_open() {
            assert!(poll_once(&mut fut).await.is_none());
        }
        h.overlay.send(RegionInput::Command(RegionCommand::Fullscreen));
        fut.await.unwrap()
    });
    run(&h, h.app.dispatch(Action::LastRegion, None)).unwrap();

    let files: Vec<_> = std::fs::read_dir(tmp.path().join("2026-11")).unwrap().map(|f| f.unwrap().path()).collect();
    assert_eq!(files.len(), 2, "{files:?}");
    let read = |path: &Path| {
        let mut reader = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap())).read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut buf).unwrap();
        buf
    };
    assert!(read(&files[0]) == read(&files[1]), "the repeated capture is the same picture");
}

#[test]
fn print_screen_keeps_the_positions_when_the_monitor_list_fails() {
    let tmp = TempDir::new().unwrap();
    let h = harness_with(tmp.path(), |_| {}, mixed_scale_frames());
    *h.monitors.list.lock().unwrap() = Err(PortError::Unsupported("the monitor list".to_owned()));

    run(&h, h.app.dispatch(Action::PrintScreen, None)).unwrap();

    let (width, height, pixels) = saved_rgba(tmp.path());
    assert_eq!((width, height), (64, 18));
    assert_eq!(rgba_at(&pixels, width, 20, 5), [0, 0, 0, 0], "the gap stays empty");
    assert_eq!(rgba_at(&pixels, width, 4, 4), [60, 60, 60, 255]);
    assert_eq!(rgba_at(&pixels, width, 40, 4), [200, 200, 200, 255]);
}

#[test]
fn a_custom_area_on_a_monitor_follows_that_monitor_when_it_moves() {
    // The area is measured from its monitor's corner, so it reads that monitor's pixels wherever the monitor sits.
    for origin in [8, 20] {
        let tmp = TempDir::new().unwrap();
        let mut moved = scaled_frame(origin, 0, 8, 8, 1.0, 200);
        moved.monitor.id = MonitorId("right".to_owned());
        let h = harness_with(
            tmp.path(),
            |s| {
                s.defaults.capture.custom_region = Some(PhysRect { x: 2, y: 2, width: 4, height: 4 });
                s.defaults.capture.custom_region_monitor = Some("right".to_owned());
            },
            vec![scaled_frame(0, 0, 8, 8, 1.0, 10), moved],
        );
        run(&h, h.app.dispatch(Action::CustomRegion, None)).unwrap();
        let (width, height, pixels) = saved_rgba(tmp.path());
        assert_eq!((width, height), (4, 4), "the monitor at {origin}");
        assert_eq!(rgba_at(&pixels, width, 0, 0), [200, 200, 200, 255], "the monitor at {origin}");
    }
}

#[test]
fn a_custom_area_whose_monitor_is_not_connected_captures_nothing() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |s| {
        s.defaults.capture.custom_region = Some(PhysRect { x: 2, y: 2, width: 4, height: 4 });
        s.defaults.capture.custom_region_monitor = Some("DP-2".to_owned());
    });
    let result = run(&h, h.app.dispatch(Action::CustomRegion, None));
    assert!(
        matches!(&result, Err(AppError::Unsupported(message)) if message.as_str() == "The monitor for the custom area (DP-2) isn't connected. Choose another under Capture in Settings.")
    );
    assert!(!tmp.path().join("2026-11").exists(), "nothing is saved");
}

#[test]
fn a_last_region_on_a_monitor_that_is_gone_asks_for_a_new_one() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |s| s.defaults.capture.delay_ms = 3000);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    // The first region is drawn on the second monitor, which is unplugged afterwards.
    pool.install(|| {
        block_on(async {
            let mut fut = h.app.dispatch(Action::RectangleRegion, None);
            while !h.overlay.is_open() {
                assert!(poll_once(&mut fut).await.is_none());
            }
            for i in [
                RegionInput::PointerMove { x: 9, y: 1 },
                RegionInput::PointerDown { x: 9, y: 1, button: Button::Left },
                RegionInput::PointerMove { x: 14, y: 5 },
                RegionInput::PointerUp { x: 14, y: 5, button: Button::Left },
            ] {
                h.overlay.send(i);
            }
            assert!(matches!(fut.await, Ok(Dispatched::Task(_))));
        })
    });
    run(&h, async {});
    *h.screen.result.lock().unwrap() = Ok(vec![frame(0, 10)]);

    // The last region is on no monitor now, so LastRegion opens the overlay for a new one.
    pool.install(|| {
        block_on(async {
            let mut fut = h.app.dispatch(Action::LastRegion, None);
            while !h.overlay.is_open() {
                assert!(poll_once(&mut fut).await.is_none(), "the last region was reused");
            }
            for i in [
                RegionInput::PointerMove { x: 1, y: 1 },
                RegionInput::PointerDown { x: 1, y: 1, button: Button::Left },
                RegionInput::PointerMove { x: 6, y: 5 },
                RegionInput::PointerUp { x: 6, y: 5, button: Button::Left },
            ] {
                h.overlay.send(i);
            }
            assert!(matches!(fut.await, Ok(Dispatched::Task(_))));
        })
    });
    run(&h, async {});
    let files = std::fs::read_dir(tmp.path().join("2026-11")).unwrap();
    let mut names: Vec<String> = files.map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    let seconds: Vec<u32> = names.iter().map(|n| n.trim_end_matches(".png").rsplit('-').next().unwrap().parse().unwrap()).collect();
    assert_eq!(seconds.len(), 2);
    assert_eq!(seconds[1] - seconds[0], 3, "the capture delay passes once: {names:?}");
}

/// The routing table: every action returns without hanging or panicking. Region-selecting actions
/// (which wait for overlay input) are covered above.
#[test]
fn every_action_routes() {
    // Region selections wait on the overlay; recordings start a driver that runs until stopped.
    let waits = [
        Action::RectangleRegion,
        Action::RectangleLight,
        Action::RectangleTransparent,
        Action::LastRegion,
        Action::ScreenRecorder,
        Action::ScreenRecorderActiveWindow,
        Action::StartScreenRecorder,
        Action::ScreenRecorderGif,
        Action::ScreenRecorderGifActiveWindow,
        Action::StartScreenRecorderGif,
        // Scrolling capture waits on the overlay; auto capture keeps a timer loop running.
        Action::ScrollingCapture,
        Action::AutoCapture,
        Action::StartAutoCapture,
        // Tools that select a region first.
        Action::ScreenColorPicker,
        Action::Ruler,
        Action::PinToScreen,
        Action::PinToScreenFromScreen,
        Action::Ocr,
        Action::QrCodeScanRegion,
        Action::AnalyzeImage,
        Action::Lens,
        Action::RemoveBackground,
    ];
    for &a in Action::ALL.iter().filter(|a| !waits.contains(a)) {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), |_| {});
        let r = run(&h, h.app.dispatch(a, None));
        match a {
            Action::ExitLaqta => assert_eq!(r.unwrap(), Dispatched::Exit),
            Action::CustomRegion | Action::CustomWindow => assert!(r.is_err()),
            _ => {
                if let Err(e) = &r {
                    assert!(matches!(e, AppError::Unsupported(_)), "{a:?}: {e:?}");
                    // The catch-all's answer means the action has no route, which this table is here to catch.
                    if let AppError::Unsupported(why) = e {
                        assert!(!why.ends_with("is not available yet"), "{a:?} has no route: {why}");
                    }
                }
            }
        }
    }
}

#[test]
fn tool_actions_open_their_windows() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    for (action, kind) in [
        (Action::ColorPicker, laqta_ports::ToolKind::ColorPicker),
        (Action::HashCheck, laqta_ports::ToolKind::HashCheck),
        (Action::IndexFolder, laqta_ports::ToolKind::IndexFolder),
        (Action::NetworkMonitor, laqta_ports::ToolKind::NetworkMonitor),
    ] {
        assert_eq!(run(&h, h.app.dispatch(action, None)).unwrap(), Dispatched::Done);
        assert_eq!(h.tools.opened.lock().unwrap().last(), Some(&ToolWindow::Tool(kind, Vec::new())));
    }
}

#[test]
fn pins_and_highlighter() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path(), |_| {});
    h.tools.pins.lock().unwrap().push((4, 4));
    run(&h, h.app.dispatch(Action::PinToScreenCloseAll, None)).unwrap();
    assert!(h.tools.pins.lock().unwrap().is_empty());
    run(&h, h.app.dispatch(Action::MouseHighlighter, None)).unwrap();
    assert!(laqta_ports::PointerHighlighter::is_enabled(&*h.highlighter));
    run(&h, h.app.dispatch(Action::MouseHighlighter, None)).unwrap();
    assert!(!laqta_ports::PointerHighlighter::is_enabled(&*h.highlighter));
}
