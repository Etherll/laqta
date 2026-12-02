//! FFmpeg end to end: record, pause and resume, GIF, transcode, thumbnail and crash survival.
//! Each test skips (and says so) when `ffmpeg` and `ffprobe` are not on PATH.

use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use futures_lite::future::block_on;
use laqta_domain::Bitmap;
use laqta_domain::PixelFormat;
use laqta_domain::geometry::PhysRect;
use laqta_domain::record::{FitPlan, Quality, RecordSpec, VideoCodec};
use laqta_media::{FfmpegMedia, argv, find_ffmpeg};
use laqta_ports::PortError;
#[cfg(unix)]
use laqta_ports::recording::{AudioInput, PcmFormat, PcmSource};
use laqta_ports::recording::{FrameSource, Media, MediaInfo, RecordingHandle, RecordingInput, TranscodeSpec, VideoSource};

/// Frames paced in real time, so a recording can be paused and killed while it runs. `left` ends
/// the source after that many frames (None = endless). The same instance is reused across
/// segments.
struct PacedFrames {
    size: (u32, u32),
    fps: u32,
    left: Option<u32>,
    frame: u32,
    /// When the next frame is due. Sleeping to a deadline keeps the pace when a sleep runs long.
    due: Option<Instant>,
}

impl PacedFrames {
    fn new(fps: u32, left: Option<u32>) -> Self {
        PacedFrames { size: (64, 48), fps, left, frame: 0, due: None }
    }
}

impl FrameSource for PacedFrames {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn fps(&self) -> u32 {
        self.fps
    }

    fn next_frame(&mut self) -> Result<Option<Bitmap>, PortError> {
        if let Some(left) = self.left {
            if left == 0 {
                return Ok(None);
            }
            self.left = Some(left - 1);
        }
        let gap = Duration::from_secs(1) / self.fps;
        let now = Instant::now();
        // A pause leaves the deadline far behind; the pace restarts from now.
        let due = self.due.filter(|due| now < *due + gap * 4).unwrap_or(now) + gap;
        thread::sleep(due.saturating_duration_since(now));
        self.due = Some(due);
        self.frame = self.frame.wrapping_add(1);
        let (width, height) = self.size;
        let shade = (self.frame % 256) as u8;
        let pixels = vec![shade; width as usize * height as usize * 4];
        Bitmap::new(width, height, PixelFormat::Bgra8, pixels.into()).map(Some).map_err(|err| PortError::Failed(err.to_string()))
    }

    fn stop(&mut self) {
        self.left = Some(0);
    }
}

/// Frames that arrive at the source's own rate, not at the recording's: one every `gap` (none
/// waits for the next at all) from the first call on. After `run` of wall time it ends (None =
/// endless). The same instance is reused across segments.
struct TimedFrames {
    gap: Duration,
    run: Option<Duration>,
    started: Option<Instant>,
    frame: u32,
}

impl TimedFrames {
    fn new(gap: Duration, run: Option<Duration>) -> Self {
        TimedFrames { gap, run, started: None, frame: 0 }
    }
}

impl FrameSource for TimedFrames {
    fn size(&self) -> (u32, u32) {
        (64, 48)
    }

    fn fps(&self) -> u32 {
        15
    }

    fn next_frame(&mut self) -> Result<Option<Bitmap>, PortError> {
        let started = *self.started.get_or_insert_with(Instant::now);
        if self.frame > 0 {
            thread::sleep(self.gap);
        }
        if self.run.is_some_and(|run| started.elapsed() >= run) {
            return Ok(None);
        }
        self.frame = self.frame.wrapping_add(1);
        let pixels = vec![(self.frame % 256) as u8; 64 * 48 * 4];
        Bitmap::new(64, 48, PixelFormat::Bgra8, pixels.into()).map(Some).map_err(|err| PortError::Failed(err.to_string()))
    }

    fn stop(&mut self) {
        self.run = Some(Duration::ZERO);
    }
}

/// `total` frames of 320x200 with a pattern that moves from frame to frame, handed out without
/// waiting (the recorder paces them). Then the source ends.
struct MovingFrames {
    fps: u32,
    left: u32,
    frame: u32,
}

impl FrameSource for MovingFrames {
    fn size(&self) -> (u32, u32) {
        (320, 200)
    }

    fn fps(&self) -> u32 {
        self.fps
    }

    fn next_frame(&mut self) -> Result<Option<Bitmap>, PortError> {
        if self.left == 0 {
            return Ok(None);
        }
        self.left -= 1;
        self.frame += 1;
        let shift = self.frame as usize * 3;
        let mut pixels = Vec::with_capacity(320 * 200 * 4);
        for y in 0..200usize {
            for x in 0..320usize {
                pixels.extend_from_slice(&[((x + shift) % 256) as u8, (y * 255 / 199) as u8, ((x + y + shift) % 256) as u8, 255]);
            }
        }
        Bitmap::new(320, 200, PixelFormat::Bgra8, pixels.into()).map(Some).map_err(|err| PortError::Failed(err.to_string()))
    }

    fn stop(&mut self) {
        self.left = 0;
    }
}

fn input(source: impl FrameSource + 'static) -> RecordingInput {
    RecordingInput { video: VideoSource::Frames(Box::new(source)), audio: Vec::new() }
}

fn spec(codec: VideoCodec, fps: u32) -> RecordSpec {
    RecordSpec {
        area: PhysRect { x: 0, y: 0, width: 64, height: 48 },
        codec,
        fps,
        quality: Quality::Default,
        show_cursor: false,
        audio: Vec::new(),
        custom_args: String::new(),
        camera: None,
        gif_max_width: 0,
        backend: laqta_domain::record::RecorderBackend::Ffmpeg,
        encode: laqta_domain::record::EncodeOptions::default(),
    }
}

/// The media adapter over the FFmpeg on PATH, with its work folder inside `dir`. `None` skips.
fn media(dir: &Path) -> Option<FfmpegMedia> {
    match find_ffmpeg("", dir) {
        Some(paths) => Some(FfmpegMedia::new(paths, dir.join("work"))),
        None => {
            eprintln!("skipping: ffmpeg and ffprobe are not on PATH");
            None
        }
    }
}

/// True when the FFmpeg on PATH has `encoder`. Homebrew's build has no `libwebp_anim`.
fn has_encoder(dir: &Path, encoder: &str) -> bool {
    let Some(paths) = find_ffmpeg("", dir) else { return false };
    let listed = Command::new(paths.ffmpeg).args(["-hide_banner", "-encoders"]).output().expect("list the encoders");
    String::from_utf8_lossy(&listed.stdout).split_whitespace().any(|word| word == encoder)
}

fn probe(media: &FfmpegMedia, path: &Path) -> MediaInfo {
    block_on(media.probe(path)).expect("probe the output")
}

/// For a source that ends by itself after `expected` seconds of frames. The frame clock starts
/// before FFmpeg reads its first frame, and frames that wait are repeated to keep the time, so
/// the file is longer by FFmpeg's start-up time (about half a second on a macOS runner).
fn assert_lasts(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        actual >= expected - tolerance && actual <= expected + tolerance + 1.0,
        "expected {expected} +/- {tolerance} plus start-up, got {actual}"
    );
}

fn assert_near(actual: f64, expected: f64, tolerance: f64) {
    assert!((actual - expected).abs() <= tolerance, "expected {expected} +/- {tolerance}, got {actual}");
}

#[test]
fn records_mp4_and_probes_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("clip.mp4");
    let recording =
        block_on(media.start(input(PacedFrames::new(30, Some(30))), spec(VideoCodec::X264, 30), output.clone())).expect("start");
    thread::sleep(Duration::from_millis(1500));
    let path = block_on(recording.stop()).expect("stop");
    assert_eq!(path, output);
    let info = probe(&media, &output);
    assert_eq!((info.width, info.height), (64, 48));
    assert_eq!(info.video_codec, "h264");
    assert_lasts(info.duration_secs, 1.0, 0.4);
}

#[test]
fn pause_and_resume_join_two_segments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("paused.mp4");
    let mut recording =
        block_on(media.start(input(PacedFrames::new(30, None)), spec(VideoCodec::X264, 30), output.clone())).expect("start");
    thread::sleep(Duration::from_secs(1));
    block_on(recording.pause()).expect("pause");
    thread::sleep(Duration::from_millis(500));
    block_on(recording.resume()).expect("resume");
    thread::sleep(Duration::from_secs(1));
    assert!(recording.is_alive());
    let path = block_on(recording.stop()).expect("stop");
    assert_eq!(path, output);
    let info = probe(&media, &output);
    // Only the two running stretches have frames: about 2 s, not 2.5 s.
    assert_near(info.duration_secs, 2.0, 0.6);
    assert_eq!((info.width, info.height), (64, 48));
}

/// A 440 Hz tone at wall-clock speed from its first read, as the macOS loopback gives it.
#[cfg(unix)]
struct Tone {
    started: Option<Instant>,
    sent: u64,
    stopped: bool,
}

#[cfg(unix)]
impl PcmSource for Tone {
    fn format(&self) -> PcmFormat {
        PcmFormat { sample_rate: 48_000, channels: 2 }
    }

    fn read(&mut self, buf: &mut [i16]) -> Result<usize, PortError> {
        if self.stopped {
            return Ok(0);
        }
        // Wait only when nothing is due. A sleep before every read would cap the tone at one buffer
        // per sleep, and a sleep that runs long (50 ms on a macOS runner) then falls behind the clock.
        let started = *self.started.get_or_insert_with(Instant::now);
        let due = |started: Instant| (started.elapsed().as_secs_f64() * 48_000.0) as u64;
        if due(started) <= self.sent {
            thread::sleep(Duration::from_millis(10));
        }
        let frames = (due(started).saturating_sub(self.sent) as usize).min(buf.len() / 2);
        for (i, frame) in buf[..frames * 2].chunks_mut(2).enumerate() {
            let t = (self.sent + i as u64) as f64 / 48_000.0;
            frame.fill(((t * 440.0 * std::f64::consts::TAU).sin() * 8000.0) as i16);
        }
        self.sent += frames as u64;
        // Never 0 while running: 0 means the end of the sound.
        if frames == 0 {
            buf[..2].fill(0);
            return Ok(2);
        }
        Ok(frames * 2)
    }

    fn stop(&mut self) {
        self.stopped = true;
    }
}

/// macOS hands over frames and system sound together; the sound goes through a named pipe.
#[cfg(unix)]
#[test]
fn raw_frames_and_pcm_sound_are_recorded_together_across_a_pause() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    // Long stretches, as below: a pause or stop that comes while the encoder is behind cuts what it
    // has not written yet, and a slow machine is a second behind.
    record_sound_across_a_pause(&media, dir.path(), &spec(VideoCodec::X264, 30), Duration::from_secs(3));
}

/// Dropped frames must not cost time: each stretch keeps its length, and the sound stays whole.
#[cfg(unix)]
#[test]
fn skipping_unchanged_frames_keeps_both_stretches_and_the_sound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let mut spec = spec(VideoCodec::X264, 30);
    spec.encode.skip_unchanged = true;
    spec.encode.keyframe_secs = 1;
    let lasted = record_sound_across_a_pause(&media, dir.path(), &spec, Duration::from_secs(3));
    assert_lasts(lasted, 6.0, 1.0);
}

/// FFmpeg takes about half a second to start on macOS. The recording must come out whole however
/// long the start takes.
#[cfg(unix)]
#[test]
fn sound_is_whole_when_ffmpeg_is_slow_to_start() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(paths) = find_ffmpeg("", dir.path()) else { return };
    let slow = dir.path().join("slow-ffmpeg");
    std::fs::write(&slow, format!("#!/bin/sh\nsleep 0.6\nexec '{}' \"$@\"\n", paths.ffmpeg.display())).expect("write the wrapper");
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).expect("make it executable");
    let media = FfmpegMedia::new(laqta_media::FfmpegPaths { ffmpeg: slow, ffprobe: paths.ffprobe }, dir.path().join("work"));
    // Long stretches: a stop that comes while the frames from the wait are still being written
    // cuts them, which is not what this test is about.
    record_sound_across_a_pause(&media, dir.path(), &spec(VideoCodec::X264, 30), Duration::from_secs(3));
}

/// Records two stretches of `stretch` with a pause between, and expects a file of both.
#[cfg(unix)]
fn record_sound_across_a_pause(media: &FfmpegMedia, dir: &Path, spec: &RecordSpec, stretch: Duration) -> f64 {
    let output = dir.join("sound.mp4");
    let input = RecordingInput {
        video: VideoSource::Frames(Box::new(PacedFrames::new(30, None))),
        audio: vec![AudioInput::Pcm(Box::new(Tone { started: None, sent: 0, stopped: false }))],
    };
    let mut recording = block_on(media.start(input, spec.clone(), output.clone())).expect("start");
    thread::sleep(stretch);
    block_on(recording.pause()).expect("pause");
    thread::sleep(Duration::from_millis(300));
    block_on(recording.resume()).expect("resume");
    thread::sleep(stretch);
    assert!(recording.is_alive());
    let started = Instant::now();
    block_on(recording.stop()).expect("stop");
    assert!(started.elapsed() < Duration::from_secs(4), "stop did not wait on the sound pipe");
    let info = probe(media, &output);
    assert!(info.audio_codec.is_some(), "the recording has a sound stream");
    // Which stream is short says where the time went, so a failure names both.
    let streams = Command::new(&media.paths().ffprobe)
        .args(["-v", "error", "-count_packets", "-show_entries", "stream=codec_type,start_time,duration,nb_read_packets", "-of", "compact"])
        .arg(&output)
        .output()
        .expect("run ffprobe");
    let streams = String::from_utf8_lossy(&streams.stdout).replace('\n', "; ");
    let expected = stretch.as_secs_f64() * 2.0;
    assert!((info.duration_secs - expected).abs() <= expected * 0.3, "expected {expected} +/- 30%, got {}: {streams}", info.duration_secs);
    assert!(!dir.join("work").read_dir().is_ok_and(|mut entries| entries.next().is_some()), "the session folder is gone");
    info.duration_secs
}

/// Silence that records when it was stopped.
#[cfg(unix)]
struct Silence(std::sync::Arc<std::sync::atomic::AtomicBool>);

#[cfg(unix)]
impl PcmSource for Silence {
    fn format(&self) -> PcmFormat {
        PcmFormat { sample_rate: 48_000, channels: 2 }
    }

    fn read(&mut self, buf: &mut [i16]) -> Result<usize, PortError> {
        thread::sleep(Duration::from_millis(10));
        buf.fill(0);
        Ok(buf.len())
    }

    fn stop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A recorder dropped before FFmpeg opened the sound pipe: the sound thread is still waiting in
/// `open`, and must be let go so the source is stopped. The "FFmpeg" here never opens the pipe.
#[cfg(unix)]
#[test]
fn dropping_the_recorder_stops_a_sound_source_whose_pipe_was_never_opened() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("ffmpeg");
    std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n").expect("write the stand-in");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("make it executable");
    let media = FfmpegMedia::new(laqta_media::FfmpegPaths { ffmpeg: script.clone(), ffprobe: script }, dir.path().join("work"));
    let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let input = RecordingInput {
        video: VideoSource::Frames(Box::new(PacedFrames::new(30, None))),
        audio: vec![AudioInput::Pcm(Box::new(Silence(stopped.clone())))],
    };
    let recording = block_on(media.start(input, spec(VideoCodec::X264, 30), dir.path().join("never.mp4"))).expect("start");
    thread::sleep(Duration::from_millis(300));
    drop(recording);
    assert!(stopped.load(std::sync::atomic::Ordering::SeqCst), "the sound source was stopped when the recorder was dropped");
}

#[test]
fn a_fast_source_is_paced_to_wall_time() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("fast.mp4");
    let source = TimedFrames::new(Duration::ZERO, Some(Duration::from_secs(2)));
    let recording = block_on(media.start(input(source), spec(VideoCodec::X264, 15), output.clone())).expect("start");
    thread::sleep(Duration::from_millis(2400));
    block_on(recording.stop()).expect("stop");
    assert_near(probe(&media, &output).duration_secs, 2.0, 0.3);
}

#[test]
fn a_slow_source_is_filled_to_wall_time() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("slow.mp4");
    let source = TimedFrames::new(Duration::from_millis(200), Some(Duration::from_secs(2)));
    let recording = block_on(media.start(input(source), spec(VideoCodec::X264, 15), output.clone())).expect("start");
    thread::sleep(Duration::from_millis(2400));
    block_on(recording.stop()).expect("stop");
    assert_near(probe(&media, &output).duration_secs, 2.0, 0.3);
}

#[test]
fn a_resumed_segment_does_not_fill_the_pause() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("resumed.mp4");
    let source = TimedFrames::new(Duration::ZERO, None);
    let mut recording = block_on(media.start(input(source), spec(VideoCodec::X264, 15), output.clone())).expect("start");
    thread::sleep(Duration::from_secs(1));
    block_on(recording.pause()).expect("pause");
    thread::sleep(Duration::from_millis(800));
    block_on(recording.resume()).expect("resume");
    thread::sleep(Duration::from_secs(1));
    block_on(recording.stop()).expect("stop");
    // Two running stretches of 1 s each, not the 0.8 s pause between them.
    assert_near(probe(&media, &output).duration_secs, 2.0, 0.4);
}

#[test]
fn pause_right_after_start_leaves_out_the_empty_segment() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("quick.mp4");
    let recording = block_on(media.start(input(PacedFrames::new(30, None)), spec(VideoCodec::X264, 30), output.clone())).expect("start");
    thread::sleep(Duration::from_millis(50));
    let mut recording = recording;
    block_on(recording.pause()).expect("pause");
    thread::sleep(Duration::from_millis(300));
    block_on(recording.resume()).expect("resume");
    thread::sleep(Duration::from_secs(1));
    block_on(recording.stop()).expect("stop joins the usable segments");
    // The first segment may be too short to hold a cluster. Either way about 1 s is kept.
    assert_near(probe(&media, &output).duration_secs, 1.0, 0.6);
}

#[test]
fn gif_is_converted_from_the_lossless_intermediate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("clip.gif");
    let recording = block_on(media.start(input(PacedFrames::new(15, Some(15))), spec(VideoCodec::Gif, 15), output.clone())).expect("start");
    thread::sleep(Duration::from_millis(1500));
    let path = block_on(recording.stop()).expect("stop");
    assert_eq!(path, output);
    let info = probe(&media, &output);
    assert_eq!(info.video_codec, "gif");
    assert_eq!((info.width, info.height), (64, 48));
    let head = std::fs::read(&output).expect("read gif");
    assert!(head.starts_with(b"GIF8"), "not a GIF");
}

/// The number of video packets in `path`, which for a GIF is its number of frames.
fn frame_count(media: &FfmpegMedia, path: &Path) -> u64 {
    let output = Command::new(&media.paths().ffprobe).args(argv::packet_count_args(path)).output().expect("run ffprobe");
    assert!(output.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().parse().expect("a packet count")
}

#[test]
fn a_120_frame_gif_keeps_its_frames_and_leaves_no_temporary_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("clip.gif");
    let mut gif = spec(VideoCodec::Gif, 30);
    gif.area = PhysRect { x: 0, y: 0, width: 320, height: 200 };
    let source = MovingFrames { fps: 30, left: 120, frame: 0 };
    let recording = block_on(media.start(input(source), gif, output.clone())).expect("start");
    // 120 frames at 30 fps take 4 s to feed; the source then ends and FFmpeg finishes.
    thread::sleep(Duration::from_millis(4600));
    let path = block_on(recording.stop()).expect("stop");
    assert_eq!(path, output);
    let info = probe(&media, &output);
    assert_eq!(info.video_codec, "gif");
    assert_eq!((info.width, info.height), (320, 200));
    // A frame that arrives late is written again for the period it missed, so a loaded machine can
    // add frames (a shared macOS runner added 19). None may be lost.
    let frames = frame_count(&media, &output);
    assert!((120..=150).contains(&frames), "expected 120 frames, got {frames}");
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .expect("list the output folder")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!names.iter().any(|name| name.ends_with(".part") || name.ends_with(".mkv")), "left over: {names:?}");
    let leftovers = std::fs::read_dir(dir.path().join("work")).map(|entries| entries.count()).unwrap_or(0);
    assert_eq!(leftovers, 0, "the session folder, with its palette, is removed");
}

#[test]
fn a_failed_gif_conversion_leaves_no_gif_and_keeps_the_intermediate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("clip.gif");
    // A directory where the temporary file belongs makes FFmpeg unable to write it.
    std::fs::create_dir(dir.path().join("clip.gif.part")).expect("block the temporary name");
    let recording = block_on(media.start(input(PacedFrames::new(15, Some(15))), spec(VideoCodec::Gif, 15), output.clone())).expect("start");
    thread::sleep(Duration::from_millis(1500));
    let error = block_on(recording.stop()).expect_err("the conversion fails");
    let kept = dir.path().join("clip.gif.mkv");
    assert!(error.to_string().contains(&kept.display().to_string()), "the error names the intermediate: {error}");
    assert!(!output.exists(), "no broken GIF is left");
    // The intermediate is a playable file, and the session folder (palette, logs) is gone.
    assert!(probe(&media, &kept).duration_secs > 0.5);
    let leftovers = std::fs::read_dir(dir.path().join("work")).map(|entries| entries.count()).unwrap_or(0);
    assert_eq!(leftovers, 0, "the session folder is removed");
}

#[test]
fn webp_and_apng_are_converted_through_a_temporary_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    for (codec, name, expected) in [(VideoCodec::WebP, "clip.webp", "webp"), (VideoCodec::Apng, "clip.png", "apng")] {
        if codec == VideoCodec::WebP && !has_encoder(dir.path(), "libwebp_anim") {
            eprintln!("skipping WebP: this ffmpeg has no libwebp_anim");
            continue;
        }
        let output = dir.path().join(name);
        let recording = block_on(media.start(input(PacedFrames::new(15, Some(15))), spec(codec, 15), output.clone())).expect("start");
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(block_on(recording.stop()).expect("stop"), output);
        // FFmpeg names the WebP codec `webp_anim`.
        let codec_name = probe(&media, &output).video_codec;
        assert!(codec_name.contains(expected), "{name}: {codec_name}");
        assert!(!dir.path().join(format!("{name}.part")).exists());
    }
}

/// C6: an x264 fit transcode of a 10 s clip lands at or under 110% of its target size.
#[test]
fn x264_fit_transcode_of_a_10_second_clip_lands_within_110_percent_of_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let source = dir.path().join("clip.mp4");
    let made = Command::new(&media.paths().ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=30:duration=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=10",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-b:v",
            "4000k",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ])
        .arg(&source)
        .status()
        .expect("run ffmpeg");
    assert!(made.success(), "making the clip failed");
    let target_bytes: u64 = 1_000_000;
    let audio_kbps = 96;
    // 1 MB over 10 s is 800 kbps in all; the audio takes its share.
    let video_kbps = (target_bytes * 8 / 10 / 1000) as u32 - audio_kbps;
    let fit = TranscodeSpec {
        codec: Some(VideoCodec::X264),
        fit: Some(FitPlan { video_kbps, audio_kbps, height: None }),
        ..TranscodeSpec::default()
    };
    let output = dir.path().join("fit.mp4");
    block_on(media.transcode(&source, &output, fit)).expect("fit transcode");
    let size = std::fs::metadata(&output).expect("the fitted file").len();
    assert!(size as f64 <= target_bytes as f64 * 1.1, "{size} bytes for a target of {target_bytes}");
}

/// Each hardware encoder that works here records a file of its own format, with every option it can meet. One
/// that does not work is skipped, so this proves VideoToolbox on a Mac and VA-API or NVENC on a PC.
#[test]
fn every_hardware_encoder_that_works_records() {
    use laqta_domain::record::{EncodeOptions, Quality, QualityLevel, VideoFormat};
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let options = [
        (Quality::Level(QualityLevel::Balanced), EncodeOptions::default()),
        (Quality::Bitrate(3000), EncodeOptions { max_height: 240, keyframe_secs: 1, skip_unchanged: true, ..EncodeOptions::default() }),
        (Quality::Level(QualityLevel::Best), EncodeOptions { sharp_text: true, ..EncodeOptions::default() }),
    ];
    for codec in VideoCodec::ALL.into_iter().filter(|codec| codec.vendor().is_some()) {
        for (quality, encode) in options {
            let mut spec = spec(codec, 30);
            (spec.area.width, spec.area.height) = (640, 360);
            (spec.quality, spec.encode) = (quality, encode);
            let Ok(picked) = block_on(media.pick_encoder(vec![codec], spec.clone())) else {
                eprintln!("skipped: {codec:?} with {quality:?} does not work here");
                continue;
            };
            assert_eq!(picked, codec);
            let output = dir.path().join(format!("{codec:?}-{}.mp4", encode.max_height));
            let frames = PacedFrames { size: (640, 360), fps: 30, left: Some(30), frame: 0, due: None };
            let recording = block_on(media.start(input(frames), spec, output.clone())).expect("start");
            thread::sleep(Duration::from_millis(1800));
            block_on(recording.stop()).unwrap_or_else(|err| panic!("{codec:?} {quality:?}: {err}"));
            let info = probe(&media, &output);
            let wanted = match codec.format() {
                Some(VideoFormat::Hevc) => "hevc",
                Some(VideoFormat::Av1) => "av1",
                _ => "h264",
            };
            assert_eq!(info.video_codec, wanted, "{codec:?}");
            assert_eq!(info.height, if encode.max_height == 0 { 360 } else { encode.max_height }, "{codec:?}");
            assert_lasts(info.duration_secs, 1.0, 0.6);
            eprintln!("recorded: {codec:?} with {quality:?}");
        }
    }
}

/// Every format a recording can have fits a size it can reach, and leaves no pass logs behind.
#[test]
fn every_software_format_fits_a_target() {
    for codec in [VideoCodec::X264, VideoCodec::X265, VideoCodec::Av1, VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Xvid] {
        let dir = tempfile::tempdir().expect("tempdir");
        let Some(media) = media(dir.path()) else { return };
        let folder = dir.path().join("with space");
        std::fs::create_dir(&folder).expect("folder");
        let source = folder.join(format!("clip.{}", codec.extension()));
        let made = Command::new(&media.paths().ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30:duration=5"])
            .args(["-f", "lavfi", "-i", "sine=duration=5", "-b:v", "6000k"])
            .arg(&source)
            .status()
            .expect("run ffmpeg");
        assert!(made.success(), "{codec:?}: making the clip failed");
        let fit = TranscodeSpec {
            codec: Some(codec),
            fit: Some(FitPlan { video_kbps: 900, audio_kbps: 64, height: Some(240) }),
            ..TranscodeSpec::default()
        };
        let output = folder.join(format!("fit.{}", codec.extension()));
        block_on(media.transcode(&source, &output, fit)).unwrap_or_else(|err| panic!("{codec:?}: {err}"));
        let info = probe(&media, &output);
        assert_eq!(info.height, 240, "{codec:?}");
        assert!(info.audio_codec.is_some(), "{codec:?} keeps its sound");
        let target = 964 * 125 * 5;
        // One pass lands wide on a clip this short; the session then tries a lower bitrate.
        let slack = if matches!(codec, VideoCodec::Av1 | VideoCodec::Xvid) { 16 } else { 12 };
        assert!(info.size_bytes < target * slack / 10, "{codec:?}: {} bytes for {target}", info.size_bytes);
        assert_eq!(std::fs::read_dir(&folder).expect("list").count(), 2, "{codec:?} left a pass log");
    }
}

#[test]
fn transcode_trims_and_a_thumbnail_is_one_frame() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let source = dir.path().join("source.mp4");
    let recording =
        block_on(media.start(input(PacedFrames::new(30, Some(60))), spec(VideoCodec::X264, 30), source.clone())).expect("start");
    thread::sleep(Duration::from_millis(2500));
    block_on(recording.stop()).expect("stop");
    assert_lasts(probe(&media, &source).duration_secs, 2.0, 0.5);

    let trimmed = dir.path().join("trimmed.mp4");
    let trim = TranscodeSpec { start_secs: Some(0.5), duration_secs: Some(1.0), ..TranscodeSpec::default() };
    block_on(media.transcode(&source, &trimmed, trim)).expect("trim");
    assert_near(probe(&media, &trimmed).duration_secs, 1.0, 0.4);

    let thumb = dir.path().join("thumb.png");
    let frame = TranscodeSpec { start_secs: Some(0.5), single_frame: true, ..TranscodeSpec::default() };
    block_on(media.transcode(&source, &thumb, frame)).expect("thumbnail");
    let info = probe(&media, &thumb);
    assert_eq!(info.video_codec, "png");
    assert_eq!((info.width, info.height), (64, 48));
}

#[test]
fn a_clip_with_odd_sides_is_converted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let source = dir.path().join("odd.gif");
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=s=321x241:d=1:r=5"])
        .arg(&source)
        .status()
        .expect("run ffmpeg");
    assert!(made.success());

    for (width, expected) in [(None, (320, 240)), (Some(153), (152, 114))] {
        let out = dir.path().join(format!("{width:?}.mp4"));
        let spec = TranscodeSpec { width, ..TranscodeSpec::default() };
        block_on(media.transcode(&source, &out, spec)).expect("convert");
        let info = probe(&media, &out);
        assert_eq!((info.width, info.height), expected, "{width:?}");
    }
}

#[test]
fn crash_survival_keeps_a_playable_partial_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("crashed.mp4");
    let recording =
        block_on(media.start_recorder(input(PacedFrames::new(30, None)), spec(VideoCodec::X264, 30), output.clone())).expect("start");
    thread::sleep(Duration::from_secs(2));
    let pid = recording.pid().expect("the segment has a process");
    // A hard kill, as a crash would be: SIGKILL on Unix, TerminateProcess on Windows.
    let killed = if cfg!(windows) {
        Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).status()
    } else {
        Command::new("kill").args(["-KILL", &pid.to_string()]).status()
    }
    .expect("run the kill tool");
    assert!(killed.success());
    thread::sleep(Duration::from_millis(500));

    let mut handle: Box<dyn RecordingHandle> = Box::new(recording);
    assert!(!handle.is_alive(), "the killed FFmpeg is reported as gone");
    let path = block_on(handle.stop()).expect("stop returns the partial file");
    assert_eq!(path, output);
    let info = probe(&media, &output);
    assert!(info.duration_secs > 0.5, "partial file has frames: {info:?}");
    assert_eq!((info.width, info.height), (64, 48));
}

#[test]
fn abort_deletes_everything() {
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(media) = media(dir.path()) else { return };
    let output = dir.path().join("aborted.mp4");
    let recording = block_on(media.start(input(PacedFrames::new(30, None)), spec(VideoCodec::X264, 30), output.clone())).expect("start");
    thread::sleep(Duration::from_millis(500));
    block_on(recording.abort()).expect("abort");
    assert!(!output.exists());
    let leftovers = std::fs::read_dir(dir.path().join("work")).map(|entries| entries.count()).unwrap_or(0);
    assert_eq!(leftovers, 0, "the session folder is removed");
}
