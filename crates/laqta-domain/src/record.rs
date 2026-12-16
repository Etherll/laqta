//! Recording as data: what to record and how to encode it (GLOSSARY: Record spec).

use crate::geometry::PhysRect;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum VideoCodec {
    #[default]
    X264,
    X265,
    Vp8,
    Vp9,
    Av1,
    Xvid,
    Nvenc,
    NvencHevc,
    Amf,
    Qsv,
    Vaapi,
    Gif,
    WebP,
    Apng,
    NvencAv1,
    AmfHevc,
    AmfAv1,
    QsvHevc,
    QsvAv1,
    VaapiHevc,
    VaapiAv1,
    VtH264,
    VtHevc,
}

/// What the video is encoded as, whoever encodes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VideoFormat {
    H264,
    Hevc,
    Av1,
    Vp9,
    Vp8,
    Xvid,
}

impl VideoFormat {
    pub const ALL: [VideoFormat; 6] =
        [VideoFormat::H264, VideoFormat::Hevc, VideoFormat::Av1, VideoFormat::Vp9, VideoFormat::Vp8, VideoFormat::Xvid];

    pub fn label(self) -> &'static str {
        match self {
            VideoFormat::H264 => "H.264",
            VideoFormat::Hevc => "H.265",
            VideoFormat::Av1 => "AV1",
            VideoFormat::Vp9 => "VP9",
            VideoFormat::Vp8 => "VP8",
            VideoFormat::Xvid => "Xvid",
        }
    }
}

/// The hardware encoder families, in the order automatic choice tries them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HwVendor {
    Nvenc,
    Amf,
    Qsv,
    Vaapi,
    VideoToolbox,
}

impl HwVendor {
    pub const ALL: [HwVendor; 5] = [HwVendor::Nvenc, HwVendor::Amf, HwVendor::Qsv, HwVendor::Vaapi, HwVendor::VideoToolbox];

    pub fn label(self) -> &'static str {
        match self {
            HwVendor::Nvenc => "NVIDIA",
            HwVendor::Amf => "AMD",
            HwVendor::Qsv => "Intel",
            HwVendor::Vaapi => "VA-API",
            HwVendor::VideoToolbox => "Apple",
        }
    }

    /// The operating systems this family's drivers exist on.
    pub fn available_on(self, os: Os) -> bool {
        match self {
            HwVendor::Nvenc | HwVendor::Amf | HwVendor::Qsv => matches!(os, Os::Windows | Os::Linux),
            HwVendor::Vaapi => os == Os::Linux,
            HwVendor::VideoToolbox => os == Os::MacOs,
        }
    }
}

impl VideoCodec {
    pub const ALL: [VideoCodec; 23] = [
        VideoCodec::X264,
        VideoCodec::X265,
        VideoCodec::Vp8,
        VideoCodec::Vp9,
        VideoCodec::Av1,
        VideoCodec::Xvid,
        VideoCodec::Nvenc,
        VideoCodec::NvencHevc,
        VideoCodec::Amf,
        VideoCodec::Qsv,
        VideoCodec::Vaapi,
        VideoCodec::NvencAv1,
        VideoCodec::AmfHevc,
        VideoCodec::AmfAv1,
        VideoCodec::QsvHevc,
        VideoCodec::QsvAv1,
        VideoCodec::VaapiHevc,
        VideoCodec::VaapiAv1,
        VideoCodec::VtH264,
        VideoCodec::VtHevc,
        VideoCodec::Gif,
        VideoCodec::WebP,
        VideoCodec::Apng,
    ];

    /// The container the finished file uses.
    pub fn extension(self) -> &'static str {
        match self {
            VideoCodec::Vp8 | VideoCodec::Vp9 => "webm",
            VideoCodec::Xvid => "avi",
            VideoCodec::Gif => "gif",
            VideoCodec::WebP => "webp",
            VideoCodec::Apng => "png",
            _ => "mp4",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::X264 => "H.264 (x264)",
            VideoCodec::X265 => "H.265 (x265)",
            VideoCodec::Vp8 => "VP8",
            VideoCodec::Vp9 => "VP9",
            VideoCodec::Av1 => "AV1 (SVT-AV1)",
            VideoCodec::Xvid => "Xvid",
            VideoCodec::Nvenc => "H.264 (NVIDIA NVENC)",
            VideoCodec::NvencHevc => "H.265 (NVIDIA NVENC)",
            VideoCodec::Amf => "H.264 (AMD AMF)",
            VideoCodec::Qsv => "H.264 (Intel Quick Sync)",
            VideoCodec::Vaapi => "H.264 (VA-API)",
            VideoCodec::NvencAv1 => "AV1 (NVIDIA NVENC)",
            VideoCodec::AmfHevc => "H.265 (AMD AMF)",
            VideoCodec::AmfAv1 => "AV1 (AMD AMF)",
            VideoCodec::QsvHevc => "H.265 (Intel Quick Sync)",
            VideoCodec::QsvAv1 => "AV1 (Intel Quick Sync)",
            VideoCodec::VaapiHevc => "H.265 (VA-API)",
            VideoCodec::VaapiAv1 => "AV1 (VA-API)",
            VideoCodec::VtH264 => "H.264 (Apple VideoToolbox)",
            VideoCodec::VtHevc => "H.265 (Apple VideoToolbox)",
            VideoCodec::Gif => "GIF",
            VideoCodec::WebP => "Animated WebP",
            VideoCodec::Apng => "Animated PNG",
        }
    }

    pub fn is_animation(self) -> bool {
        matches!(self, VideoCodec::Gif | VideoCodec::WebP | VideoCodec::Apng)
    }

    /// The format this encoder writes; `None` for an animation.
    pub fn format(self) -> Option<VideoFormat> {
        Some(self.parts()?.0)
    }

    /// The hardware family of this encoder; `None` for a software one.
    pub fn vendor(self) -> Option<HwVendor> {
        self.parts()?.1
    }

    /// The encoder for `format`, on `vendor`'s hardware or in software; `None` when there is none.
    pub fn with(format: VideoFormat, vendor: Option<HwVendor>) -> Option<VideoCodec> {
        Self::ALL.into_iter().find(|codec| codec.parts() == Some((format, vendor)))
    }

    /// The software encoder of the same format. An animation is its own.
    pub fn software(self) -> VideoCodec {
        self.format().and_then(|format| Self::with(format, None)).unwrap_or(self)
    }

    /// The hardware encoders a recording may try, best first: the one chosen, or with `auto` every one
    /// that writes this format. Empty for software and animations.
    pub fn encoder_candidates(self, auto: bool) -> Vec<VideoCodec> {
        match (self.format(), self.vendor()) {
            (Some(format), _) if auto => HwVendor::ALL.into_iter().filter_map(|vendor| Self::with(format, Some(vendor))).collect(),
            (_, Some(_)) => vec![self],
            _ => Vec::new(),
        }
    }

    fn parts(self) -> Option<(VideoFormat, Option<HwVendor>)> {
        use HwVendor as H;
        use VideoFormat as F;
        Some(match self {
            VideoCodec::X264 => (F::H264, None),
            VideoCodec::X265 => (F::Hevc, None),
            VideoCodec::Vp8 => (F::Vp8, None),
            VideoCodec::Vp9 => (F::Vp9, None),
            VideoCodec::Av1 => (F::Av1, None),
            VideoCodec::Xvid => (F::Xvid, None),
            VideoCodec::Nvenc => (F::H264, Some(H::Nvenc)),
            VideoCodec::NvencHevc => (F::Hevc, Some(H::Nvenc)),
            VideoCodec::NvencAv1 => (F::Av1, Some(H::Nvenc)),
            VideoCodec::Amf => (F::H264, Some(H::Amf)),
            VideoCodec::AmfHevc => (F::Hevc, Some(H::Amf)),
            VideoCodec::AmfAv1 => (F::Av1, Some(H::Amf)),
            VideoCodec::Qsv => (F::H264, Some(H::Qsv)),
            VideoCodec::QsvHevc => (F::Hevc, Some(H::Qsv)),
            VideoCodec::QsvAv1 => (F::Av1, Some(H::Qsv)),
            VideoCodec::Vaapi => (F::H264, Some(H::Vaapi)),
            VideoCodec::VaapiHevc => (F::Hevc, Some(H::Vaapi)),
            VideoCodec::VaapiAv1 => (F::Av1, Some(H::Vaapi)),
            VideoCodec::VtH264 => (F::H264, Some(H::VideoToolbox)),
            VideoCodec::VtHevc => (F::Hevc, Some(H::VideoToolbox)),
            VideoCodec::Gif | VideoCodec::WebP | VideoCodec::Apng => return None,
        })
    }

    /// The finished file's extension: the codec's own, or `mkv` when the user chose it over MP4.
    pub fn file_extension(self, container: Container) -> &'static str {
        match (self.extension(), container) {
            ("mp4", Container::Mkv) => "mkv",
            (own, _) => own,
        }
    }

    /// Whether `os` has this encoder: every software one, and the hardware families whose drivers it has.
    pub fn available_on(self, os: Os) -> bool {
        self.vendor().is_none_or(|vendor| vendor.available_on(os))
    }

    /// The codecs `os` has, in `ALL` order.
    pub fn available(os: Os) -> impl Iterator<Item = VideoCodec> {
        Self::ALL.into_iter().filter(move |codec| codec.available_on(os))
    }
}

/// The operating systems Laqta builds for. `main` passes the running one in; the core never detects it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Windows,
    Linux,
    MacOs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Quality {
    /// Constant rate factor (lower = better); used by x264/x265/VP9/AV1.
    Crf(u8),
    /// Target bitrate in kbit/s.
    Bitrate(u32),
    /// The same picture quality whatever the encoder: each one has its own number for it.
    Level(QualityLevel),
    #[default]
    Default,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum QualityLevel {
    /// Smallest file; small text may look soft.
    Small,
    #[default]
    Balanced,
    High,
    /// Hard to tell from the screen.
    Best,
}

/// How hard the encoder works to make the file small.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum Effort {
    Faster,
    #[default]
    Balanced,
    Smaller,
}

/// The file type of the formats that fit in more than one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum Container {
    #[default]
    Mp4,
    Mkv,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum GifDither {
    None,
    #[default]
    Bayer,
    FloydSteinberg,
}

/// How a recording is encoded, beyond its codec, frame rate and quality. An option the codec has no use
/// for is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EncodeOptions {
    /// Use whichever hardware encoder of the format works; the codec is then only the format.
    pub auto_hardware: bool,
    pub effort: Effort,
    /// A taller video is scaled down to this height (0 = no limit).
    pub max_height: u32,
    /// Leave out frames that show nothing new.
    pub skip_unchanged: bool,
    /// Seconds between keyframes (0 = the encoder's choice).
    pub keyframe_secs: u32,
    /// Keep full colour detail (4:4:4) where the encoder can.
    pub sharp_text: bool,
    pub container: Container,
    pub audio_kbps: u32,
    pub audio_mono: bool,
    pub gif_colors: u16,
    pub gif_dither: GifDither,
    pub webp_quality: u8,
    /// A finished video over this many megabytes is encoded again to fit (0 = off).
    pub target_size_mb: u32,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        EncodeOptions {
            auto_hardware: false,
            effort: Effort::Balanced,
            max_height: 0,
            skip_unchanged: false,
            keyframe_secs: 0,
            sharp_text: false,
            container: Container::Mp4,
            audio_kbps: 192,
            audio_mono: false,
            gif_colors: 256,
            gif_dither: GifDither::Bayer,
            webp_quality: 75,
            target_size_mb: 0,
        }
    }
}

impl EncodeOptions {
    /// The size a video of `width` x `height` is encoded at: both sides even, the aspect ratio kept.
    pub fn output_size(&self, width: u32, height: u32) -> (u32, u32) {
        if self.max_height == 0 || height <= self.max_height { (width, height) } else { scaled_to(width, height, self.max_height) }
    }
}

/// `width` x `height` scaled to `to` rows, both sides even.
fn scaled_to(width: u32, height: u32, to: u32) -> (u32, u32) {
    let to = (to & !1).max(2);
    let scaled = (u64::from(width) * u64::from(to) + u64::from(height)) / (2 * u64::from(height.max(1))) * 2;
    ((scaled as u32).max(2), to)
}

/// How to encode a finished recording again so that it fits a size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FitPlan {
    pub video_kbps: u32,
    pub audio_kbps: u32,
    /// The height to scale to; `None` keeps the recorded one.
    pub height: Option<u32>,
}

/// What a finished recording is, for `fit_plan`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recorded {
    pub duration_secs: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// The sound's bitrate in kbit/s; 0 for none.
    pub audio_kbps: u32,
}

/// The least video bitrate worth watching, in kbit/s.
const FIT_MIN_VIDEO_KBPS: u64 = 80;
/// The least sound bitrate, in kbit/s.
const FIT_MIN_AUDIO_KBPS: u64 = 32;
/// Part of the target left for the container.
const FIT_MARGIN: f64 = 0.95;
/// Below this many bits per pixel the picture gets smaller instead of blockier. A screen changes little
/// from frame to frame, so it needs far fewer than camera video.
const FIT_BITS_PER_PIXEL: f64 = 0.02;
const FIT_HEIGHTS: [u32; 4] = [1080, 720, 480, 360];

/// How to make `recorded` at most `target_bytes`; `None` when no bitrate worth watching fits.
pub fn fit_plan(target_bytes: u64, recorded: Recorded) -> Option<FitPlan> {
    if !(recorded.duration_secs.is_finite() && recorded.duration_secs > 0.0) || recorded.width == 0 || recorded.height == 0 {
        return None;
    }
    let total = (target_bytes as f64 * 8.0 / 1000.0 / recorded.duration_secs * FIT_MARGIN) as u64;
    let audio = match u64::from(recorded.audio_kbps) {
        0 => 0,
        wanted => (total * 15 / 100).clamp(FIT_MIN_AUDIO_KBPS, wanted.max(FIT_MIN_AUDIO_KBPS)),
    };
    let video = total.checked_sub(audio).filter(|video| *video >= FIT_MIN_VIDEO_KBPS)?;
    let fps = if recorded.fps.is_finite() && recorded.fps > 0.0 { recorded.fps } else { 30.0 };
    let enough = |(width, height): (u32, u32)| video as f64 * 1000.0 / (f64::from(width) * f64::from(height) * fps) >= FIT_BITS_PER_PIXEL;
    let height = if enough((recorded.width, recorded.height)) {
        None
    } else {
        let smaller = FIT_HEIGHTS.into_iter().filter(|height| *height < recorded.height);
        let fits = smaller.clone().find(|height| enough(scaled_to(recorded.width, recorded.height, *height)));
        fits.or_else(|| smaller.clone().next_back())
    };
    let kbps = |value: u64| u32::try_from(value).unwrap_or(u32::MAX);
    Some(FitPlan { video_kbps: kbps(video), audio_kbps: kbps(audio), height })
}

/// An audio device, as the platform lists it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    /// System sound (loopback/monitor) rather than a microphone.
    pub loopback: bool,
}

impl AudioDevice {
    /// The kind of sound it gives a recording.
    pub fn source(&self) -> AudioSource {
        if self.loopback { AudioSource::System } else { AudioSource::Microphone }
    }
}

/// Where a recording's sound comes from: what a mute while recording names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum AudioSource {
    Microphone,
    /// What the computer plays (a loopback or monitor device).
    System,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RecordingSettings {
    pub codec: VideoCodec,
    pub gif_codec: VideoCodec,
    pub fps: u32,
    pub gif_fps: u32,
    /// A GIF, WebP or APNG wider than this is scaled down to it (0 = no limit).
    pub gif_max_width: u32,
    pub quality: Quality,
    pub show_cursor: bool,
    pub record_system_audio: bool,
    pub microphone: Option<String>,
    pub countdown_secs: u32,
    /// Stop automatically after this many seconds (0 = off).
    pub fixed_duration_secs: u32,
    pub show_border: bool,
    /// No recording bar where it would be in the video: the area leaves no room for it, and the
    /// system cannot leave a window out of a recording.
    pub hide_bar_in_video: bool,
    /// Extra FFmpeg arguments added before the output (power users).
    pub custom_args: String,
    /// Path to FFmpeg; empty = PATH or the downloaded copy.
    pub ffmpeg_path: String,
    /// Turn the mouse highlighter on while recording.
    pub highlight_mouse: bool,
    /// The camera overlay.
    pub camera: CameraOverlay,
    /// FFmpeg or, on Windows, the native recorder.
    pub backend: RecorderBackend,
    pub encode: EncodeOptions,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RecorderBackend {
    #[default]
    Ffmpeg,
    /// Windows.Graphics.Capture + Media Foundation (Windows only; elsewhere FFmpeg is used).
    Native,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CameraShape {
    #[default]
    Circle,
    RoundedRectangle,
    Rectangle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

/// A camera picture over the recording.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CameraOverlay {
    pub enabled: bool,
    /// The OS device name (`/dev/video0`, a DirectShow name); empty = the first camera.
    pub device: String,
    pub shape: CameraShape,
    pub corner: Corner,
    /// Width as a percentage of the recording's width.
    pub size_percent: u8,
    /// Distance from the edges, in pixels.
    pub margin: u32,
}

impl Default for CameraOverlay {
    fn default() -> Self {
        CameraOverlay {
            enabled: false,
            device: String::new(),
            shape: CameraShape::Circle,
            corner: Corner::BottomRight,
            size_percent: 25,
            margin: 16,
        }
    }
}

impl Default for RecordingSettings {
    fn default() -> Self {
        RecordingSettings {
            codec: VideoCodec::X264,
            gif_codec: VideoCodec::Gif,
            fps: 30,
            gif_fps: 15,
            gif_max_width: 1280,
            quality: Quality::Level(QualityLevel::Balanced),
            show_cursor: true,
            record_system_audio: false,
            microphone: None,
            countdown_secs: 0,
            fixed_duration_secs: 0,
            show_border: true,
            hide_bar_in_video: false,
            custom_args: String::new(),
            ffmpeg_path: String::new(),
            highlight_mouse: false,
            camera: CameraOverlay::default(),
            backend: RecorderBackend::Ffmpeg,
            encode: EncodeOptions::default(),
        }
    }
}

/// One recording: the area and how to encode it.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordSpec {
    pub area: PhysRect,
    pub codec: VideoCodec,
    pub fps: u32,
    pub quality: Quality,
    pub show_cursor: bool,
    pub audio: Vec<AudioDevice>,
    pub custom_args: String,
    /// The camera picture over the recording; `None` = off.
    pub camera: Option<CameraOverlay>,
    /// A GIF, WebP or APNG wider than this is scaled down to it (0 = no limit).
    pub gif_max_width: u32,
    /// Which recorder the Recording session chose, from the effective task settings of this recording.
    pub backend: RecorderBackend,
    pub encode: EncodeOptions,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions() {
        assert_eq!(VideoCodec::Vp9.extension(), "webm");
        assert_eq!(VideoCodec::Gif.extension(), "gif");
        assert!(VideoCodec::Apng.is_animation());
        assert_eq!(VideoCodec::X265.file_extension(Container::Mkv), "mkv");
        assert_eq!(VideoCodec::Vp9.file_extension(Container::Mkv), "webm", "only an MP4 becomes an MKV");
    }

    #[test]
    fn gif_max_width_defaults_to_1280_and_round_trips() {
        assert_eq!(RecordingSettings::default().gif_max_width, 1280);
        let old: RecordingSettings = serde_json::from_str(r#"{"fps": 24}"#).expect("old settings still load");
        assert_eq!(old.gif_max_width, 1280, "a settings file from before the field gets the default");
        let unlimited = RecordingSettings { gif_max_width: 0, ..RecordingSettings::default() };
        let json = serde_json::to_string(&unlimited).expect("serialises");
        let back: RecordingSettings = serde_json::from_str(&json).expect("deserialises");
        assert_eq!(back.gif_max_width, 0);
        assert_eq!(back, unlimited);
    }

    #[test]
    fn each_os_has_its_own_hardware_encoders() {
        let vendors = |os| HwVendor::ALL.into_iter().filter(|v| v.available_on(os)).collect::<Vec<_>>();
        assert_eq!(vendors(Os::Windows), [HwVendor::Nvenc, HwVendor::Amf, HwVendor::Qsv]);
        assert_eq!(vendors(Os::Linux), [HwVendor::Nvenc, HwVendor::Amf, HwVendor::Qsv, HwVendor::Vaapi]);
        assert_eq!(vendors(Os::MacOs), [HwVendor::VideoToolbox]);
        for os in [Os::Windows, Os::Linux, Os::MacOs] {
            let codecs: Vec<_> = VideoCodec::available(os).collect();
            for codec in VideoCodec::ALL.into_iter().filter(|c| c.vendor().is_none()) {
                assert!(codecs.contains(&codec), "{codec:?} is software, so {os:?} has it");
            }
        }
        assert!(!VideoCodec::VaapiHevc.available_on(Os::Windows));
        assert!(!VideoCodec::NvencAv1.available_on(Os::MacOs));
        assert!(VideoCodec::VtHevc.available_on(Os::MacOs));
    }

    #[test]
    fn a_codec_is_its_format_and_its_hardware() {
        for codec in VideoCodec::ALL {
            match codec.format() {
                Some(format) => assert_eq!(VideoCodec::with(format, codec.vendor()), Some(codec)),
                None => assert!(codec.is_animation() && codec.vendor().is_none()),
            }
            if codec.vendor().is_some() {
                assert_eq!(codec.extension(), codec.software().extension(), "a fallback keeps the file name");
            }
        }
        assert_eq!(VideoCodec::with(VideoFormat::Vp8, Some(HwVendor::Nvenc)), None);
        assert_eq!(VideoCodec::VaapiAv1.software(), VideoCodec::Av1);
        assert_eq!(VideoCodec::Gif.software(), VideoCodec::Gif);
    }

    #[test]
    fn automatic_choice_tries_every_family_of_the_format() {
        use VideoCodec as C;
        assert_eq!(C::X265.encoder_candidates(true), [C::NvencHevc, C::AmfHevc, C::QsvHevc, C::VaapiHevc, C::VtHevc]);
        assert_eq!(C::Qsv.encoder_candidates(true), C::X264.encoder_candidates(true));
        assert_eq!(C::Qsv.encoder_candidates(false), [C::Qsv]);
        for none in [C::X264.encoder_candidates(false), C::Vp9.encoder_candidates(true), C::Gif.encoder_candidates(true)] {
            assert!(none.is_empty(), "{none:?}");
        }
    }

    #[test]
    fn older_settings_files_keep_their_values() {
        let old: RecordingSettings = serde_json::from_str(r#"{"codec":"Nvenc","quality":{"Crf":23},"fps":60}"#).expect("loads");
        assert_eq!((old.codec, old.quality, old.fps), (VideoCodec::Nvenc, Quality::Crf(23), 60));
        assert_eq!(old.encode, EncodeOptions::default());
        let part: EncodeOptions = serde_json::from_str(r#"{"max_height":720}"#).expect("loads");
        assert_eq!(part, EncodeOptions { max_height: 720, ..EncodeOptions::default() });
    }

    #[test]
    fn a_height_limit_only_shrinks() {
        let limit = EncodeOptions { max_height: 720, ..EncodeOptions::default() };
        assert_eq!(limit.output_size(1920, 1080), (1280, 720));
        assert_eq!(limit.output_size(640, 480), (640, 480));
        assert_eq!(limit.output_size(3440, 1440), (1720, 720));
        assert_eq!(EncodeOptions::default().output_size(3840, 2160), (3840, 2160));
        let (width, height) = EncodeOptions { max_height: 333, ..limit }.output_size(1001, 777);
        assert_eq!((width % 2, height % 2), (0, 0));
    }

    const CLIP: Recorded = Recorded { duration_secs: 60.0, width: 1920, height: 1080, fps: 30.0, audio_kbps: 192 };

    #[test]
    fn a_fit_stays_under_the_target() {
        for mb in [2u64, 10, 25, 100] {
            for duration_secs in [5.0, 60.0, 130.0] {
                let Some(plan) = fit_plan(mb * 1_000_000, Recorded { duration_secs, ..CLIP }) else { continue };
                let bytes = f64::from(plan.video_kbps + plan.audio_kbps) * 125.0 * duration_secs;
                assert!(bytes <= mb as f64 * 1_000_000.0 * FIT_MARGIN + 1.0, "{mb} MB, {duration_secs} s: {plan:?}");
                assert!(plan.audio_kbps <= 192);
            }
        }
    }

    #[test]
    fn a_tight_fit_gets_a_smaller_picture_and_an_impossible_one_is_refused() {
        assert_eq!(fit_plan(100_000_000, CLIP).expect("roomy").height, None);
        let tight = fit_plan(3_000_000, CLIP).expect("tight");
        assert_eq!(tight.height, Some(480), "{tight:?}");
        assert_eq!(fit_plan(1_000_000, Recorded { height: 300, width: 400, ..CLIP }).expect("small").height, None);
        assert_eq!(fit_plan(1_000_000, Recorded { duration_secs: 3600.0, ..CLIP }), None);
        assert_eq!(fit_plan(10_000_000, Recorded { duration_secs: 0.0, ..CLIP }), None);
        assert_eq!(fit_plan(10_000_000, Recorded { duration_secs: f64::NAN, ..CLIP }), None);
        assert_eq!(fit_plan(10_000_000, Recorded { audio_kbps: 0, ..CLIP }).expect("silent").audio_kbps, 0);
    }
}
