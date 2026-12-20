//! The settings window's text fields read back into `Settings`: the inverse of `settings_reset::InputTexts::of`.

use std::fmt;
use std::path::PathBuf;

use laqta_domain::Settings;
use laqta_domain::color::Rgba;
use laqta_domain::geometry::{Monitor, PhysRect};
use laqta_domain::record::{Quality, VideoCodec};
use laqta_domain::settings::{AutoCaptureOptions, limits};
use laqta_domain::workflow::BeautifySettings;

use crate::presenters::settings_numbers::{NumberError, parse_bounded, parse_bounded_or};
use crate::presenters::settings_reset::{InputTexts, megabytes, shadow_percent};

/// A field the settings window refuses: its name and what is wrong with its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldError {
    pub field: &'static str,
    pub message: String,
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

/// Writes the window's text into `s`, field by field, the way `InputTexts::of` read them. The first
/// refused field stops the write: the fields before it are already in `s`.
pub fn apply(texts: &InputTexts, s: &mut Settings) -> Result<(), FieldError> {
    if texts.dir.is_empty() {
        return Err(FieldError { field: "Screenshots folder", message: "Choose a folder for screenshots".into() });
    }
    s.screenshots_dir = texts.dir.as_str().into();
    let d = &mut s.defaults;
    d.naming.pattern = texts.pattern.clone();
    d.naming.window_pattern = texts.window_pattern.clone();
    d.naming.subfolder = texts.subfolder.clone();
    d.image.jpeg_quality = bounded(&texts.jpeg_quality, "JPEG quality", limits::JPEG_QUALITY, 90)? as u8;
    let kb = whole(&texts.auto_jpeg, "The JPEG size threshold")?;
    // The field shows whole KiB: a stored size it rounds to the same number stays as it was.
    if d.image.auto_jpeg_above_bytes.map(|b| b / 1024) != (kb > 0).then_some(u64::from(kb)) {
        d.image.auto_jpeg_above_bytes = (kb > 0).then_some(kb as u64 * 1024);
    }
    d.image.thumbnail_width = bounded(&texts.thumb_w, "Thumbnail width", limits::THUMBNAIL_PX, 0)?;
    d.image.thumbnail_height = bounded(&texts.thumb_h, "Thumbnail height", limits::THUMBNAIL_PX, 0)?;
    let b = &mut d.beautify;
    b.padding = bounded(&texts.beautify[0], "Padding", limits::BEAUTIFY_PADDING, 0)?;
    b.background = color(&texts.beautify[1], "Background color")?.unwrap_or(BeautifySettings::default().background);
    b.background_end = color(&texts.beautify[2], "Second color")?;
    b.corner_radius = bounded(&texts.beautify[3], "Corner radius", limits::BEAUTIFY_CORNERS, 0)?;
    b.shadow_size = bounded(&texts.beautify[4], "Shadow size", limits::BEAUTIFY_SHADOW, 0)?;
    let shadow = bounded(&texts.beautify[5], "Shadow strength", limits::BEAUTIFY_SHADOW_PERCENT, 0)?;
    // The field shows whole percents: a stored opacity it rounds to the same number stays as it was.
    if shadow != shadow_percent(b.shadow_opacity) {
        b.shadow_opacity = shadow as f32 / 100.0;
    }
    d.capture.delay_ms = bounded(&texts.delay, "Capture delay", limits::DELAY_MS, 0)?;
    d.capture.custom_window_title = texts.window_title.clone();
    d.capture.custom_region = parse_region(&texts.custom_region).map_err(|message| FieldError { field: "Custom region", message })?;
    d.general.custom_capture_sound = path(&texts.sound_capture);
    d.general.custom_task_sound = path(&texts.sound_task);
    d.general.custom_error_sound = path(&texts.sound_error);
    d.general.toast.duration_ms = bounded(&texts.toast_ms, "Notification time", limits::TOAST_DURATION_MS, 3000)?;
    d.general.toast.fade_ms = bounded(&texts.toast_fade, "Fade time", limits::TOAST_FADE_MS, 0)?;
    // An ending that is already stored blocks no save of other settings.
    // Refused on every system: a settings file goes with its user to Windows, which refuses these in a file name.
    if texts.thumb_suffix != d.image.thumbnail_suffix && texts.thumb_suffix.contains(laqta_domain::naming::not_in_file_names) {
        return Err(FieldError { field: "Thumbnail name ending", message: "It can't contain / \\ : * ? \" < > |".into() });
    }
    d.image.thumbnail_suffix = texts.thumb_suffix.clone();
    let region = &mut d.capture.region;
    region.magnifier_pixels = bounded(&texts.magnifier_pixels, "Magnifier size", limits::MAGNIFIER_PIXELS, 15)?;
    region.min_size = bounded(&texts.min_size, "Smallest selection", limits::MIN_SELECTION, 5)?;
    let r = &mut d.recording;
    r.fps = bounded(&texts.rec_fps, "Frame rate", limits::FPS, 30)?;
    r.gif_fps = bounded(&texts.rec_gif_fps, "GIF frame rate", limits::GIF_FPS, 15)?;
    // 0 (or nothing) keeps the recorded width.
    r.gif_max_width = match texts.rec_gif_max_width.trim() {
        "" | "0" => 0,
        text => bounded(text, "GIF maximum width", limits::GIF_MAX_WIDTH, 0)?,
    };
    // The draft says which kind of quality was chosen; only a custom one and a bitrate have a field.
    r.quality = match r.quality {
        Quality::Level(level) => Quality::Level(level),
        Quality::Bitrate(_) => Quality::Bitrate(bounded(&texts.rec_bitrate, "Bitrate", limits::BITRATE_KBPS, 8000)?),
        Quality::Crf(_) | Quality::Default if texts.rec_crf.trim().is_empty() => Quality::Default,
        Quality::Crf(_) | Quality::Default => {
            Quality::Crf(parse_bounded(&texts.rec_crf, limits::CRF.0, limits::CRF.1).map_err(|e| refused("Quality (CRF)", e))? as u8)
        }
    };
    // 0 (or nothing) leaves the recording as it is.
    r.encode.target_size_mb = match texts.rec_target_size.trim() {
        "" | "0" => 0,
        text => bounded(text, "Fit to a target size", limits::TARGET_SIZE_MB, 0)?,
    };
    r.encode.keyframe_secs = bounded(&texts.rec_keyframe, "Keyframe interval", limits::KEYFRAME_SECS, 0)?;
    // Its field shows only for a WebP.
    if r.gif_codec == VideoCodec::WebP {
        r.encode.webp_quality = bounded(&texts.rec_webp_quality, "WebP quality", limits::WEBP_QUALITY, 75)? as u8;
    }
    r.countdown_secs = bounded(&texts.rec_countdown, "Countdown", limits::COUNTDOWN_SECS, 0)?;
    r.fixed_duration_secs = bounded(&texts.rec_duration, "Fixed duration", limits::FIXED_DURATION_SECS, 0)?;
    r.microphone = (!texts.rec_microphone.is_empty()).then(|| texts.rec_microphone.clone());
    r.custom_args = texts.rec_args.clone();
    r.ffmpeg_path = texts.rec_ffmpeg.clone();
    r.camera.device = texts.rec_camera_device.clone();
    r.camera.size_percent = bounded(&texts.rec_camera_size, "Camera size", limits::CAMERA_SIZE_PERCENT, 25)? as u8;
    let o = &mut d.capture.scrolling;
    o.start_delay_ms = bounded(&texts.scroll[0], "Start delay", limits::DELAY_MS, 0)?;
    o.scroll_delay_ms = bounded(&texts.scroll[1], "Scroll delay", limits::SCROLL_DELAY_MS, 300)?;
    o.max_frames = bounded(&texts.scroll[2], "Maximum frames", limits::SCROLL_FRAMES, 50)?;
    o.scroll_amount = bounded(&texts.scroll[3], "Scroll amount", limits::SCROLL_AMOUNT, 2)?;
    o.ignore_top = bounded(&texts.scroll[4], "Fixed rows at the top", limits::IGNORE_ROWS, 0)?;
    o.ignore_bottom = bounded(&texts.scroll[5], "Fixed rows at the bottom", limits::IGNORE_ROWS, 0)?;
    s.cloud.analyzer.base_url = texts.cloud[0].clone();
    s.cloud.analyzer.model = texts.cloud[1].clone();
    s.cloud.analyzer.prompt = texts.cloud[2].clone();
    let (min_s, max_s) = (AutoCaptureOptions::MIN_INTERVAL_MS / 1000, AutoCaptureOptions::MAX_INTERVAL_MS / 1000);
    let secs = bounded(&texts.auto_interval, "Capture every (seconds)", (min_s, max_s), 60)?;
    // The field shows whole seconds: a stored interval it rounds to the same number stays as it was.
    if secs != s.auto_capture.interval_ms / 1000 {
        s.auto_capture.interval_ms = secs * 1000;
    }
    s.auto_capture.count = whole(&texts.auto_count, "Auto-capture count")?;
    d.upload.clipboard_format = texts.clipboard_format.clone();
    let mb = u64::from(bounded(&texts.large_file, "Ask before uploading more than", limits::LARGE_FILE_MB, 0)?);
    let stored = d.upload.large_file_warning_bytes;
    // The field shows whole megabytes: a stored size it rounds to the same number stays as it was.
    if mb == 0 || stored == 0 || megabytes(stored) != mb {
        d.upload.large_file_warning_bytes = mb * 1024 * 1024;
    }
    d.upload.retries = bounded(&texts.retries, "Retries", limits::RETRIES, 2)?;
    Ok(())
}

/// A whole number from `min` to `max`; an empty field is `empty`.
fn bounded(text: &str, field: &'static str, (min, max): (u32, u32), empty: u32) -> Result<u32, FieldError> {
    parse_bounded_or(text, min, max, empty).map_err(|e| refused(field, e))
}

/// A whole number with no upper limit; an empty field is 0.
fn whole(text: &str, field: &'static str) -> Result<u32, FieldError> {
    bounded(text, field, (0, u32::MAX), 0)
}

fn refused(field: &'static str, e: NumberError) -> FieldError {
    FieldError { field, message: e.to_string() }
}

/// A typed color; an empty field is none.
fn color(text: &str, field: &'static str) -> Result<Option<Rgba>, FieldError> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let refused = || FieldError { field, message: "Type a color such as #6a5acd".into() };
    laqta_app::parse_color(text).map(Some).ok_or_else(refused)
}

/// A file typed into the window; an empty field is no file.
fn path(text: &str) -> Option<PathBuf> {
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// The monitors a custom area can be measured from: the whole desktop, each connected one by name, left to
/// right, and the `saved` one when it is not connected. Two of one name are told apart by their IDs.
pub fn area_monitors(monitors: &[Monitor], saved: Option<&str>) -> Vec<(Option<String>, String)> {
    let mut sorted: Vec<&Monitor> = monitors.iter().collect();
    sorted.sort_by_key(|m| (m.rect.x, m.rect.y));
    let label = |m: &Monitor| match m.name.as_str() {
        "" => m.id.0.clone(),
        name if sorted.iter().filter(|other| other.name == name).count() > 1 && name != m.id.0 => format!("{name} ({})", m.id.0),
        name => name.to_owned(),
    };
    let connected = sorted.iter().map(|m| (Some(m.id.0.clone()), label(m)));
    let missing = saved.filter(|id| !sorted.iter().any(|m| m.id.0 == *id)).map(|id| (Some(id.to_owned()), format!("{id} (not connected)")));
    std::iter::once((None, "Whole desktop".to_owned())).chain(connected).chain(missing).collect()
}

/// "x, y, width, height" → a rect; empty → None.
pub fn parse_region(text: &str) -> Result<Option<PhysRect>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let parts: Vec<&str> = text.split(',').map(str::trim).collect();
    let bad = || "Enter four numbers: x, y, width, height".to_string();
    if parts.len() != 4 {
        return Err(bad());
    }
    let x = parts[0].parse::<i32>().map_err(|_| bad())?;
    let y = parts[1].parse::<i32>().map_err(|_| bad())?;
    let width = parts[2].parse::<u32>().map_err(|_| bad())?;
    let height = parts[3].parse::<u32>().map_err(|_| bad())?;
    if width == 0 || height == 0 {
        return Err(bad());
    }
    Ok(Some(PhysRect { x, y, width, height }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A settings value with a non-default text or number in every field the window shows.
    fn every_field_set() -> Settings {
        let mut s = Settings::default_for(PathBuf::from("/home/u/Pictures"));
        s.screenshots_dir = "/home/u/Shots".into();
        let d = &mut s.defaults;
        d.naming.pattern = "{date}-{n}".into();
        d.naming.window_pattern = "{title}".into();
        d.naming.subfolder = "2026".into();
        d.image.jpeg_quality = 75;
        d.image.auto_jpeg_above_bytes = Some(512 * 1024);
        d.image.thumbnail_width = 200;
        d.image.thumbnail_height = 150;
        d.beautify = BeautifySettings {
            padding: 20,
            background: Rgba { r: 1, g: 2, b: 3, a: 4 },
            background_end: None,
            corner_radius: 5,
            shadow_size: 6,
            shadow_opacity: 0.25,
        };
        d.capture.delay_ms = 500;
        d.capture.custom_window_title = "Laqta".into();
        d.capture.custom_region = Some(PhysRect { x: -10, y: 20, width: 300, height: 400 });
        d.general.custom_capture_sound = Some("/s/capture.wav".into());
        d.general.custom_task_sound = Some("/s/task.wav".into());
        d.general.custom_error_sound = Some("/s/error.wav".into());
        d.general.toast.duration_ms = 5000;
        d.general.toast.fade_ms = 250;
        d.image.thumbnail_suffix = "_small".into();
        d.capture.region.magnifier_pixels = 21;
        d.capture.region.min_size = 9;
        d.upload.clipboard_format = "png".into();
        d.upload.retries = 3;
        d.upload.large_file_warning_bytes = 20 * 1024 * 1024;
        let r = &mut d.recording;
        r.fps = 60;
        r.gif_fps = 10;
        r.gif_max_width = 640;
        r.quality = Quality::Crf(20);
        r.encode.target_size_mb = 10;
        r.encode.keyframe_secs = 4;
        r.gif_codec = VideoCodec::WebP;
        r.encode.webp_quality = 60;
        r.countdown_secs = 3;
        r.fixed_duration_secs = 30;
        r.microphone = Some("Mic".into());
        r.custom_args = "-x 1".into();
        r.ffmpeg_path = "/usr/bin/ffmpeg".into();
        r.camera.device = "cam0".into();
        r.camera.size_percent = 30;
        let o = &mut d.capture.scrolling;
        o.start_delay_ms = 100;
        o.scroll_delay_ms = 400;
        o.max_frames = 60;
        o.scroll_amount = 3;
        o.ignore_top = 5;
        o.ignore_bottom = 6;
        s.cloud.analyzer.base_url = "https://ai.example".into();
        s.cloud.analyzer.model = "model-x".into();
        s.cloud.analyzer.prompt = "Describe it".into();
        s.auto_capture.interval_ms = 120_000;
        s.auto_capture.count = 7;
        s
    }

    type Slot = fn(&mut InputTexts) -> &mut String;

    /// Each bounded field: its name in the message, the text it takes, and its bounds.
    fn bounded_fields() -> [(&'static str, Slot, (u32, u32)); 20] {
        [
            ("JPEG quality", |t| &mut t.jpeg_quality, limits::JPEG_QUALITY),
            ("Notification time", |t| &mut t.toast_ms, limits::TOAST_DURATION_MS),
            ("Frame rate", |t| &mut t.rec_fps, limits::FPS),
            ("GIF frame rate", |t| &mut t.rec_gif_fps, limits::GIF_FPS),
            ("Quality (CRF)", |t| &mut t.rec_crf, limits::CRF),
            ("WebP quality", |t| &mut t.rec_webp_quality, limits::WEBP_QUALITY),
            ("Camera size", |t| &mut t.rec_camera_size, limits::CAMERA_SIZE_PERCENT),
            ("Scroll delay", |t| &mut t.scroll[1], limits::SCROLL_DELAY_MS),
            ("Maximum frames", |t| &mut t.scroll[2], limits::SCROLL_FRAMES),
            ("Scroll amount", |t| &mut t.scroll[3], limits::SCROLL_AMOUNT),
            (
                "Capture every (seconds)",
                |t| &mut t.auto_interval,
                (AutoCaptureOptions::MIN_INTERVAL_MS / 1000, AutoCaptureOptions::MAX_INTERVAL_MS / 1000),
            ),
            ("Retries", |t| &mut t.retries, limits::RETRIES),
            ("Ask before uploading more than", |t| &mut t.large_file, limits::LARGE_FILE_MB),
            ("Fade time", |t| &mut t.toast_fade, limits::TOAST_FADE_MS),
            ("Magnifier size", |t| &mut t.magnifier_pixels, limits::MAGNIFIER_PIXELS),
            ("Smallest selection", |t| &mut t.min_size, limits::MIN_SELECTION),
            ("Padding", |t| &mut t.beautify[0], limits::BEAUTIFY_PADDING),
            ("Corner radius", |t| &mut t.beautify[3], limits::BEAUTIFY_CORNERS),
            ("Shadow size", |t| &mut t.beautify[4], limits::BEAUTIFY_SHADOW),
            ("Shadow strength", |t| &mut t.beautify[5], limits::BEAUTIFY_SHADOW_PERCENT),
        ]
    }

    #[test]
    fn the_text_of_a_setting_reads_back_to_it() {
        let default = Settings::default();
        let mut back = default.clone();
        apply(&InputTexts::of(&default), &mut back).unwrap();
        assert_eq!(back, default);

        let full = every_field_set();
        let mut back = full.clone();
        apply(&InputTexts::of(&full), &mut back).unwrap();
        assert_eq!(back, full);

        // The kind of quality and the animation format are choices, not texts.
        let mut fresh = Settings::default();
        fresh.defaults.recording.gif_codec = VideoCodec::WebP;
        fresh.defaults.recording.quality = Quality::Default;
        apply(&InputTexts::of(&full), &mut fresh).unwrap();
        assert_eq!(fresh, full, "every field the texts carry is written");
    }

    #[test]
    fn a_bounded_field_refuses_a_value_just_outside_its_bounds_by_name() {
        let base = InputTexts::of(&Settings::default());
        for (field, slot, (min, max)) in bounded_fields() {
            let typed = |text: String| {
                let mut texts = base.clone();
                *slot(&mut texts) = text;
                let mut s = Settings::default();
                s.defaults.recording.quality = Quality::Default;
                s.defaults.recording.gif_codec = VideoCodec::WebP;
                apply(&texts, &mut s)
            };
            assert!(typed(min.to_string()).is_ok(), "{field} takes its minimum");
            assert!(typed(max.to_string()).is_ok(), "{field} takes its maximum");
            let over = typed((max + 1).to_string()).expect_err(field);
            assert_eq!(over.to_string(), format!("{field}: Must be at most {max}"));
            if let Some(under) = min.checked_sub(1) {
                let err = typed(under.to_string()).expect_err(field);
                assert_eq!(err.to_string(), format!("{field}: Must be at least {min}"));
            }
        }
    }

    #[test]
    fn a_background_takes_any_color_text_and_refuses_the_rest() {
        let typed = |first: &str, second: &str| {
            let mut texts = InputTexts::of(&Settings::default());
            (texts.beautify[1], texts.beautify[2]) = (first.into(), second.into());
            let mut s = Settings::default();
            apply(&texts, &mut s).map(|()| (s.defaults.beautify.background, s.defaults.beautify.background_end))
        };
        assert_eq!(typed("rgb(1, 2, 3)", "").unwrap(), (Rgba::rgb(1, 2, 3), None));
        assert_eq!(typed("#000", "white").unwrap(), (Rgba::BLACK, Some(Rgba::WHITE)));
        assert_eq!(typed("#000", "soon").unwrap_err().to_string(), "Second color: Type a color such as #6a5acd");
    }

    #[test]
    fn a_thumbnail_ending_stays_in_the_folder() {
        for (ending, ok) in [
            ("_small", true),
            ("", true),
            ("/up", false),
            ("..\\up", false),
            ("*thumb", false),
            ("a:b", false),
            ("x?", false),
            ("tab\t", false),
        ] {
            let texts = InputTexts { thumb_suffix: ending.into(), ..InputTexts::of(&Settings::default()) };
            assert_eq!(apply(&texts, &mut Settings::default()).is_ok(), ok, "{ending}");
        }
    }

    #[test]
    fn a_webp_quality_that_is_not_shown_never_stops_a_save() {
        let texts = InputTexts { rec_webp_quality: "0".into(), ..InputTexts::of(&Settings::default()) };
        let mut s = Settings::default();
        apply(&texts, &mut s).unwrap();
        assert_eq!(s.defaults.recording.encode.webp_quality, 75);
    }

    #[test]
    fn an_empty_field_takes_its_default() {
        let texts = InputTexts { dir: "/home/u/Shots".into(), ..InputTexts::default() };
        let mut s = Settings::default();
        apply(&texts, &mut s).unwrap();
        let d = &s.defaults;
        assert_eq!(d.image.jpeg_quality, 90);
        assert_eq!(d.general.toast.duration_ms, 3000);
        assert_eq!(d.recording.fps, 30);
        assert_eq!(d.recording.gif_fps, 15);
        assert_eq!(d.recording.quality, Settings::default().defaults.recording.quality, "a level has no field to empty");
        assert_eq!(d.recording.encode, laqta_domain::record::EncodeOptions::default());
        assert_eq!(d.recording.camera.size_percent, 25);
        assert_eq!(d.capture.scrolling.scroll_delay_ms, 300);
        assert_eq!(d.capture.scrolling.max_frames, 50);
        assert_eq!(d.capture.scrolling.scroll_amount, 2);
        assert_eq!(s.auto_capture.interval_ms, 60_000);
        assert_eq!(d.upload.retries, 2);
        assert_eq!(d.image.auto_jpeg_above_bytes, None);
        assert_eq!(d.image.thumbnail_width, 0);
        assert_eq!(d.capture.delay_ms, 0);
        assert_eq!(d.recording.countdown_secs, 0);
        assert_eq!(s.auto_capture.count, 0);
        assert_eq!(d.capture.custom_region, None);
        assert_eq!(d.recording.microphone, None);
        assert_eq!(d.general.custom_capture_sound, None);
    }

    #[test]
    fn values_the_window_cannot_show_exactly_survive_a_save_of_other_fields() {
        let mut s = Settings::default();
        s.defaults.recording.quality = Quality::Bitrate(8000);
        s.auto_capture.interval_ms = 1500;
        s.defaults.image.auto_jpeg_above_bytes = Some(1500);
        s.defaults.upload.large_file_warning_bytes = 5000;
        let mut back = s.clone();
        apply(&InputTexts::of(&s), &mut back).unwrap();
        assert_eq!(back.defaults.recording.quality, Quality::Bitrate(8000));
        assert_eq!(back.auto_capture.interval_ms, 1500);
        assert_eq!(back.defaults.image.auto_jpeg_above_bytes, Some(1500));
        assert_eq!(back.defaults.upload.large_file_warning_bytes, 5000);
    }

    #[test]
    fn only_the_chosen_kind_of_quality_reads_its_field() {
        use laqta_domain::record::QualityLevel;
        let with = |quality, crf: &str, kbps: &str| {
            let mut s = Settings::default();
            s.defaults.recording.quality = quality;
            let texts = InputTexts { rec_crf: crf.into(), rec_bitrate: kbps.into(), ..InputTexts::of(&Settings::default()) };
            apply(&texts, &mut s).map(|()| s.defaults.recording.quality)
        };
        let high = Quality::Level(QualityLevel::High);
        assert_eq!(with(high, "banana", "banana"), Ok(high));
        assert_eq!(with(Quality::Crf(1), "18", "banana"), Ok(Quality::Crf(18)));
        assert_eq!(with(Quality::Default, "18", ""), Ok(Quality::Crf(18)));
        assert_eq!(with(Quality::Crf(1), "", ""), Ok(Quality::Default));
        assert_eq!(with(Quality::Bitrate(1), "banana", "2500"), Ok(Quality::Bitrate(2500)));
        assert_eq!(with(Quality::Bitrate(1), "", ""), Ok(Quality::Bitrate(8000)));
        assert!(with(Quality::Bitrate(1), "", "5").is_err());
    }

    #[test]
    fn a_target_size_is_off_or_a_size() {
        let base = InputTexts::of(&Settings::default());
        for (text, mb) in [("", 0), ("0", 0), ("25", 25)] {
            let mut s = Settings::default();
            apply(&InputTexts { rec_target_size: text.into(), ..base.clone() }, &mut s).unwrap();
            assert_eq!(s.defaults.recording.encode.target_size_mb, mb, "{text:?}");
        }
        let err = apply(&InputTexts { rec_target_size: "-1".into(), ..base }, &mut Settings::default()).expect_err("negative");
        assert!(err.to_string().starts_with("Fit to a target size"), "{err}");
    }

    #[test]
    fn a_gif_width_is_none_or_at_least_the_smallest() {
        let base = InputTexts { dir: "/home/u/Shots".into(), ..InputTexts::default() };
        for (text, width) in [("", 0), ("0", 0), ("640", 640)] {
            let mut s = Settings::default();
            apply(&InputTexts { rec_gif_max_width: text.into(), ..base.clone() }, &mut s).unwrap();
            assert_eq!(s.defaults.recording.gif_max_width, width, "{text:?}");
        }
        let err = apply(&InputTexts { rec_gif_max_width: "1".into(), ..base }, &mut Settings::default()).expect_err("too small");
        assert!(err.to_string().starts_with("GIF maximum width"), "{err}");
    }

    #[test]
    fn an_empty_folder_is_refused() {
        let err = apply(&InputTexts::default(), &mut Settings::default()).expect_err("no folder");
        assert_eq!(err.to_string(), "Screenshots folder: Choose a folder for screenshots");
    }

    #[test]
    fn an_area_can_be_measured_from_the_desktop_or_any_monitor() {
        use laqta_domain::geometry::MonitorId;
        let monitor = |id: &str, name: &str, x: i32| Monitor {
            id: MonitorId(id.into()),
            name: name.into(),
            rect: PhysRect { x, y: 0, width: 1920, height: 1080 },
            scale: 1.0,
            primary: false,
        };
        let labels = |monitors: &[Monitor], saved| area_monitors(monitors, saved).into_iter().map(|(_, label)| label).collect::<Vec<_>>();
        let all = [monitor("DP-3", "", 3840), monitor("DP-2", "Dell", 1920), monitor("DP-1", "Dell", 0)];
        assert_eq!(labels(&all, Some("DP-1")), ["Whole desktop", "Dell (DP-1)", "Dell (DP-2)", "DP-3"]);
        assert_eq!(labels(&all[..2], Some("DP-1")), ["Whole desktop", "Dell", "DP-3", "DP-1 (not connected)"]);
        assert_eq!(labels(&[], Some("DP-1")), ["Whole desktop", "DP-1 (not connected)"], "the monitors cannot be listed");
        assert_eq!(area_monitors(&all, None)[1].0.as_deref(), Some("DP-1"));
    }

    #[test]
    fn a_custom_region_is_four_numbers_with_a_size() {
        assert_eq!(parse_region(""), Ok(None));
        assert_eq!(parse_region(" 1, -2, 30, 40 "), Ok(Some(PhysRect { x: 1, y: -2, width: 30, height: 40 })));
        for bad in ["1, 2, 3", "1, 2, 0, 4", "a, 2, 3, 4", "1, 2, -3, 4"] {
            assert!(parse_region(bad).is_err(), "{bad}");
        }
    }
}
