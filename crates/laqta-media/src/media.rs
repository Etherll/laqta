//! The `Media` port over FFmpeg: recording, file conversion and probing (ADR 005).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use laqta_domain::record::{RecordSpec, VideoCodec};
use laqta_ports::recording::{AudioInput, Media, MediaInfo, RecordingHandle, RecordingInput, TranscodeSpec, VideoSource};
use laqta_ports::{BoxFuture, PortError};
use serde::Deserialize;

use crate::argv::{self, AudioInputDesc, Host, VideoInputDesc};
use crate::encoders::{self, Encoders};
use crate::locate::FfmpegPaths;
use crate::process::{Feed, FfmpegRecorder, MutedPcm, Mutes, Plan, SIDE_PIPE, ensure_success, run_tool};
use crate::run_blocking;

/// FFmpeg as the `Media` adapter. `work_dir` holds each recording's segments until it stops.
#[derive(Clone, Debug)]
pub struct FfmpegMedia {
    paths: FfmpegPaths,
    work_dir: PathBuf,
    /// The encoder checks, kept for every recording and settings page of this FFmpeg.
    encoders: Arc<Encoders>,
}

static NEXT_SESSION: AtomicU64 = AtomicU64::new(0);

/// Single-frame transcodes that may run at once. A page of history cards asks for a frame of each
/// video together, and one FFmpeg per card would load every core.
static FRAMES: async_lock::Semaphore = async_lock::Semaphore::new(2);

/// How long a single frame keeps its turn. An FFmpeg stuck reading a stalled mount gives its turn up
/// then and runs on without one, so it cannot hold up every other video.
const FRAME_HOLD: std::time::Duration = std::time::Duration::from_secs(30);

/// Runs a single-frame `work` in its turn, giving the turn up if it outlasts `hold`.
async fn in_frame_turn(work: impl FnOnce() -> Result<(), PortError> + Send + 'static, hold: std::time::Duration) -> Result<(), PortError> {
    let turn = FRAMES.acquire().await;
    let mut job = run_blocking(work);
    // The watcher ends when the frame does (`done` dropped), so no thread outlives its frame.
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let (wake, slow) = futures_channel::oneshot::channel::<()>();
    let watched = std::thread::Builder::new().name("laqta-frame-watch".to_owned()).spawn(move || {
        if finished.recv_timeout(hold) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            let _ = wake.send(());
        }
    });
    if watched.is_err() {
        return job.await;
    }
    let watch = async {
        match slow.await {
            Ok(()) => None,
            // The watcher ended without firing: only the frame's end counts then.
            Err(_) => futures_lite::future::pending().await,
        }
    };
    let ended = futures_lite::future::or(async { Some((&mut job).await) }, watch).await;
    drop(done);
    match ended {
        Some(result) => result,
        None => {
            drop(turn);
            job.await
        }
    }
}

impl FfmpegMedia {
    pub fn new(paths: FfmpegPaths, work_dir: PathBuf) -> Self {
        Self { paths, work_dir, encoders: Arc::new(Encoders::new()) }
    }

    pub fn paths(&self) -> &FfmpegPaths {
        &self.paths
    }

    /// Starts a recording and returns the concrete recorder, which exposes its process id.
    #[doc(hidden)]
    pub fn start_recorder(
        &self,
        input: RecordingInput,
        spec: RecordSpec,
        output: PathBuf,
    ) -> BoxFuture<'static, Result<FfmpegRecorder, PortError>> {
        let host = Host::current();
        let mutes = Arc::<Mutes>::default();
        let prepared = prepare(input, &spec, host, &mutes);
        let session = self.work_dir.join(format!("rec-{}-{}", std::process::id(), NEXT_SESSION.fetch_add(1, Ordering::Relaxed)));
        let paths = self.paths.clone();
        // The render node of this recording's encoder check; the default when none was checked.
        let vaapi_device = self.encoders.node_for(&spec).unwrap_or_else(|| argv::VAAPI_DEVICE.to_owned());
        let plan = Plan { video: prepared.video, audio: prepared.audio, spec, host, vaapi_device, mutes };
        let (feed, side) = (prepared.feed, prepared.side);
        run_blocking(move || FfmpegRecorder::start(paths, plan, session, output, feed, side))
    }
}

impl Media for FfmpegMedia {
    /// Nothing to get: the binaries are already here.
    fn prepare(&self, _spec: RecordSpec) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn start(
        &self,
        input: RecordingInput,
        spec: RecordSpec,
        output: PathBuf,
    ) -> BoxFuture<'_, Result<Box<dyn RecordingHandle>, PortError>> {
        let recording = self.start_recorder(input, spec, output);
        Box::pin(async move { recording.await.map(|recorder| Box::new(recorder) as Box<dyn RecordingHandle>) })
    }

    fn transcode(&self, input: &Path, output: &Path, spec: TranscodeSpec) -> BoxFuture<'_, Result<(), PortError>> {
        let paths = self.paths.clone();
        let input = input.to_owned();
        let output = output.to_owned();
        let frame = spec.single_frame;
        let work = move || {
            if two_pass_gif(&spec, &output) {
                transcode_gif(&paths.ffmpeg, &spec, &input, &output)?;
            } else if spec.fit.is_some() && argv::two_pass(argv::transcode_codec(&spec, &output)) {
                transcode_two_pass(&paths.ffmpeg, &spec, &input, &output)?;
            } else {
                let args = argv::transcode_args(&spec, &input, &output);
                let result = run_tool(&paths.ffmpeg, &args, None)?;
                ensure_success(&result, "transcode")?;
            }
            if output.is_file() { Ok(()) } else { Err(PortError::Failed(format!("transcode wrote no file at {}", output.display()))) }
        };
        // A frame takes its turn before its thread starts: `run_blocking` starts FFmpeg's thread at once.
        Box::pin(async move { if frame { in_frame_turn(work, FRAME_HOLD).await } else { run_blocking(work).await } })
    }

    fn probe(&self, input: &Path) -> BoxFuture<'_, Result<MediaInfo, PortError>> {
        let paths = self.paths.clone();
        let input = input.to_owned();
        run_blocking(move || {
            let result = run_tool(&paths.ffprobe, &argv::probe_args(&input), None)?;
            ensure_success(&result, "probe")?;
            let size = std::fs::metadata(&input).map(|meta| meta.len()).unwrap_or(0);
            parse_probe(&result.stdout, size)
        })
    }

    fn pick_encoder(&self, candidates: Vec<VideoCodec>, spec: RecordSpec) -> BoxFuture<'_, Result<VideoCodec, PortError>> {
        let ffmpeg = self.paths.ffmpeg.clone();
        let cache = Arc::clone(&self.encoders);
        run_blocking(move || {
            let host = Host::current();
            let nodes = encoders::render_nodes(host);
            cache.pick(&ffmpeg, host, &nodes, &candidates, &spec)
        })
    }
}

/// Whether a transcode makes a GIF, named or implied by a `.gif` output (a trimmed GIF), which takes
/// the two runs of `transcode_gif`.
fn two_pass_gif(spec: &TranscodeSpec, output: &Path) -> bool {
    argv::transcode_codec(spec, output) == VideoCodec::Gif && !spec.single_frame
}

/// A GIF in two runs (palette, then the GIF), so memory stays flat with the clip's length. The
/// palette sits next to the output and is removed either way.
fn transcode_gif(ffmpeg: &Path, spec: &TranscodeSpec, input: &Path, output: &Path) -> Result<(), PortError> {
    let mut name = output.file_name().unwrap_or_default().to_os_string();
    name.push(".palette.png");
    let palette = output.with_file_name(name);
    let result = run_tool(ffmpeg, &argv::transcode_palette_args(spec, input, &palette), None)
        .and_then(|r| ensure_success(&r, "transcode palette"))
        .and_then(|()| run_tool(ffmpeg, &argv::transcode_gif_args(spec, input, &palette, output), None))
        .and_then(|r| ensure_success(&r, "transcode"));
    let _ = std::fs::remove_file(&palette);
    result
}

/// A fitted transcode in two passes. The first writes its analysis to a pass log next to the output and no
/// file; the second reads the log and writes the output. The logs are removed either way.
fn transcode_two_pass(ffmpeg: &Path, spec: &TranscodeSpec, input: &Path, output: &Path) -> Result<(), PortError> {
    let absolute = |path: &Path| std::path::absolute(path).map_err(|err| PortError::Failed(format!("{}: {err}", path.display())));
    let (input, output) = (absolute(input)?, absolute(output)?);
    let dir = output.parent().map(Path::to_path_buf).unwrap_or_default();
    let log = format!("laqta-fit-{}-{}.stats", std::process::id(), NEXT_SESSION.fetch_add(1, Ordering::Relaxed));
    let pass = |n: u8| {
        run_tool(ffmpeg, &argv::transcode_pass_args(spec, &input, &output, &log, n), Some(&dir))
            .and_then(|r| ensure_success(&r, if n == 1 { "transcode pass 1" } else { "transcode pass 2" }))
    };
    let result = pass(1).and_then(|()| pass(2));
    remove_pass_logs(&dir.join(&log));
    result
}

/// Removes the pass log and the side files an encoder writes beside it (x264 and x265 add suffixes to the name).
fn remove_pass_logs(log: &Path) {
    let (Some(dir), Some(stem)) = (log.parent(), log.file_name()) else { return };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&*stem.to_string_lossy()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The recording inputs as FFmpeg sees them, the one stdin source they share, if any, and the PCM
/// source that goes through a pipe of its own because raw frames have stdin.
struct Prepared {
    video: VideoInputDesc,
    audio: Vec<AudioInputDesc>,
    feed: Option<Feed>,
    side: Option<Box<dyn laqta_ports::recording::PcmSource>>,
}

/// Maps the port's inputs to FFmpeg's. Only one input can use stdin. Raw frames come first; PCM
/// beside them gets a named pipe on Unix (`SIDE_PIPE`, placed by the recorder) and is dropped on
/// Windows, as is a second PCM source anywhere. GIF, WebP and APNG take no sound. A loopback device
/// cannot be recorded through dshow, so on Windows it is dropped (system sound is `Pcm`).
/// Every PCM source reads through `mutes`, so muting system sound silences it.
fn prepare(input: RecordingInput, spec: &RecordSpec, host: Host, mutes: &Arc<Mutes>) -> Prepared {
    let animation = spec.codec.is_animation();
    let mut feed = None;
    let mut side = None;
    let video = match input.video {
        VideoSource::Target(screen) => VideoInputDesc::Target(screen.screen().clone()),
        VideoSource::Frames(source) => {
            let (width, height) = source.size();
            feed = Some(Feed::Frames(source));
            VideoInputDesc::RawFrames { width, height, fps: spec.fps }
        }
    };
    let mut audio = Vec::new();
    for item in input.audio {
        match item {
            AudioInput::Device(device) => {
                if animation {
                    continue;
                }
                if host == Host::Windows && device.loopback {
                    tracing::warn!(device = %device.name, "dshow cannot record a loopback device; system sound needs the PCM input");
                    continue;
                }
                audio.push(AudioInputDesc::Device { id: device.id, name: device.name, loopback: device.loopback });
            }
            AudioInput::Pcm(source) => {
                let mut source = MutedPcm::wrap(source, Arc::clone(mutes));
                let format = source.format();
                if animation {
                    source.stop();
                    continue;
                }
                if matches!(feed, Some(Feed::Frames(_))) && side.is_none() && cfg!(unix) {
                    audio.push(AudioInputDesc::Pcm { rate: format.sample_rate, channels: format.channels, pipe: SIDE_PIPE.into() });
                    side = Some(source);
                    continue;
                }
                if feed.is_some() {
                    tracing::warn!("PCM audio is ignored because stdin is already in use");
                    source.stop();
                    continue;
                }
                feed = Some(Feed::Pcm(source));
                audio.push(AudioInputDesc::Pcm { rate: format.sample_rate, channels: format.channels, pipe: "-".into() });
            }
        }
    }
    Prepared { video, audio, feed, side }
}

#[derive(Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    format: Option<ProbeFormat>,
}

#[derive(Deserialize)]
struct ProbeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
}

#[derive(Deserialize)]
struct ProbeFormat {
    duration: Option<String>,
    size: Option<String>,
}

/// Reads `ffprobe -print_format json` output. `file_size` is the fallback when the container does
/// not report one.
pub(crate) fn parse_probe(json: &[u8], file_size: u64) -> Result<MediaInfo, PortError> {
    let probe: ProbeOutput =
        serde_json::from_slice(json).map_err(|err| PortError::Failed(format!("could not read the probe output: {err}")))?;
    let video = probe.streams.iter().find(|stream| stream.codec_type.as_deref() == Some("video"));
    let audio = probe.streams.iter().find(|stream| stream.codec_type.as_deref() == Some("audio"));
    let format = probe.format.as_ref();
    let duration_secs = format.and_then(|f| f.duration.as_deref()).and_then(|text| text.parse::<f64>().ok()).unwrap_or(0.0);
    let size_bytes = format.and_then(|f| f.size.as_deref()).and_then(|text| text.parse::<u64>().ok()).unwrap_or(file_size);
    let fps = video
        .map(|stream| [stream.avg_frame_rate.as_deref(), stream.r_frame_rate.as_deref()])
        .into_iter()
        .flatten()
        .flatten()
        .map(parse_rate)
        .find(|rate| *rate > 0.0)
        .unwrap_or(0.0);
    Ok(MediaInfo {
        duration_secs,
        width: video.and_then(|stream| stream.width).unwrap_or(0),
        height: video.and_then(|stream| stream.height).unwrap_or(0),
        fps,
        video_codec: video.and_then(|stream| stream.codec_name.clone()).unwrap_or_default(),
        audio_codec: audio.and_then(|stream| stream.codec_name.clone()),
        size_bytes,
    })
}

/// A frame rate such as `30000/1001`, or a plain number. Zero denominators give 0.
fn parse_rate(rate: &str) -> f64 {
    match rate.split_once('/') {
        Some((num, den)) => {
            let num = num.parse::<f64>().unwrap_or(0.0);
            let den = den.parse::<f64>().unwrap_or(0.0);
            if den > 0.0 { num / den } else { 0.0 }
        }
        None => rate.parse().unwrap_or(0.0),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use laqta_domain::PixelFormat;
    use laqta_domain::geometry::PhysRect;
    use laqta_domain::record::AudioDevice;
    use laqta_ports::PortError;
    use laqta_ports::fakes::FakeFrames;
    use laqta_ports::recording::{FrameSource, OsScreenRef, PcmFormat, PcmSource};

    use super::*;

    /// A PCM source that records whether it was stopped.
    struct Pcm {
        stopped: Arc<AtomicBool>,
    }

    impl PcmSource for Pcm {
        fn format(&self) -> PcmFormat {
            PcmFormat { sample_rate: 48_000, channels: 2 }
        }
        fn read(&mut self, _buf: &mut [i16]) -> Result<usize, PortError> {
            Ok(0)
        }
        fn stop(&mut self) {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    fn spec(codec: laqta_domain::record::VideoCodec) -> RecordSpec {
        RecordSpec {
            area: PhysRect { x: 0, y: 0, width: 64, height: 48 },
            codec,
            fps: 30,
            quality: laqta_domain::record::Quality::Default,
            show_cursor: true,
            audio: Vec::new(),
            custom_args: String::new(),
            camera: None,
            gif_max_width: 0,
            backend: laqta_domain::record::RecorderBackend::Ffmpeg,
            encode: laqta_domain::record::EncodeOptions::default(),
        }
    }

    fn frames() -> VideoSource {
        VideoSource::Frames(Box::new(FakeFrames { size: (64, 48), left: 1 }))
    }

    fn device(name: &str, loopback: bool) -> AudioInput {
        AudioInput::Device(AudioDevice { id: format!("{name}-id"), name: name.into(), loopback })
    }

    #[test]
    fn probe_reads_streams_and_format() {
        let json = br#"{
            "streams": [
                {"codec_type": "video", "codec_name": "h264", "width": 64, "height": 48,
                 "avg_frame_rate": "30/1", "r_frame_rate": "30/1"},
                {"codec_type": "audio", "codec_name": "aac"}
            ],
            "format": {"duration": "1.000000", "size": "2048"}
        }"#;
        let info = parse_probe(json, 0).expect("parse");
        assert_eq!(info.duration_secs, 1.0);
        assert_eq!((info.width, info.height), (64, 48));
        assert_eq!(info.fps, 30.0);
        assert_eq!(info.video_codec, "h264");
        assert_eq!(info.audio_codec.as_deref(), Some("aac"));
        assert_eq!(info.size_bytes, 2048);
    }

    #[test]
    fn probe_falls_back_to_the_real_rate_and_file_size() {
        let json = br#"{"streams": [{"codec_type": "video", "codec_name": "vp9", "width": 2, "height": 2,
            "avg_frame_rate": "0/0", "r_frame_rate": "30000/1001"}], "format": {}}"#;
        let info = parse_probe(json, 777).expect("parse");
        assert!((info.fps - 29.97).abs() < 0.01);
        assert_eq!(info.size_bytes, 777);
        assert_eq!(info.audio_codec, None);
        assert_eq!(info.duration_secs, 0.0);
    }

    #[test]
    fn probe_rejects_non_json() {
        assert!(parse_probe(b"not json", 0).is_err());
    }

    #[test]
    fn frames_feed_stdin_and_pcm_gets_a_pipe_of_its_own() {
        let stopped = Arc::new(AtomicBool::new(false));
        let input = RecordingInput {
            video: frames(),
            audio: vec![AudioInput::Pcm(Box::new(Pcm { stopped: Arc::clone(&stopped) })), device("Mic", false)],
        };
        let prepared = prepare(input, &spec(laqta_domain::record::VideoCodec::X264), Host::Linux, &Arc::default());
        assert!(matches!(prepared.feed, Some(Feed::Frames(_))));
        assert!(matches!(prepared.video, VideoInputDesc::RawFrames { width: 64, height: 48, fps: 30 }));
        if cfg!(unix) {
            assert!(prepared.side.is_some());
            assert!(!stopped.load(Ordering::SeqCst), "the PCM source is kept for its pipe");
            assert_eq!(prepared.audio.len(), 2);
            assert!(matches!(&prepared.audio[0], AudioInputDesc::Pcm { pipe, .. } if pipe == SIDE_PIPE));
        } else {
            assert!(stopped.load(Ordering::SeqCst), "the dropped PCM source is stopped");
            assert_eq!(prepared.audio.len(), 1);
        }
        assert!(matches!(prepared.audio.last(), Some(AudioInputDesc::Device { name, .. }) if name == "Mic"));
    }

    #[test]
    fn target_with_pcm_puts_pcm_on_stdin() {
        let stopped = Arc::new(AtomicBool::new(false));
        let screen = OsScreenRef::new(laqta_ports::recording::OsScreen::Windows {
            adapter_index: 0,
            output_index: 0,
            offset_x: 0,
            offset_y: 0,
            width: 64,
            height: 48,
            desktop_x: 0,
            desktop_y: 0,
            unrotated: None,
        });
        let input = RecordingInput {
            video: VideoSource::Target(screen),
            audio: vec![AudioInput::Pcm(Box::new(Pcm { stopped: Arc::clone(&stopped) }))],
        };
        let prepared = prepare(input, &spec(laqta_domain::record::VideoCodec::X264), Host::Windows, &Arc::default());
        assert!(matches!(prepared.feed, Some(Feed::Pcm(_))));
        assert!(matches!(&prepared.audio[0], AudioInputDesc::Pcm { pipe, rate: 48_000, channels: 2 } if pipe == "-"));
        assert!(!stopped.load(Ordering::SeqCst));
    }

    #[test]
    fn a_gif_output_takes_the_two_run_path_whether_or_not_the_spec_names_it() {
        use laqta_domain::record::VideoCodec;
        let gif = Path::new("/out/clip.GIF");
        // A trim of a GIF names no codec: the extension makes it a GIF all the same.
        let trim = TranscodeSpec { start_secs: Some(1.0), duration_secs: Some(60.0), ..TranscodeSpec::default() };
        assert!(two_pass_gif(&trim, gif));
        assert!(two_pass_gif(&TranscodeSpec { codec: Some(VideoCodec::Gif), ..TranscodeSpec::default() }, Path::new("/out/x.part")));
        assert!(!two_pass_gif(&trim, Path::new("/out/clip.mp4")));
        assert!(!two_pass_gif(&TranscodeSpec { single_frame: true, ..TranscodeSpec::default() }, gif), "one frame needs no palette");
    }

    #[test]
    fn animations_take_no_audio_and_windows_drops_loopback_devices() {
        let input = RecordingInput { video: frames(), audio: vec![device("Mic", false)] };
        let gif = prepare(input, &spec(laqta_domain::record::VideoCodec::Gif), Host::Linux, &Arc::default());
        assert!(gif.audio.is_empty());

        let input = RecordingInput { video: frames(), audio: vec![device("Speakers", true), device("Mic", false)] };
        let windows = prepare(input, &spec(laqta_domain::record::VideoCodec::X264), Host::Windows, &Arc::default());
        assert_eq!(windows.audio.len(), 1);
        assert!(matches!(&windows.audio[0], AudioInputDesc::Device { name, .. } if name == "Mic"));
    }

    #[test]
    fn fake_frames_are_bgra_sized() {
        let mut source = FakeFrames { size: (4, 2), left: 1 };
        let frame = source.next_frame().expect("frame").expect("some");
        assert_eq!(frame.format(), PixelFormat::Bgra8);
        assert_eq!(frame.pixels().len(), 4 * 2 * 4);
    }

    /// The frame tests count the process-wide turns, so they take turns themselves: `cargo test` runs
    /// a crate's tests on parallel threads of one process.
    static TURN_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A frame that says when it runs and ends when told, so a test sees it hold its turn.
    fn held_frame() -> (impl FnOnce() -> Result<(), PortError> + Send + 'static, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>)
    {
        let (started, runs) = std::sync::mpsc::channel();
        let (end, ended) = std::sync::mpsc::channel::<()>();
        let frame = move || {
            let _ = started.send(());
            let _ = ended.recv();
            Ok(())
        };
        (frame, runs, end)
    }

    /// The number of turns free now. Taking them for the count gives them straight back.
    fn free_turns() -> usize {
        let turns = [super::FRAMES.try_acquire(), super::FRAMES.try_acquire()];
        turns.iter().filter(|turn| turn.is_some()).count()
    }

    #[test]
    fn a_frame_that_runs_too_long_gives_its_turn_up() {
        let _one_at_a_time = TURN_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let hold = std::time::Duration::from_millis(50);
        let (frame, runs, end) = held_frame();
        let runner = std::thread::spawn(move || futures_lite::future::block_on(super::in_frame_turn(frame, hold)));
        runs.recv_timeout(std::time::Duration::from_secs(10)).expect("the frame runs");
        // Still running past its hold: its turn comes free.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while free_turns() < 2 {
            assert!(std::time::Instant::now() < deadline, "the turn was never given up");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        end.send(()).expect("the frame waits");
        assert!(runner.join().expect("frame").is_ok());
    }

    #[test]
    fn a_quick_frame_keeps_its_turn_until_it_ends() {
        let _one_at_a_time = TURN_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let hold = std::time::Duration::from_secs(30);
        let started = std::time::Instant::now();
        let (frame, runs, end) = held_frame();
        let runner = std::thread::spawn(move || futures_lite::future::block_on(super::in_frame_turn(frame, hold)));
        runs.recv_timeout(std::time::Duration::from_secs(10)).expect("the frame runs");
        assert_eq!(free_turns(), 1, "one of the two turns is the running frame's");
        end.send(()).expect("the frame waits");
        assert!(runner.join().expect("frame").is_ok());
        assert_eq!(free_turns(), 2, "the turn comes back when the frame ends");
        // The frame ended without waiting out the hold.
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}
