#![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::unwrap_used)]

//! Recording session: the start actions and their areas, the countdown, pause and resume, stop and abort, the
//! fixed duration, an encoder that dies, and the hand-off of the finished file to Task. The driver is a spawned
//! future that runs until it is told to stop (or its duration runs out), so each test steps the spawned futures
//! one poll at a time.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_broadcast::Receiver;
use futures_lite::future::{block_on, poll_once};
use laqta_app::{App, Dispatched, Ports};
use laqta_domain::record::{AudioDevice, AudioSource, Container, RecordSpec, RecordingSettings, VideoCodec};
use laqta_domain::region::{Button, HoverTarget, RegionInput, TargetKind};
use laqta_domain::workflow::{AfterCaptureTasks, TaskSettingsPatch, Workflow, WorkflowId};
use laqta_domain::{Action, Bitmap, Frame, Monitor, MonitorId, PhysRect, PixelFormat, Settings};
use laqta_ports::fakes::{
    ClipboardBehaviour, FakeClipboard, FakeHoverSource, FakeMedia, FakeNotifier, FakeOverlay, FakeScreen, FakeScreenStream, FakeShell,
    InlineSpawner,
};
use laqta_ports::{
    AppError, BoxFuture, Media, MediaInfo, Notifier, PortError, RecordingHandle, RecordingInput, ScreenStream, TaskEvent, TaskId,
    TaskStatus, Toast, TranscodeSpec,
};
use tempfile::TempDir;

struct H {
    app: Arc<App>,
    screen: Arc<FakeScreen>,
    highlighter: Arc<laqta_ports::fakes::FakeHighlighter>,
    overlay: Arc<FakeOverlay>,
    spawner: Arc<InlineSpawner>,
    media: Arc<FakeMedia>,
    stream: Arc<FakeScreenStream>,
    hover: Arc<FakeHoverSource>,
    clipboard: Arc<FakeClipboard>,
    shell: Arc<FakeShell>,
    notifier: Arc<FakeNotifier>,
    monitors: Arc<laqta_ports::fakes::FakeMonitors>,
    events: Receiver<TaskEvent>,
    /// Every event seen so far, in order.
    log: Vec<TaskEvent>,
    /// Spawned futures that have not finished: the drivers of running recordings, and the Task jobs they submit.
    running: Vec<BoxFuture<'static, ()>>,
}

/// Runs a test body inside a 2-thread compute pool. Region selection composes frames there (ADR 024).
fn in_pool(body: impl FnOnce() + Send) {
    rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap().install(body);
}

fn frame(x: i32, colour: u8) -> Frame {
    Frame {
        monitor: Monitor {
            id: MonitorId(format!("m{x}")),
            name: format!("M{x}"),
            rect: PhysRect { x, y: 0, width: 8, height: 8 },
            scale: 1.0,
            primary: x == 0,
        },
        image: Bitmap::new(8, 8, PixelFormat::Bgra8, vec![colour; 256].into()).unwrap(),
    }
}

/// The window the active-window actions pick: 4 wide and 3 high, so the even area is 4x2.
fn window() -> HoverTarget {
    HoverTarget {
        handle: 0,
        rect: PhysRect { x: 9, y: 1, width: 4, height: 3 },
        title: "Notes - Editor".into(),
        process: "editor".into(),
        kind: TargetKind::Window,
    }
}

/// Ports a test swaps in for the fakes the harness builds. A swapped port is used by the app; the fake of the same
/// name in `H` then sees nothing.
#[derive(Default)]
struct Swap {
    stream: Option<Arc<dyn ScreenStream>>,
    media: Option<Arc<dyn Media>>,
    notifier: Option<Arc<dyn Notifier>>,
}

/// The monitor at `x`, as the monitor list reports it.
fn layout(x: i32) -> laqta_ports::MonitorLayout {
    let monitor = frame(x, 0).monitor;
    let room = monitor.rect;
    laqta_ports::MonitorLayout { monitor, logical: laqta_ports::LogicalRect::default(), room }
}

fn harness(dir: &Path, edit: impl FnOnce(&mut Settings)) -> H {
    harness_with(dir, edit, Swap::default())
}

fn harness_with(dir: &Path, edit: impl FnOnce(&mut Settings), swap: Swap) -> H {
    let screen = Arc::new(FakeScreen::new(vec![frame(0, 10), frame(8, 200)]));
    let overlay = Arc::new(FakeOverlay::default());
    let highlighter = Arc::new(laqta_ports::fakes::FakeHighlighter::default());
    let spawner = Arc::new(InlineSpawner::default());
    let hover = Arc::new(FakeHoverSource::new(vec![window()]));
    *hover.active.lock().unwrap() = Some(window());
    let monitors = Arc::new(laqta_ports::fakes::FakeMonitors::default());
    *monitors.list.lock().unwrap() = Ok(vec![layout(0), layout(8)]);
    let stream = Arc::new(FakeScreenStream::default());
    let media = Arc::new(FakeMedia::default());
    let clipboard = Arc::new(FakeClipboard::new(ClipboardBehaviour::Succeed));
    let shell = Arc::new(FakeShell::default());
    let notifier = Arc::new(FakeNotifier::default());
    let ports = Ports {
        screen: screen.clone(),
        clipboard: clipboard.clone(),
        shell: shell.clone(),
        spawner: spawner.clone(),
        overlay: overlay.clone(),
        media: swap.media.unwrap_or_else(|| media.clone()),
        stream: swap.stream.unwrap_or_else(|| stream.clone()),
        highlighter: highlighter.clone(),
        hover: hover.clone(),
        monitors: monitors.clone(),
        notifier: swap.notifier.unwrap_or_else(|| notifier.clone()),
        ..Ports::fakes()
    };
    let mut settings = Settings::default_for(dir.to_path_buf());
    settings.screenshots_dir = dir.to_path_buf();
    settings.defaults.capture.region.min_size = 2;
    // Drawing the area ends the selection at once; there is no capture toolbar to confirm it.
    settings.defaults.capture.region.show_tools_after_select = false;
    edit(&mut settings);
    let app = App::new(ports, settings);
    let events = app.events();
    H {
        app,
        screen,
        highlighter,
        overlay,
        spawner,
        media,
        stream,
        hover,
        clipboard,
        shell,
        notifier,
        monitors,
        events,
        log: Vec::new(),
        running: Vec::new(),
    }
}

/// Polls every spawned future once, keeping the ones that are still running. A driver with nothing due does not
/// move, and a driver with a command or a second due takes one step.
fn step(h: &mut H) {
    h.running.extend(h.spawner.take_spawned());
    h.running.retain_mut(|job| block_on(poll_once(job)).is_none());
}

/// Steps until nothing runs: the driver ended (after a stop, an abort, its fixed duration or a crash) and the job it
/// submitted has finished.
fn settle(h: &mut H) {
    for _ in 0..50 {
        step(h);
        if h.running.is_empty() && h.spawner.spawned.lock().unwrap().is_empty() {
            return;
        }
    }
    panic!("still running after 50 steps; media calls: {:?}", calls(h));
}

/// Every event so far, in order.
fn events(h: &mut H) -> Vec<TaskEvent> {
    while let Ok(event) = h.events.try_recv() {
        h.log.push(event);
    }
    h.log.clone()
}

fn calls(h: &H) -> Vec<String> {
    h.media.calls.lock().unwrap().clone()
}

/// A start action that needs no drawn area.
fn start(h: &H, action: Action) -> Result<Dispatched, AppError> {
    block_on(h.app.dispatch(action, None))
}

/// A start action that draws an area: the overlay opens, the user's `inputs` play, and the action completes.
fn start_drawn(h: &H, action: Action, inputs: Vec<RegionInput>) -> Result<Dispatched, AppError> {
    let mut fut = h.app.dispatch(action, None);
    block_on(async {
        while !h.overlay.is_open() {
            assert!(poll_once(&mut fut).await.is_none(), "the action finished before the overlay opened");
        }
        for input in inputs {
            h.overlay.send(input);
        }
        fut.await
    })
}

/// A drag from (1, 1) to (6, 5): a 6x5 area, which becomes 6x4.
fn drag() -> Vec<RegionInput> {
    vec![
        RegionInput::PointerMove { x: 1, y: 1 },
        RegionInput::PointerDown { x: 1, y: 1, button: Button::Left },
        RegionInput::PointerMove { x: 6, y: 5 },
        RegionInput::PointerUp { x: 6, y: 5, button: Button::Left },
    ]
}

/// The id of the recording, from its `RecordingStarted` event.
fn recording_id(h: &mut H) -> TaskId {
    events(h)
        .iter()
        .find_map(|event| match event {
            TaskEvent::RecordingStarted { id, .. } => Some(*id),
            _ => None,
        })
        .expect("the recording started")
}

fn custom_region(s: &mut Settings) {
    s.defaults.capture.custom_region = Some(PhysRect { x: 6, y: 2, width: 5, height: 4 });
}

#[test]
fn custom_region_starts_with_an_even_size() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), custom_region);
        assert_eq!(start(&h, Action::ScreenRecorderCustomRegion).unwrap(), Dispatched::Done);
        assert_eq!(calls(&h), vec!["start X264 4x4".to_owned()]);
        assert!(h.app.is_recording());
        assert!(tmp.path().join("2026-11").is_dir(), "the output folder is made before the encoder starts");
    });
}

#[test]
fn an_unnamed_camera_is_the_first_one_the_stream_lists() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let camera_on = |s: &mut Settings| {
            custom_region(s);
            s.defaults.recording.camera.enabled = true;
        };
        // A platform that lists cameras: the first one is named for the recorder.
        let h = harness(tmp.path(), camera_on);
        *h.stream.cameras.lock().unwrap() = Some(vec!["Integrated Camera".into(), "USB Camera".into()]);
        assert_eq!(start(&h, Action::ScreenRecorderCustomRegion).unwrap(), Dispatched::Done);
        assert_eq!(calls(&h), vec!["start X264 4x4 camera=Integrated Camera".to_owned()]);
        // A platform whose recorder picks the camera itself: the name stays empty.
        let h = harness(tmp.path(), camera_on);
        assert_eq!(start(&h, Action::ScreenRecorderCustomRegion).unwrap(), Dispatched::Done);
        assert_eq!(calls(&h), vec!["start X264 4x4 camera=".to_owned()]);
        // A camera the user named is kept.
        let h = harness(tmp.path(), |s| {
            camera_on(s);
            s.defaults.recording.camera.device = "USB Camera".into();
        });
        *h.stream.cameras.lock().unwrap() = Some(vec!["Integrated Camera".into()]);
        assert_eq!(start(&h, Action::ScreenRecorderCustomRegion).unwrap(), Dispatched::Done);
        assert_eq!(calls(&h), vec!["start X264 4x4 camera=USB Camera".to_owned()]);
    });
}

#[test]
fn drawn_region_starts_with_an_even_size() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), |_| {});
        assert_eq!(start_drawn(&h, Action::ScreenRecorder, drag()).unwrap(), Dispatched::Done);
        assert_eq!(calls(&h), vec!["start X264 6x4".to_owned()]);
    });
}

#[test]
fn active_window_records_the_window_rect() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), |_| {});
        assert_eq!(start(&h, Action::ScreenRecorderActiveWindow).unwrap(), Dispatched::Done);
        assert_eq!(calls(&h), vec!["start X264 4x2".to_owned()]);
    });
}

#[test]
fn missing_custom_region_is_unsupported() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), |_| {});
        assert!(matches!(start(&h, Action::ScreenRecorderCustomRegion), Err(AppError::Unsupported(_))));
        assert!(!h.app.is_recording());
        assert!(calls(&h).is_empty());
    });
}

#[test]
fn countdown_emits_one_event_per_second() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.countdown_secs = 3;
        });
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        let seen = events(&mut h);
        let countdown: Vec<u32> = seen
            .iter()
            .filter_map(|event| match event {
                TaskEvent::RecordingCountdown { seconds_left, .. } => Some(*seconds_left),
                _ => None,
            })
            .collect();
        assert_eq!(countdown, vec![3, 2, 1]);
        let started = seen.iter().position(|e| matches!(e, TaskEvent::RecordingStarted { .. })).unwrap();
        let last_count = seen.iter().rposition(|e| matches!(e, TaskEvent::RecordingCountdown { .. })).unwrap();
        assert!(last_count < started, "the countdown ends before the recording starts");
        assert_eq!(calls(&h), vec!["start X264 4x4".to_owned()]);
    });
}

#[test]
fn gif_routes_use_the_gif_codec() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), custom_region);
        assert_eq!(start(&h, Action::ScreenRecorderGifCustomRegion).unwrap(), Dispatched::Done);
        assert_eq!(calls(&h), vec!["start Gif 4x4".to_owned()]);
    });
}

#[test]
fn stop_hands_the_file_to_task() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        let recording = recording_id(&mut h);

        h.app.recording_stop();
        settle(&mut h);

        let seen = events(&mut h);
        let stopped = seen.iter().find_map(|e| match e {
            TaskEvent::RecordingStopped { path, .. } => Some(path.clone()),
            _ => None,
        });
        let path = stopped.expect("RecordingStopped");
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("mp4"));
        let file_task = seen
            .iter()
            .find_map(|e| match e {
                TaskEvent::Saved { id, .. } => Some(*id),
                _ => None,
            })
            .expect("the file is reported as saved");
        assert_ne!(file_task, recording, "the file goes through a Task job of its own");
        assert!(seen.iter().any(|e| matches!(e, TaskEvent::Notified { id } if *id == file_task)));
        assert!(seen.iter().any(|e| matches!(e, TaskEvent::StatusChanged { id, status: TaskStatus::Completed } if *id == file_task)));
        assert_eq!(h.notifier.toasts.lock().unwrap().first().unwrap().path.as_deref(), Some(path.as_path()));
        assert_eq!(calls(&h), vec!["start X264 4x4".to_owned(), "stop".to_owned()]);
        assert!(!h.app.is_recording());
    });
}

#[test]
fn saved_file_runs_copy_and_reveal_steps() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.after_capture = AfterCaptureTasks::COPY_FILE_TO_CLIPBOARD
                | AfterCaptureTasks::COPY_FILE_PATH_TO_CLIPBOARD
                | AfterCaptureTasks::SHOW_IN_EXPLORER;
        });
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        h.app.recording_stop();
        settle(&mut h);

        let seen = events(&mut h);
        let file_task = seen
            .iter()
            .find_map(|e| match e {
                TaskEvent::Saved { id, .. } => Some(*id),
                _ => None,
            })
            .expect("the file is reported as saved");
        assert!(seen.iter().any(|e| matches!(e, TaskEvent::FileCopied { id } if *id == file_task)));
        assert!(
            !seen.iter().any(|e| matches!(e, TaskEvent::PathCopied { id, .. } if *id == file_task)),
            "the file copy wins over the path copy, as for an image"
        );
        assert!(seen.iter().any(|e| matches!(e, TaskEvent::Revealed { id, .. } if *id == file_task)));
        assert!(seen.iter().any(|e| matches!(e, TaskEvent::StatusChanged { id, status: TaskStatus::Completed } if *id == file_task)));
        assert_eq!(h.clipboard.files.lock().unwrap().len(), 1);
        assert_eq!(h.shell.revealed.lock().unwrap().len(), 1);
    });
}

#[test]
fn pause_and_resume_pass_through_to_the_encoder() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();

        h.app.recording_pause();
        step(&mut h);
        h.app.recording_resume();
        step(&mut h);
        h.app.recording_stop();
        settle(&mut h);

        let seen = events(&mut h);
        let paused = seen.iter().position(|e| matches!(e, TaskEvent::RecordingPaused { .. })).expect("paused");
        let resumed = seen.iter().position(|e| matches!(e, TaskEvent::RecordingResumed { .. })).expect("resumed");
        assert!(paused < resumed);
        assert_eq!(calls(&h), vec!["start X264 4x4", "pause", "resume", "stop"]);
    });
}

#[test]
fn mutes_toggle_per_source_and_report_the_sound() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        *h.media.audio_sources.lock().unwrap() = vec![AudioSource::Microphone, AudioSource::System];
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        step(&mut h);

        h.app.recording_toggle_mute(AudioSource::Microphone);
        step(&mut h);
        assert_eq!(start(&h, Action::ToggleRecordingSystemAudio).unwrap(), Dispatched::Done);
        step(&mut h);
        h.app.recording_toggle_mute(AudioSource::Microphone);
        step(&mut h);
        h.app.recording_stop();
        settle(&mut h);

        let sound: Vec<Vec<AudioSource>> = events(&mut h)
            .into_iter()
            .filter_map(|e| match e {
                TaskEvent::RecordingSound { sources, muted, .. } => {
                    assert_eq!(sources, vec![AudioSource::Microphone, AudioSource::System]);
                    Some(muted)
                }
                _ => None,
            })
            .collect();
        let both = vec![AudioSource::Microphone, AudioSource::System];
        assert_eq!(sound, vec![vec![], vec![AudioSource::Microphone], both, vec![AudioSource::System]]);
        assert_eq!(calls(&h), vec!["start X264 4x4", "mute Microphone true", "mute System true", "mute Microphone false", "stop"]);
    });
}

#[test]
fn a_mute_before_the_encoder_runs_applies_once_it_does() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        *h.media.audio_sources.lock().unwrap() = vec![AudioSource::Microphone, AudioSource::System];
        *h.media.slow_start.lock().unwrap() = true;
        // Pressed while the encoder starts, as during the countdown: the microphone muted, system sound muted and
        // unmuted again.
        let mut fut = h.app.dispatch(Action::ScreenRecorderCustomRegion, None);
        assert_pending(&mut fut);
        h.app.recording_toggle_mute(AudioSource::Microphone);
        h.app.recording_toggle_mute(AudioSource::System);
        h.app.recording_toggle_mute(AudioSource::System);
        assert_eq!(block_on(fut).unwrap(), Dispatched::Done);
        step(&mut h);
        h.app.recording_stop();
        settle(&mut h);
        let sound: Vec<Vec<AudioSource>> = events(&mut h)
            .into_iter()
            .filter_map(|e| match e {
                TaskEvent::RecordingSound { muted, .. } => Some(muted),
                _ => None,
            })
            .collect();
        assert_eq!(sound, vec![vec![AudioSource::Microphone]]);
        assert_eq!(calls(&h), vec!["start X264 4x4", "mute Microphone true", "stop"]);
    });
}

#[test]
fn a_mute_for_a_source_the_recording_lacks_does_nothing() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        step(&mut h);
        h.app.recording_toggle_mute(AudioSource::Microphone);
        step(&mut h);
        h.app.recording_stop();
        settle(&mut h);
        assert!(!events(&mut h).iter().any(|e| matches!(e, TaskEvent::RecordingSound { .. })));
        assert_eq!(calls(&h), vec!["start X264 4x4", "stop"]);
    });
}

#[test]
fn pause_action_toggles_pause_and_resume() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();

        assert_eq!(start(&h, Action::PauseScreenRecording).unwrap(), Dispatched::Done);
        step(&mut h);
        assert_eq!(start(&h, Action::PauseScreenRecording).unwrap(), Dispatched::Done);
        step(&mut h);
        h.app.recording_stop();
        settle(&mut h);

        let seen = events(&mut h);
        assert!(seen.iter().any(|e| matches!(e, TaskEvent::RecordingPaused { .. })));
        assert!(seen.iter().any(|e| matches!(e, TaskEvent::RecordingResumed { .. })));
        assert_eq!(calls(&h), vec!["start X264 4x4", "pause", "resume", "stop"]);
    });
}

#[test]
fn abort_reports_cancelled_and_hands_nothing_to_task() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();

        h.app.recording_abort();
        settle(&mut h);

        let seen = events(&mut h);
        assert!(seen.iter().any(|e| matches!(e, TaskEvent::RecordingFailed { error: AppError::Cancelled, partial: None, .. })));
        assert!(!seen.iter().any(|e| matches!(e, TaskEvent::Saved { .. } | TaskEvent::RecordingStopped { .. })));
        assert!(h.spawner.spawned.lock().unwrap().is_empty());
        assert_eq!(calls(&h), vec!["start X264 4x4".to_owned(), "abort".to_owned()]);
        assert!(!h.app.is_recording());
        assert!(h.notifier.toasts.lock().unwrap().is_empty(), "an abort is the user's choice, so it shows no toast");
    });
}

#[test]
fn second_start_stops_the_running_recording() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();

        assert_eq!(start(&h, Action::ScreenRecorderCustomRegion).unwrap(), Dispatched::Done);
        settle(&mut h);

        assert_eq!(calls(&h), vec!["start X264 4x4".to_owned(), "stop".to_owned()]);
        assert!(!h.app.is_recording());
    });
}

#[test]
fn fixed_duration_stops_by_itself() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.fixed_duration_secs = 2;
        });
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        settle(&mut h);

        let seen = events(&mut h);
        let ticks: Vec<u32> = seen
            .iter()
            .filter_map(|e| match e {
                TaskEvent::RecordingTick { elapsed_secs, .. } => Some(*elapsed_secs),
                _ => None,
            })
            .collect();
        assert_eq!(ticks, vec![1, 2]);
        assert!(seen.iter().any(|e| matches!(e, TaskEvent::RecordingStopped { .. })));
        assert_eq!(calls(&h), vec!["start X264 4x4".to_owned(), "stop".to_owned()]);
        assert!(!h.app.is_recording());
    });
}

#[test]
fn crashed_encoder_reports_failure_with_the_partial_file() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        *h.media.crash.lock().unwrap() = true;
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        settle(&mut h);

        let seen = events(&mut h);
        let partial = seen.iter().find_map(|e| match e {
            TaskEvent::RecordingFailed { error: AppError::Io(_), partial: Some(path), .. } => Some(path.clone()),
            _ => None,
        });
        let partial = partial.expect("RecordingFailed with the partial file");
        assert_eq!(partial.extension().and_then(|e| e.to_str()), Some("mp4"));
        assert!(!seen.iter().any(|e| matches!(e, TaskEvent::Saved { .. } | TaskEvent::RecordingStopped { .. })));
        assert!(h.spawner.spawned.lock().unwrap().is_empty());
        assert!(!h.app.is_recording());
        let toasts = h.notifier.toasts.lock().unwrap();
        assert_eq!(toasts.len(), 1, "a failed recording shows one toast");
        assert_eq!(toasts[0].title, "Recording failed");
        assert!(toasts[0].body.contains("recorder stopped"), "the toast says why: {}", toasts[0].body);
    });
}

#[test]
fn a_recording_whose_source_stopped_says_why() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        *h.media.crash.lock().unwrap() = true;
        *h.media.crash_reason.lock().unwrap() = Some("the screen share stopped (target not found)".into());
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        settle(&mut h);

        let toasts = h.notifier.toasts.lock().unwrap();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].body, "The screen share stopped (target not found)");
    });
}

#[test]
fn last_recording_area_is_reused_without_asking() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        h.app.recording_stop();
        settle(&mut h);

        assert_eq!(start(&h, Action::StartScreenRecorder).unwrap(), Dispatched::Done);
        assert!(!h.overlay.is_open(), "the last area is used, so no overlay opens");
        assert_eq!(calls(&h), vec!["start X264 4x4".to_owned(), "stop".to_owned(), "start X264 4x4".to_owned()]);
    });
}

/// The monitor at `x` with ID `m8`, as the list reports it once it is moved to `x`.
fn moved_to(x: i32) -> laqta_ports::MonitorLayout {
    let mut moved = layout(8);
    moved.monitor.rect.x = x;
    moved.room.x = x;
    moved
}

/// A custom area of 4x4 at (2, 2) on the monitor `m8`.
fn custom_area_on_m8(s: &mut Settings) {
    s.defaults.capture.custom_region = Some(PhysRect { x: 2, y: 2, width: 4, height: 4 });
    s.defaults.capture.custom_region_monitor = Some("m8".to_owned());
}

#[test]
fn a_custom_area_on_a_monitor_follows_that_monitor_when_it_moves() {
    in_pool(|| {
        for (origin, opened_at) in [(8, 10), (20, 22)] {
            let tmp = TempDir::new().unwrap();
            let mut h = harness(tmp.path(), custom_area_on_m8);
            *h.monitors.list.lock().unwrap() = Ok(vec![layout(0), moved_to(origin)]);

            assert_eq!(start(&h, Action::ScreenRecorderCustomRegion).unwrap(), Dispatched::Done);
            h.app.recording_stop();
            settle(&mut h);
            let opened = h.stream.opened.lock().unwrap().clone();
            assert_eq!(opened, vec![PhysRect { x: opened_at, y: 2, width: 4, height: 4 }], "the monitor at {origin}");
        }
    });
}

#[test]
fn a_custom_area_whose_monitor_is_not_connected_records_nothing() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), |s| {
            custom_area_on_m8(s);
            s.defaults.capture.custom_region_monitor = Some("DP-2".to_owned());
        });
        let result = start(&h, Action::ScreenRecorderCustomRegion);
        assert!(
            matches!(&result, Err(AppError::Unsupported(message)) if message.as_str() == "The monitor for the custom area (DP-2) isn't connected. Choose another under Capture in Settings.")
        );
        assert!(calls(&h).is_empty());
        assert!(h.stream.opened.lock().unwrap().is_empty());
        assert!(!h.app.is_recording());
    });
}

#[test]
fn a_custom_area_on_a_monitor_stops_when_the_monitor_list_cannot_be_read() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), custom_area_on_m8);
        *h.monitors.list.lock().unwrap() = Err(PortError::Unsupported("no list".to_owned()));
        let result = start(&h, Action::ScreenRecorderCustomRegion);
        assert!(matches!(&result, Err(AppError::Io(message)) if message.as_str() == "Couldn't read the monitors"));
        assert!(calls(&h).is_empty());
    });
}

#[test]
fn a_last_recording_area_on_a_monitor_that_is_gone_asks_for_a_new_one() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |_| {});
        // The first area is drawn on the second monitor, which is unplugged afterwards.
        let first = start_drawn(
            &h,
            Action::ScreenRecorder,
            vec![
                RegionInput::PointerMove { x: 9, y: 1 },
                RegionInput::PointerDown { x: 9, y: 1, button: Button::Left },
                RegionInput::PointerMove { x: 14, y: 5 },
                RegionInput::PointerUp { x: 14, y: 5, button: Button::Left },
            ],
        );
        assert_eq!(first.unwrap(), Dispatched::Done);
        h.app.recording_stop();
        settle(&mut h);
        *h.monitors.list.lock().unwrap() = Ok(vec![layout(0)]);

        let mut fut = h.app.dispatch(Action::StartScreenRecorder, None);
        let second = block_on(async {
            while !h.overlay.is_open() {
                assert!(poll_once(&mut fut).await.is_none(), "the last area was reused");
            }
            for input in drag() {
                h.overlay.send(input);
            }
            fut.await
        });
        assert_eq!(second.unwrap(), Dispatched::Done);
        h.app.recording_stop();
        settle(&mut h);
        let opened = h.stream.opened.lock().unwrap().clone();
        assert_eq!(opened.last(), Some(&PhysRect { x: 1, y: 1, width: 6, height: 4 }));
    });
}

#[test]
fn control_actions_with_nothing_running_are_done() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), |_| {});
        for action in [Action::StopScreenRecording, Action::PauseScreenRecording, Action::AbortScreenRecording] {
            assert_eq!(start(&h, action).unwrap(), Dispatched::Done);
        }
        assert!(calls(&h).is_empty());
    });
}

#[test]
fn highlighter_is_on_only_while_recording() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.highlight_mouse = true;
        });
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        recording_id(&mut h);
        step(&mut h);
        assert!(laqta_ports::PointerHighlighter::is_enabled(&*h.highlighter));
        h.app.recording_stop();
        settle(&mut h);
        assert!(!laqta_ports::PointerHighlighter::is_enabled(&*h.highlighter));
    });
}

/// The `RecordingFailed` events in `seen`, as (error, partial).
fn failures(seen: &[TaskEvent]) -> Vec<(AppError, Option<std::path::PathBuf>)> {
    seen.iter()
        .filter_map(|e| match e {
            TaskEvent::RecordingFailed { error, partial, .. } => Some((error.clone(), partial.clone())),
            _ => None,
        })
        .collect()
}

/// Polls `fut` once and asserts it is waiting.
fn assert_pending<T>(fut: &mut (impl std::future::Future<Output = T> + Unpin)) {
    assert!(block_on(poll_once(fut)).is_none(), "the action should still be waiting");
}

#[test]
fn an_unsupported_active_window_reports_a_failure_and_a_toast() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |s| s.defaults.recording.countdown_secs = 2);
        *h.hover.active_error.lock().unwrap() = Some(PortError::Unsupported("active window needs sway".into()));

        assert!(matches!(start(&h, Action::ScreenRecorderActiveWindow), Err(AppError::Unsupported(_))));

        let seen = events(&mut h);
        let failed = failures(&seen);
        assert_eq!(failed.len(), 1, "exactly one terminal event: {seen:?}");
        assert!(matches!(&failed[0], (AppError::Unsupported(message), None) if message.contains("needs sway")));
        assert!(!seen.iter().any(|e| matches!(e, TaskEvent::RecordingCountdown { .. } | TaskEvent::RecordingStarted { .. })));
        assert!(!h.app.is_recording());
        assert!(calls(&h).is_empty());
        let toasts = h.notifier.toasts.lock().unwrap();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title, "Recording failed");
        assert!(toasts[0].body.contains("needs sway"), "the toast says why: {}", toasts[0].body);
        assert!(!toasts[0].body.starts_with("unsupported:"), "without the kind of error: {}", toasts[0].body);
    });
}

#[test]
fn a_cancelled_portal_after_the_countdown_ends_with_cancelled_and_no_toast() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.countdown_secs = 2;
        });
        *h.stream.fail.lock().unwrap() = Some(PortError::Cancelled);

        assert!(matches!(start(&h, Action::ScreenRecorderCustomRegion), Err(AppError::Cancelled)));

        let seen = events(&mut h);
        let kinds: Vec<&str> = seen
            .iter()
            .map(|e| match e {
                TaskEvent::RecordingCountdown { seconds_left: 2, .. } => "count 2",
                TaskEvent::RecordingCountdown { seconds_left: 1, .. } => "count 1",
                TaskEvent::RecordingStarted { .. } => "started",
                TaskEvent::RecordingFailed { error: AppError::Cancelled, partial: None, .. } => "cancelled",
                _ => "other",
            })
            .collect();
        // `RecordingStarted` closes the countdown before the stream opens, so the failed open comes after it.
        assert_eq!(kinds, vec!["count 2", "count 1", "started", "cancelled"]);
        assert!(!h.app.is_recording());
        assert!(h.notifier.toasts.lock().unwrap().is_empty(), "the user closed the portal, so there is nothing to report");
    });
}

#[test]
fn a_failed_stream_open_reports_a_failure_and_a_toast() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        *h.stream.fail.lock().unwrap() = Some(PortError::Failed("the portal is gone".into()));

        assert!(matches!(start(&h, Action::ScreenRecorderCustomRegion), Err(AppError::Io(_))));

        let failed = failures(&events(&mut h));
        assert!(matches!(failed.as_slice(), [(AppError::Io(message), None)] if message.contains("portal is gone")));
        assert!(!h.app.is_recording());
        assert_eq!(h.notifier.toasts.lock().unwrap().len(), 1);
        assert!(calls(&h).is_empty(), "the encoder never started");
    });
}

#[test]
fn stop_abort_and_a_second_start_each_cancel_a_stream_that_never_opens() {
    type Cancel = fn(&H);
    let cancels: [(&str, Cancel); 3] = [
        ("stop", |h| h.app.recording_stop()),
        ("abort", |h| h.app.recording_abort()),
        ("second start", |h| assert_eq!(start(h, Action::ScreenRecorderCustomRegion).unwrap(), Dispatched::Done)),
    ];
    for (name, cancel) in cancels {
        in_pool(|| {
            let tmp = TempDir::new().unwrap();
            let mut h = harness(tmp.path(), custom_region);
            *h.stream.hang.lock().unwrap() = true;

            let mut first = h.app.dispatch(Action::ScreenRecorderCustomRegion, None);
            assert_pending(&mut first);
            assert!(h.app.is_recording(), "{name}: the slot is held while the portal is open");

            // Pause and resume mean nothing yet, and must not end the wait.
            h.app.recording_pause();
            h.app.recording_resume();
            assert_pending(&mut first);
            assert!(h.app.is_recording());

            cancel(&h);
            assert_eq!(block_on(first).unwrap(), Dispatched::Done, "{name}");

            let seen = events(&mut h);
            let failed = failures(&seen);
            assert!(matches!(failed.as_slice(), [(AppError::Cancelled, None)]), "{name}: {seen:?}");
            assert!(!seen.iter().any(|e| matches!(e, TaskEvent::RecordingStopped { .. } | TaskEvent::Saved { .. })), "{name}");
            assert!(!h.app.is_recording(), "{name}: the slot is free");
            assert!(calls(&h).is_empty(), "{name}: the encoder never started");
            assert!(h.notifier.toasts.lock().unwrap().is_empty(), "{name}: a cancel shows no toast");

            // The next start works.
            *h.stream.hang.lock().unwrap() = false;
            assert_eq!(start(&h, Action::ScreenRecorderCustomRegion).unwrap(), Dispatched::Done, "{name}");
            assert_eq!(calls(&h), vec!["start X264 4x4".to_owned()], "{name}");
            assert!(h.app.is_recording());
        });
    }
}

#[test]
fn stop_while_the_area_is_drawn_closes_the_overlay_and_records_nothing() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |_| {});
        let mut fut = h.app.dispatch(Action::ScreenRecorder, None);
        block_on(async {
            while !h.overlay.is_open() {
                assert!(poll_once(&mut fut).await.is_none(), "the action finished before the overlay opened");
            }
        });

        h.app.recording_stop();
        assert_eq!(block_on(fut).unwrap(), Dispatched::Done);

        assert!(!h.overlay.is_open(), "the overlay closes when the start is cancelled");
        let failed = failures(&events(&mut h));
        assert!(matches!(failed.as_slice(), [(AppError::Cancelled, None)]));
        assert!(!h.app.is_recording());
        assert!(calls(&h).is_empty());
    });
}

#[test]
fn stop_while_the_encoder_starts_saves_nothing() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        *h.media.slow_start.lock().unwrap() = true;

        let mut fut = h.app.dispatch(Action::ScreenRecorderCustomRegion, None);
        assert_pending(&mut fut);
        assert_eq!(calls(&h), vec!["start X264 4x4".to_owned()], "the encoder is starting");

        h.app.recording_stop();
        assert_eq!(block_on(fut).unwrap(), Dispatched::Done);
        settle(&mut h);

        let seen = events(&mut h);
        let failed = failures(&seen);
        assert!(matches!(failed.as_slice(), [(AppError::Cancelled, None)]), "{seen:?}");
        let kept = |e: &&TaskEvent| matches!(e, TaskEvent::RecordingStopped { .. } | TaskEvent::Saved { .. });
        assert!(!seen.iter().any(|e| kept(&e)), "nothing was stopped or saved");
        assert_eq!(calls(&h), vec!["start X264 4x4".to_owned(), "abort".to_owned()], "the started encoder is aborted, not stopped");
        assert!(!h.app.is_recording());
        assert!(h.notifier.toasts.lock().unwrap().is_empty());
    });
}

/// A media port whose recording takes as long to finish as the test says: `stop` waits for `gate`. It keeps the
/// specs it was started with.
struct GatedMedia {
    gate: Arc<AtomicBool>,
    specs: Mutex<Vec<RecordSpec>>,
}

impl GatedMedia {
    fn new(open: bool) -> Arc<Self> {
        Arc::new(GatedMedia { gate: Arc::new(AtomicBool::new(open)), specs: Mutex::new(Vec::new()) })
    }
}

struct GatedHandle {
    gate: Arc<AtomicBool>,
    output: PathBuf,
}

/// Pending until the gate opens.
struct WaitFor(Arc<AtomicBool>);

impl Future for WaitFor {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0.load(Ordering::SeqCst) {
            return Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

impl RecordingHandle for GatedHandle {
    fn pause(&mut self) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
    fn resume(&mut self) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Result<PathBuf, PortError>> {
        Box::pin(async move {
            WaitFor(self.gate.clone()).await;
            Ok(self.output)
        })
    }
    fn abort(self: Box<Self>) -> BoxFuture<'static, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
    fn is_alive(&mut self) -> bool {
        true
    }
}

impl Media for GatedMedia {
    fn prepare(&self, _spec: RecordSpec) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
    fn start(
        &self,
        _input: RecordingInput,
        spec: RecordSpec,
        output: PathBuf,
    ) -> BoxFuture<'_, Result<Box<dyn RecordingHandle>, PortError>> {
        self.specs.lock().unwrap().push(spec);
        let handle: Box<dyn RecordingHandle> = Box::new(GatedHandle { gate: self.gate.clone(), output });
        Box::pin(async move { Ok(handle) })
    }
    fn transcode(&self, _input: &Path, _output: &Path, _spec: TranscodeSpec) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
    fn probe(&self, _input: &Path) -> BoxFuture<'_, Result<MediaInfo, PortError>> {
        Box::pin(async {
            Ok(MediaInfo {
                duration_secs: 3.0,
                width: 640,
                height: 480,
                fps: 30.0,
                video_codec: "h264".into(),
                audio_codec: None,
                size_bytes: 1000,
            })
        })
    }
}

#[test]
fn finishing_is_reported_before_a_slow_stop_ends() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let media = GatedMedia::new(false);
        let swap = Swap { media: Some(media.clone()), ..Swap::default() };
        let mut h = harness_with(tmp.path(), custom_region, swap);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();

        h.app.recording_stop();
        step(&mut h);

        // The encoder is still finishing the file: the driver has said so, and has not said it is done.
        let seen = events(&mut h);
        assert!(seen.iter().any(|e| matches!(e, TaskEvent::RecordingFinishing { .. })), "{seen:?}");
        assert!(!seen.iter().any(|e| matches!(e, TaskEvent::RecordingStopped { .. })), "{seen:?}");
        assert!(h.app.is_recording(), "the slot is held until the file is done");
        assert!(h.app.is_finishing_recording(), "a quit waits for it");

        media.gate.store(true, Ordering::SeqCst);
        settle(&mut h);

        let seen = events(&mut h);
        let finishing = seen.iter().position(|e| matches!(e, TaskEvent::RecordingFinishing { .. })).expect("finishing");
        let stopped = seen.iter().position(|e| matches!(e, TaskEvent::RecordingStopped { .. })).expect("stopped");
        assert!(finishing < stopped, "{seen:?}");
        assert_eq!(seen.iter().filter(|e| matches!(e, TaskEvent::RecordingFinishing { .. })).count(), 1);
        let started_id = recording_id(&mut h);
        assert!(
            seen.iter().any(|e| matches!(e, TaskEvent::RecordingFinishing { id } if *id == started_id)),
            "it is the recording's own id"
        );
        assert!(!h.app.is_recording());
    });
}

#[test]
fn an_abort_does_not_report_finishing() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), custom_region);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        h.app.recording_abort();
        settle(&mut h);
        assert!(!events(&mut h).iter().any(|e| matches!(e, TaskEvent::RecordingFinishing { .. })));
    });
}

/// A stream port that notes which task events had been emitted when `open` was called.
struct SnoopStream {
    inner: FakeScreenStream,
    events: Mutex<Option<Receiver<TaskEvent>>>,
    at_open: Mutex<Option<Vec<TaskEvent>>>,
}

impl ScreenStream for SnoopStream {
    fn open(&self, area: PhysRect, show_cursor: bool, fps: u32, audio: &[AudioDevice]) -> BoxFuture<'_, Result<RecordingInput, PortError>> {
        if let Some(events) = self.events.lock().unwrap().as_mut() {
            let mut seen = Vec::new();
            while let Ok(event) = events.try_recv() {
                seen.push(event);
            }
            *self.at_open.lock().unwrap() = Some(seen);
        }
        self.inner.open(area, show_cursor, fps, audio)
    }
    fn audio_devices(&self) -> BoxFuture<'_, Result<Vec<AudioDevice>, PortError>> {
        self.inner.audio_devices()
    }
    fn camera_devices(&self) -> BoxFuture<'_, Result<Vec<String>, PortError>> {
        self.inner.camera_devices()
    }
}

#[test]
fn the_countdown_is_closed_before_the_stream_opens() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let snoop = Arc::new(SnoopStream { inner: FakeScreenStream::default(), events: Mutex::new(None), at_open: Mutex::new(None) });
        let swap = Swap { stream: Some(snoop.clone()), ..Swap::default() };
        let h = harness_with(
            tmp.path(),
            |s| {
                custom_region(s);
                s.defaults.recording.countdown_secs = 3;
            },
            swap,
        );
        *snoop.events.lock().unwrap() = Some(h.app.events());

        start(&h, Action::ScreenRecorderCustomRegion).unwrap();

        // `RecordingStarted` is the event that closes the countdown window. The stream saw it, and the whole countdown,
        // before it was asked to open.
        let before_open = snoop.at_open.lock().unwrap().clone().expect("the stream was opened");
        let kinds: Vec<String> = before_open
            .iter()
            .map(|e| match e {
                TaskEvent::RecordingCountdown { seconds_left, .. } => format!("count {seconds_left}"),
                TaskEvent::RecordingStarted { .. } => "started".to_owned(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(kinds, vec!["count 3", "count 2", "count 1", "started"]);
        assert_eq!(calls(&h), vec!["start X264 4x4".to_owned()], "and the recording went on to start");
    });
}

#[test]
fn the_hdr_setting_reaches_the_stream_before_it_opens() {
    in_pool(|| {
        for on in [true, false] {
            let tmp = TempDir::new().unwrap();
            let h = harness(tmp.path(), |s| {
                custom_region(s);
                s.defaults.capture.hdr_tonemap = on;
            });
            start(&h, Action::ScreenRecorderCustomRegion).unwrap();
            assert_eq!(*h.stream.hdr_tonemap.lock().unwrap(), [on]);
            assert_eq!(h.stream.opened.lock().unwrap().len(), 1);
        }
    });
}

#[test]
fn recording_started_carries_the_border_and_bar_settings_of_the_task() {
    in_pool(|| {
        let border_and_hide = |seen: &[TaskEvent]| {
            seen.iter()
                .find_map(|e| match e {
                    TaskEvent::RecordingStarted { show_border, hide_bar_in_video, .. } => Some((*show_border, *hide_bar_in_video)),
                    _ => None,
                })
                .expect("the recording started")
        };
        let tmp = TempDir::new().unwrap();
        for show in [true, false] {
            let mut h = harness(tmp.path(), |s| {
                custom_region(s);
                s.defaults.recording.show_border = show;
                s.defaults.recording.hide_bar_in_video = !show;
            });
            start(&h, Action::ScreenRecorderCustomRegion).unwrap();
            assert_eq!(border_and_hide(&events(&mut h)), (show, !show), "the default settings");
        }

        // A workflow's own recording section wins over the defaults.
        let workflow = Workflow {
            id: WorkflowId(7),
            name: "No border".into(),
            action: Action::ScreenRecorderCustomRegion,
            hotkey: None,
            enabled: true,
            patch: TaskSettingsPatch {
                recording: Some(RecordingSettings { show_border: false, hide_bar_in_video: true, ..RecordingSettings::default() }),
                ..TaskSettingsPatch::default()
            },
        };
        let mut h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.show_border = true;
            s.workflows.push(workflow);
        });
        block_on(h.app.dispatch(Action::ScreenRecorderCustomRegion, Some(WorkflowId(7)))).unwrap();
        assert_eq!(border_and_hide(&events(&mut h)), (false, true), "the workflow turns the border off and hides the bar");
    });
}

#[test]
fn the_gif_width_limit_reaches_the_encoder() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let media = GatedMedia::new(true);
        let swap = Swap { media: Some(media.clone()), ..Swap::default() };
        let h = harness_with(
            tmp.path(),
            |s| {
                custom_region(s);
                s.defaults.recording.gif_max_width = 800;
            },
            swap,
        );
        start(&h, Action::ScreenRecorderGifCustomRegion).unwrap();
        assert_eq!(media.specs.lock().unwrap().iter().map(|spec| spec.gif_max_width).collect::<Vec<_>>(), vec![800]);
    });
}

/// A stream like the Windows one: it takes an area on one 8 px wide monitor and refuses an area over the edge.
struct OneMonitorStream {
    inner: FakeScreenStream,
}

impl ScreenStream for OneMonitorStream {
    fn open(&self, area: PhysRect, show_cursor: bool, fps: u32, audio: &[AudioDevice]) -> BoxFuture<'_, Result<RecordingInput, PortError>> {
        if (area.x < 8) != (area.right() <= 8) {
            return Box::pin(async { Err(PortError::Unsupported("the area spans more than one display".into())) });
        }
        self.inner.open(area, show_cursor, fps, audio)
    }
    fn audio_devices(&self) -> BoxFuture<'_, Result<Vec<AudioDevice>, PortError>> {
        self.inner.audio_devices()
    }
}

#[test]
fn an_area_over_two_monitors_is_clipped_to_the_larger_part_with_a_warning() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let stream = Arc::new(OneMonitorStream { inner: FakeScreenStream::default() });
        let swap = Swap { stream: Some(stream.clone()), ..Swap::default() };
        // The monitors are 8x8 at x = 0 and x = 8. The area has 4 columns on the first and 6 on the second.
        let mut h = harness_with(
            tmp.path(),
            |s| {
                s.defaults.capture.custom_region = Some(PhysRect { x: 4, y: 0, width: 10, height: 6 });
                s.defaults.naming.pattern = "rec-%widthx%height".into();
            },
            swap,
        );
        assert_eq!(start(&h, Action::ScreenRecorderCustomRegion).unwrap(), Dispatched::Done);

        assert_eq!(*stream.inner.opened.lock().unwrap(), vec![PhysRect { x: 8, y: 0, width: 6, height: 6 }]);
        assert_eq!(calls(&h), vec!["start X264 6x6".to_owned()]);
        assert_eq!(*h.screen.calls.lock().unwrap(), 0, "the monitors are listed, not captured");
        let seen = events(&mut h);
        assert!(
            seen.iter().any(|event| matches!(event, TaskEvent::StepFailed { step: "recording area", .. })),
            "the clip is reported: {seen:?}"
        );
        let started: Vec<PhysRect> =
            seen.iter().filter_map(|event| if let TaskEvent::RecordingStarted { area, .. } = event { Some(*area) } else { None }).collect();
        assert_eq!(
            started.last(),
            Some(&PhysRect { x: 8, y: 0, width: 6, height: 6 }),
            "the bar and border follow the recorded part: {seen:?}"
        );
        assert!(h.app.is_recording());
        h.app.recording_stop();
        settle(&mut h);
        let stopped = events(&mut h).iter().find_map(|e| match e {
            TaskEvent::RecordingStopped { path, .. } => Some(path.clone()),
            _ => None,
        });
        let name = stopped.expect("RecordingStopped").file_stem().unwrap().to_string_lossy().into_owned();
        assert_eq!(name, "rec-6x6", "the file is named from the recorded size, not the 10x6 that was asked for");
    });
}

#[test]
fn an_unsupported_stream_with_no_monitor_part_fails_the_recording() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let stream = Arc::new(OneMonitorStream { inner: FakeScreenStream::default() });
        let swap = Swap { stream: Some(stream), ..Swap::default() };
        // Off every monitor: there is nothing to clip to, so the refusal stands.
        let h = harness_with(tmp.path(), |s| s.defaults.capture.custom_region = Some(PhysRect { x: 7, y: 20, width: 4, height: 4 }), swap);
        assert!(matches!(start(&h, Action::ScreenRecorderCustomRegion), Err(AppError::Unsupported(_))));
        assert!(calls(&h).is_empty());
    });
}

#[test]
fn a_workflows_recorder_backend_reaches_the_media_spec() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let workflow = Workflow {
            id: WorkflowId(8),
            name: "Native".into(),
            action: Action::ScreenRecorderCustomRegion,
            hotkey: None,
            enabled: true,
            patch: TaskSettingsPatch {
                recording: Some(RecordingSettings {
                    backend: laqta_domain::record::RecorderBackend::Native,
                    ..RecordingSettings::default()
                }),
                ..TaskSettingsPatch::default()
            },
        };
        let media = GatedMedia::new(true);
        let swap = Swap { media: Some(media.clone()), ..Swap::default() };
        let h = harness_with(
            tmp.path(),
            |s| {
                custom_region(s);
                // The defaults say FFmpeg; only the workflow asks for the native recorder.
                s.defaults.recording.backend = laqta_domain::record::RecorderBackend::Ffmpeg;
                s.workflows.push(workflow);
            },
            swap,
        );

        block_on(h.app.dispatch(Action::ScreenRecorderCustomRegion, Some(WorkflowId(8)))).unwrap();
        assert_eq!(media.specs.lock().unwrap().last().unwrap().backend, laqta_domain::record::RecorderBackend::Native);

        // The same action without the workflow uses the defaults.
        let media = GatedMedia::new(true);
        let swap = Swap { media: Some(media.clone()), ..Swap::default() };
        let h = harness_with(tmp.path(), custom_region, swap);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        assert_eq!(media.specs.lock().unwrap().last().unwrap().backend, laqta_domain::record::RecorderBackend::Ffmpeg);
    });
}

/// A media port on first use: the encoder is still being downloaded.
struct DownloadingMedia {
    gate: Arc<AtomicBool>,
    inner: FakeMedia,
}

impl Media for DownloadingMedia {
    fn prepare(&self, _spec: RecordSpec) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async move {
            WaitFor(self.gate.clone()).await;
            Ok(())
        })
    }
    fn start(
        &self,
        input: RecordingInput,
        spec: RecordSpec,
        output: PathBuf,
    ) -> BoxFuture<'_, Result<Box<dyn RecordingHandle>, PortError>> {
        self.inner.start(input, spec, output)
    }
    fn transcode(&self, input: &Path, output: &Path, spec: TranscodeSpec) -> BoxFuture<'_, Result<(), PortError>> {
        self.inner.transcode(input, output, spec)
    }
    fn probe(&self, input: &Path) -> BoxFuture<'_, Result<MediaInfo, PortError>> {
        self.inner.probe(input)
    }
}

#[test]
fn nothing_is_shown_while_the_encoder_downloads() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let gate = Arc::new(AtomicBool::new(false));
        let media = Arc::new(DownloadingMedia { gate: gate.clone(), inner: FakeMedia::default() });
        let swap = Swap { media: Some(media.clone()), ..Swap::default() };
        let with_countdown = |s: &mut Settings| {
            custom_region(s);
            s.defaults.recording.countdown_secs = 3;
        };
        let mut h = harness_with(tmp.path(), with_countdown, swap);

        let mut fut = h.app.dispatch(Action::ScreenRecorderCustomRegion, None);
        assert_pending(&mut fut);

        // Neither the countdown nor the border and bar, and no stream reads the screen.
        let seen = events(&mut h);
        assert!(seen.is_empty(), "{seen:?}");
        assert!(h.stream.opened.lock().unwrap().is_empty());
        gate.store(true, Ordering::SeqCst);
        block_on(fut).unwrap();
        h.app.recording_abort();
        settle(&mut h);

        // A drawn area: the overlay waits too.
        gate.store(false, Ordering::SeqCst);
        let mut fut = h.app.dispatch(Action::ScreenRecorder, None);
        assert_pending(&mut fut);
        assert!(!h.overlay.is_open(), "the overlay is up");
        h.app.recording_stop();
        block_on(fut).unwrap();
    });
}

#[test]
fn stop_and_abort_cancel_the_encoder_download() {
    for abort in [false, true] {
        in_pool(|| {
            let tmp = TempDir::new().unwrap();
            let media = Arc::new(DownloadingMedia { gate: Arc::new(AtomicBool::new(false)), inner: FakeMedia::default() });
            let swap = Swap { media: Some(media.clone()), ..Swap::default() };
            let mut h = harness_with(tmp.path(), custom_region, swap);

            let mut fut = h.app.dispatch(Action::ScreenRecorderCustomRegion, None);
            assert_pending(&mut fut);
            if abort {
                h.app.recording_abort()
            } else {
                h.app.recording_stop()
            }

            let ended = block_on(poll_once(&mut fut));
            assert!(matches!(ended, Some(Ok(Dispatched::Done))), "abort={abort}: the recording waits for the download: {ended:?}");
            let failed = failures(&events(&mut h));
            assert!(matches!(failed.as_slice(), [(AppError::Cancelled, None)]));
            assert!(!h.app.is_recording());
        });
    }
}

#[test]
fn a_missing_custom_region_fails_before_the_encoder_downloads() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let media = Arc::new(DownloadingMedia { gate: Arc::new(AtomicBool::new(false)), inner: FakeMedia::default() });
        let swap = Swap { media: Some(media.clone()), ..Swap::default() };
        let h = harness_with(tmp.path(), |_| {}, swap);

        let mut fut = h.app.dispatch(Action::ScreenRecorderCustomRegion, None);
        let ended = block_on(poll_once(&mut fut));
        assert!(matches!(ended, Some(Err(AppError::Unsupported(_)))), "a recording that cannot start waits for a download: {ended:?}");
    });
}

#[test]
fn the_active_window_is_the_one_at_the_start_not_after_the_download() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let gate = Arc::new(AtomicBool::new(false));
        let media = Arc::new(DownloadingMedia { gate: gate.clone(), inner: FakeMedia::default() });
        let swap = Swap { media: Some(media.clone()), ..Swap::default() };
        let h = harness_with(tmp.path(), |_| {}, swap);

        let mut fut = h.app.dispatch(Action::ScreenRecorderActiveWindow, None);
        assert_pending(&mut fut);
        // The user goes on working in another window while it downloads.
        *h.hover.active.lock().unwrap() = Some(HoverTarget { rect: PhysRect { x: 0, y: 0, width: 8, height: 8 }, ..window() });
        gate.store(true, Ordering::SeqCst);
        block_on(fut).unwrap();

        assert_eq!(media.inner.calls.lock().unwrap().clone(), vec!["start X264 4x2".to_owned()]);
    });
}

// Encoder choice and fit to size. `FileMedia` writes real files, so a fit can be checked by the bytes it leaves.

/// A media port that writes real files: `start` writes `recorded` bytes at the output. `transcode` writes the bytes its
/// plan's bitrate makes over `duration` seconds, scaled by the next entry of `fit_scale` (1.0 once none is left).
/// `probe` reports `duration`. Every call is noted in `calls`.
#[derive(Default)]
struct FileMedia {
    calls: Arc<Mutex<Vec<String>>>,
    recorded: u64,
    duration: f64,
    probe_fails: bool,
    transcode_fails: bool,
    fit_scale: Mutex<Vec<f64>>,
    /// The hardware encoders that work, answered as `FakeMedia` answers them. `None` fails every question.
    encoders: Option<Vec<VideoCodec>>,
    /// The probe never answers, so only a stop can end the start.
    pending_pick: bool,
}

impl FileMedia {
    fn of(recorded: u64) -> Arc<Self> {
        Arc::new(FileMedia { recorded, duration: 10.0, ..FileMedia::default() })
    }

    fn note(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    fn noted(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

/// The recording a `FileMedia` started. Its file is already written, so `stop` only reports it.
struct FileHandle {
    calls: Arc<Mutex<Vec<String>>>,
    output: PathBuf,
}

impl RecordingHandle for FileHandle {
    fn pause(&mut self) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
    fn resume(&mut self) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Result<PathBuf, PortError>> {
        self.calls.lock().unwrap().push("stop".into());
        let output = self.output.clone();
        Box::pin(async move { Ok(output) })
    }
    fn abort(self: Box<Self>) -> BoxFuture<'static, Result<(), PortError>> {
        let _ = std::fs::remove_file(&self.output);
        Box::pin(async { Ok(()) })
    }
    fn is_alive(&mut self) -> bool {
        true
    }
}

impl Media for FileMedia {
    fn prepare(&self, _spec: RecordSpec) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
    fn start(
        &self,
        _input: RecordingInput,
        spec: RecordSpec,
        output: PathBuf,
    ) -> BoxFuture<'_, Result<Box<dyn RecordingHandle>, PortError>> {
        self.note(format!("start {:?} {}x{}", spec.codec, spec.area.width, spec.area.height));
        std::fs::write(&output, vec![0u8; self.recorded as usize]).unwrap();
        let handle: Box<dyn RecordingHandle> = Box::new(FileHandle { calls: self.calls.clone(), output });
        Box::pin(async move { Ok(handle) })
    }
    fn transcode(&self, _input: &Path, output: &Path, spec: TranscodeSpec) -> BoxFuture<'_, Result<(), PortError>> {
        let mono = if spec.audio_mono { " mono" } else { "" };
        self.note(format!("transcode {:?} fit={}{mono}", spec.codec, spec.fit.is_some()));
        if self.transcode_fails {
            return Box::pin(async { Err(PortError::Failed("the encoder stopped".into())) });
        }
        let scale = {
            let mut scales = self.fit_scale.lock().unwrap();
            if scales.is_empty() { 1.0 } else { scales.remove(0) }
        };
        let kbps = spec.fit.map_or(0, |plan| plan.video_kbps + plan.audio_kbps);
        let bytes = (f64::from(kbps) * 125.0 * self.duration * scale) as usize;
        std::fs::write(output, vec![0u8; bytes]).unwrap();
        Box::pin(async { Ok(()) })
    }
    fn probe(&self, input: &Path) -> BoxFuture<'_, Result<MediaInfo, PortError>> {
        self.note("probe".into());
        if self.probe_fails {
            return Box::pin(async { Err(PortError::Failed("the file cannot be read".into())) });
        }
        let info = MediaInfo {
            duration_secs: self.duration,
            width: 1920,
            height: 1080,
            fps: 30.0,
            video_codec: "h264".into(),
            audio_codec: None,
            size_bytes: std::fs::metadata(input).map_or(0, |meta| meta.len()),
        };
        Box::pin(async move { Ok(info) })
    }
    fn pick_encoder(&self, candidates: Vec<VideoCodec>, spec: RecordSpec) -> BoxFuture<'_, Result<VideoCodec, PortError>> {
        self.note(format!("pick {candidates:?} {}x{}", spec.area.width, spec.area.height));
        if self.pending_pick {
            return Box::pin(std::future::pending::<Result<VideoCodec, PortError>>());
        }
        let answer = match &self.encoders {
            None => Err(PortError::Failed("no FFmpeg".into())),
            Some(working) => candidates
                .into_iter()
                .find(|codec| working.contains(codec))
                .ok_or_else(|| PortError::Unsupported("no working hardware encoder".into())),
        };
        Box::pin(async move { answer })
    }
}

/// The file a recording was stopped with, from its `RecordingStopped` event.
fn stopped(seen: &[TaskEvent]) -> Option<PathBuf> {
    seen.iter().find_map(|event| match event {
        TaskEvent::RecordingStopped { path, .. } => Some(path.clone()),
        _ => None,
    })
}

/// The steps that failed, with their reasons.
fn step_failures(seen: &[TaskEvent]) -> Vec<(&'static str, String)> {
    seen.iter()
        .filter_map(|event| match event {
            TaskEvent::StepFailed { step, reason, .. } => Some((*step, reason.clone())),
            _ => None,
        })
        .collect()
}

/// What a recording reported when it was stopped: its events, its file, the file's size, and how many files are in
/// its folder.
struct Stopped {
    events: Vec<TaskEvent>,
    size: u64,
    files: usize,
}

/// Starts `action` with `target_mb` as the fit target, stops it, and reports the result.
fn record_and_stop_fitting(media: Arc<FileMedia>, target_mb: u32, action: Action) -> Stopped {
    let tmp = TempDir::new().unwrap();
    let swap = Swap { media: Some(media), ..Swap::default() };
    let mut h = harness_with(
        tmp.path(),
        move |s| {
            custom_region(s);
            s.defaults.recording.encode.target_size_mb = target_mb;
        },
        swap,
    );
    start(&h, action).unwrap();
    h.app.recording_stop();
    settle(&mut h);
    let seen = events(&mut h);
    let told = h.notifier.toasts.lock().unwrap().iter().any(|t| t.title == "Fit to a target size");
    assert_eq!(told, !step_failures(&seen).is_empty(), "a fit that failed shows a toast, and no other does");
    assert!(!h.app.is_finishing_recording(), "a quit has nothing left to wait for");
    let path = stopped(&seen).expect("RecordingStopped");
    let size = std::fs::metadata(&path).unwrap().len();
    let files = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
    Stopped { events: seen, size, files }
}

const PICK_ALL_H264: &str = "pick [Nvenc, Amf, Qsv, Vaapi, VtH264] 4x4";

#[test]
fn automatic_choice_records_with_the_first_hardware_encoder_that_works() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.encode.auto_hardware = true;
        });
        *h.media.encoders.lock().unwrap() = Some(vec![VideoCodec::Amf]);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        assert_eq!(calls(&h), vec![PICK_ALL_H264.to_owned(), "start Amf 4x4".to_owned()]);
    });
}

#[test]
fn automatic_choice_with_no_working_encoder_uses_the_processor_silently() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.encode.auto_hardware = true;
        });
        *h.media.encoders.lock().unwrap() = Some(vec![]);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        assert_eq!(calls(&h), vec![PICK_ALL_H264.to_owned(), "start X264 4x4".to_owned()]);
        assert!(step_failures(&events(&mut h)).is_empty());
    });
}

#[test]
fn an_explicit_hardware_encoder_that_cannot_run_falls_back_with_one_notice() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.codec = VideoCodec::Nvenc;
        });
        *h.media.encoders.lock().unwrap() = Some(vec![]);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        assert_eq!(calls(&h), vec!["pick [Nvenc] 4x4".to_owned(), "start X264 4x4".to_owned()]);
        h.app.recording_stop();
        settle(&mut h);
        let seen = events(&mut h);
        assert_eq!(step_failures(&seen), vec![("hardware encoding", "It doesn't work here, so the processor is used.".to_owned())]);
        assert_eq!(stopped(&seen).expect("RecordingStopped").extension().and_then(|e| e.to_str()), Some("mp4"));
        let toasts = h.notifier.toasts.lock().unwrap();
        assert!(toasts.iter().any(|t| t.title == "Hardware encoding" && t.body.contains("processor")), "the user is told");
    });
}

#[test]
fn an_explicit_hardware_encoder_whose_check_cannot_run_is_kept() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.codec = VideoCodec::Nvenc;
        });
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        assert_eq!(calls(&h), vec!["pick [Nvenc] 4x4".to_owned(), "start Nvenc 4x4".to_owned()]);
        assert!(step_failures(&events(&mut h)).is_empty());
    });
}

#[test]
fn software_and_gif_recordings_are_never_checked() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.encode.auto_hardware = true;
        });
        *h.media.encoders.lock().unwrap() = Some(vec![VideoCodec::Nvenc]);
        start(&h, Action::ScreenRecorderGifCustomRegion).unwrap();
        assert_eq!(calls(&h), vec!["start Gif 4x4".to_owned()]);

        // A format with no hardware encoder has nothing to check either.
        let h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.encode.auto_hardware = true;
            s.defaults.recording.codec = VideoCodec::Vp9;
        });
        *h.media.encoders.lock().unwrap() = Some(vec![VideoCodec::Nvenc]);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        assert_eq!(calls(&h), vec!["start Vp9 4x4".to_owned()]);
    });
}

#[test]
fn a_clipped_area_is_checked_again_at_the_size_that_is_recorded() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let stream = Arc::new(OneMonitorStream { inner: FakeScreenStream::default() });
        let swap = Swap { stream: Some(stream), ..Swap::default() };
        let h = harness_with(
            tmp.path(),
            |s| {
                s.defaults.capture.custom_region = Some(PhysRect { x: 4, y: 0, width: 10, height: 6 });
                s.defaults.recording.encode.auto_hardware = true;
            },
            swap,
        );
        *h.media.encoders.lock().unwrap() = Some(vec![VideoCodec::Nvenc]);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        assert_eq!(
            calls(&h),
            vec![
                "pick [Nvenc, Amf, Qsv, Vaapi, VtH264] 10x6".to_owned(),
                "pick [Nvenc, Amf, Qsv, Vaapi, VtH264] 6x6".to_owned(),
                "start Nvenc 6x6".to_owned(),
            ]
        );
    });
}

#[test]
fn a_stop_while_the_encoder_is_checked_starts_nothing() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let media = Arc::new(FileMedia { pending_pick: true, ..FileMedia::default() });
        let swap = Swap { media: Some(media.clone()), ..Swap::default() };
        let mut h = harness_with(
            tmp.path(),
            |s| {
                custom_region(s);
                s.defaults.recording.encode.auto_hardware = true;
            },
            swap,
        );
        let mut fut = h.app.dispatch(Action::ScreenRecorderCustomRegion, None);
        assert_pending(&mut fut);
        h.app.recording_stop();
        assert_eq!(block_on(fut).unwrap(), Dispatched::Done);

        assert!(!h.app.is_recording());
        assert!(media.noted().iter().all(|call| !call.starts_with("start")), "{:?}", media.noted());
        assert!(h.stream.opened.lock().unwrap().is_empty(), "the stream is not opened");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0, "nothing is written");
        assert!(failures(&events(&mut h)).iter().any(|(error, _)| matches!(error, AppError::Cancelled)));
    });
}

#[test]
fn an_mkv_container_names_the_file_mkv() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let mut h = harness(tmp.path(), |s| {
            custom_region(s);
            s.defaults.recording.codec = VideoCodec::X265;
            s.defaults.recording.encode.container = Container::Mkv;
        });
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        h.app.recording_stop();
        settle(&mut h);
        let path = stopped(&events(&mut h)).expect("RecordingStopped");
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("mkv"));
        assert_eq!(calls(&h), vec!["start X265 4x4".to_owned(), "stop".to_owned()]);
    });
}

#[test]
fn a_recording_over_the_target_is_fitted_in_place() {
    in_pool(|| {
        let media = FileMedia::of(3_000_000);
        let stopped = record_and_stop_fitting(media.clone(), 1, Action::ScreenRecorderCustomRegion);
        assert!(stopped.size > 0 && stopped.size <= 1_000_000, "{} bytes", stopped.size);
        assert_eq!(stopped.files, 1, "the fitted file replaces the recording and no temp file is left");
        assert!(step_failures(&stopped.events).is_empty());
        assert_eq!(
            media.noted(),
            vec!["start X264 4x4".to_owned(), "stop".to_owned(), "probe".to_owned(), "transcode Some(X264) fit=true".to_owned()]
        );
    });
}

#[test]
fn a_mono_recording_is_fitted_in_mono() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let media = FileMedia::of(3_000_000);
        let swap = Swap { media: Some(media.clone()), ..Swap::default() };
        let with_target = |s: &mut Settings| {
            custom_region(s);
            s.defaults.recording.encode.target_size_mb = 1;
            s.defaults.recording.encode.audio_mono = true;
        };
        let mut h = harness_with(tmp.path(), with_target, swap);
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        h.app.recording_stop();
        settle(&mut h);
        assert!(media.noted().contains(&"transcode Some(X264) fit=true mono".to_owned()), "{:?}", media.noted());
    });
}

#[test]
fn a_fit_still_over_the_target_is_tried_once_more_with_a_lower_bitrate() {
    in_pool(|| {
        let media = Arc::new(FileMedia { recorded: 3_000_000, duration: 10.0, fit_scale: Mutex::new(vec![1.2]), ..FileMedia::default() });
        let stopped = record_and_stop_fitting(media.clone(), 1, Action::ScreenRecorderCustomRegion);
        assert!(stopped.size <= 1_000_000, "{} bytes", stopped.size);
        assert_eq!(stopped.files, 1);
        assert!(step_failures(&stopped.events).is_empty());
        assert_eq!(media.noted().iter().filter(|call| call.starts_with("transcode")).count(), 2);
    });
}

/// Notes, at each toast, whether a quit would wait for the recording. The notice of a failed fit comes after the slot
/// is freed and before the file is a task.
#[derive(Default)]
struct QuitProbe {
    app: std::sync::OnceLock<std::sync::Weak<App>>,
    waits: Mutex<Vec<(String, bool)>>,
}

impl Notifier for QuitProbe {
    fn toast(&self, toast: Toast) -> Result<(), PortError> {
        let app = self.app.get().and_then(std::sync::Weak::upgrade).unwrap();
        self.waits.lock().unwrap().push((toast.title, app.is_finishing_recording()));
        Ok(())
    }
}

#[test]
fn a_quit_waits_until_the_stopped_recording_is_a_task() {
    in_pool(|| {
        let tmp = TempDir::new().unwrap();
        let media = Arc::new(FileMedia { recorded: 3_000_000, duration: 10.0, probe_fails: true, ..FileMedia::default() });
        let probe = Arc::new(QuitProbe::default());
        let swap = Swap { media: Some(media), notifier: Some(probe.clone()), ..Swap::default() };
        let with_target = |s: &mut Settings| {
            custom_region(s);
            s.defaults.recording.encode.target_size_mb = 1;
        };
        let mut h = harness_with(tmp.path(), with_target, swap);
        probe.app.set(Arc::downgrade(&h.app)).unwrap();
        start(&h, Action::ScreenRecorderCustomRegion).unwrap();
        assert!(!h.app.is_finishing_recording());
        h.app.recording_stop();
        assert!(h.app.is_finishing_recording(), "the driver has not read the stop yet");
        settle(&mut h);
        let waits = probe.waits.lock().unwrap();
        assert!(waits.contains(&("Fit to a target size".to_owned(), true)), "{waits:?}");
        assert!(!h.app.is_finishing_recording());
    });
}

#[test]
fn each_failed_fit_keeps_the_recording_and_leaves_no_temp_file() {
    in_pool(|| {
        let recorded = 3_000_000;
        let cases = [
            (
                "the probe fails",
                FileMedia { recorded, duration: 10.0, probe_fails: true, ..FileMedia::default() },
                "Making it smaller failed. Kept as recorded.",
            ),
            (
                "the encode fails",
                FileMedia { recorded, duration: 10.0, transcode_fails: true, ..FileMedia::default() },
                "Making it smaller failed. Kept as recorded.",
            ),
            (
                "still over after the retry",
                FileMedia { recorded, duration: 10.0, fit_scale: Mutex::new(vec![1.2, 1.5]), ..FileMedia::default() },
                "Still over that size. Kept as recorded.",
            ),
            (
                "no bitrate fits",
                FileMedia { recorded, duration: 100_000.0, ..FileMedia::default() },
                "Too long for that size. Kept as recorded.",
            ),
            (
                "the length is unknown",
                FileMedia { recorded, duration: 0.0, ..FileMedia::default() },
                "Making it smaller failed. Kept as recorded.",
            ),
        ];
        for (case, media, reason) in cases {
            let stopped = record_and_stop_fitting(Arc::new(media), 1, Action::ScreenRecorderCustomRegion);
            assert_eq!(stopped.size, recorded, "{case}: the original bytes are kept");
            assert_eq!(stopped.files, 1, "{case}: no temp file is left");
            assert_eq!(step_failures(&stopped.events), vec![("fit to size", reason.to_owned())], "{case}");
        }
    });
}

#[test]
fn a_recording_under_the_target_and_an_animation_are_not_touched() {
    in_pool(|| {
        let media = FileMedia::of(100_000);
        let stopped = record_and_stop_fitting(media.clone(), 1, Action::ScreenRecorderCustomRegion);
        assert_eq!(stopped.size, 100_000);
        assert_eq!(media.noted(), vec!["start X264 4x4".to_owned(), "stop".to_owned()]);

        let media = FileMedia::of(3_000_000);
        let stopped = record_and_stop_fitting(media.clone(), 1, Action::ScreenRecorderGifCustomRegion);
        assert_eq!(stopped.size, 3_000_000, "a GIF is never fitted");
        assert_eq!(media.noted(), vec!["start Gif 4x4".to_owned(), "stop".to_owned()]);
    });
}
