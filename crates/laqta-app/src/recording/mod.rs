//! The Recording session (ARCHITECTURE §2.2 and §4.4). A start action gets the recorder ready (`Media::prepare`, which
//! may download the encoder, so nothing is on screen yet; an area that is not drawn is taken before it), picks the area (a drawn region, the active
//! window, the custom region or the last recording's area), counts down, opens the screen stream and starts the
//! encoder. A driver future (`drive.rs`) then owns the encoder: it takes pause, resume, stop and abort commands,
//! ticks every second, and watches the encoder. The finished file goes to Task.
//!
//! One recording runs at a time. Its slot is claimed before the area is chosen, so a second start stops the
//! recording instead of starting another one.
//!
//! After the claim, every start ends in a `RecordingFailed` or a running recording, and the slot is always freed.
//! `RecordingStarted` comes as soon as the countdown is over, before the stream opens: it is the event that closes the
//! countdown window, which must be gone before anything is captured. A start that fails after it ends in
//! `RecordingFailed`. A stop or abort that arrives while the recorder is prepared, the area is chosen or the stream
//! opens (a portal dialog nobody answers) cancels that step instead of waiting for it.

mod drive;
mod fit;
mod notices;

use std::any::Any;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::Duration;

use futures_channel::mpsc;
use futures_lite::{FutureExt, StreamExt, future};
use laqta_domain::geometry::{Monitor, PhysRect, on_monitors, resolve_area};
use laqta_domain::record::{AudioDevice, AudioSource, RecordSpec, VideoCodec};
use laqta_domain::workflow::{TaskSettings, ToastOptions};
use laqta_ports::{AppError, PortError, RecordingHandle, TaskEvent, TaskId, Toast};

use crate::dispatcher::{App, Dispatched, area_error};
use crate::files;
use crate::region;

/// One second: the spacing of the countdown and of `RecordingTick`.
const SECOND: Duration = Duration::from_secs(1);
/// The device name the system-sound (loopback) input carries.
const LOOPBACK: &str = "loopback";

/// What a start action records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Area {
    /// An area the user draws on the screen.
    Region,
    /// The active window's rectangle.
    ActiveWindow,
    /// `capture.custom_region` from the settings.
    CustomRegion,
    /// The last recording's area, or a drawn one when there is none.
    LastRecording,
}

/// What the control methods send to the driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    Pause,
    Resume,
    /// Pauses a running recording, or resumes a paused one.
    TogglePause,
    /// Mutes a sound source of the recording, or unmutes it.
    ToggleMute(AudioSource),
    Stop,
    Abort,
}

/// The recording that is starting or running: its task id and the channel its driver reads.
pub(crate) struct ActiveRecording {
    id: TaskId,
    control: mpsc::UnboundedSender<Control>,
    /// Whether a stop was asked for. The driver can be busy (a pause) and read it later.
    stopping: bool,
}

impl ActiveRecording {
    fn send(&mut self, control: Control) {
        self.stopping |= matches!(control, Control::Stop);
        let _ = self.control.unbounded_send(control);
    }
}

/// A stopped recording that is being finished. It outlives the slot: the next recording can start before the file of
/// this one is a task.
struct Finishing<'a>(&'a AtomicUsize);

impl Drop for Finishing<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A started recording, handed to its driver.
struct Live {
    handle: Box<dyn RecordingHandle>,
    output: PathBuf,
    /// The codec the user chose for this recording (the GIF codec for a GIF). A fit re-encodes to its format.
    codec: VideoCodec,
    commands: mpsc::UnboundedReceiver<Control>,
    /// The settings the file goes to Task with. They are the ones the start action ran with.
    ts: TaskSettings,
    /// Stop after this many seconds of recording (0 = until stopped).
    fixed_secs: u32,
    /// The encoder the user chose did not run, and the software one records.
    encoder_fell_back: bool,
    /// The sources muted before the encoder started (during the countdown): the driver mutes them first.
    muted: Vec<AudioSource>,
}

impl App {
    /// Whether a recording is running, or starting (its area is being chosen, or it is counting down).
    pub fn is_recording(&self) -> bool {
        self.slot().is_some()
    }

    /// Whether a recording was asked to stop and its file is still being made (an animation converted, a fit to a
    /// size), or is not a task yet.
    pub fn is_finishing_recording(&self) -> bool {
        // In this order: the driver counts itself before it frees the slot.
        let stopping = self.slot().as_ref().is_some_and(|active| active.stopping);
        stopping || self.finishing_recordings.load(Ordering::SeqCst) > 0
    }

    /// Pauses the current recording, if any.
    pub fn recording_pause(&self) {
        self.send_control(Control::Pause);
    }

    /// Resumes the current recording, if it is paused.
    pub fn recording_resume(&self) {
        self.send_control(Control::Resume);
    }

    /// Pauses a running recording, or resumes a paused one (the pause action).
    pub fn recording_toggle_pause(&self) {
        self.send_control(Control::TogglePause);
    }

    /// Mutes `source` in the current recording, or unmutes it. Nothing happens to a recording without that source.
    pub fn recording_toggle_mute(&self, source: AudioSource) {
        self.send_control(Control::ToggleMute(source));
    }

    /// Stops the current recording; the file goes to Task.
    pub fn recording_stop(&self) {
        self.send_control(Control::Stop);
    }

    /// Stops and discards the current recording.
    pub fn recording_abort(&self) {
        self.send_control(Control::Abort);
    }

    /// A start action. Starting while a recording runs (or starts) stops it instead.
    pub(crate) async fn record(self: Arc<Self>, area: Area, gif: bool, ts: TaskSettings) -> Result<Dispatched, AppError> {
        let (control, commands) = mpsc::unbounded();
        let Some(id) = self.claim(control) else {
            return Ok(Dispatched::Done);
        };
        let toast = ts.general.toast.clone();
        match self.begin(id, Commands { receiver: commands, muted: Vec::new() }, area, gif, ts).await {
            Ok(Some(live)) => {
                let app = Arc::clone(&self);
                let toast = live.ts.general.toast.clone();
                self.ports.spawner.spawn(Box::pin(async move {
                    // A panic in the driver ends the recording as a failure and frees the slot (ADR 020).
                    if let Err(payload) = AssertUnwindSafe(drive::run(Arc::clone(&app), id, live)).catch_unwind().await {
                        app.release(id);
                        app.emit_failed(id, AppError::Panic(panic_message(&*payload)), None, &toast);
                    }
                }));
                Ok(Dispatched::Done)
            }
            Ok(None) => {
                self.release(id);
                self.emit_failed(id, AppError::Cancelled, None, &toast);
                Ok(Dispatched::Done)
            }
            Err(error) => {
                self.release(id);
                self.emit_failed(id, error.clone(), None, &toast);
                Err(error)
            }
        }
    }

    /// Claims the slot for a new recording and returns its task id. A recording already holds it: that one gets a
    /// stop, and `None` comes back.
    fn claim(&self, control: mpsc::UnboundedSender<Control>) -> Option<TaskId> {
        let mut slot = self.slot();
        if let Some(active) = slot.as_mut() {
            active.send(Control::Stop);
            return None;
        }
        let id = self.task.next_id();
        *slot = Some(ActiveRecording { id, control, stopping: false });
        Some(id)
    }

    /// Gets the recorder ready, draws the area, counts down, opens the stream and starts the encoder. `None` means a
    /// stop or abort arrived first, so nothing started.
    async fn begin(&self, id: TaskId, mut commands: Commands, area: Area, gif: bool, ts: TaskSettings) -> Result<Option<Live>, AppError> {
        let (codec, fps) = if gif { (ts.recording.gif_codec, ts.recording.gif_fps) } else { (ts.recording.codec, ts.recording.fps) };
        // Read once, so that what is decided here holds below when a monitor goes in between.
        let last = if area == Area::LastRecording {
            let Some(last) = unless_stopped(&mut commands, self.last_area()).await else {
                return Ok(None);
            };
            last
        } else {
            None
        };
        // Whether the area is drawn: a stop while choosing then has an overlay of this recording's to close.
        let draws = match area {
            Area::Region => true,
            Area::LastRecording => last.is_none(),
            Area::ActiveWindow | Area::CustomRegion => false,
        };
        // An area that is not drawn is the one at the moment of the request, so it is taken before the wait below; a
        // recording with none (no custom region is set) ends here, with nothing downloaded.
        let known = if draws {
            None
        } else if let Some(last) = last {
            Some(even(last)?)
        } else {
            let Some(chosen) = unless_stopped(&mut commands, self.choose_area(area, &ts)).await else {
                return Ok(None);
            };
            Some(chosen?)
        };
        // While nothing is on screen: it may download the encoder, which takes minutes.
        let mut spec = RecordSpec {
            area: PhysRect::default(),
            codec,
            fps,
            quality: ts.recording.quality,
            show_cursor: ts.recording.show_cursor,
            audio: requested_audio(&ts),
            custom_args: ts.recording.custom_args.clone(),
            camera: ts.recording.camera.enabled.then(|| ts.recording.camera.clone()),
            gif_max_width: ts.recording.gif_max_width,
            backend: ts.recording.backend,
            encode: ts.recording.encode,
        };
        let Some(prepared) = unless_stopped(&mut commands, self.ports.media.prepare(spec.clone())).await else {
            return Ok(None);
        };
        prepared.map_err(AppError::from)?;
        let rect = match known {
            Some(rect) => rect,
            None => {
                let Some(chosen) = unless_stopped(&mut commands, self.choose_area(area, &ts)).await else {
                    // Dropping the choice leaves a drawn area's overlay open.
                    self.ports.overlay.close();
                    return Ok(None);
                };
                chosen?
            }
        };
        if stop_requested(&mut commands) {
            return Ok(None);
        }
        // The encoder is found before the countdown, so a probe never delays the first frame.
        spec.area = rect;
        let Some(probed) = self.probe_encoder(&mut commands, &spec).await else {
            return Ok(None);
        };
        for seconds_left in (1..=ts.recording.countdown_secs).rev() {
            self.emit(TaskEvent::RecordingCountdown { id, seconds_left, area: rect, codec });
            self.ports.clock.sleep(SECOND).await;
            if stop_requested(&mut commands) {
                return Ok(None);
            }
        }
        // This closes the countdown window, so it goes before the stream opens: the countdown must be gone before the
        // first frame is captured.
        self.emit(TaskEvent::RecordingStarted {
            id,
            area: rect,
            show_border: ts.recording.show_border,
            hide_bar_in_video: ts.recording.hide_bar_in_video,
            codec,
        });
        // The output is prepared before the stream opens, so no error path below drops an open stream.
        let dir = self.settings.get().screenshots_dir_for(&ts);
        let output =
            self.task.recording_output(&ts, &dir, (rect.width, rect.height), codec.file_extension(ts.recording.encode.container)).await?;
        if let Some(folder) = output.parent() {
            files::create_dir_all(self.ports.spawner.as_ref(), folder.to_path_buf())
                .await
                .map_err(|error| AppError::Io(error.to_string()))?;
        }
        self.ports.stream.set_hdr_tonemap(ts.capture.hdr_tonemap);
        let opened = unless_stopped(&mut commands, async {
            let devices = self.audio_devices(&ts).await;
            let mut clipped = None;
            let input = match self.ports.stream.open(rect, ts.recording.show_cursor, fps, &devices).await {
                // A stream that cannot take an area over several monitors says so: the part on the monitor that holds
                // most of it is recorded instead, and the user is told.
                Err(PortError::Unsupported(why)) => {
                    let Some(part) = self.largest_monitor_part(rect).await.filter(|part| *part != rect) else {
                        return Err(AppError::from(PortError::Unsupported(why)));
                    };
                    let part = even(part)?;
                    let input = self.ports.stream.open(part, ts.recording.show_cursor, fps, &devices).await.map_err(AppError::from)?;
                    clipped = Some(part);
                    input
                }
                other => other.map_err(AppError::from)?,
            };
            Ok::<_, AppError>((devices, input, clipped))
        })
        .await;
        let Some(opened) = opened else {
            return Ok(None);
        };
        let (devices, input, clipped) = opened?;
        // A clipped area is asked again, at the size that is recorded.
        let answer = match clipped {
            Some(part) => {
                spec.area = part;
                match self.probe_encoder(&mut commands, &spec).await {
                    Some(answer) => answer,
                    None => {
                        self.ports.spawner.run_blocking(Box::new(move || drop(input))).await;
                        return Ok(None);
                    }
                }
            }
            None => probed,
        };
        // Nothing is written to `output` until the encoder starts, so a clipped area names its file again
        // from the size that is recorded (`%width`, `%height`).
        let output = match clipped {
            Some(part) => match self.clipped_output(&ts, &dir, part, codec.file_extension(ts.recording.encode.container)).await {
                Ok(path) => path,
                Err(error) => {
                    self.ports.spawner.run_blocking(Box::new(move || drop(input))).await;
                    return Err(error);
                }
            },
            None => output,
        };
        let rect = match clipped {
            Some(part) => {
                self.emit(TaskEvent::StepFailed {
                    id,
                    step: "recording area",
                    reason: "Only the part of the area on one monitor is recorded.".to_owned(),
                });
                // The bar and border follow the area that is recorded, not the one that was asked for.
                self.emit(TaskEvent::RecordingStarted {
                    id,
                    area: part,
                    show_border: ts.recording.show_border,
                    hide_bar_in_video: ts.recording.hide_bar_in_video,
                    codec,
                });
                part
            }
            None => rect,
        };
        if stop_requested(&mut commands) {
            // Closing a stream blocks (PipeWire, the portal), so it is dropped off the async worker.
            self.ports.spawner.run_blocking(Box::new(move || drop(input))).await;
            return Ok(None);
        }
        let encoder_fell_back = !ts.recording.encode.auto_hardware && matches!(answer, Err(PortError::Unsupported(_)));
        spec.codec = self.settle_encoder(id, &ts, codec, answer);
        spec.audio = devices;
        spec.camera = self.camera(&ts).await;
        let handle = self.ports.media.start(input, spec, output.clone()).await.map_err(AppError::from)?;
        if stop_requested(&mut commands) {
            // The stop came while the encoder started. It is not dropped midway; it is stopped here, and its file goes.
            let _ = handle.abort().await;
            return Ok(None);
        }
        *self.last_recording_area.lock().unwrap_or_else(PoisonError::into_inner) = Some(rect);
        let fixed_secs = ts.recording.fixed_duration_secs;
        let Commands { receiver: commands, muted } = commands;
        Ok(Some(Live { handle, output, codec, commands, ts, fixed_secs, encoder_fell_back, muted }))
    }

    /// The encoder `spec` records with, as `Media::pick_encoder` answers. A codec with no hardware candidate is not
    /// asked. `None` means a stop arrived while the probe ran.
    async fn probe_encoder(&self, commands: &mut Commands, spec: &RecordSpec) -> Option<Result<VideoCodec, PortError>> {
        let candidates = spec.codec.encoder_candidates(spec.encode.auto_hardware);
        if candidates.is_empty() {
            return Some(Ok(spec.codec));
        }
        unless_stopped(commands, self.ports.media.pick_encoder(candidates, spec.clone())).await
    }

    /// The encoder the recording starts with, from the probe's answer. A hardware encoder that cannot run falls back to
    /// its software sibling: an explicit choice says so with a StepFailed, an automatic one falls back silently. Any
    /// other probe failure keeps an explicit choice and falls back for an automatic one.
    fn settle_encoder(&self, id: TaskId, ts: &TaskSettings, codec: VideoCodec, answer: Result<VideoCodec, PortError>) -> VideoCodec {
        let auto = ts.recording.encode.auto_hardware;
        match answer {
            Ok(encoder) => encoder,
            Err(PortError::Unsupported(_)) => {
                if !auto {
                    self.emit(TaskEvent::StepFailed { id, step: notices::ENCODER_STEP, reason: notices::ENCODER_FALLBACK.to_owned() });
                }
                codec.software()
            }
            Err(error) => {
                tracing::warn!(%error, "recording: the encoder could not be checked");
                if auto { codec.software() } else { codec }
            }
        }
    }

    /// A custom area in desktop pixels. One that names a monitor is resolved against the port's monitor list, which is
    /// read only then.
    async fn custom_area(&self, area: PhysRect, monitor: Option<&str>) -> Result<PhysRect, AppError> {
        let Some(id) = monitor else {
            return Ok(area);
        };
        let layouts = region::monitor_layouts(&self.ports).await.ok_or_else(|| AppError::Io("Couldn't read the monitors".to_owned()))?;
        let monitors = layouts.into_iter().map(|layout| layout.monitor).collect::<Vec<Monitor>>();
        resolve_area(area, Some(id), &monitors).map_err(|error| area_error(error, id))
    }

    /// The last recording's area while it is on a monitor. When the list cannot be read the area is kept as it is.
    async fn last_area(&self) -> Option<PhysRect> {
        let rect = (*self.last_recording_area.lock().unwrap_or_else(PoisonError::into_inner))?;
        let Some(layouts) = region::monitor_layouts(&self.ports).await else {
            return Some(rect);
        };
        let monitors = layouts.into_iter().map(|layout| layout.monitor).collect::<Vec<Monitor>>();
        on_monitors(&[rect], &monitors).first().copied()
    }

    /// The area to record: a drawn one, the active window's rectangle or the custom region.
    async fn choose_area(&self, area: Area, ts: &TaskSettings) -> Result<PhysRect, AppError> {
        let rect = match area {
            // The last recording's area, where it is still on a monitor, is taken in `begin`.
            Area::Region | Area::LastRecording => self.drawn_area(ts).await?,
            Area::ActiveWindow => {
                self.ports.hover.set_include_own_windows(ts.capture.include_own_windows);
                let target = self.ports.hover.active_window().await.map_err(AppError::from)?;
                target.ok_or_else(|| AppError::Unsupported("no active window".to_owned()))?.rect
            }
            Area::CustomRegion => {
                let area = ts
                    .capture
                    .custom_region
                    .ok_or_else(|| AppError::Unsupported("set the custom area under Capture in Settings".to_owned()))?;
                self.custom_area(area, ts.capture.custom_region_monitor.as_deref()).await?
            }
        };
        even(rect)
    }

    /// The output path for a recording clipped to `part`, with its folder made.
    async fn clipped_output(
        &self,
        ts: &TaskSettings,
        dir: &std::path::Path,
        part: PhysRect,
        ext: &str,
    ) -> Result<std::path::PathBuf, AppError> {
        let output = self.task.recording_output(ts, dir, (part.width, part.height), ext).await?;
        if let Some(folder) = output.parent() {
            files::create_dir_all(self.ports.spawner.as_ref(), folder.to_path_buf())
                .await
                .map_err(|error| AppError::Io(error.to_string()))?;
        }
        Ok(output)
    }

    /// `area` clipped to the monitor it overlaps most. `None` when the monitors cannot be listed or none overlaps it.
    async fn largest_monitor_part(&self, area: PhysRect) -> Option<PhysRect> {
        let layouts = region::monitor_layouts(&self.ports).await?;
        let rects: Vec<PhysRect> = layouts.iter().map(|layout| layout.monitor.rect).collect();
        laqta_domain::geometry::largest_overlap(area, &rects)
    }

    /// An area the user draws. Several drawn rects give their bounding box.
    async fn drawn_area(&self, ts: &TaskSettings) -> Result<PhysRect, AppError> {
        let (frames, in_use) = self.frames_with_monitor(ts).await?;
        let selection = region::pick_to_record(&self.ports, frames, in_use.as_ref(), &ts.capture).await?;
        selection.rects.into_iter().reduce(PhysRect::union).ok_or_else(|| AppError::Io("no area was selected".to_owned()))
    }

    /// The audio inputs the settings ask for, the microphone with its name from the stream's device list.
    async fn audio_devices(&self, ts: &TaskSettings) -> Vec<AudioDevice> {
        let mut devices = requested_audio(ts);
        if let Some(microphone) = devices.iter_mut().find(|device| !device.loopback) {
            let listed = self.ports.stream.audio_devices().await.unwrap_or_default();
            if let Some(found) = listed.into_iter().find(|device| device.id == microphone.id) {
                microphone.name = found.name;
            }
        }
        devices
    }

    /// The camera overlay the settings ask for. With no camera named, the first camera the stream
    /// lists is used; a platform that lists none leaves the name empty for its recorder to resolve.
    async fn camera(&self, ts: &TaskSettings) -> Option<laqta_domain::record::CameraOverlay> {
        let mut camera = ts.recording.camera.enabled.then(|| ts.recording.camera.clone())?;
        if camera.device.trim().is_empty()
            && let Ok(listed) = self.ports.stream.camera_devices().await
            && let Some(first) = listed.into_iter().next()
        {
            camera.device = first;
        }
        Some(camera)
    }

    /// Sends a control command to the recording, if one runs. Its driver does the work.
    fn send_control(&self, control: Control) {
        if let Some(active) = self.slot().as_mut() {
            active.send(control);
        }
    }

    fn slot(&self) -> MutexGuard<'_, Option<ActiveRecording>> {
        self.recording.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Frees the slot when the recording `id` holds it.
    fn release(&self, id: TaskId) {
        let mut slot = self.slot();
        if slot.as_ref().is_some_and(|active| active.id == id) {
            *slot = None;
        }
    }

    fn emit(&self, event: TaskEvent) {
        self.task.emit(event);
    }

    /// Counts a stopped recording as being finished until the guard is dropped, which a panic does too.
    fn finishing(&self) -> Finishing<'_> {
        self.finishing_recordings.fetch_add(1, Ordering::SeqCst);
        Finishing(&self.finishing_recordings)
    }

    /// A toast about a recording that was made, but not the way the settings ask. It stays at least six seconds: the
    /// toast of the finished file comes over it.
    fn show_notice(&self, title: &str, body: &str, options: &ToastOptions) {
        let options = ToastOptions { duration_ms: options.duration_ms.max(6000), ..options.clone() };
        let toast = Toast { title: title.to_owned(), body: body.to_owned(), image: None, path: None, url: None, options };
        if let Err(error) = self.ports.notifier.toast(toast) {
            tracing::warn!(%error, "recording: the notice was not shown");
        }
    }

    /// Reports the recording `id` as failed: the event, and a toast unless the user cancelled it. The toast names
    /// the error. A toast that cannot be shown is logged.
    fn emit_failed(&self, id: TaskId, error: AppError, partial: Option<PathBuf>, options: &ToastOptions) {
        if !matches!(error, AppError::Cancelled) {
            let toast = Toast {
                title: "Recording failed".to_owned(),
                body: crate::task::reason(&error),
                image: None,
                path: None,
                url: None,
                options: options.clone(),
            };
            if let Err(error) = self.ports.notifier.toast(toast) {
                tracing::warn!(%error, "recording: the failure notice was not shown");
            }
        }
        self.emit(TaskEvent::RecordingFailed { id, error, partial });
    }
}

/// The microphone and the system sound, as the settings ask for them. The microphone's name is its id.
fn requested_audio(ts: &TaskSettings) -> Vec<AudioDevice> {
    let mut devices = Vec::new();
    if let Some(id) = ts.recording.microphone.as_deref().filter(|id| !id.is_empty()) {
        devices.push(AudioDevice { id: id.to_owned(), name: id.to_owned(), loopback: false });
    }
    if ts.recording.record_system_audio {
        devices.push(AudioDevice { id: LOOPBACK.to_owned(), name: LOOPBACK.to_owned(), loopback: true });
    }
    devices
}

/// The area with an even width and height: an odd side loses its last pixel. An area with a zero side is an error.
fn even(rect: PhysRect) -> Result<PhysRect, AppError> {
    let rect = PhysRect { width: rect.width & !1, height: rect.height & !1, ..rect };
    if rect.width == 0 || rect.height == 0 {
        return Err(AppError::Unsupported("the recording area is empty".to_owned()));
    }
    Ok(rect)
}

/// A panic payload as text, as the Task module reads it.
fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic".to_owned()
    }
}

/// The controls of a recording that has not started yet. Pause and resume are dropped: nothing is recording yet. A mute
/// is kept, so a source muted during the countdown is muted once the encoder runs.
struct Commands {
    receiver: mpsc::UnboundedReceiver<Control>,
    /// The sources muted so far.
    muted: Vec<AudioSource>,
}

impl Commands {
    /// Takes in `control`; true for a stop or abort.
    fn take(&mut self, control: Control) -> bool {
        match control {
            Control::Stop | Control::Abort => return true,
            Control::ToggleMute(source) => match self.muted.iter().position(|s| *s == source) {
                Some(at) => {
                    self.muted.remove(at);
                }
                None => self.muted.push(source),
            },
            Control::Pause | Control::Resume | Control::TogglePause => {}
        }
        false
    }
}

/// Resolves when a stop or abort arrives, or when the channel closes. The other controls are taken in as `Commands`
/// says.
async fn wait_for_stop(commands: &mut Commands) {
    while let Some(control) = commands.receiver.next().await {
        if commands.take(control) {
            return;
        }
    }
}

/// Runs `work` unless a stop or abort arrives first. `None` means the stop won, and `work` was dropped (a portal
/// request in `work` goes with it). `commands` is only borrowed, so it works afterwards.
async fn unless_stopped<T>(commands: &mut Commands, work: impl Future<Output = T>) -> Option<T> {
    future::or(async { Some(work.await) }, async {
        wait_for_stop(commands).await;
        None
    })
    .await
}

/// Whether a stop or abort is waiting. The other controls are taken in as `Commands` says.
fn stop_requested(commands: &mut Commands) -> bool {
    while let Ok(control) = commands.receiver.try_recv() {
        if commands.take(control) {
            return true;
        }
    }
    false
}
