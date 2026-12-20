//! FFmpeg argument lists (ARCHITECTURE §6). They are built as data and passed to `Command`
//! without a shell. Every function here is pure, so `process` and `media` only run what it returns.

use std::path::Path;

use laqta_domain::record::{
    AudioSource, Effort, EncodeOptions, GifDither, HwVendor, Quality, QualityLevel, RecordSpec, VideoCodec, VideoFormat,
};
use laqta_ports::recording::{OsScreen, TranscodeSpec, Turn};

/// Every run starts with these: overwrite the output, and print only errors.
const COMMON: [&str; 5] = ["-y", "-hide_banner", "-loglevel", "error", "-nostats"];
/// Segments are Matroska, which survives a crash. The final remux writes the chosen container.
const SEGMENT_FORMAT: &str = "matroska";
/// Clusters close every 500 ms, and packets are flushed as they are written. A segment killed
/// midway then keeps everything up to its last closed cluster. Without this the file is only a
/// header (checked with ffmpeg 9.0.2 on a SIGKILL after 2 s).
const CLUSTER_MS: &str = "500";
/// The VAAPI render node used when none is configured.
pub(crate) const VAAPI_DEVICE: &str = "/dev/dri/renderD128";
/// VP8 and VP9 without a set quality use this CRF.
const VPX_DEFAULT_CRF: u8 = 30;
/// VP8 has no pure constant quality: its CRF is a floor under this bitrate. With `-b:v 0`, which VP9
/// wants, VP8 starves the picture (luma SSIM 0.95, checked with ffmpeg 9.1).
const VP8_CEILING: &str = "20M";
/// Colour tags written on the video stream of the encoders `bt709` names. Screen frames are Rec. 709
/// (sRGB primaries), but FFmpeg leaves them unset, so players guess from the frame size and some
/// pick BT.601, which shifts colours.
const BT709_TAGS: [&str; 6] = ["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"];
/// Converts RGB frames to YUV with the BT.709 matrix and limited range, which is what `BT709_TAGS`
/// say. Without it FFmpeg's own RGB to YUV conversion before the encoder uses BT.601, so a file
/// tagged BT.709 would decode with shifted colours. It is always followed by the pixel format.
const BT709_SCALE: &str = "scale=out_color_matrix=bt709:out_range=tv";
/// Stamps the converted frames as BT.709 limited range. The FFmpeg command line writes the colour
/// primaries and transfer of a stream from the frames, not from `BT709_TAGS`, so without this only
/// the matrix tag reaches the file (checked with ffmpeg 9.0.2). It follows the pixel format.
const BT709_STAMP: &str = "setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv";

/// The OS whose audio devices the argument lists address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Windows,
    Linux,
    MacOs,
}

impl Host {
    /// The host this build runs on.
    pub fn current() -> Host {
        if cfg!(windows) {
            Host::Windows
        } else if cfg!(target_os = "macos") {
            Host::MacOs
        } else {
            Host::Linux
        }
    }

    pub fn os(self) -> laqta_domain::record::Os {
        match self {
            Host::Windows => laqta_domain::record::Os::Windows,
            Host::Linux => laqta_domain::record::Os::Linux,
            Host::MacOs => laqta_domain::record::Os::MacOs,
        }
    }
}

/// How Windows captures a `Target`. `ddagrab` is the default. `gdigrab` is the fallback
/// when `ddagrab` fails at start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowsCapture {
    Ddagrab,
    Gdigrab,
}

/// The video input, as the process layer describes it.
#[derive(Clone, Debug, PartialEq)]
pub enum VideoInputDesc {
    /// The OS captures the area itself: `ddagrab` or `gdigrab` on Windows, `x11grab` on X11.
    Target(OsScreen),
    /// BGRA frames on stdin, at `width` x `height`.
    RawFrames { width: u32, height: u32, fps: u32 },
}

/// An audio input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioInputDesc {
    /// An OS device: `dshow` by its name on Windows, `pulse` by its id on Linux.
    Device { id: String, name: String, loopback: bool },
    /// Interleaved s16le PCM from `pipe`. `-` means stdin.
    Pcm { rate: u32, channels: u16, pipe: String },
}

/// The recording command for one segment, for the host this build runs on. Windows captures with
/// `ddagrab`. Use `record_args_on` to pick the `gdigrab` fallback, another host, or another VA-API node.
pub fn record_args(spec: &RecordSpec, video: &VideoInputDesc, audio: &[AudioInputDesc], output: &Path) -> Vec<String> {
    record_args_on(Host::current(), WindowsCapture::Ddagrab, VAAPI_DEVICE, spec, video, audio, output)
}

/// The recording command for `host`, with the given Windows capture tool and VA-API render node. A stdin
/// input (raw frames or PCM) ends with EOF, so `-shortest` is added, and `amix` ends with the shortest
/// input. At most one input may use stdin.
pub fn record_args_on(
    host: Host,
    capture: WindowsCapture,
    vaapi: &str,
    spec: &RecordSpec,
    video: &VideoInputDesc,
    audio: &[AudioInputDesc],
    output: &Path,
) -> Vec<String> {
    record_args_muted(host, capture, vaapi, spec, video, audio, output, &[])
}

/// `record_args_on` with the `muted` sources silenced. A muted device stays an input, through `volume=0`, so
/// every segment has the same sound stream and the segments still join. PCM is silenced before FFmpeg gets it.
#[allow(clippy::too_many_arguments)]
pub fn record_args_muted(
    host: Host,
    capture: WindowsCapture,
    vaapi: &str,
    spec: &RecordSpec,
    video: &VideoInputDesc,
    audio: &[AudioInputDesc],
    output: &Path,
    muted: &[AudioSource],
) -> Vec<String> {
    let codec = spec.codec;
    // GIF, WebP and APNG carry no sound.
    let audio: &[AudioInputDesc] = if codec.is_animation() { &[] } else { audio };
    let stdin_fed = stdin_fed(video, audio);
    let mut a = Argv::default();
    a.flag(&COMMON);
    device_options(&mut a, codec, video, capture, vaapi);
    video_input(&mut a, spec, video, capture);
    for input in audio {
        audio_input(&mut a, host, input);
    }
    let skip = skips_unchanged(spec, video, audio);
    // Input 0 is the screen, unless the graph makes it.
    let screen = screen_source(spec, video, capture);
    let first_audio = usize::from(screen.is_none());
    let camera = spec.camera.as_ref().filter(|c| c.enabled && camera_device(host, c).is_some());
    if let Some(cam) = camera {
        camera_input(&mut a, host, cam);
        let index = first_audio + audio.len();
        let screen = screen.map_or_else(|| "[0:v]".to_owned(), |source| format!("{source},"));
        a.flag(&["-filter_complex"]).push(camera_graph(spec, cam, &screen, index, video, capture, skip));
        a.flag(&["-map", "[vout]"]);
    } else if let Some(source) = screen {
        let filters = screen_filters(spec, video, capture, skip).join(",");
        a.flag(&["-filter_complex"]).push(format!("{source},{filters}[vout]")).flag(&["-map", "[vout]"]);
    } else {
        let filters = screen_filters(spec, video, capture, skip);
        if !filters.is_empty() {
            a.opt("-vf", filters.join(","));
        }
        a.flag(&["-map", "0:v"]);
    }
    map_audio(&mut a, first_audio, audio, stdin_fed, muted);
    encoder(&mut a, codec, spec.quality, &spec.encode, gop_frames(spec));
    if !audio.is_empty() {
        audio_encoder(&mut a, codec, spec.encode.audio_kbps, spec.encode.audio_mono);
    }
    if skip {
        // Dropped frames leave gaps in time, so the frame rate of the file varies.
        a.flag(&["-fps_mode", "vfr"]);
        // `-g` counts frames, and fewer frames are left.
        if spec.encode.keyframe_secs > 0 {
            a.opt("-force_key_frames", format!("expr:gte(t,n_forced*{})", spec.encode.keyframe_secs));
            // These make plain I-frames of forced keyframes otherwise, which no player can seek to.
            match codec.vendor() {
                Some(HwVendor::Nvenc) => a.flag(&["-forced-idr", "1"]),
                Some(HwVendor::Amf | HwVendor::Qsv) => a.flag(&["-forced_idr", "1"]),
                _ => &mut a,
            };
        }
    }
    // With skipped frames the recording ends without it (see `skips_unchanged`).
    if stdin_fed && !audio.is_empty() && !skip {
        a.flag(&["-shortest"]);
        // PCM on a pipe of its own arrives in real time beside the frames. `-shortest` holds
        // output back (10 s by default) while the video encoder is behind, and FFmpeg then stops
        // reading the sound, which is lost when the segment ends. A short hold keeps both moving.
        if audio.iter().any(|input| matches!(input, AudioInputDesc::Pcm { pipe, .. } if pipe != "-")) {
            a.flag(&["-shortest_buf_duration", "0.5"]);
        }
    }
    for arg in split_args(&spec.custom_args) {
        a.push(arg);
    }
    a.flag(&["-f", SEGMENT_FORMAT, "-flush_packets", "1", "-cluster_time_limit", CLUSTER_MS]);
    a.push(output.to_string_lossy().into_owned());
    a.finish()
}

/// The command that converts a finished file: a transcode, a trim, a scale, or a single thumbnail
/// frame. With no codec named, the output's extension picks one (see `codec_for_extension`). A
/// transcode with `fit` runs at the fitted bitrate, height and audio rate.
pub fn transcode_args(spec: &TranscodeSpec, input: &Path, output: &Path) -> Vec<String> {
    transcode_run(spec, input, output, None)
}

/// One run of a two-pass transcode (see `two_pass`). Pass 1 writes its analysis to the pass log `log`, a
/// bare file name in the working directory (x265 splits its parameters at the colon of a Windows path),
/// and no output. Pass 2 reads the log and writes `output`. Both take the same settings, and the caller
/// removes the log afterwards.
pub fn transcode_pass_args(spec: &TranscodeSpec, input: &Path, output: &Path, log: &str, pass: u8) -> Vec<String> {
    transcode_run(spec, input, output, Some((pass, log)))
}

/// Whether a transcode that fits a size runs two passes with this codec. The others run one pass at the fitted bitrate.
pub fn two_pass(codec: VideoCodec) -> bool {
    matches!(codec, VideoCodec::X264 | VideoCodec::X265 | VideoCodec::Vp8 | VideoCodec::Vp9)
}

fn transcode_run(spec: &TranscodeSpec, input: &Path, output: &Path, pass: Option<(u8, &str)>) -> Vec<String> {
    let codec = transcode_codec(spec, output);
    let first_pass = matches!(pass, Some((1, _)));
    let mut a = Argv::default();
    a.flag(&COMMON);
    if codec.vendor() == Some(HwVendor::Vaapi) {
        a.flag(&["-vaapi_device", VAAPI_DEVICE]);
    }
    if let Some(start) = spec.start_secs {
        a.opt("-ss", seconds(start));
    }
    a.flag(&["-i"]).push(input.to_string_lossy().into_owned());
    if spec.single_frame {
        if let Some(width) = spec.width {
            a.opt("-vf", scale(width));
        }
        a.flag(&["-frames:v", "1", "-q:v", "2", "-an"]);
    } else if codec.is_animation() {
        animation_transcode(&mut a, codec, spec);
    } else {
        // A file from elsewhere keeps its own colour description: no BT.709 conversion or tags, which
        // are for Laqta's own RGB screen frames.
        let mut filters: Vec<String> = spec.width.map(scale).into_iter().collect();
        if let Some(height) = spec.fit.as_ref().and_then(|fit| fit.height) {
            filters.push(format!("scale=-2:{height}:flags=lanczos"));
        }
        // Half-size colour needs even sides: a clip from elsewhere, or a typed width, can be odd.
        let scaled_even = spec.width.is_some_and(|width| width % 2 == 0) || spec.fit.as_ref().is_some_and(|fit| fit.height.is_some());
        if !scaled_even {
            filters.push("crop=trunc(iw/2)*2:trunc(ih/2)*2".to_owned());
        }
        filters.extend(pixel_filters(codec).into_iter().map(String::from));
        if !filters.is_empty() {
            a.opt("-vf", filters.join(","));
        }
        // A fit transcode runs at the fitted bitrate; otherwise at the spec's quality.
        let quality = spec.fit.as_ref().map_or(spec.quality, |fit| Quality::Bitrate(fit.video_kbps));
        // A fit is made once and nothing waits on a frame, so the encoder takes its time.
        let effort = if spec.fit.is_some() { Effort::Smaller } else { Effort::Balanced };
        video_encoder(&mut a, codec, quality, &EncodeOptions { effort, ..EncodeOptions::default() }, 0);
        match pass {
            // libx265 reads no `-pass`.
            Some((pass, log)) if codec == VideoCodec::X265 => {
                a.opt("-x265-params", format!("pass={pass}:stats={log}"));
            }
            Some((pass, log)) => {
                a.opt("-pass", pass).opt("-passlogfile", log);
            }
            None => {}
        }
        if spec.fit.is_some() && matches!(codec, VideoCodec::Vp8 | VideoCodec::Vp9) {
            // The last one counts: libvpx refuses a second pass in real time.
            a.flag(&["-deadline", "good"]);
        }
        if !first_pass {
            mp4_flags(&mut a, codec, output);
        }
        if first_pass {
            a.flag(&["-an"]);
        } else {
            let audio_kbps = spec.fit.as_ref().map_or(EncodeOptions::default().audio_kbps, |fit| fit.audio_kbps);
            audio_encoder(&mut a, codec, audio_kbps, spec.audio_mono);
        }
        if let Some(fps) = spec.fps {
            a.opt("-r", fps);
        }
    }
    if let Some(duration) = spec.duration_secs.filter(|_| !spec.single_frame) {
        a.opt("-t", seconds(duration));
    }
    if first_pass {
        // The analysis run writes no file, and leaves out the extra arguments, which are for the output.
        a.flag(&["-f", "null", "-"]);
        return a.finish();
    }
    for arg in split_args(&spec.extra_args) {
        a.push(arg);
    }
    a.push(output.to_string_lossy().into_owned());
    a.finish()
}

/// The codec a transcode to `output` encodes with: the one `spec` names, or else the one its extension
/// needs (see `codec_for_extension`).
pub fn transcode_codec(spec: &TranscodeSpec, output: &Path) -> VideoCodec {
    spec.codec.unwrap_or_else(|| codec_for_extension(output))
}

/// The codec for a transcode that names none: a `.gif`, `.webm`, `.webp` or `.apng` output must stay in its container's
/// codec, or FFmpeg's muxer refuses it. Any other file gets H.264.
fn codec_for_extension(output: &Path) -> VideoCodec {
    match output.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("gif") => VideoCodec::Gif,
        Some(ext) if ext.eq_ignore_ascii_case("webm") => VideoCodec::Vp9,
        Some(ext) if ext.eq_ignore_ascii_case("webp") => VideoCodec::WebP,
        Some(ext) if ext.eq_ignore_ascii_case("apng") => VideoCodec::Apng,
        _ => VideoCodec::X264,
    }
}

/// A transcode to GIF is two runs, like a recording's: this one writes the clip's palette (same
/// start, length, scale and rate as the second run), `transcode_gif_args` then maps through it.
pub fn transcode_palette_args(spec: &TranscodeSpec, input: &Path, palette: &Path) -> Vec<String> {
    let mut a = Argv::default();
    a.flag(&COMMON);
    if let Some(start) = spec.start_secs {
        a.opt("-ss", seconds(start));
    }
    // Before the input: after it, the length cuts the output, and the palette takes in the rest of the clip.
    if let Some(duration) = spec.duration_secs {
        a.opt("-t", seconds(duration));
    }
    a.flag(&["-i"]).push(input.to_string_lossy().into_owned());
    a.opt("-vf", format!("{},palettegen=stats_mode=diff", gif_prefilter(spec)));
    a.flag(&["-update", "1"]).push(palette.to_string_lossy().into_owned());
    a.finish()
}

/// The second run of a transcode to GIF, through the palette from `transcode_palette_args`.
pub fn transcode_gif_args(spec: &TranscodeSpec, input: &Path, palette: &Path, output: &Path) -> Vec<String> {
    let mut a = Argv::default();
    a.flag(&COMMON);
    if let Some(start) = spec.start_secs {
        a.opt("-ss", seconds(start));
    }
    a.flag(&["-i"]).push(input.to_string_lossy().into_owned());
    a.flag(&["-i"]).push(palette.to_string_lossy().into_owned());
    a.opt("-filter_complex", format!("[0:v]{}[x];[x][1:v]paletteuse=dither=bayer:bayer_scale=5", gif_prefilter(spec)));
    a.flag(&["-an"]);
    if let Some(duration) = spec.duration_secs {
        a.opt("-t", seconds(duration));
    }
    for arg in split_args(&spec.extra_args) {
        a.push(arg);
    }
    a.push(output.to_string_lossy().into_owned());
    a.finish()
}

fn gif_prefilter(spec: &TranscodeSpec) -> String {
    let scale_part = spec.width.map(|w| format!("{},", gif_fit(w))).unwrap_or_default();
    format!("{scale_part}fps={}", spec.fps.unwrap_or(15))
}

/// Converts a lossless intermediate to a WebP or APNG animation in one run. Any other codec falls
/// back to APNG. Both stream: their memory stays flat with the clip's length. A GIF is two runs
/// instead (`palette_args`, then `paletteuse_args`). The container is named, so `output` may carry
/// any extension (the recorder writes to a `.part` name first). `gif_max_width` scales the animation
/// (see `gif_scale_width`), and `webp_quality` sets a WebP's quality.
pub fn animation_args(spec: &RecordSpec, input: &Path, output: &Path) -> Vec<String> {
    let mut a = Argv::default();
    a.flag(&COMMON).flag(&["-i"]).push(input.to_string_lossy().into_owned());
    if let Some(width) = gif_scale_width(spec) {
        a.opt("-vf", gif_scale(width));
    }
    match spec.codec {
        VideoCodec::WebP => {
            a.flag(&["-c:v", "libwebp_anim", "-loop", "0", "-lossless", "0"]).opt("-q:v", spec.encode.webp_quality).flag(&["-f", "webp"]);
        }
        _ => {
            a.flag(&["-plays", "0", "-f", "apng"]);
        }
    }
    a.push(output.to_string_lossy().into_owned());
    a.finish()
}

/// The width a GIF recording of `spec` is scaled down to: `gif_max_width` when the area is wider than it, and
/// `None` when it fits or the limit is 0 (no limit). Pass it to `palette_args` and `paletteuse_args`.
pub fn gif_scale_width(spec: &RecordSpec) -> Option<u32> {
    (spec.gif_max_width > 0 && spec.area.width > spec.gif_max_width).then_some(spec.gif_max_width)
}

/// The scale step of a GIF recording's two runs. Lanczos keeps text sharp when a wide area shrinks; the height
/// follows the aspect ratio and stays even.
fn gif_scale(width: u32) -> String {
    format!("scale={width}:-2:flags=lanczos")
}

/// The filters both GIF runs share: the frame rate, then the scale when the clip is wider than `scale_to`.
fn gif_filters(fps: u32, scale_to: Option<u32>) -> String {
    match scale_to {
        Some(width) => format!("fps={fps},{}", gif_scale(width)),
        None => format!("fps={fps}"),
    }
}

/// The first GIF run: one palette for the whole clip, written as a single-frame PNG. `palettegen`
/// keeps only a histogram, so the clip is not held in memory. The colour count comes from `spec`
/// (`gif_colors`, 256 by default), and the width from `gif_scale_width`. The second run
/// (`paletteuse_args`) takes the same `spec`.
pub fn palette_args(input: &Path, spec: &RecordSpec, output: &Path) -> Vec<String> {
    let colours = match spec.encode.gif_colors {
        256 => String::new(),
        count => format!("max_colors={count}:"),
    };
    let mut a = Argv::default();
    a.flag(&COMMON).flag(&["-i"]).push(input.to_string_lossy().into_owned());
    a.opt("-vf", format!("{},palettegen={colours}stats_mode=diff", gif_filters(spec.fps, gif_scale_width(spec))));
    a.flag(&["-update", "1"]).push(output.to_string_lossy().into_owned());
    a.finish()
}

/// The second GIF run: maps `input` through the palette in `palette`, dithered as `spec` asks. One graph
/// with `split` feeding both `palettegen` and `paletteuse` would buffer every frame (about 9 MB each at
/// 1920x1188); two runs keep the memory flat. The container is named, so `output` may carry any
/// extension.
pub fn paletteuse_args(input: &Path, palette: &Path, spec: &RecordSpec, output: &Path) -> Vec<String> {
    let mut a = Argv::default();
    a.flag(&COMMON).flag(&["-i"]).push(input.to_string_lossy().into_owned());
    a.flag(&["-i"]).push(palette.to_string_lossy().into_owned());
    // `diff_mode=rectangle` redraws only the changed rectangle of each frame, which keeps a mostly still screen small.
    a.opt(
        "-filter_complex",
        format!(
            "[0:v]{}[x];[x][1:v]paletteuse={}:diff_mode=rectangle",
            gif_filters(spec.fps, gif_scale_width(spec)),
            gif_dither(spec.encode.gif_dither)
        ),
    );
    a.flag(&["-f", "gif"]).push(output.to_string_lossy().into_owned());
    a.finish()
}

/// The `paletteuse` option for a GIF recording's dither. Bayer is the default.
fn gif_dither(dither: GifDither) -> &'static str {
    match dither {
        GifDither::None => "dither=none",
        GifDither::Bayer => "dither=bayer:bayer_scale=5",
        GifDither::FloydSteinberg => "dither=floyd_steinberg",
    }
}

/// `mp4_tags` when `output` is an MP4.
fn mp4_flags(a: &mut Argv, codec: VideoCodec, output: &Path) {
    if output.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mp4")) {
        mp4_tags(a, Some(codec));
    }
}

/// The MP4 index at the front, so the file plays while it is still being read, and the HEVC tag Apple
/// players and browsers need.
fn mp4_tags(a: &mut Argv, codec: Option<VideoCodec>) {
    a.flag(&["-movflags", "+faststart"]);
    if codec.and_then(VideoCodec::format) == Some(VideoFormat::Hevc) {
        a.flag(&["-tag:v", "hvc1"]);
    }
}

/// Whether the user's own arguments choose the video encoder, so the recording may not hold its codec.
pub fn overrides_video_codec(custom_args: &str) -> bool {
    split_args(custom_args)
        .iter()
        .any(|arg| matches!(arg.as_str(), "-c" | "-codec" | "-vcodec") || arg.starts_with("-c:v") || arg.starts_with("-codec:v"))
}

/// Joins the segments in `list` (a file of `file '<name>'` lines in the same folder) into `output`, which
/// holds `codec`. `format` names the container when it is not the extension of `output`. An MP4 gets its
/// index at the front (`+faststart`), so it can play while it is still being read. HEVC in an MP4 is
/// tagged `hvc1`, which Apple players and browsers need. Matroska has no such tag. Without a `codec` nothing is tagged.
pub fn concat_args(list: &str, output: &str, format: Option<&str>, codec: Option<VideoCodec>) -> Vec<String> {
    let mp4 = match format {
        Some(format) => format == "mp4",
        None => Path::new(output).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mp4")),
    };
    let mut a = Argv::default();
    a.flag(&COMMON).flag(&["-f", "concat", "-safe", "0", "-i"]).push(list).flag(&["-c", "copy"]);
    if let Some(format) = format {
        a.flag(&["-f", format]);
    }
    if mp4 {
        mp4_tags(&mut a, codec);
    }
    a.push(output);
    a.finish()
}

/// The concat demuxer list for `names`, which are bare file names next to the list file. A quote
/// in a name is escaped the shell-free way the concat demuxer expects.
pub fn concat_list(names: &[String]) -> String {
    names.iter().map(|name| format!("file '{}'\n", name.replace('\'', r"'\''"))).collect()
}

/// The `ffprobe` command that counts the video packets of a file. It demuxes and does not decode,
/// and it works on a killed Matroska file, which has no duration element.
pub fn packet_count_args(input: &Path) -> Vec<String> {
    let mut a = Argv::default();
    a.flag(&["-v", "error", "-count_packets", "-select_streams", "v:0", "-show_entries", "stream=nb_read_packets", "-of", "csv=p=0"]);
    a.push(input.to_string_lossy().into_owned());
    a.finish()
}

/// The `ffprobe` command that prints the container and stream facts as JSON.
pub fn probe_args(input: &Path) -> Vec<String> {
    let mut a = Argv::default();
    a.flag(&["-v", "error", "-print_format", "json", "-show_format", "-show_streams"]);
    a.push(input.to_string_lossy().into_owned());
    a.finish()
}

/// Splits a user-written argument string the way a shell would, without running one. Words are
/// separated by whitespace. Single quotes keep everything literal. Double quotes allow `\"` and
/// `\\`. Outside quotes, a backslash escapes a quote, a backslash or whitespace, and is literal
/// otherwise, so Windows paths keep their backslashes.
pub fn split_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            c if c.is_whitespace() => {
                if in_word {
                    args.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    current.push(c);
                }
            }
            '"' => {
                in_word = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.peek().copied() {
                            Some(next @ ('"' | '\\')) => {
                                chars.next();
                                current.push(next);
                            }
                            _ => current.push('\\'),
                        },
                        other => current.push(other),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.peek().copied() {
                    Some(next) if next.is_whitespace() || next == '"' || next == '\'' || next == '\\' => {
                        chars.next();
                        current.push(next);
                    }
                    _ => current.push('\\'),
                }
            }
            other => {
                in_word = true;
                current.push(other);
            }
        }
    }
    if in_word {
        args.push(current);
    }
    args
}

/// Accumulates an argument list.
#[derive(Default)]
struct Argv(Vec<String>);

impl Argv {
    fn flag(&mut self, items: &[&str]) -> &mut Self {
        self.0.extend(items.iter().map(|item| (*item).to_owned()));
        self
    }

    fn opt(&mut self, key: &str, value: impl std::fmt::Display) -> &mut Self {
        self.0.push(key.to_owned());
        self.0.push(value.to_string());
        self
    }

    fn push(&mut self, value: impl Into<String>) -> &mut Self {
        self.0.push(value.into());
        self
    }

    fn finish(self) -> Vec<String> {
        self.0
    }
}

/// True when stdin carries an input (raw frames, or PCM through `-`). Such a file ends by EOF.
pub fn stdin_fed(video: &VideoInputDesc, audio: &[AudioInputDesc]) -> bool {
    matches!(video, VideoInputDesc::RawFrames { .. })
        || audio.iter().any(|input| matches!(input, AudioInputDesc::Pcm { pipe, .. } if pipe == "-"))
}

/// Options that must come before the inputs: the D3D11 device for `ddagrab`, and the VA-API device
/// for every VAAPI encoder (the transcode path uses the same device).
fn device_options(a: &mut Argv, codec: VideoCodec, video: &VideoInputDesc, capture: WindowsCapture, vaapi: &str) {
    if let (VideoInputDesc::Target(OsScreen::Windows { adapter_index, .. }), WindowsCapture::Ddagrab) = (video, capture) {
        a.opt("-init_hw_device", format!("d3d11va=dx:{adapter_index}")).flag(&["-filter_hw_device", "dx"]);
        // FFmpeg hands the only device of a type to an encoder that can use one, and NVENC or AMF then opens on
        // the display's GPU, which can be another maker's. With two, the encoder finds its own GPU, as it did
        // in the encoder check.
        a.opt("-init_hw_device", format!("d3d11va=unused:{adapter_index}"));
    }
    if codec.vendor() == Some(HwVendor::Vaapi) {
        a.flag(&["-vaapi_device"]).push(vaapi);
    }
}

/// The `ddagrab` filter that captures the screen. Empty for a screen that is not a Windows one. A rotated monitor
/// is read in its unrotated picture, so the area is the one `unrotated` gives.
fn ddagrab(spec: &RecordSpec, video: &VideoInputDesc) -> String {
    let VideoInputDesc::Target(OsScreen::Windows { output_index, offset_x, offset_y, width, height, unrotated, .. }) = video else {
        return String::new();
    };
    let (offset_x, offset_y, width, height) = match unrotated {
        Some(area) => (area.x, area.y, area.width, area.height),
        None => (*offset_x, *offset_y, *width, *height),
    };
    let cursor = u8::from(spec.show_cursor);
    format!(
        "ddagrab=output_idx={output_index}:framerate={}:offset_x={offset_x}:offset_y={offset_y}:video_size={width}x{height}:draw_mouse={cursor}",
        spec.fps
    )
}

/// The filter that makes the screen inside the filter graph, for a monitor on a second GPU. `-filter_hw_device` only
/// reaches filters there: as a `lavfi` input `ddagrab` always captures from the first GPU, so it would record another
/// monitor or fail. Every other screen is an input, `None` here.
fn screen_source(spec: &RecordSpec, video: &VideoInputDesc, capture: WindowsCapture) -> Option<String> {
    match (video, capture) {
        (VideoInputDesc::Target(OsScreen::Windows { adapter_index: 1.., .. }), WindowsCapture::Ddagrab) => Some(ddagrab(spec, video)),
        _ => None,
    }
}

fn video_input(a: &mut Argv, spec: &RecordSpec, video: &VideoInputDesc, capture: WindowsCapture) {
    if screen_source(spec, video, capture).is_some() {
        return;
    }
    let cursor = if spec.show_cursor { "1" } else { "0" };
    let fps = spec.fps;
    match video {
        VideoInputDesc::Target(OsScreen::Windows { width, height, desktop_x, desktop_y, .. }) => match capture {
            WindowsCapture::Ddagrab => {
                a.flag(&["-f", "lavfi", "-i"]).push(ddagrab(spec, video));
            }
            WindowsCapture::Gdigrab => {
                a.flag(&["-f", "gdigrab"])
                    .opt("-framerate", fps)
                    .opt("-offset_x", desktop_x)
                    .opt("-offset_y", desktop_y)
                    .opt("-video_size", format!("{width}x{height}"))
                    .opt("-draw_mouse", cursor)
                    .flag(&["-i", "desktop"]);
            }
        },
        VideoInputDesc::Target(OsScreen::X11 { display, x, y, width, height }) => {
            a.flag(&["-f", "x11grab"])
                .opt("-framerate", fps)
                .opt("-video_size", format!("{width}x{height}"))
                .opt("-draw_mouse", cursor)
                .flag(&["-i"])
                .push(format!("{display}+{x},{y}"));
        }
        VideoInputDesc::RawFrames { width, height, fps: raw_fps } => {
            a.flag(&["-f", "rawvideo", "-pix_fmt", "bgra"]).opt("-s", format!("{width}x{height}")).opt("-r", raw_fps).flag(&["-i", "-"]);
        }
    }
}

fn audio_input(a: &mut Argv, host: Host, input: &AudioInputDesc) {
    match input {
        AudioInputDesc::Device { id, name, .. } => match host {
            // The id is dshow's exact "alternative name" when the adapter could build one; the
            // friendly name is cut to 31 characters and can match two devices.
            Host::Windows => {
                let device = if id.starts_with("@device_") { id } else { name };
                a.flag(&["-f", "dshow", "-i"]).push(format!("audio={device}"));
            }
            Host::Linux => {
                a.flag(&["-f", "pulse", "-i"]).push(id.as_str());
            }
            // avfoundation names an input `video:audio`; an empty video part means audio only.
            Host::MacOs => {
                a.flag(&["-f", "avfoundation", "-i"]).push(format!(":{name}"));
            }
        },
        AudioInputDesc::Pcm { rate, channels, pipe } => {
            a.flag(&["-f", "s16le"]).opt("-ar", rate).opt("-ac", channels).flag(&["-i"]).push(pipe.as_str());
        }
    }
}

/// Filters that bring a frame from the OS capture to the encoder. A rotated monitor is turned back after the
/// download, so that the frame has the shape the monitor shows.
fn input_filters(video: &VideoInputDesc, capture: WindowsCapture) -> Vec<&'static str> {
    match (video, capture) {
        (VideoInputDesc::Target(OsScreen::Windows { unrotated, .. }), WindowsCapture::Ddagrab) => {
            let mut filters = vec!["hwdownload", "format=bgra"];
            if let Some(area) = unrotated {
                let turn: &[&'static str] = match area.turn {
                    Turn::Quarter => &["transpose=1"],
                    Turn::Half => &["hflip", "vflip"],
                    Turn::ThreeQuarters => &["transpose=2"],
                };
                filters.extend_from_slice(turn);
            }
            filters
        }
        _ => Vec::new(),
    }
}

/// Whether the encoder gets `BT709_TAGS`, and so `BT709_SCALE` ahead of it. Every hardware and software
/// video encoder does, so the file says what its pixels are. Only the GIF, WebP and APNG intermediate is
/// left out: it is lossless RGB with no colour matrix.
fn bt709(codec: VideoCodec) -> bool {
    !codec.is_animation()
}

/// The pixel format an encoder takes. `yuv444p` is the sharp text option, for the encoders that can keep
/// the chroma at full size. The hardware encoders take NV12, and the software ones `yuv420p`.
fn pixel_format(codec: VideoCodec, sharp: bool) -> &'static str {
    match codec {
        VideoCodec::X264 | VideoCodec::X265 | VideoCodec::Nvenc | VideoCodec::NvencHevc if sharp => "yuv444p",
        _ if codec.vendor().is_some() => "nv12",
        _ => "yuv420p",
    }
}

/// The pixel format the filters work in: the encoder's, but planar while `mpdecimate` runs. It takes no
/// NV12, and FFmpeg would convert for it and never back, which a VA-API upload refuses.
fn filter_format(codec: VideoCodec, sharp: bool, skip: bool) -> &'static str {
    match pixel_format(codec, sharp) {
        "nv12" if skip => "yuv420p",
        format => format,
    }
}

/// The colour conversion from the screen's RGB frame to the encoder's pixel format: the BT.709 matrix
/// first, then the format. Empty for the animation intermediate.
fn colour_filters(codec: VideoCodec, sharp: bool, skip: bool) -> Vec<String> {
    if !bt709(codec) {
        return Vec::new();
    }
    vec![BT709_SCALE.to_owned(), format!("format={}", filter_format(codec, sharp, skip))]
}

/// The filters after the colour conversion: `mpdecimate` when unchanged frames are skipped (before any
/// upload), then the BT.709 frame stamp, then the upload for VAAPI.
fn finish_filters(codec: VideoCodec, sharp: bool, skip: bool, fps: u32) -> Vec<String> {
    if !bt709(codec) {
        return Vec::new();
    }
    let mut filters = Vec::new();
    if skip {
        filters.push(format!("mpdecimate=max={}", max_skipped(fps)));
        if codec.vendor().is_some() {
            // What `filter_format` left out.
            filters.push(format!("format={}", pixel_format(codec, sharp)));
        }
    }
    filters.push(BT709_STAMP.to_owned());
    if codec.vendor() == Some(HwVendor::Vaapi) {
        filters.push("hwupload".to_owned());
    }
    filters
}

/// The filters that bring a recording's frame to the encoder, for a recording without a camera.
fn screen_filters(spec: &RecordSpec, video: &VideoInputDesc, capture: WindowsCapture, skip: bool) -> Vec<String> {
    let mut filters: Vec<String> = input_filters(video, capture).into_iter().map(String::from).collect();
    filters.extend(height_filter(spec));
    filters.extend(colour_filters(spec.codec, spec.encode.sharp_text, skip));
    filters.extend(finish_filters(spec.codec, spec.encode.sharp_text, skip, spec.fps));
    filters
}

/// The scale to `max_height`, when the area is taller than it and the codec is not an animation. The
/// width follows the aspect ratio. A screen can give less than the area (a window partly off it), which
/// is not enlarged.
fn height_filter(spec: &RecordSpec) -> Option<String> {
    let max = spec.encode.max_height & !1;
    (!spec.codec.is_animation() && max > 0 && spec.area.height > max).then(|| format!("scale=-2:'min(ih,{max})':flags=lanczos"))
}

/// Whether unchanged frames are dropped. Never for an animation, nor below 10 fps, where there is little
/// to drop (`mpdecimate=max=0` would mean no limit). Nor where only `-shortest` ends the recording: a
/// sound device beside frames on stdin, or a screen the OS captures beside sound on stdin. An encoder that
/// looks some frames ahead is seconds behind when few frames come, so `-shortest` would cut those off.
fn skips_unchanged(spec: &RecordSpec, video: &VideoInputDesc, audio: &[AudioInputDesc]) -> bool {
    let ends_by_itself = match video {
        VideoInputDesc::RawFrames { .. } => !audio.iter().any(|input| matches!(input, AudioInputDesc::Device { .. })),
        VideoInputDesc::Target(_) => !stdin_fed(video, audio),
    };
    spec.encode.skip_unchanged && !spec.codec.is_animation() && max_skipped(spec.fps) >= 2 && ends_by_itself
}

/// The most frames dropped in a row: a fifth of a second, which is also the most a segment can end early by.
fn max_skipped(fps: u32) -> u32 {
    fps / 5
}

/// The keyframe interval in frames (`-g`), or 0 for the encoder's own choice.
fn gop_frames(spec: &RecordSpec) -> u32 {
    if spec.codec.is_animation() { 0 } else { spec.encode.keyframe_secs.saturating_mul(spec.fps) }
}

/// The camera device FFmpeg opens: the setting, or the first V4L2 device on Linux. Windows needs a
/// DirectShow name, so an empty setting there means no camera.
fn camera_device(host: Host, cam: &laqta_domain::record::CameraOverlay) -> Option<String> {
    match (host, cam.device.trim()) {
        (Host::Linux, "") => Some("/dev/video0".into()),
        (Host::Windows, "") => None,
        (Host::MacOs, "") => Some("default".into()),
        (_, name) => Some(name.to_owned()),
    }
}

/// The camera input, after the screen and the audio inputs (so audio keeps indices 1..). There is no
/// `-thread_queue_size`: FFmpeg 9.1 rejects it on an input.
fn camera_input(a: &mut Argv, host: Host, cam: &laqta_domain::record::CameraOverlay) {
    let device = camera_device(host, cam).unwrap_or_default();
    match host {
        Host::Linux => {
            a.flag(&["-f", "v4l2", "-i"]).push(device);
        }
        Host::Windows => {
            a.flag(&["-f", "dshow", "-i"]).push(format!("video={device}"));
        }
        // avfoundation refuses a camera without a frame rate it supports; 30 is common to all.
        Host::MacOs => {
            a.flag(&["-f", "avfoundation", "-framerate", "30", "-i"]).push(format!("{device}:none"));
        }
    }
}

/// The video graph with the camera: the screen, the camera scaled to `size_percent` of the recording's
/// width and masked to its shape, overlaid at the corner, then the encoder's filters. `screen` starts the
/// graph: the label of the screen's input, or its source and a comma. The result is `[vout]`. The screen goes to yuv420p before the overlay, since `overlay` works in YUV and the
/// conversion FFmpeg would insert is BT.601. The tail then sets the encoder's format and stamp.
fn camera_graph(
    spec: &RecordSpec,
    cam: &laqta_domain::record::CameraOverlay,
    screen: &str,
    index: usize,
    video: &VideoInputDesc,
    capture: WindowsCapture,
    skip: bool,
) -> String {
    use laqta_domain::record::{CameraShape, Corner};
    let codec = spec.codec;
    let width = (spec.area.width * u32::from(cam.size_percent.clamp(5, 100)) / 100).max(16) & !1;
    // `overlay` works in 4:2:0 unless told, which would blur the text that 4:4:4 keeps sharp.
    let full_chroma = pixel_format(codec, spec.encode.sharp_text) == "yuv444p";
    let mut base: Vec<String> = input_filters(video, capture).into_iter().map(String::from).collect();
    if bt709(codec) {
        base.extend([BT709_SCALE.to_owned(), format!("format={}", if full_chroma { "yuv444p" } else { "yuv420p" })]);
    }
    let base = if base.is_empty() { "null".to_owned() } else { base.join(",") };
    let shape = match cam.shape {
        CameraShape::Circle => format!(
            "crop='min(iw,ih)':'min(iw,ih)',scale={width}:{width},format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(lte(hypot(X-W/2,Y-H/2),W/2),255,0)'"
        ),
        CameraShape::RoundedRectangle => format!(
            "scale={width}:-2,format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(gt(abs(X-W/2),W/2-W/8)*gt(abs(Y-H/2),H/2-W/8)*gt(hypot(abs(X-W/2)-(W/2-W/8),abs(Y-H/2)-(H/2-W/8)),W/8),0,255)'"
        ),
        CameraShape::Rectangle => format!("scale={width}:-2"),
    };
    let m = cam.margin;
    let (x, y) = match cam.corner {
        Corner::TopLeft => (format!("{m}"), format!("{m}")),
        Corner::TopRight => (format!("main_w-overlay_w-{m}"), format!("{m}")),
        Corner::BottomLeft => (format!("{m}"), format!("main_h-overlay_h-{m}")),
        Corner::BottomRight => (format!("main_w-overlay_w-{m}"), format!("main_h-overlay_h-{m}")),
    };
    let mut tail: Vec<String> = height_filter(spec).into_iter().collect();
    if bt709(codec) {
        tail.push(format!("format={}", filter_format(codec, spec.encode.sharp_text, skip)));
    }
    tail.extend(finish_filters(codec, spec.encode.sharp_text, skip, spec.fps));
    let chroma = if full_chroma { ":format=yuv444" } else { "" };
    let mut chain = vec![format!("[base][cam]overlay={x}:{y}:shortest=1{chroma}")];
    chain.extend(tail);
    format!("{screen}{base}[base];[{index}:v]{shape}[cam];{}[vout]", chain.join(","))
}

/// Maps the audio, `count` inputs from `first`: one input as is, several through `amix`. A stdin input ends
/// `amix` with the shortest input, so a stopped PCM stream ends the file.
fn map_audio(a: &mut Argv, first: usize, audio: &[AudioInputDesc], stdin_fed: bool, muted: &[AudioSource]) {
    let count = audio.len();
    let quiet: Vec<usize> = (first..).zip(audio).filter(|(_, input)| silenced(input, muted)).map(|(index, _)| index).collect();
    let label = |index: usize| if quiet.contains(&index) { format!("[q{index}]") } else { format!("[{index}:a]") };
    match count {
        0 => {}
        1 if quiet.is_empty() => {
            a.opt("-map", format!("{first}:a"));
        }
        1 => {
            a.flag(&["-filter_complex"]).push(format!("[{first}:a]volume=0[aout]")).flag(&["-map", "[aout]"]);
        }
        _ => {
            let silence: String = quiet.iter().map(|index| format!("[{index}:a]volume=0[q{index}];")).collect();
            let labels: String = (first..first + count).map(label).collect();
            let shortest = if stdin_fed { ":duration=shortest" } else { "" };
            // By itself amix halves two sources. The limiter keeps their loud moments together from clipping.
            let mix = format!("{silence}{labels}amix=inputs={count}{shortest}:normalize=0,alimiter=limit=0.97:level=0[aout]");
            a.flag(&["-filter_complex"]).push(mix).flag(&["-map", "[aout]"]);
        }
    }
}

/// Whether FFmpeg silences `input`: a device whose source is muted.
fn silenced(input: &AudioInputDesc, muted: &[AudioSource]) -> bool {
    match input {
        AudioInputDesc::Device { loopback, .. } => muted.contains(&source_of(*loopback)),
        AudioInputDesc::Pcm { .. } => false,
    }
}

/// The source a device gives: system sound for a loopback device, else a microphone.
pub(crate) fn source_of(loopback: bool) -> AudioSource {
    if loopback { AudioSource::System } else { AudioSource::Microphone }
}

/// The encoder and its quality, with the BT.709 tags for every encoder that `bt709` names. The filters
/// convert the pixels to match. The GIF, WebP and APNG intermediate is a lossless RGB H.264 with no
/// colour matrix, so it has no tags.
fn encoder(a: &mut Argv, codec: VideoCodec, quality: Quality, encode: &EncodeOptions, gop: u32) {
    video_encoder(a, codec, quality, encode, gop);
    if bt709(codec) {
        a.flag(&BT709_TAGS);
    }
}

/// The video encoder with its effort, rate control and pixel format. `gop` is the keyframe interval in
/// frames, 0 for none.
fn video_encoder(a: &mut Argv, codec: VideoCodec, quality: Quality, encode: &EncodeOptions, gop: u32) {
    if codec.is_animation() {
        a.flag(&["-c:v", "libx264rgb", "-crf", "0", "-preset", "ultrafast"]);
        return;
    }
    let quality = resolved(codec, quality);
    a.flag(&["-c:v", encoder_name(codec)]);
    match codec {
        VideoCodec::Vp9 => {
            a.flag(&["-row-mt", "1"]);
        }
        VideoCodec::Xvid => {
            a.flag(&["-vtag", "xvid"]);
        }
        _ => {}
    }
    effort_flags(a, codec, encode.effort);
    rate_control(a, codec, quality);
    if matches!(codec, VideoCodec::Vp8 | VideoCodec::Vp9) {
        a.flag(&["-deadline", "realtime"]);
    }
    if encode.sharp_text {
        match codec {
            VideoCodec::Nvenc => {
                a.flag(&["-profile:v", "high444p"]);
            }
            VideoCodec::NvencHevc => {
                a.flag(&["-profile:v", "rext"]);
            }
            _ => {}
        }
    }
    if gop > 0 {
        a.opt("-g", gop);
    }
    // The software encoders take their pixel format here. The hardware ones get theirs from the filters.
    if codec.vendor().is_none() {
        a.opt("-pix_fmt", pixel_format(codec, encode.sharp_text));
    }
}

/// The FFmpeg encoder name for each codec.
fn encoder_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::X264 => "libx264",
        VideoCodec::X265 => "libx265",
        VideoCodec::Vp8 => "libvpx",
        VideoCodec::Vp9 => "libvpx-vp9",
        VideoCodec::Av1 => "libsvtav1",
        VideoCodec::Xvid => "mpeg4",
        VideoCodec::Nvenc => "h264_nvenc",
        VideoCodec::NvencHevc => "hevc_nvenc",
        VideoCodec::NvencAv1 => "av1_nvenc",
        VideoCodec::Amf => "h264_amf",
        VideoCodec::AmfHevc => "hevc_amf",
        VideoCodec::AmfAv1 => "av1_amf",
        VideoCodec::Qsv => "h264_qsv",
        VideoCodec::QsvHevc => "hevc_qsv",
        VideoCodec::QsvAv1 => "av1_qsv",
        VideoCodec::Vaapi => "h264_vaapi",
        VideoCodec::VaapiHevc => "hevc_vaapi",
        VideoCodec::VaapiAv1 => "av1_vaapi",
        VideoCodec::VtH264 => "h264_videotoolbox",
        VideoCodec::VtHevc => "hevc_videotoolbox",
        VideoCodec::Gif | VideoCodec::WebP | VideoCodec::Apng => "libx264rgb",
    }
}

/// A hardware encoder's Default is Balanced. A software encoder keeps its own default.
fn resolved(codec: VideoCodec, quality: Quality) -> Quality {
    match quality {
        Quality::Default if codec.vendor().is_some() => Quality::Level(QualityLevel::Balanced),
        other => other,
    }
}

/// The speed preset for an effort. Balanced is each encoder's usual preset, so a default encode is unchanged.
/// libvpx has no preset: Balanced leaves its own default in place.
fn effort_flags(a: &mut Argv, codec: VideoCodec, effort: Effort) {
    match codec {
        VideoCodec::X264 | VideoCodec::X265 => {
            let preset = match effort {
                Effort::Faster => "superfast",
                Effort::Balanced => "veryfast",
                Effort::Smaller => "fast",
            };
            a.opt("-preset", preset);
        }
        VideoCodec::Av1 => {
            let preset = match effort {
                Effort::Faster => 12,
                Effort::Balanced => 10,
                Effort::Smaller => 8,
            };
            a.opt("-preset", preset);
        }
        VideoCodec::Vp8 | VideoCodec::Vp9 => match effort {
            Effort::Faster => {
                a.opt("-cpu-used", 8);
            }
            Effort::Balanced => {}
            Effort::Smaller => {
                a.opt("-cpu-used", 4);
            }
        },
        VideoCodec::Nvenc | VideoCodec::NvencHevc | VideoCodec::NvencAv1 => {
            let preset = match effort {
                Effort::Faster => "p2",
                Effort::Balanced => "p4",
                Effort::Smaller => "p6",
            };
            a.opt("-preset", preset);
        }
        VideoCodec::Amf | VideoCodec::AmfHevc | VideoCodec::AmfAv1 => {
            let mode = match effort {
                Effort::Faster => "speed",
                Effort::Balanced => "balanced",
                Effort::Smaller => "quality",
            };
            a.opt("-quality", mode);
        }
        VideoCodec::Qsv | VideoCodec::QsvHevc | VideoCodec::QsvAv1 => {
            let preset = match effort {
                Effort::Faster => "veryfast",
                Effort::Balanced => "medium",
                Effort::Smaller => "slow",
            };
            a.opt("-preset", preset);
        }
        _ => {}
    }
}

/// One rate-control mode: a bitrate, a constant quality from a level or a CRF value, or the encoder's own
/// default. A hardware encoder never gets Default here, since `resolved` made it Balanced.
fn rate_control(a: &mut Argv, codec: VideoCodec, quality: Quality) {
    match quality {
        Quality::Bitrate(kbps) => bitrate_flags(a, codec, kbps),
        Quality::Crf(value) => constant_quality(a, codec, crf_value(codec, u32::from(value))),
        Quality::Level(level) => constant_quality(a, codec, level_value(codec, level)),
        Quality::Default => match codec {
            VideoCodec::Vp8 => {
                a.flag(&["-b:v", VP8_CEILING]).opt("-crf", VPX_DEFAULT_CRF);
            }
            VideoCodec::Vp9 => {
                a.flag(&["-b:v", "0"]).opt("-crf", VPX_DEFAULT_CRF);
            }
            _ => {}
        },
    }
}

/// A target bitrate in kbit/s. The peak is 1.5 times it and the buffer 2 times, except where the encoder
/// takes neither (VideoToolbox, MPEG-4 part 2 and SVT-AV1).
fn bitrate_flags(a: &mut Argv, codec: VideoCodec, kbps: u32) {
    match codec {
        VideoCodec::Nvenc | VideoCodec::NvencHevc | VideoCodec::NvencAv1 => {
            a.flag(&["-rc", "vbr"]);
        }
        VideoCodec::Vaapi | VideoCodec::VaapiHevc | VideoCodec::VaapiAv1 => {
            a.flag(&["-rc_mode", "VBR"]);
        }
        _ => {}
    }
    a.opt("-b:v", format!("{kbps}k"));
    if !matches!(codec, VideoCodec::VtH264 | VideoCodec::VtHevc | VideoCodec::Xvid | VideoCodec::Av1) {
        a.opt("-maxrate", format!("{}k", kbps.saturating_mul(3) / 2)).opt("-bufsize", format!("{}k", kbps.saturating_mul(2)));
    }
}

/// A CRF as the encoder's own number. VideoToolbox counts the other way, up to 100 for the best; its line runs
/// through the x264 numbers of the levels (see `level_value`).
fn crf_value(codec: VideoCodec, crf: u32) -> u32 {
    match codec {
        VideoCodec::VtH264 | VideoCodec::VtHevc => 129_u32.saturating_sub(3 * crf),
        _ => crf,
    }
}

/// Constant quality at `value`, clamped to the encoder's range, with the flag each encoder reads it from.
fn constant_quality(a: &mut Argv, codec: VideoCodec, value: u32) {
    let (low, high) = quality_range(codec);
    let value = value.clamp(low, high);
    match codec {
        VideoCodec::X264 | VideoCodec::X265 | VideoCodec::Av1 => {
            a.opt("-crf", value);
        }
        VideoCodec::Vp8 => {
            a.opt("-crf", value).flag(&["-b:v", VP8_CEILING]);
        }
        VideoCodec::Vp9 => {
            a.opt("-crf", value).flag(&["-b:v", "0"]);
        }
        VideoCodec::Xvid => {
            a.opt("-q:v", value);
        }
        VideoCodec::Nvenc | VideoCodec::NvencHevc | VideoCodec::NvencAv1 => {
            a.flag(&["-rc", "vbr", "-b:v", "0"]).opt("-cq", value).flag(&["-spatial-aq", "1"]);
        }
        VideoCodec::Amf | VideoCodec::AmfHevc | VideoCodec::AmfAv1 => {
            a.flag(&["-rc", "cqp"]).opt("-qp_i", value).opt("-qp_p", value);
        }
        VideoCodec::Qsv | VideoCodec::QsvHevc | VideoCodec::QsvAv1 => {
            a.opt("-global_quality", value);
        }
        VideoCodec::Vaapi | VideoCodec::VaapiHevc => {
            a.flag(&["-rc_mode", "CQP"]).opt("-qp", value);
        }
        VideoCodec::VaapiAv1 => {
            a.flag(&["-rc_mode", "CQP"]).opt("-global_quality", value);
        }
        VideoCodec::VtH264 | VideoCodec::VtHevc => {
            a.opt("-q:v", value);
        }
        VideoCodec::Gif | VideoCodec::WebP | VideoCodec::Apng => {}
    }
}

/// The range each encoder's constant-quality value takes.
fn quality_range(codec: VideoCodec) -> (u32, u32) {
    match codec {
        VideoCodec::X264
        | VideoCodec::X265
        | VideoCodec::Nvenc
        | VideoCodec::NvencHevc
        | VideoCodec::Amf
        | VideoCodec::AmfHevc
        | VideoCodec::Vaapi
        | VideoCodec::VaapiHevc => (0, 51),
        VideoCodec::Vp8 | VideoCodec::Vp9 | VideoCodec::Av1 | VideoCodec::NvencAv1 => (0, 63),
        VideoCodec::AmfAv1 | VideoCodec::VaapiAv1 => (0, 255),
        VideoCodec::Qsv | VideoCodec::QsvHevc | VideoCodec::QsvAv1 => (1, 51),
        VideoCodec::Xvid => (1, 31),
        VideoCodec::VtH264 | VideoCodec::VtHevc => (1, 100),
        VideoCodec::Gif | VideoCodec::WebP | VideoCodec::Apng => (0, 51),
    }
}

/// The constant-quality value of each level, per encoder, for about the same picture: luma SSIM 0.994,
/// 0.997, 0.998 and 0.999 on 1080p screen content. Measured with ffmpeg 9.1 on software encoders, NVENC
/// (RTX 5090) and VA-API (Radeon 610M). AMF follows VA-API, the same hardware. Quick Sync, VideoToolbox
/// and AV1 on AMF and VA-API are estimates. VP8 and Xvid stay under these numbers at their best.
/// The lossless animation intermediate never reads it.
fn level_value(codec: VideoCodec, level: QualityLevel) -> u32 {
    let row: [u32; 4] = match codec {
        VideoCodec::X264 => [28, 23, 19, 15],
        VideoCodec::X265 => [30, 24, 20, 16],
        VideoCodec::Vp8 => [40, 24, 14, 6],
        VideoCodec::Vp9 => [42, 32, 22, 12],
        VideoCodec::Av1 => [48, 38, 28, 18],
        VideoCodec::Xvid => [5, 3, 2, 1],
        VideoCodec::Nvenc | VideoCodec::NvencHevc => [36, 31, 27, 22],
        VideoCodec::Vaapi | VideoCodec::Amf => [28, 22, 17, 13],
        VideoCodec::VaapiHevc | VideoCodec::AmfHevc => [30, 24, 19, 15],
        VideoCodec::Qsv => [29, 24, 20, 16],
        VideoCodec::QsvHevc => [30, 25, 21, 17],
        VideoCodec::NvencAv1 => [50, 42, 35, 25],
        VideoCodec::AmfAv1 | VideoCodec::VaapiAv1 => [140, 110, 80, 55],
        VideoCodec::QsvAv1 => [34, 28, 23, 18],
        VideoCodec::VtH264 | VideoCodec::VtHevc => [45, 60, 72, 85],
        VideoCodec::Gif | VideoCodec::WebP | VideoCodec::Apng => [0, 0, 0, 0],
    };
    match level {
        QualityLevel::Small => row[0],
        QualityLevel::Balanced => row[1],
        QualityLevel::High => row[2],
        QualityLevel::Best => row[3],
    }
}

/// The audio encoder: Opus for VP8 and VP9, AAC for the rest. `mono` mixes the channels down to one.
fn audio_encoder(a: &mut Argv, codec: VideoCodec, kbps: u32, mono: bool) {
    let opus = matches!(codec, VideoCodec::Vp8 | VideoCodec::Vp9);
    let name = if opus { "libopus" } else { "aac" };
    // libopus refuses more than 256 kbit/s a channel, and a microphone or a file to fit can have only one: a
    // higher rate gets two.
    let over = opus && kbps > 256;
    let kbps = if over && mono { 256 } else { kbps };
    a.flag(&["-c:a", name]).opt("-b:a", format!("{kbps}k"));
    if mono {
        a.flag(&["-ac", "1"]);
    } else if over {
        a.flag(&["-ac", "2"]);
    }
}

/// The encoder's pixel format for transcodes: VAAPI needs NV12 uploaded to the device. The other encoders
/// convert on their own.
fn pixel_filters(codec: VideoCodec) -> Vec<&'static str> {
    if codec.vendor() == Some(HwVendor::Vaapi) { vec!["format=nv12", "hwupload"] } else { Vec::new() }
}

/// The FFmpeg command that checks an encoder runs at a recording's settings. It encodes 0.3 s of black
/// at the output size and rate, through the same encoder and filters as a recording, into nothing. It has
/// no custom arguments and no camera. `vaapi` is the VA-API device, as for `record_args_on`.
pub fn encoder_probe_args(vaapi: &str, spec: &RecordSpec) -> Vec<String> {
    let codec = spec.codec;
    let (width, height) = spec.encode.output_size(spec.area.width, spec.area.height);
    let video = VideoInputDesc::RawFrames { width, height, fps: spec.fps };
    let mut a = Argv::default();
    a.flag(&COMMON);
    device_options(&mut a, codec, &video, WindowsCapture::Ddagrab, vaapi);
    a.flag(&["-f", "lavfi", "-i"]).push(format!("color=c=black:s={width}x{height}:r={}", spec.fps));
    let skip = skips_unchanged(spec, &video, &[]);
    let filters = screen_filters(spec, &video, WindowsCapture::Ddagrab, skip);
    if !filters.is_empty() {
        a.opt("-vf", filters.join(","));
    }
    encoder(&mut a, codec, spec.quality, &spec.encode, gop_frames(spec));
    if skip {
        a.flag(&["-fps_mode", "vfr"]);
    }
    a.flag(&["-t", "0.3", "-an", "-f", "null", "-"]);
    a.finish()
}

fn animation_transcode(a: &mut Argv, codec: VideoCodec, spec: &TranscodeSpec) {
    match codec {
        VideoCodec::Gif => {
            let fps = spec.fps.unwrap_or(15);
            a.flag(&["-filter_complex"]).push(gif_filter(spec.width, fps)).flag(&["-an"]);
        }
        VideoCodec::WebP => {
            if let Some(width) = spec.width {
                a.opt("-vf", scale(width));
            }
            a.flag(&["-c:v", "libwebp_anim", "-loop", "0", "-lossless", "0", "-q:v", "75", "-an"]);
        }
        _ => {
            if let Some(width) = spec.width {
                a.opt("-vf", scale(width));
            }
            a.flag(&["-plays", "0", "-an", "-f", "apng"]);
        }
    }
}

/// One palette for the whole clip in a single graph. The `split` buffers every frame, so the
/// `Media` adapter runs GIFs as two runs instead (`transcode_palette_args`, `palette_args`).
fn gif_filter(width: Option<u32>, fps: u32) -> String {
    let scale_part = width.map(|w| format!("{},", gif_fit(w))).unwrap_or_default();
    format!("{scale_part}fps={fps},split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5")
}

fn scale(width: u32) -> String {
    format!("scale={width}:-2")
}

/// A GIF's width as a GIF recording's: at most `width`, never enlarged, with Lanczos for sharp text.
fn gif_fit(width: u32) -> String {
    format!("scale='min(iw,{width})':-2:flags=lanczos")
}

fn seconds(value: f64) -> String {
    format!("{value:.3}")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use laqta_domain::geometry::PhysRect;
    use laqta_ports::recording::{OsScreenRef, Unrotated};

    use super::*;

    fn spec(codec: VideoCodec, quality: Quality) -> RecordSpec {
        RecordSpec {
            area: PhysRect { x: 0, y: 0, width: 640, height: 480 },
            codec,
            fps: 30,
            quality,
            show_cursor: true,
            audio: Vec::new(),
            custom_args: String::new(),
            camera: None,
            gif_max_width: 1280,
            backend: laqta_domain::record::RecorderBackend::Ffmpeg,
            encode: laqta_domain::record::EncodeOptions::default(),
        }
    }

    fn windows_target() -> VideoInputDesc {
        let screen = OsScreenRef::new(OsScreen::Windows {
            adapter_index: 0,
            output_index: 2,
            offset_x: 10,
            offset_y: 20,
            width: 640,
            height: 480,
            desktop_x: 1930,
            desktop_y: -50,
            unrotated: None,
        });
        VideoInputDesc::Target(screen.screen().clone())
    }

    fn x11_target() -> VideoInputDesc {
        VideoInputDesc::Target(OsScreen::X11 { display: ":0".into(), x: 100, y: 200, width: 1920, height: 1080 })
    }

    fn raw() -> VideoInputDesc {
        VideoInputDesc::RawFrames { width: 64, height: 48, fps: 30 }
    }

    fn device(id: &str, name: &str) -> AudioInputDesc {
        AudioInputDesc::Device { id: id.into(), name: name.into(), loopback: false }
    }

    fn pcm() -> AudioInputDesc {
        AudioInputDesc::Pcm { rate: 48_000, channels: 2, pipe: "-".into() }
    }

    fn out() -> PathBuf {
        PathBuf::from("/work/seg-0001.mkv")
    }

    /// True when `expected` appears as consecutive arguments.
    fn seq(args: &[String], expected: &[&str]) -> bool {
        args.windows(expected.len()).any(|window| window.iter().zip(expected).all(|(got, want)| got.as_str() == *want))
    }

    fn record(host: Host, capture: WindowsCapture, s: &RecordSpec, video: &VideoInputDesc, audio: &[AudioInputDesc]) -> Vec<String> {
        record_args_on(host, capture, VAAPI_DEVICE, s, video, audio, &out())
    }

    #[test]
    fn unchanged_frames_are_skipped_only_where_no_time_is_lost() {
        let mut s = spec(VideoCodec::X264, Quality::Default);
        s.encode.skip_unchanged = true;
        let skips = |s: &RecordSpec, video: &VideoInputDesc, audio: &[AudioInputDesc]| {
            let args = record(Host::Linux, WindowsCapture::Ddagrab, s, video, audio);
            let skipped = args.iter().any(|arg| arg.contains("mpdecimate=max=6"));
            assert_eq!(seq(&args, &["-fps_mode", "vfr"]), skipped, "{args:?}");
            assert!(!skipped || !args.contains(&"-shortest".to_owned()), "{args:?}");
            skipped
        };
        assert!(skips(&s, &raw(), &[]));
        assert!(skips(&s, &raw(), &[pcm()]));
        assert!(skips(&s, &x11_target(), &[device("m", "Mic")]));
        assert!(skips(&s, &windows_target(), &[device("m", "Mic")]));
        assert!(!skips(&s, &windows_target(), &[pcm()]), "only -shortest ends the screen");
        assert!(!skips(&s, &raw(), &[device("m", "Mic")]), "only -shortest ends the microphone");
        s.fps = 9;
        assert!(!skips(&s, &raw(), &[]));
        s.fps = 30;
        s.codec = VideoCodec::Gif;
        assert!(!skips(&s, &raw(), &[]));
    }

    #[test]
    fn opus_stays_within_its_limit_a_channel() {
        let mut s = spec(VideoCodec::Vp9, Quality::Default);
        for (kbps, mono, expected) in [(320, true, ["256k", "-ac", "1"]), (320, false, ["320k", "-ac", "2"])] {
            (s.encode.audio_kbps, s.encode.audio_mono) = (kbps, mono);
            let args = record(Host::Linux, WindowsCapture::Ddagrab, &s, &x11_target(), &[device("m", "Mic")]);
            assert!(seq(&args, &["-c:a", "libopus", "-b:a"]) && seq(&args, &expected), "{args:?}");
        }
        (s.encode.audio_kbps, s.encode.audio_mono) = (256, false);
        let args = record(Host::Linux, WindowsCapture::Ddagrab, &s, &x11_target(), &[device("m", "Mic")]);
        assert!(!args.iter().any(|arg| arg == "-ac"), "the device's own channels: {args:?}");
    }

    fn quality_of(codec: VideoCodec, quality: Quality) -> Vec<String> {
        record(Host::Linux, WindowsCapture::Ddagrab, &spec(codec, quality), &x11_target(), &[])
    }

    #[test]
    fn camera_overlay_adds_an_input_and_a_graph() {
        use laqta_domain::record::{CameraOverlay, CameraShape, Corner};
        let mut s = spec(VideoCodec::X264, Quality::Crf(23));
        s.camera = Some(CameraOverlay {
            enabled: true,
            device: String::new(),
            shape: CameraShape::Circle,
            corner: Corner::BottomRight,
            size_percent: 25,
            margin: 16,
        });
        let video = VideoInputDesc::RawFrames { width: 64, height: 48, fps: 30 };
        let args = record_args_on(Host::Linux, WindowsCapture::Ddagrab, VAAPI_DEVICE, &s, &video, &[], Path::new("/o.mkv"));
        assert!(seq(&args, &["-f", "v4l2", "-i", "/dev/video0"]));
        assert!(!args.iter().any(|a| a == "-thread_queue_size"), "FFmpeg 9.1 refuses it on an input");
        let graph = args.iter().skip_while(|a| *a != "-filter_complex").nth(1).expect("a filter graph");
        assert!(graph.starts_with("[0:v]scale=out_color_matrix=bt709:out_range=tv,format=yuv420p[base];[1:v]crop="), "{graph}");
        assert!(
            graph.ends_with("[base][cam]overlay=main_w-overlay_w-16:main_h-overlay_h-16:shortest=1,format=yuv420p,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv[vout]"),
            "{graph}"
        );
        assert!(seq(&args, &["-map", "[vout]"]));
        assert!(!args.iter().any(|a| a == "-vf"));
        // Windows needs a device name; without one there is no camera.
        let none = record_args_on(Host::Windows, WindowsCapture::Ddagrab, VAAPI_DEVICE, &s, &video, &[], Path::new("/o.mkv"));
        assert!(!none.iter().any(|a| a == "dshow" || a.starts_with("video=")));
    }

    #[test]
    fn starts_with_common_flags_and_ends_with_segment_output() {
        let args = record(Host::Linux, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &x11_target(), &[]);
        assert_eq!(args[..5], COMMON.map(String::from));
        assert!(seq(&args, &["-f", "matroska", "-flush_packets", "1", "-cluster_time_limit", "500", "/work/seg-0001.mkv"]));
        assert_eq!(args.last().map(String::as_str), Some("/work/seg-0001.mkv"));
    }

    #[test]
    fn ddagrab_targets_adapter_and_output_with_download_filter() {
        let args = record(Host::Windows, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &windows_target(), &[]);
        assert!(seq(&args, &["-init_hw_device", "d3d11va=dx:0", "-filter_hw_device", "dx", "-init_hw_device", "d3d11va=unused:0"]));
        assert!(seq(
            &args,
            &["-f", "lavfi", "-i", "ddagrab=output_idx=2:framerate=30:offset_x=10:offset_y=20:video_size=640x480:draw_mouse=1"]
        ));
        assert!(seq(
            &args,
            &[
                "-vf",
                "hwdownload,format=bgra,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv"
            ]
        ));
        // The device setup comes before the first input.
        let first_input = args.iter().position(|arg| arg == "-i").unwrap_or(usize::MAX);
        let device = args.iter().position(|arg| arg == "-init_hw_device").unwrap_or(usize::MAX);
        assert!(device < first_input);
    }

    /// A 1080x1920 monitor shown in portrait, with the area 100 px in and 300 px down, 640 wide and 480 high. The
    /// tests give the area in its unrotated picture.
    fn rotated_target(unrotated: Unrotated) -> VideoInputDesc {
        VideoInputDesc::Target(OsScreen::Windows {
            adapter_index: 0,
            output_index: 2,
            offset_x: 100,
            offset_y: 300,
            width: 640,
            height: 480,
            desktop_x: 1930,
            desktop_y: -50,
            unrotated: Some(unrotated),
        })
    }

    /// Each turn of that monitor, with the area `ddagrab` reads for it and the filter that turns the frame back.
    fn turned_cases() -> [(Unrotated, &'static str); 3] {
        [
            (Unrotated { x: 300, y: 340, width: 480, height: 640, turn: Turn::Quarter }, "transpose=1"),
            (Unrotated { x: 340, y: 1140, width: 640, height: 480, turn: Turn::Half }, "hflip,vflip"),
            (Unrotated { x: 1140, y: 100, width: 480, height: 640, turn: Turn::ThreeQuarters }, "transpose=2"),
        ]
    }

    #[test]
    fn a_rotated_monitor_is_read_unrotated_and_turned_back() {
        for (area, turn_filter) in turned_cases() {
            let Unrotated { x, y, width, height, turn } = area;
            let video = rotated_target(area);
            let args = record(Host::Windows, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &video, &[]);
            let lavfi = format!("ddagrab=output_idx=2:framerate=30:offset_x={x}:offset_y={y}:video_size={width}x{height}:draw_mouse=1");
            assert!(seq(&args, &["-f", "lavfi", "-i", lavfi.as_str()]), "{turn:?}: {args:?}");
            let filters = format!(
                "hwdownload,format=bgra,{turn_filter},scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv"
            );
            assert!(seq(&args, &["-vf", filters.as_str()]), "{turn:?}: {args:?}");
        }
    }

    #[test]
    fn a_rotated_monitor_on_a_second_gpu_is_turned_in_the_graph() {
        for (area, turn_filter) in turned_cases() {
            let Unrotated { x, y, width, height, turn } = area;
            let mut video = rotated_target(area);
            if let VideoInputDesc::Target(OsScreen::Windows { adapter_index, .. }) = &mut video {
                *adapter_index = 1;
            }
            let args = record(Host::Windows, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &video, &[]);
            let graph = args.iter().skip_while(|arg| *arg != "-filter_complex").nth(1).expect("a filter graph");
            let source = format!(
                "ddagrab=output_idx=2:framerate=30:offset_x={x}:offset_y={y}:video_size={width}x{height}:draw_mouse=1,hwdownload,format=bgra,{turn_filter},"
            );
            assert!(graph.starts_with(source.as_str()), "{turn:?}: {graph}");
        }
    }

    /// A `lavfi` input takes no device, so it would capture a monitor of the first GPU.
    #[test]
    fn a_monitor_on_a_second_gpu_is_captured_in_the_graph() {
        let mut video = windows_target();
        if let VideoInputDesc::Target(OsScreen::Windows { adapter_index, .. }) = &mut video {
            *adapter_index = 1;
        }
        let source = "ddagrab=output_idx=2:framerate=30:offset_x=10:offset_y=20:video_size=640x480:draw_mouse=1,hwdownload,format=bgra,";
        let mut s = spec(VideoCodec::X264, Quality::Default);
        let args = record(Host::Windows, WindowsCapture::Ddagrab, &s, &video, &[device("m", "Mic")]);
        assert!(seq(&args, &["-init_hw_device", "d3d11va=dx:1", "-filter_hw_device", "dx"]), "{args:?}");
        let graph = args.iter().skip_while(|arg| *arg != "-filter_complex").nth(1).expect("a filter graph");
        assert!(graph.starts_with(source) && graph.ends_with("[vout]"), "{graph}");
        assert!(seq(&args, &["-map", "[vout]", "-map", "0:a"]), "the sound is the first input: {args:?}");
        assert!(!args.iter().any(|arg| arg == "lavfi" || arg == "-vf"), "{args:?}");

        let two = record(Host::Windows, WindowsCapture::Ddagrab, &s, &video, &[pcm(), device("m", "Mic")]);
        assert!(two.iter().any(|arg| arg.starts_with("[0:a][1:a]amix=inputs=2")), "{two:?}");

        s.camera = Some(laqta_domain::record::CameraOverlay {
            enabled: true,
            device: "Cam".into(),
            shape: laqta_domain::record::CameraShape::Rectangle,
            corner: laqta_domain::record::Corner::TopLeft,
            size_percent: 25,
            margin: 8,
        });
        let args = record(Host::Windows, WindowsCapture::Ddagrab, &s, &video, &[device("m", "Mic")]);
        let graph = args.iter().skip_while(|arg| *arg != "-filter_complex").nth(1).expect("a filter graph");
        assert!(graph.starts_with(source) && graph.contains("[base];[1:v]"), "{graph}");

        // `gdigrab` reads the desktop, whatever the GPU.
        s.camera = None;
        let args = record(Host::Windows, WindowsCapture::Gdigrab, &s, &video, &[]);
        assert!(seq(&args, &["-map", "0:v"]) && !args.iter().any(|arg| arg.contains("ddagrab")), "{args:?}");
    }

    #[test]
    fn ddagrab_hides_cursor_when_asked() {
        let mut s = spec(VideoCodec::X264, Quality::Default);
        s.show_cursor = false;
        let args = record(Host::Windows, WindowsCapture::Ddagrab, &s, &windows_target(), &[]);
        assert!(args.iter().any(|arg| arg.ends_with("draw_mouse=0")));
    }

    #[test]
    fn gdigrab_fallback_uses_desktop_offsets_and_no_download_filter() {
        let args = record(Host::Windows, WindowsCapture::Gdigrab, &spec(VideoCodec::X264, Quality::Default), &windows_target(), &[]);
        assert!(seq(
            &args,
            &[
                "-f",
                "gdigrab",
                "-framerate",
                "30",
                "-offset_x",
                "1930",
                "-offset_y",
                "-50",
                "-video_size",
                "640x480",
                "-draw_mouse",
                "1",
                "-i",
                "desktop"
            ]
        ));
        assert!(!args.iter().any(|arg| arg == "-init_hw_device"));
        assert!(
            seq(
                &args,
                &[
                    "-vf",
                    "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv"
                ]
            ),
            "only the colour conversion, no hwdownload"
        );
    }

    #[test]
    fn x11grab_target_takes_display_and_offset() {
        let args = record(Host::Linux, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &x11_target(), &[]);
        assert!(seq(&args, &["-f", "x11grab", "-framerate", "30", "-video_size", "1920x1080", "-draw_mouse", "1", "-i", ":0+100,200"]));
        assert!(
            seq(
                &args,
                &[
                    "-vf",
                    "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv"
                ]
            ),
            "only the colour conversion"
        );
    }

    #[test]
    fn macos_opens_a_microphone_through_avfoundation() {
        let args = record(
            Host::MacOs,
            WindowsCapture::Ddagrab,
            &spec(VideoCodec::X264, Quality::Default),
            &raw(),
            &[device("id", "MacBook Microphone")],
        );
        assert!(seq(&args, &["-f", "avfoundation", "-i", ":MacBook Microphone"]));
    }

    #[test]
    fn frames_with_piped_pcm_keep_the_shortest_hold_short() {
        let piped = AudioInputDesc::Pcm { rate: 48_000, channels: 2, pipe: "/s/sound.pcm".into() };
        let args = record(Host::MacOs, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &raw(), &[piped]);
        assert!(seq(&args, &["-f", "s16le", "-ar", "48000", "-ac", "2", "-i", "/s/sound.pcm"]));
        assert!(seq(&args, &["-shortest", "-shortest_buf_duration", "0.5"]));
        let mic = record(Host::Linux, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &raw(), &[device("m", "Mic")]);
        assert!(!mic.iter().any(|arg| arg == "-shortest_buf_duration"), "other recordings are unchanged");
    }

    #[test]
    fn raw_frames_read_bgra_from_stdin() {
        let args = record(Host::Linux, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &raw(), &[]);
        assert!(seq(&args, &["-f", "rawvideo", "-pix_fmt", "bgra", "-s", "64x48", "-r", "30", "-i", "-"]));
        assert!(!args.iter().any(|arg| arg == "-shortest"));
    }

    #[test]
    fn stdin_input_with_audio_adds_shortest() {
        let args =
            record(Host::Linux, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &raw(), &[device("mon", "Monitor")]);
        assert!(args.iter().any(|arg| arg == "-shortest"));
    }

    #[test]
    fn dshow_takes_the_device_name_on_windows() {
        let args = record(
            Host::Windows,
            WindowsCapture::Ddagrab,
            &spec(VideoCodec::X264, Quality::Default),
            &windows_target(),
            &[device("{0.0.1}", "Microphone (Realtek)")],
        );
        assert!(seq(&args, &["-f", "dshow", "-i", "audio=Microphone (Realtek)"]));
        let exact = r"@device_cm_{33D9A762-90C8-11D0-BD43-00A0C911CE86}\wave_{0A1B2C3D-0000-0000-0000-000000000000}";
        let args = record(
            Host::Windows,
            WindowsCapture::Ddagrab,
            &spec(VideoCodec::X264, Quality::Default),
            &windows_target(),
            &[device(exact, "Microphone (Realtek High Definition")],
        );
        assert!(args.iter().any(|arg| *arg == format!("audio={exact}")), "the exact dshow name wins over the cut friendly name");
        assert!(seq(&args, &["-map", "1:a"]));
    }

    #[test]
    fn pulse_takes_the_source_id_on_linux() {
        let args = record(
            Host::Linux,
            WindowsCapture::Ddagrab,
            &spec(VideoCodec::X264, Quality::Default),
            &x11_target(),
            &[device("alsa_output.x.monitor", "Monitor")],
        );
        assert!(seq(&args, &["-f", "pulse", "-i", "alsa_output.x.monitor"]));
        assert!(seq(&args, &["-c:a", "aac", "-b:a", "192k"]));
    }

    fn muted(audio: &[AudioInputDesc], muted: &[AudioSource]) -> Vec<String> {
        let s = spec(VideoCodec::X264, Quality::Default);
        record_args_muted(Host::Linux, WindowsCapture::Ddagrab, VAAPI_DEVICE, &s, &x11_target(), audio, &out(), muted)
    }

    #[test]
    fn a_muted_device_stays_an_input_as_silence() {
        let mic = device("mic", "Mic");
        // Unmuted, or muted for another source: mapped as it is.
        assert!(seq(&muted(std::slice::from_ref(&mic), &[]), &["-map", "1:a"]));
        assert!(seq(&muted(std::slice::from_ref(&mic), &[AudioSource::System]), &["-map", "1:a"]));
        // Muted: the same input through volume=0, so the segments still join.
        let args = muted(std::slice::from_ref(&mic), &[AudioSource::Microphone]);
        assert!(seq(&args, &["-f", "pulse", "-i", "mic"]));
        assert!(seq(&args, &["-filter_complex", "[1:a]volume=0[aout]", "-map", "[aout]"]), "{args:?}");
    }

    #[test]
    fn a_muted_device_is_silenced_before_the_mix() {
        let monitor = AudioInputDesc::Device { id: "mon".into(), name: "Monitor".into(), loopback: true };
        let args = muted(&[device("mic", "Mic"), monitor], &[AudioSource::System]);
        let mix = "[2:a]volume=0[q2];[1:a][q2]amix=inputs=2:normalize=0,alimiter=limit=0.97:level=0[aout]";
        assert!(seq(&args, &["-filter_complex", mix]), "{args:?}");
    }

    #[test]
    fn pcm_is_not_silenced_by_ffmpeg() {
        let args = muted(&[pcm()], &[AudioSource::System]);
        assert!(!args.iter().any(|arg| arg.contains("volume=0")), "{args:?}");
    }

    #[test]
    fn pcm_on_stdin_with_target_video_uses_shortest() {
        let args = record(Host::Windows, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &windows_target(), &[pcm()]);
        assert!(seq(&args, &["-f", "s16le", "-ar", "48000", "-ac", "2", "-i", "-"]));
        assert!(seq(&args, &["-map", "1:a"]));
        assert!(args.iter().any(|arg| arg == "-shortest"));
    }

    #[test]
    fn several_audio_inputs_are_mixed_and_shortest_follows_stdin() {
        let plain = record(
            Host::Linux,
            WindowsCapture::Ddagrab,
            &spec(VideoCodec::X264, Quality::Default),
            &x11_target(),
            &[device("a", "A"), device("b", "B")],
        );
        assert!(seq(
            &plain,
            &["-filter_complex", "[1:a][2:a]amix=inputs=2:normalize=0,alimiter=limit=0.97:level=0[aout]", "-map", "[aout]"]
        ));
        assert!(!plain.iter().any(|arg| arg.contains("duration=shortest")));

        let with_pcm = record(
            Host::Windows,
            WindowsCapture::Ddagrab,
            &spec(VideoCodec::X264, Quality::Default),
            &windows_target(),
            &[pcm(), device("m", "Mic")],
        );
        assert!(seq(
            &with_pcm,
            &[
                "-filter_complex",
                "[1:a][2:a]amix=inputs=2:duration=shortest:normalize=0,alimiter=limit=0.97:level=0[aout]",
                "-map",
                "[aout]"
            ]
        ));
    }

    #[test]
    fn x264_and_x265_use_crf_and_yuv420p() {
        let x264 = quality_of(VideoCodec::X264, Quality::Crf(20));
        assert!(seq(&x264, &["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p"]));
        let x265 = quality_of(VideoCodec::X265, Quality::Bitrate(4000));
        assert!(seq(
            &x265,
            &["-c:v", "libx265", "-preset", "veryfast", "-b:v", "4000k", "-maxrate", "6000k", "-bufsize", "8000k", "-pix_fmt", "yuv420p"]
        ));
    }

    /// The value of the `-vf` option, if there is one.
    fn video_filters(args: &[String]) -> Option<&str> {
        args.iter().skip_while(|arg| *arg != "-vf").nth(1).map(String::as_str)
    }

    fn has_tags(args: &[String]) -> bool {
        args.iter().any(|arg| arg == "-colorspace" || arg == "-color_primaries" || arg == "-color_trc")
    }

    fn transcode_to(codec: VideoCodec) -> Vec<String> {
        let spec = TranscodeSpec { codec: Some(codec), ..TranscodeSpec::default() };
        transcode_args(&spec, Path::new("/in.mp4"), Path::new("/out.mp4"))
    }

    #[test]
    fn every_encoder_is_tagged_bt709_except_the_animation_intermediate() {
        for codec in VideoCodec::ALL {
            let expected = !codec.is_animation();
            let args = quality_of(codec, Quality::Default);
            assert_eq!(seq(&args, &BT709_TAGS), expected, "{codec:?} tags: {args:?}");
            let converts = video_filters(&args).is_some_and(|vf| vf.contains(BT709_SCALE));
            assert_eq!(converts, expected, "{codec:?} conversion: {args:?}");
            assert_eq!(has_tags(&args), expected, "{codec:?}: all three tags or none");
        }
    }

    /// A transcoded file may be HDR10 or BT.601: it keeps its colours and its own tags.
    #[test]
    fn a_transcode_neither_converts_nor_retags_the_colours() {
        for codec in VideoCodec::ALL.into_iter().filter(|codec| !codec.is_animation()) {
            let args = transcode_to(codec);
            assert!(!has_tags(&args), "{codec:?}: {args:?}");
            assert!(!video_filters(&args).is_some_and(|vf| vf.contains("bt709")), "{codec:?}: {args:?}");
        }
        assert_eq!(video_filters(&transcode_to(VideoCodec::Vaapi)), Some("crop=trunc(iw/2)*2:trunc(ih/2)*2,format=nv12,hwupload"));
        assert!(seq(&transcode_to(VideoCodec::X264), &["-pix_fmt", "yuv420p"]));
    }

    #[test]
    fn the_bt709_conversion_ends_the_chain_in_the_encoders_pixel_format() {
        let x264 = quality_of(VideoCodec::X264, Quality::Crf(20));
        assert_eq!(
            video_filters(&x264),
            Some(
                "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv"
            )
        );
        assert!(seq(&x264, &["-pix_fmt", "yuv420p", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]));
        let vaapi = quality_of(VideoCodec::Vaapi, Quality::Crf(25));
        assert_eq!(
            video_filters(&vaapi),
            Some(
                "scale=out_color_matrix=bt709:out_range=tv,format=nv12,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv,hwupload"
            )
        );
        // The GPU encoders get the same conversion and tags: they used to take BGRA and tag nothing.
        for codec in [VideoCodec::Nvenc, VideoCodec::NvencHevc, VideoCodec::Amf, VideoCodec::Qsv] {
            let want = format!("{BT709_SCALE},format=nv12,{BT709_STAMP}");
            assert_eq!(video_filters(&quality_of(codec, Quality::Default)), Some(want.as_str()), "{codec:?}");
        }
    }

    #[test]
    fn camera_graph_converts_the_screen_to_yuv_before_the_overlay_and_tags_after_it() {
        use laqta_domain::record::{CameraOverlay, CameraShape, Corner};
        let camera = CameraOverlay {
            enabled: true,
            device: String::new(),
            shape: CameraShape::Rectangle,
            corner: Corner::TopLeft,
            size_percent: 25,
            margin: 8,
        };
        let graph_for = |codec: VideoCodec| {
            let mut s = spec(codec, Quality::Default);
            s.camera = Some(camera.clone());
            let args = record(Host::Linux, WindowsCapture::Ddagrab, &s, &raw(), &[]);
            args.iter().skip_while(|arg| *arg != "-filter_complex").nth(1).cloned().unwrap_or_default()
        };
        // The screen is YUV before the overlay, whatever the encoder; the encoder's format and stamp come after it.
        let base = "[0:v]scale=out_color_matrix=bt709:out_range=tv,format=yuv420p[base];";
        let stamp = "setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv";
        let x264 = graph_for(VideoCodec::X264);
        assert!(x264.starts_with(base), "{x264}");
        assert!(x264.ends_with(&format!("overlay=8:8:shortest=1,format=yuv420p,{stamp}[vout]")), "{x264}");
        let nvenc = graph_for(VideoCodec::Nvenc);
        assert!(nvenc.starts_with(base), "{nvenc}");
        assert!(nvenc.ends_with(&format!("overlay=8:8:shortest=1,format=nv12,{stamp}[vout]")), "{nvenc}");
        let vaapi = graph_for(VideoCodec::Vaapi);
        assert!(vaapi.starts_with(base), "{vaapi}");
        assert!(vaapi.ends_with(&format!("overlay=8:8:shortest=1,format=nv12,{stamp},hwupload[vout]")), "{vaapi}");
    }

    #[test]
    fn animation_intermediates_carry_no_colour_tags_or_conversion() {
        for codec in [VideoCodec::Gif, VideoCodec::WebP, VideoCodec::Apng] {
            let args = quality_of(codec, Quality::Default);
            assert!(!has_tags(&args), "{codec:?}");
            assert!(!args.iter().any(|arg| arg.contains("out_color_matrix")), "{codec:?}");
        }
    }

    #[test]
    fn vp8_and_vp9_use_libvpx_with_realtime_deadline() {
        let vp8 = quality_of(VideoCodec::Vp8, Quality::Crf(10));
        assert!(seq(&vp8, &["-c:v", "libvpx", "-crf", "10", "-b:v", VP8_CEILING, "-deadline", "realtime"]));
        let vp9 = quality_of(VideoCodec::Vp9, Quality::Default);
        assert!(seq(&vp9, &["-c:v", "libvpx-vp9", "-row-mt", "1", "-b:v", "0", "-crf", "30", "-deadline", "realtime"]));
        let vp9_bitrate = quality_of(VideoCodec::Vp9, Quality::Bitrate(2000));
        assert!(seq(&vp9_bitrate, &["-b:v", "2000k"]));
    }

    #[test]
    fn webm_codecs_take_opus_audio() {
        let s = spec(VideoCodec::Vp9, Quality::Default);
        let args = record(Host::Linux, WindowsCapture::Ddagrab, &s, &x11_target(), &[device("a", "A")]);
        assert!(seq(&args, &["-c:a", "libopus", "-b:a", "192k"]));
    }

    #[test]
    fn av1_uses_svt_preset_and_crf() {
        let args = quality_of(VideoCodec::Av1, Quality::Crf(35));
        assert!(seq(&args, &["-c:v", "libsvtav1", "-preset", "10", "-crf", "35", "-pix_fmt", "yuv420p"]));
    }

    #[test]
    fn xvid_is_mpeg4_with_xvid_tag_and_maps_crf_to_qscale() {
        let args = quality_of(VideoCodec::Xvid, Quality::Crf(99));
        assert!(seq(&args, &["-c:v", "mpeg4", "-vtag", "xvid", "-q:v", "31", "-pix_fmt", "yuv420p"]));
        let default = quality_of(VideoCodec::Xvid, Quality::Default);
        assert!(seq(&default, &["-c:v", "mpeg4", "-vtag", "xvid", "-pix_fmt", "yuv420p"]));
    }

    #[test]
    fn hardware_encoders_use_their_quality_flag() {
        let nvenc = quality_of(VideoCodec::Nvenc, Quality::Crf(23));
        assert!(seq(&nvenc, &["-c:v", "h264_nvenc", "-preset", "p4", "-rc", "vbr", "-b:v", "0", "-cq", "23", "-spatial-aq", "1"]));
        let hevc = quality_of(VideoCodec::NvencHevc, Quality::Bitrate(8000));
        assert!(seq(
            &hevc,
            &["-c:v", "hevc_nvenc", "-preset", "p4", "-rc", "vbr", "-b:v", "8000k", "-maxrate", "12000k", "-bufsize", "16000k"]
        ));
        let amf = quality_of(VideoCodec::Amf, Quality::Crf(22));
        assert!(seq(&amf, &["-c:v", "h264_amf", "-quality", "balanced", "-rc", "cqp", "-qp_i", "22", "-qp_p", "22"]));
        let qsv = quality_of(VideoCodec::Qsv, Quality::Crf(24));
        assert!(seq(&qsv, &["-c:v", "h264_qsv", "-preset", "medium", "-global_quality", "24"]));
        assert!(!amf.iter().any(|arg| arg == "-pix_fmt"));
    }

    #[test]
    fn vaapi_sets_device_nv12_upload_and_qp() {
        let s = spec(VideoCodec::Vaapi, Quality::Crf(25));
        let args = record(Host::Linux, WindowsCapture::Ddagrab, &s, &x11_target(), &[]);
        assert!(seq(&args, &["-vaapi_device", "/dev/dri/renderD128"]));
        assert!(seq(
            &args,
            &[
                "-vf",
                "scale=out_color_matrix=bt709:out_range=tv,format=nv12,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv,hwupload"
            ]
        ));
        assert!(seq(&args, &["-c:v", "h264_vaapi", "-rc_mode", "CQP", "-qp", "25"]));
        let device = args.iter().position(|arg| arg == "-vaapi_device").unwrap_or(usize::MAX);
        let first_input = args.iter().position(|arg| arg == "-i").unwrap_or(usize::MAX);
        assert!(device < first_input);
    }

    #[test]
    fn animations_record_lossless_without_sound() {
        for codec in [VideoCodec::Gif, VideoCodec::WebP, VideoCodec::Apng] {
            let args = record(
                Host::Windows,
                WindowsCapture::Ddagrab,
                &spec(codec, Quality::Crf(18)),
                &windows_target(),
                &[device("m", "Mic"), pcm()],
            );
            assert!(seq(&args, &["-c:v", "libx264rgb", "-crf", "0", "-preset", "ultrafast"]), "{codec:?}");
            assert!(!args.iter().any(|arg| arg == "-c:a" || arg == "-shortest"), "{codec:?}");
            assert!(!args.iter().any(|arg| arg == "dshow"), "{codec:?}");
            assert!(!args.iter().any(|arg| arg.contains("amix")), "{codec:?}");
        }
    }

    #[test]
    fn custom_args_go_before_the_segment_output() {
        let mut s = spec(VideoCodec::X264, Quality::Default);
        s.custom_args = "-tune film -x264-params 'a=b c' \"d e\"".into();
        let args = record(Host::Linux, WindowsCapture::Ddagrab, &s, &x11_target(), &[]);
        assert!(seq(&args, &["-tune", "film", "-x264-params", "a=b c", "d e"]));
        let custom = args.iter().position(|arg| arg == "-tune").unwrap_or(usize::MAX);
        let segment = args.iter().rposition(|arg| arg == "matroska").unwrap_or(0);
        assert!(custom < segment);
    }

    #[test]
    fn audio_only_maps_video_and_leaves_audio_unset_when_none() {
        let args = record(Host::Linux, WindowsCapture::Ddagrab, &spec(VideoCodec::X264, Quality::Default), &x11_target(), &[]);
        assert!(seq(&args, &["-map", "0:v"]));
        assert!(!args.iter().any(|arg| arg == "-c:a"));
    }

    #[test]
    fn codec_names_match_the_table() {
        let expected = [
            (VideoCodec::X264, "libx264"),
            (VideoCodec::X265, "libx265"),
            (VideoCodec::Vp8, "libvpx"),
            (VideoCodec::Vp9, "libvpx-vp9"),
            (VideoCodec::Av1, "libsvtav1"),
            (VideoCodec::Xvid, "mpeg4"),
            (VideoCodec::Nvenc, "h264_nvenc"),
            (VideoCodec::NvencHevc, "hevc_nvenc"),
            (VideoCodec::Amf, "h264_amf"),
            (VideoCodec::Qsv, "h264_qsv"),
            (VideoCodec::NvencAv1, "av1_nvenc"),
            (VideoCodec::AmfHevc, "hevc_amf"),
            (VideoCodec::AmfAv1, "av1_amf"),
            (VideoCodec::QsvHevc, "hevc_qsv"),
            (VideoCodec::QsvAv1, "av1_qsv"),
            (VideoCodec::Vaapi, "h264_vaapi"),
            (VideoCodec::VaapiHevc, "hevc_vaapi"),
            (VideoCodec::VaapiAv1, "av1_vaapi"),
            (VideoCodec::VtH264, "h264_videotoolbox"),
            (VideoCodec::VtHevc, "hevc_videotoolbox"),
            (VideoCodec::Gif, "libx264rgb"),
            (VideoCodec::WebP, "libx264rgb"),
            (VideoCodec::Apng, "libx264rgb"),
        ];
        assert_eq!(expected.len(), VideoCodec::ALL.len());
        for (codec, encoder) in expected {
            let args = quality_of(codec, Quality::Default);
            assert!(seq(&args, &["-c:v", encoder]), "{codec:?} should use {encoder}");
        }
    }

    #[test]
    fn gif_palette_run_reads_the_clip_once_and_writes_one_png() {
        let s = RecordSpec { fps: 15, gif_max_width: 0, ..spec(VideoCodec::Gif, Quality::Default) };
        let args = palette_args(Path::new("/work/merged.mkv"), &s, Path::new("/work/palette.png"));
        assert_eq!(
            args,
            [
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostats",
                "-i",
                "/work/merged.mkv",
                "-vf",
                "fps=15,palettegen=stats_mode=diff",
                "-update",
                "1",
                "/work/palette.png"
            ]
        );
    }

    #[test]
    fn gif_paletteuse_run_maps_the_clip_through_the_palette() {
        let s = RecordSpec { fps: 15, gif_max_width: 0, ..spec(VideoCodec::Gif, Quality::Default) };
        let args = paletteuse_args(Path::new("/work/merged.mkv"), Path::new("/work/palette.png"), &s, Path::new("/out/clip.gif.part"));
        assert_eq!(
            args,
            [
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostats",
                "-i",
                "/work/merged.mkv",
                "-i",
                "/work/palette.png",
                "-filter_complex",
                "[0:v]fps=15[x];[x][1:v]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle",
                "-f",
                "gif",
                "/out/clip.gif.part"
            ]
        );
        // No `split`: it would buffer the whole clip.
        assert!(!args.iter().any(|arg| arg.contains("split")));
    }

    /// A GIF spec of `width` pixels across, with the limit `max`.
    /// The flags an encoder reads for constant quality: a mode has exactly one of them.
    const CQ_FLAGS: [&str; 6] = ["-crf", "-cq", "-qp", "-qp_i", "-global_quality", "-q:v"];

    fn cq_flags(args: &[String]) -> usize {
        args.iter().filter(|a| CQ_FLAGS.contains(&a.as_str())).count()
    }

    fn has_bitrate(args: &[String]) -> bool {
        args.windows(2).any(|w| w[0] == "-b:v" && w[1].ends_with('k'))
    }

    #[test]
    fn each_quality_is_exactly_one_rate_control_mode_for_every_codec() {
        let levels = [QualityLevel::Small, QualityLevel::Balanced, QualityLevel::High, QualityLevel::Best];
        for codec in VideoCodec::ALL.into_iter().filter(|c| !c.is_animation()) {
            for level in levels {
                let args = quality_of(codec, Quality::Level(level));
                assert_eq!(cq_flags(&args), 1, "{codec:?} {level:?}: {args:?}");
                assert!(!has_bitrate(&args), "{codec:?} {level:?}: {args:?}");
            }
            let crf = quality_of(codec, Quality::Crf(23));
            assert_eq!(cq_flags(&crf), 1, "{codec:?} Crf: {crf:?}");
            assert!(!has_bitrate(&crf), "{codec:?} Crf: {crf:?}");
            let bitrate = quality_of(codec, Quality::Bitrate(4000));
            assert_eq!(cq_flags(&bitrate), 0, "{codec:?} Bitrate: {bitrate:?}");
            assert!(has_bitrate(&bitrate), "{codec:?} Bitrate: {bitrate:?}");
            let default = quality_of(codec, Quality::Default);
            assert!(cq_flags(&default) <= 1 && !has_bitrate(&default), "{codec:?} Default: {default:?}");
        }
    }

    /// The area is taller than the limit; the screen may give less of it, so the filter looks at the frame.
    #[test]
    fn the_height_limit_never_enlarges() {
        let mut s = spec(VideoCodec::X264, Quality::Default);
        s.area.height = 1000;
        s.encode.max_height = 720;
        let args = record(Host::Linux, WindowsCapture::Ddagrab, &s, &x11_target(), &[]);
        assert!(video_filters(&args).is_some_and(|f| f.starts_with("scale=-2:'min(ih,720)':flags=lanczos,")), "{args:?}");
    }

    #[test]
    fn a_lower_crf_is_better_on_videotoolbox_too() {
        for codec in [VideoCodec::VtH264, VideoCodec::VtHevc] {
            for (crf, quality) in [(0, "100"), (19, "72"), (23, "60"), (28, "45"), (63, "1")] {
                let args = quality_of(codec, Quality::Crf(crf));
                assert!(seq(&args, &["-q:v", quality]), "{codec:?} {crf}: {args:?}");
            }
        }
    }

    #[test]
    fn default_options_keep_software_video_args_as_they_were() {
        let cases: [(VideoCodec, &[&str]); 5] = [
            (VideoCodec::X264, &["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p"]),
            (VideoCodec::X265, &["-c:v", "libx265", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p"]),
            (VideoCodec::Vp8, &["-c:v", "libvpx", "-crf", "20", "-b:v", VP8_CEILING, "-deadline", "realtime", "-pix_fmt", "yuv420p"]),
            (
                VideoCodec::Vp9,
                &["-c:v", "libvpx-vp9", "-row-mt", "1", "-crf", "20", "-b:v", "0", "-deadline", "realtime", "-pix_fmt", "yuv420p"],
            ),
            (VideoCodec::Av1, &["-c:v", "libsvtav1", "-preset", "10", "-crf", "20", "-pix_fmt", "yuv420p"]),
        ];
        for (codec, expected) in cases {
            let args = quality_of(codec, Quality::Crf(20));
            assert!(seq(&args, expected), "{codec:?}: {args:?}");
        }
        let xvid = quality_of(VideoCodec::Xvid, Quality::Crf(20));
        assert!(seq(&xvid, &["-c:v", "mpeg4", "-vtag", "xvid"]), "Xvid: {xvid:?}");
    }

    #[test]
    fn hardware_encoders_get_their_argv_on_windows_linux_and_macos() {
        let encoders = [
            (VideoCodec::Nvenc, "h264_nvenc"),
            (VideoCodec::NvencHevc, "hevc_nvenc"),
            (VideoCodec::NvencAv1, "av1_nvenc"),
            (VideoCodec::Amf, "h264_amf"),
            (VideoCodec::AmfHevc, "hevc_amf"),
            (VideoCodec::AmfAv1, "av1_amf"),
            (VideoCodec::Qsv, "h264_qsv"),
            (VideoCodec::QsvHevc, "hevc_qsv"),
            (VideoCodec::QsvAv1, "av1_qsv"),
            (VideoCodec::Vaapi, "h264_vaapi"),
            (VideoCodec::VaapiHevc, "hevc_vaapi"),
            (VideoCodec::VaapiAv1, "av1_vaapi"),
            (VideoCodec::VtH264, "h264_videotoolbox"),
            (VideoCodec::VtHevc, "hevc_videotoolbox"),
        ];
        for codec in VideoCodec::ALL.into_iter().filter(|c| c.vendor().is_some()) {
            assert!(encoders.iter().any(|row| row.0 == codec), "{codec:?} has no encoder row");
        }
        for (codec, encoder) in encoders {
            for host in [Host::Windows, Host::Linux, Host::MacOs] {
                let args = record(host, WindowsCapture::Ddagrab, &spec(codec, Quality::Crf(23)), &x11_target(), &[]);
                assert!(seq(&args, &["-c:v", encoder]), "{codec:?} on {host:?}: {args:?}");
            }
        }
    }

    fn gif_spec(width: u32, max: u32) -> RecordSpec {
        RecordSpec {
            area: PhysRect { x: 0, y: 0, width, height: width / 2 },
            gif_max_width: max,
            fps: 15,
            ..spec(VideoCodec::Gif, Quality::Default)
        }
    }

    #[test]
    fn a_gif_scales_only_when_the_area_is_wider_than_the_limit() {
        assert_eq!(gif_scale_width(&gif_spec(1920, 1280)), Some(1280), "wider than the limit");
        assert_eq!(gif_scale_width(&gif_spec(1281, 1280)), Some(1280), "one pixel wider");
        assert_eq!(gif_scale_width(&gif_spec(1280, 1280)), None, "exactly the limit");
        assert_eq!(gif_scale_width(&gif_spec(640, 1280)), None, "narrower than the limit");
        assert_eq!(gif_scale_width(&gif_spec(3840, 0)), None, "0 means no limit");
    }

    #[test]
    fn a_scaled_gif_scales_in_both_runs_and_an_unscaled_one_in_neither() {
        let (merged, pal, out) = (Path::new("/work/merged.mkv"), Path::new("/work/palette.png"), Path::new("/out/clip.gif.part"));
        let scaled = gif_spec(1920, 1280);
        let palette = palette_args(merged, &scaled, pal);
        assert!(seq(&palette, &["-vf", "fps=15,scale=1280:-2:flags=lanczos,palettegen=stats_mode=diff"]), "{palette:?}");
        let paletteuse = paletteuse_args(merged, pal, &scaled, out);
        assert!(
            seq(
                &paletteuse,
                &[
                    "-filter_complex",
                    "[0:v]fps=15,scale=1280:-2:flags=lanczos[x];[x][1:v]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"
                ]
            ),
            "{paletteuse:?}"
        );

        let unscaled = gif_spec(1920, 0);
        assert_eq!(gif_scale_width(&unscaled), None);
        for args in [palette_args(merged, &unscaled, pal), paletteuse_args(merged, pal, &unscaled, out)] {
            assert!(!args.iter().any(|arg| arg.contains("lanczos")), "no limit, no scale filter: {args:?}");
        }
    }

    #[test]
    fn webp_and_apng_conversion_args() {
        let webp = animation_args(&spec(VideoCodec::WebP, Quality::Default), Path::new("/w/m.mkv"), Path::new("/o/a.webp.part"));
        assert!(seq(&webp, &["-c:v", "libwebp_anim", "-loop", "0", "-lossless", "0", "-q:v", "75", "-f", "webp", "/o/a.webp.part"]));
        let apng = animation_args(&spec(VideoCodec::Apng, Quality::Default), Path::new("/w/m.mkv"), Path::new("/o/a.png.part"));
        assert!(seq(&apng, &["-plays", "0", "-f", "apng", "/o/a.png.part"]));
    }

    #[test]
    fn transcode_trims_scales_and_resamples() {
        let spec = TranscodeSpec {
            codec: Some(VideoCodec::X264),
            quality: Quality::Crf(23),
            fps: Some(15),
            start_secs: Some(1.5),
            duration_secs: Some(2.0),
            width: Some(640),
            single_frame: false,
            extra_args: String::new(),
            audio_mono: false,
            fit: None,
        };
        let args = transcode_args(&spec, Path::new("/in.mp4"), Path::new("/out.mp4"));
        assert!(seq(&args, &["-ss", "1.500", "-i", "/in.mp4"]));
        assert!(seq(&args, &["-vf", "scale=640:-2"]));
        assert!(seq(&args, &["-c:v", "libx264", "-preset", "veryfast", "-crf", "23", "-pix_fmt", "yuv420p"]));
        assert!(seq(&args, &["-c:a", "aac", "-b:a", "192k"]));
        assert!(seq(&args, &["-r", "15"]));
        assert!(seq(&args, &["-t", "2.000", "/out.mp4"]));
    }

    #[test]
    fn a_converted_hevc_mp4_plays_on_apple_devices() {
        let spec = TranscodeSpec { codec: Some(VideoCodec::X265), ..TranscodeSpec::default() };
        let args = transcode_args(&spec, Path::new("/in.mkv"), Path::new("/out.mp4"));
        assert!(seq(&args, &["-movflags", "+faststart", "-tag:v", "hvc1"]), "{args:?}");
        let mkv = transcode_args(&spec, Path::new("/in.mp4"), Path::new("/out.mkv"));
        assert!(!mkv.iter().any(|arg| arg == "hvc1"));
    }

    #[test]
    fn a_trim_keeps_an_animation_in_its_format() {
        for (output, expected) in
            [("/o.webp", "libwebp_anim"), ("/o.apng", "apng"), ("/o.GIF", "-filter_complex"), ("/o.webm", "libvpx-vp9")]
        {
            let args = transcode_args(&TranscodeSpec::default(), Path::new("/in"), Path::new(output));
            assert!(args.iter().any(|arg| arg == expected), "{output}: {args:?}");
        }
    }

    #[test]
    fn transcode_default_codec_is_x264() {
        let spec = TranscodeSpec::default();
        let args = transcode_args(&spec, Path::new("/in.mp4"), Path::new("/out.mp4"));
        assert!(seq(&args, &["-c:v", "libx264"]));
        assert!(!args.iter().any(|arg| arg == "-ss" || arg == "-t"));
    }

    #[test]
    fn thumbnail_extracts_one_frame_without_encoder() {
        let spec = TranscodeSpec { start_secs: Some(0.5), single_frame: true, width: Some(320), ..TranscodeSpec::default() };
        let args = transcode_args(&spec, Path::new("/in.mp4"), Path::new("/thumb.png"));
        assert!(seq(&args, &["-ss", "0.500", "-i", "/in.mp4"]));
        assert!(seq(&args, &["-vf", "scale=320:-2", "-frames:v", "1", "-q:v", "2", "-an", "/thumb.png"]));
        assert!(!args.iter().any(|arg| arg == "-c:v"));
    }

    #[test]
    fn transcode_gif_uses_palette_and_scale() {
        let spec = TranscodeSpec { codec: Some(VideoCodec::Gif), fps: Some(10), width: Some(480), ..TranscodeSpec::default() };
        let args = transcode_args(&spec, Path::new("/in.mp4"), Path::new("/out.gif"));
        assert!(seq(
            &args,
            &[
                "-filter_complex",
                "scale='min(iw,480)':-2:flags=lanczos,fps=10,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5",
                "-an",
                "/out.gif"
            ]
        ));
    }

    #[test]
    fn a_gif_transcode_is_two_runs_with_the_same_trim_and_scale() {
        let spec = TranscodeSpec {
            codec: Some(VideoCodec::Gif),
            fps: Some(10),
            width: Some(480),
            start_secs: Some(1.5),
            duration_secs: Some(3.0),
            ..TranscodeSpec::default()
        };
        let palette = transcode_palette_args(&spec, Path::new("/in.mp4"), Path::new("/p.png"));
        assert!(
            seq(
                &palette,
                &[
                    "-ss",
                    "1.500",
                    "-t",
                    "3.000",
                    "-i",
                    "/in.mp4",
                    "-vf",
                    "scale='min(iw,480)':-2:flags=lanczos,fps=10,palettegen=stats_mode=diff"
                ]
            ),
            "{palette:?}"
        );
        let gif = transcode_gif_args(&spec, Path::new("/in.mp4"), Path::new("/p.png"), Path::new("/out.gif"));
        assert!(seq(&gif, &["-ss", "1.500", "-i", "/in.mp4", "-i", "/p.png"]), "{gif:?}");
        assert!(
            seq(
                &gif,
                &[
                    "[0:v]scale='min(iw,480)':-2:flags=lanczos,fps=10[x];[x][1:v]paletteuse=dither=bayer:bayer_scale=5",
                    "-an",
                    "-t",
                    "3.000"
                ]
            ),
            "{gif:?}"
        );
        assert_eq!(gif.last().map(String::as_str), Some("/out.gif"));
    }

    #[test]
    fn concat_list_quotes_names_for_the_demuxer() {
        let list = concat_list(&["seg-0001.mkv".to_owned(), "it's.mkv".to_owned()]);
        assert_eq!(list, "file 'seg-0001.mkv'\nfile 'it'\\''s.mkv'\n");
    }

    #[test]
    fn concat_copies_and_names_the_container() {
        let args = concat_args("list.txt", "/out/clip.mp4", None, Some(VideoCodec::X264));
        assert!(seq(&args, &["-f", "concat", "-safe", "0", "-i", "list.txt", "-c", "copy", "-movflags", "+faststart", "/out/clip.mp4"]));
        let intermediate = concat_args("list.txt", "/work/merged.mkv", Some("matroska"), Some(VideoCodec::Gif));
        assert!(seq(&intermediate, &["-c", "copy", "-f", "matroska", "/work/merged.mkv"]));
    }

    #[test]
    fn packet_count_demuxes_the_video_stream_only() {
        let args = packet_count_args(Path::new("/seg.mkv"));
        assert!(seq(
            &args,
            &["-count_packets", "-select_streams", "v:0", "-show_entries", "stream=nb_read_packets", "-of", "csv=p=0", "/seg.mkv"]
        ));
        assert!(!args.iter().any(|arg| arg == "-count_frames"));
    }

    #[test]
    fn probe_prints_json_for_the_input() {
        let args = probe_args(Path::new("/clip.mp4"));
        assert_eq!(args.last().map(String::as_str), Some("/clip.mp4"));
        assert!(seq(&args, &["-print_format", "json", "-show_format", "-show_streams"]));
    }

    #[test]
    fn a_fit_keeps_the_mono_choice_at_any_rate() {
        let fit = laqta_domain::record::FitPlan { video_kbps: 900, audio_kbps: 320, height: None };
        let spec = TranscodeSpec { codec: Some(VideoCodec::Vp9), audio_mono: true, fit: Some(fit), ..TranscodeSpec::default() };
        let args = transcode_args(&spec, Path::new("/a.webm"), Path::new("/b.webm"));
        assert!(seq(&args, &["-c:a", "libopus", "-b:a", "256k", "-ac", "1"]), "{args:?}");
    }

    #[test]
    fn forced_keyframes_can_be_seeked_to_on_hardware() {
        for (codec, flag) in [
            (VideoCodec::NvencAv1, Some("-forced-idr")),
            (VideoCodec::AmfHevc, Some("-forced_idr")),
            (VideoCodec::Qsv, Some("-forced_idr")),
            (VideoCodec::X264, None),
        ] {
            let mut s = spec(codec, Quality::Default);
            (s.encode.skip_unchanged, s.encode.keyframe_secs) = (true, 2);
            let args = record(Host::Windows, WindowsCapture::Ddagrab, &s, &windows_target(), &[]);
            assert!(args.iter().any(|arg| arg == "-force_key_frames"), "{args:?}");
            assert_eq!(args.iter().map(String::as_str).find(|arg| arg.starts_with("-forced")), flag, "{codec:?}");
        }
    }

    #[test]
    fn arguments_that_choose_the_video_encoder_are_found() {
        for args in ["-c:v libx264", "-vcodec libx264", "-crf 20 -codec:v:0 libx264", "-c copy"] {
            assert!(overrides_video_codec(args), "{args}");
        }
        for args in ["", "-c:a aac", "-crf 20 -x265-params c=1"] {
            assert!(!overrides_video_codec(args), "{args}");
        }
    }

    #[test]
    fn split_args_handles_quotes_and_backslashes() {
        assert_eq!(split_args("-a  'b c' \"d\\\"e\" f\\ g"), ["-a", "b c", "d\"e", "f g"]);
        assert_eq!(split_args(r"-i C:\clips\in.mp4"), ["-i", r"C:\clips\in.mp4"]);
        assert_eq!(split_args("\"\" x"), ["", "x"]);
        assert!(split_args("   ").is_empty());
    }
}
