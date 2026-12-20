//! Recording (ADR 016): the platform's `ScreenStream` and the `Media` encoder port.

use std::path::{Path, PathBuf};

use laqta_domain::Bitmap;
use laqta_domain::geometry::PhysRect;
use laqta_domain::record::{AudioDevice, AudioSource, FitPlan, Quality, RecordSpec, VideoCodec};

use crate::{BoxFuture, PortError};

/// What a platform adapter knows about a screen, for an encoder that captures it itself.
/// Only platform adapters build it and only `laqta-media` reads it (ADR 016).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsScreenRef(OsScreen);

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OsScreen {
    /// A DXGI output: the adapter (enumeration index) that owns it and its index on that adapter,
    /// and the area to capture relative to the output's top-left corner. `unrotated` is set when DXGI
    /// turns the output: the same area in the picture before the turn.
    Windows {
        adapter_index: u32,
        output_index: u32,
        offset_x: i32,
        offset_y: i32,
        width: u32,
        height: u32,
        desktop_x: i32,
        desktop_y: i32,
        unrotated: Option<Unrotated>,
    },
    /// An X11 display (`:0`) and the area in root-window pixels.
    X11 { display: String, x: i32, y: i32, width: u32, height: u32 },
}

/// The clockwise turn DXGI applies to a rotated output: `DXGI_MODE_ROTATION_ROTATE90`, `ROTATE180` and
/// `ROTATE270`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Quarter,
    Half,
    ThreeQuarters,
}

/// A rotated output's area in the picture before the turn: the offset and size as the picture holds them.
/// `turn` is the turn that shows that picture the way the output does.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unrotated {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub turn: Turn,
}

impl OsScreenRef {
    #[doc(hidden)]
    pub fn new(screen: OsScreen) -> Self {
        OsScreenRef(screen)
    }
    #[doc(hidden)]
    pub fn screen(&self) -> &OsScreen {
        &self.0
    }
}

/// Frames Laqta pumps to the encoder (Wayland PipeWire, Windows WGC). Blocking calls; run them
/// off the async worker. Frames arrive at the platform's rate, which may be faster or slower than
/// `fps()`; the consumer paces them to wall time.
pub trait FrameSource: Send {
    fn size(&self) -> (u32, u32);
    fn fps(&self) -> u32;
    /// The next frame (BGRA or RGBA, exactly `size()`), or `None` once the source ended.
    fn next_frame(&mut self) -> Result<Option<Bitmap>, PortError>;
    fn stop(&mut self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Interleaved 16-bit PCM captured by the platform (Windows system audio).
pub trait PcmSource: Send {
    fn format(&self) -> PcmFormat;
    /// Fills `buf` and returns the samples written; 0 means the source ended.
    fn read(&mut self, buf: &mut [i16]) -> Result<usize, PortError>;
    /// Drops the samples captured but not read yet. Resume calls it, so audio from before a pause is
    /// not recorded after it. Sources that buffer nothing keep the default.
    fn discard_pending(&mut self) {}
    fn stop(&mut self);
}

pub enum VideoSource {
    Target(OsScreenRef),
    Frames(Box<dyn FrameSource>),
}

pub enum AudioInput {
    Device(AudioDevice),
    /// Sound Laqta captures itself. Every such source is system sound (`AudioSource::System`).
    Pcm(Box<dyn PcmSource>),
}

impl std::fmt::Debug for VideoSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VideoSource::Target(t) => f.debug_tuple("Target").field(t).finish(),
            VideoSource::Frames(s) => f.debug_tuple("Frames").field(&s.size()).finish(),
        }
    }
}

impl std::fmt::Debug for AudioInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AudioInput::Device(d) => f.debug_tuple("Device").field(d).finish(),
            AudioInput::Pcm(p) => f.debug_tuple("Pcm").field(&p.format()).finish(),
        }
    }
}

pub struct RecordingInput {
    pub video: VideoSource,
    pub audio: Vec<AudioInput>,
}

impl std::fmt::Debug for RecordingInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingInput").field("video", &self.video).field("audio", &self.audio).finish()
    }
}

pub trait ScreenStream: Send + Sync {
    /// Opens a source for `area` (physical desktop pixels) with the requested audio.
    fn open(&self, area: PhysRect, show_cursor: bool, fps: u32, audio: &[AudioDevice]) -> BoxFuture<'_, Result<RecordingInput, PortError>>;
    /// Whether an HDR screen is recorded in normal colours (see `CaptureRequest::hdr_tonemap`). On by
    /// default; set before each `open`. Only Linux acts on it.
    fn set_hdr_tonemap(&self, on: bool) {
        let _ = on;
    }
    /// Microphones and loopback (system sound) devices.
    fn audio_devices(&self) -> BoxFuture<'_, Result<Vec<AudioDevice>, PortError>>;
    /// Camera names, the system's first camera first. `Unsupported` where the recorder opens the
    /// first camera itself when no name is set.
    fn camera_devices(&self) -> BoxFuture<'_, Result<Vec<String>, PortError>> {
        Box::pin(async { Err(PortError::Unsupported("the recorder picks the first camera".into())) })
    }
}

/// A recording in progress.
pub trait RecordingHandle: Send {
    fn pause(&mut self) -> BoxFuture<'_, Result<(), PortError>>;
    fn resume(&mut self) -> BoxFuture<'_, Result<(), PortError>>;
    /// Finishes and returns the output file.
    fn stop(self: Box<Self>) -> BoxFuture<'static, Result<PathBuf, PortError>>;
    /// Stops and deletes everything.
    fn abort(self: Box<Self>) -> BoxFuture<'static, Result<(), PortError>>;
    /// False once the encoder exited on its own (crash or error).
    fn is_alive(&mut self) -> bool;
    /// Why the recording stopped on its own, once `is_alive` is false and the handle knows: the
    /// picture or sound source's error, such as the screen share ending.
    fn failure(&mut self) -> Option<String> {
        None
    }
    /// The sound sources this recording takes and can mute while it runs. None where it records no
    /// sound or its encoder cannot mute.
    fn audio_sources(&self) -> Vec<AudioSource> {
        Vec::new()
    }
    /// Mutes or unmutes `source` from now on: a muted stretch is silence. A recorder that must restart its encoder
    /// for it loses the moment of the restart, as a pause and a resume would. It may be called while paused, and then
    /// applies from the resume.
    fn set_muted(&mut self, _source: AudioSource, _muted: bool) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Err(PortError::Unsupported("this recorder cannot mute while it records".into())) })
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct MediaInfo {
    pub duration_secs: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub size_bytes: u64,
}

/// A file-to-file conversion (video converter, trimmer, GIF maker, thumbnailer).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct TranscodeSpec {
    pub codec: Option<VideoCodec>,
    pub quality: Quality,
    pub fps: Option<u32>,
    pub start_secs: Option<f64>,
    pub duration_secs: Option<f64>,
    /// Scale to this width (height keeps the aspect ratio).
    pub width: Option<u32>,
    /// Extract one frame (thumbnail) at `start_secs` instead of converting.
    pub single_frame: bool,
    pub extra_args: String,
    /// Mix the sound down to one channel.
    pub audio_mono: bool,
    /// Encode to this plan's bitrates and height instead of `quality` and `width`.
    pub fit: Option<FitPlan>,
}

pub trait Media: Send + Sync {
    /// Gets what a recording with `spec` needs before `start`: an encoder that is not on this computer is asked for and
    /// downloaded here, never in `start`. The Recording session calls it before it shows anything on screen, so
    /// `spec.area` is not set yet and the audio devices and the camera may have no names. It can take minutes;
    /// dropping the future cancels it.
    fn prepare(&self, spec: RecordSpec) -> BoxFuture<'_, Result<(), PortError>>;
    /// Starts recording. It is not dropped midway, so it never waits for the user or the network.
    fn start(&self, input: RecordingInput, spec: RecordSpec, output: PathBuf)
    -> BoxFuture<'_, Result<Box<dyn RecordingHandle>, PortError>>;
    fn transcode(&self, input: &Path, output: &Path, spec: TranscodeSpec) -> BoxFuture<'_, Result<(), PortError>>;
    fn probe(&self, input: &Path) -> BoxFuture<'_, Result<MediaInfo, PortError>>;
    /// The first of `candidates` that this machine can record `spec` with. A recorder with an encoder of its own takes
    /// none of them and answers `spec.codec`. `Unsupported` when none can; any other error means it could not be
    /// found out.
    fn pick_encoder(&self, _candidates: Vec<VideoCodec>, _spec: RecordSpec) -> BoxFuture<'_, Result<VideoCodec, PortError>> {
        Box::pin(async { Err(PortError::Unsupported("this recorder has no encoders to choose from".into())) })
    }
}

/// The processes of this machine, as the recovery of a recording whose Laqta is gone needs them: an FFmpeg that
/// outlived its Laqta still writes its file. A platform that can't list or stop processes says `Unsupported`.
pub trait Processes: Send + Sync {
    /// Whether a process runs under `pid`. Where that can't be told, it is taken to run.
    fn alive(&self, pid: u32) -> bool;
    /// Every process this user may read, with its program and arguments.
    fn running(&self) -> Result<Vec<(u32, Vec<std::ffi::OsString>)>, crate::PortError>;
    /// Sends `pid` the interrupt Ctrl+C sends, which lets it finish its file.
    fn interrupt(&self, pid: u32) -> Result<(), crate::PortError>;
}
