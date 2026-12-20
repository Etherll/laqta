//! The settings value the application receives from `main`.

use std::path::PathBuf;

use crate::action::Action;
use crate::hotkey::{Key, KeyChord, Modifiers};
use crate::workflow::{TaskSettings, TaskSettingsPatch, Workflow, WorkflowId};

pub const SETTINGS_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Native upload host accounts (secrets live in the OS secret store).
    pub hosts: Vec<crate::hosts::HostAccount>,
    /// External programs for `PERFORM_ACTIONS`.
    pub actions: Vec<crate::workflow::ExternalAction>,
    /// Image effect presets, with `.sxie` import and export.
    pub effect_presets: Vec<crate::effects::Preset>,
    /// Editor tools hidden from the toolbar (tool names, e.g. "Spotlight"); their shortcuts still work.
    pub editor_hidden_tools: Vec<String>,
    /// The colour and size picked for each drawing tool on the capture toolbar.
    pub capture_marks: Vec<crate::capture::MarkStyle>,
    pub version: u32,
    pub screenshots_dir: PathBuf,
    pub defaults: TaskSettings,
    pub workflows: Vec<Workflow>,
    pub disable_hotkeys: bool,
    pub history: HistoryOptions,
    pub tray_click: Action,
    pub theme: Theme,
    /// Look for a newer version once a day and say so.
    pub check_updates: bool,
    /// UI language tag (`de`, `pt-BR`, …); `None` follows the system.
    pub language: Option<String>,
    /// Watch folders.
    pub watch_folders: Vec<WatchFolder>,
    /// Auto capture.
    pub auto_capture: AutoCaptureOptions,
    /// Local models (ADR 023): the model per task, custom models, CPU or GPU.
    pub models: ModelOptions,
    /// Cloud services: background removal provider and the image analyzer.
    pub cloud: CloudOptions,
    /// Lens: similar captures, object identification and reverse image search (ADR 035).
    pub lens: crate::lens::LensSettings,
    /// Windows only: start Laqta with administrator rights (one UAC prompt per start), so its
    /// shortcuts and capture reach elevated windows. Other platforms ignore it.
    pub run_as_admin: bool,
    /// Windows only: catch the shortcuts with a keyboard hook instead of `RegisterHotKey`, so they
    /// still work in games that take the keyboard for themselves. The hook takes the keys it
    /// matches. Other platforms ignore it.
    pub hotkeys_via_hook: bool,
}

/// Bounds for numbers the settings window takes as text. The window shows an error for a value outside
/// them and never changes it silently; a settings file read at start-up is clamped to them.
pub mod limits {
    /// JPEG quality, in percent.
    pub const JPEG_QUALITY: (u32, u32) = (1, 100);
    /// Recording frame rate.
    pub const FPS: (u32, u32) = (1, 240);
    /// GIF frame rate.
    pub const GIF_FPS: (u32, u32) = (1, 60);
    /// Camera picture width, in percent of the recording.
    pub const CAMERA_SIZE_PERCENT: (u32, u32) = (5, 100);
    /// How long a notification stays, in milliseconds.
    pub const TOAST_DURATION_MS: (u32, u32) = (500, 600_000);
    /// Upload retries after the first attempt.
    pub const RETRIES: (u32, u32) = (0, 10);
    /// Constant rate factor of x264 and friends.
    pub const CRF: (u32, u32) = (0, 63);
    /// Video bitrate, in kbit/s.
    pub const BITRATE_KBPS: (u32, u32) = (100, 200_000);
    /// Height limit of a recording, in pixels (0: no limit).
    pub const MAX_HEIGHT: (u32, u32) = (144, 4_320);
    /// Seconds between keyframes (0: the encoder's choice).
    pub const KEYFRAME_SECS: (u32, u32) = (0, 60);
    /// Sound bitrate, in kbit/s.
    pub const AUDIO_KBPS: (u32, u32) = (32, 320);
    /// Colours in a GIF.
    pub const GIF_COLORS: (u32, u32) = (4, 256);
    /// WebP quality, in percent.
    pub const WEBP_QUALITY: (u32, u32) = (1, 100);
    /// Size a finished recording is made to fit, in megabytes (0: off).
    pub const TARGET_SIZE_MB: (u32, u32) = (1, 100_000);
    /// Scrolling capture: frames, wheel notches per step, and the wait between steps in milliseconds.
    pub const SCROLL_FRAMES: (u32, u32) = (2, 500);
    pub const SCROLL_AMOUNT: (u32, u32) = (1, 50);
    pub const SCROLL_DELAY_MS: (u32, u32) = (50, 60_000);
    /// Waits before a capture or a scrolling capture starts, in milliseconds.
    pub const DELAY_MS: (u32, u32) = (0, 600_000);
    /// Recording countdown, in seconds.
    pub const COUNTDOWN_SECS: (u32, u32) = (0, 3_600);
    /// Fixed recording length, in seconds (0: until stopped).
    pub const FIXED_DURATION_SECS: (u32, u32) = (0, 86_400);
    /// Largest GIF width, in pixels (0: no limit). Below the smallest a GIF is not worth keeping.
    pub const GIF_MAX_WIDTH: (u32, u32) = (16, 7_680);
    /// Thumbnail width or height, in pixels (0: follows the other side).
    pub const THUMBNAIL_PX: (u32, u32) = (0, 4_096);
    /// Background and padding: the space around the image, its corners and its shadow, in pixels, and how dark the
    /// shadow is, in percent.
    pub const BEAUTIFY_PADDING: (u32, u32) = (0, 1_000);
    pub const BEAUTIFY_CORNERS: (u32, u32) = (0, 500);
    pub const BEAUTIFY_SHADOW: (u32, u32) = (0, 200);
    pub const BEAUTIFY_SHADOW_PERCENT: (u32, u32) = (0, 100);
    /// Size of a file that is asked about before it is uploaded, in megabytes (0: never).
    pub const LARGE_FILE_MB: (u32, u32) = (0, 1_000_000);
    /// How long a notification takes to fade, in milliseconds.
    pub const TOAST_FADE_MS: (u32, u32) = (0, 5_000);
    /// Selection screen: the pixels the magnifier shows, and the smallest drag that selects.
    pub const MAGNIFIER_PIXELS: (u32, u32) = (5, 51);
    pub const MIN_SELECTION: (u32, u32) = (1, 100);
    /// Scrolling capture: fixed rows at the top or bottom, in pixels.
    pub const IGNORE_ROWS: (u32, u32) = (0, 10_000);
}

impl AutoCaptureOptions {
    /// The shortest wait between two automatic captures, in milliseconds.
    pub const MIN_INTERVAL_MS: u32 = 1_000;
    /// The longest: a day. Larger values would overflow when the window converts seconds to milliseconds.
    pub const MAX_INTERVAL_MS: u32 = 86_400_000;
}

/// A setting the application refuses to save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsIssue {
    /// A screenshots folder that is not an absolute path: it would mean a different folder for every
    /// process, depending on where it was started. `workflow` is the shortcut that overrides the folder.
    RelativeScreenshotsDir { workflow: Option<WorkflowId>, path: PathBuf },
    /// An automatic capture interval outside [`AutoCaptureOptions::MIN_INTERVAL_MS`, `MAX_INTERVAL_MS`].
    AutoCaptureInterval { interval_ms: u32 },
    /// A custom action that is on but names no program: every capture that runs it would fail.
    ActionWithoutProgram { name: String },
    /// Two effect presets with one name: presets are found by name, so the first would run for both.
    PresetNamedTwice { name: String },
}

impl std::fmt::Display for SettingsIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SettingsIssue::RelativeScreenshotsDir { path, .. } if path.as_os_str().is_empty() => {
                write!(f, "The screenshots folder can't be empty")
            }
            SettingsIssue::RelativeScreenshotsDir { path, .. } => {
                write!(f, "The screenshots folder must be a full path, not \"{}\"", path.display())
            }
            SettingsIssue::AutoCaptureInterval { interval_ms } => write!(
                f,
                "The auto-capture interval must be between {} and {} seconds, not {}",
                seconds(AutoCaptureOptions::MIN_INTERVAL_MS),
                seconds(AutoCaptureOptions::MAX_INTERVAL_MS),
                seconds(*interval_ms)
            ),
            SettingsIssue::ActionWithoutProgram { name } if name.trim().is_empty() => {
                write!(f, "A custom action has no program. Choose one, or remove the action")
            }
            SettingsIssue::ActionWithoutProgram { name } => {
                write!(f, "The custom action “{name}” has no program. Choose one, or remove the action")
            }
            SettingsIssue::PresetNamedTwice { name } => write!(f, "Two presets are named “{name}”. Give one another name"),
        }
    }
}

/// `ms` in seconds, with the fraction only when there is one ("1", "0.5", "1.25").
fn seconds(ms: u32) -> String {
    let (whole, part) = (ms / 1000, ms % 1000);
    if part == 0 { whole.to_string() } else { format!("{whole}.{part:03}").trim_end_matches('0').to_owned() }
}

/// What is wrong with `settings`, in the order a person would fix it; empty when it can be saved.
pub fn validate(settings: &Settings) -> Vec<SettingsIssue> {
    let mut issues = Vec::new();
    let mut folder = |workflow: Option<WorkflowId>, path: &std::path::Path| {
        if !path.is_absolute() {
            issues.push(SettingsIssue::RelativeScreenshotsDir { workflow, path: path.to_path_buf() });
        }
    };
    folder(None, &settings.screenshots_dir);
    if let Some(dir) = &settings.defaults.screenshots_dir {
        folder(None, dir);
    }
    for w in &settings.workflows {
        if let Some(dir) = &w.patch.screenshots_dir {
            folder(Some(w.id), dir);
        }
    }
    let interval = settings.auto_capture.interval_ms;
    if !(AutoCaptureOptions::MIN_INTERVAL_MS..=AutoCaptureOptions::MAX_INTERVAL_MS).contains(&interval) {
        issues.push(SettingsIssue::AutoCaptureInterval { interval_ms: interval });
    }
    for action in settings.actions.iter().filter(|a| a.enabled && a.program.as_os_str().is_empty()) {
        issues.push(SettingsIssue::ActionWithoutProgram { name: action.name.clone() });
    }
    if let Some(name) = crate::effects::Preset::shared_name(&settings.effect_presets) {
        issues.push(SettingsIssue::PresetNamedTwice { name: name.to_owned() });
    }
    issues
}

/// A number or region `Settings::bring_into_range` changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adjustment {
    /// A bounded number, moved from `was` to the nearest bound `now`.
    Number { setting: &'static str, was: u32, now: u32 },
    /// A custom capture region with no size, which was dropped.
    EmptyRegion,
}

impl Settings {
    /// Points every destination that names `id` (the defaults' and each workflow's) back at its default in
    /// `defaults`: a removed uploader would fail every upload sent to it. Whether any did.
    pub fn forget_destination(&mut self, defaults: &crate::workflow::UploadSettings, id: &str) -> bool {
        let patches = self.workflows.iter_mut().filter_map(|w| w.patch.upload.as_mut());
        let mut moved = false;
        for u in std::iter::once(&mut self.defaults.upload).chain(patches) {
            for (field, default) in [
                (&mut u.image_destination, &defaults.image_destination),
                (&mut u.text_destination, &defaults.text_destination),
                (&mut u.file_destination, &defaults.file_destination),
                (&mut u.url_shortener, &defaults.url_shortener),
                (&mut u.url_sharer, &defaults.url_sharer),
            ] {
                if *field == id {
                    field.clone_from(default);
                    moved = true;
                }
            }
        }
        moved
    }

    /// Brings each bounded number of the defaults back inside its [`limits`] range, so a hand-edited or
    /// imported file cannot hand a reader a value the window would refuse. Zero means no limit where the
    /// setting says so. Returns what changed, in the order it was checked; a second call returns nothing.
    pub fn bring_into_range(&mut self) -> Vec<Adjustment> {
        let mut moved = clamp_task(&mut self.defaults);
        // A workflow's own sections are read the same way, so they are held to the same ranges.
        for workflow in &mut self.workflows {
            let mut task = TaskSettings::effective(&self.defaults, &workflow.patch);
            moved.extend(clamp_task(&mut task));
            let p = &mut workflow.patch;
            if p.recording.is_some() {
                p.recording = Some(task.recording);
            }
            if p.general.is_some() {
                p.general = Some(task.general);
            }
            if p.capture.is_some() {
                p.capture = Some(task.capture);
            }
            if p.image.is_some() {
                p.image = Some(task.image);
            }
            if p.upload.is_some() {
                p.upload = Some(task.upload);
            }
            if p.beautify.is_some() {
                p.beautify = Some(task.beautify);
            }
        }
        moved
    }
}

/// Brings the bounded numbers of one set of task settings into range; see [`Settings::bring_into_range`].
fn clamp_task(d: &mut TaskSettings) -> Vec<Adjustment> {
    use crate::record::Quality;
    let mut moved = Vec::new();
    moved.extend(clamp_number("fps", &mut d.recording.fps, limits::FPS));
    moved.extend(clamp_number("gif_fps", &mut d.recording.gif_fps, limits::GIF_FPS));
    if d.recording.gif_max_width != 0 {
        moved.extend(clamp_number("gif_max_width", &mut d.recording.gif_max_width, limits::GIF_MAX_WIDTH));
    }
    moved.extend(clamp_number("countdown_secs", &mut d.recording.countdown_secs, limits::COUNTDOWN_SECS));
    moved.extend(clamp_number("fixed_duration_secs", &mut d.recording.fixed_duration_secs, limits::FIXED_DURATION_SECS));
    moved.extend(clamp_number("toast.duration_ms", &mut d.general.toast.duration_ms, limits::TOAST_DURATION_MS));
    moved.extend(clamp_number("toast.fade_ms", &mut d.general.toast.fade_ms, limits::TOAST_FADE_MS));
    moved.extend(clamp_number("region.magnifier_pixels", &mut d.capture.region.magnifier_pixels, limits::MAGNIFIER_PIXELS));
    moved.extend(clamp_number("region.min_size", &mut d.capture.region.min_size, limits::MIN_SELECTION));
    moved.extend(clamp_number("delay_ms", &mut d.capture.delay_ms, limits::DELAY_MS));
    moved.extend(clamp_number("thumbnail_width", &mut d.image.thumbnail_width, limits::THUMBNAIL_PX));
    moved.extend(clamp_number("thumbnail_height", &mut d.image.thumbnail_height, limits::THUMBNAIL_PX));
    moved.extend(clamp_number("retries", &mut d.upload.retries, limits::RETRIES));
    const MB: u64 = 1024 * 1024;
    let most = limits::LARGE_FILE_MB.1;
    if d.upload.large_file_warning_bytes / MB > u64::from(most) {
        let was = u32::try_from(d.upload.large_file_warning_bytes / MB).unwrap_or(u32::MAX);
        d.upload.large_file_warning_bytes = u64::from(most) * MB;
        moved.push(Adjustment::Number { setting: "large_file_warning_mb", was, now: most });
    }
    moved.extend(clamp_number("beautify.padding", &mut d.beautify.padding, limits::BEAUTIFY_PADDING));
    moved.extend(clamp_number("beautify.corner_radius", &mut d.beautify.corner_radius, limits::BEAUTIFY_CORNERS));
    moved.extend(clamp_number("beautify.shadow_size", &mut d.beautify.shadow_size, limits::BEAUTIFY_SHADOW));
    // The window refuses an empty region, and an untouched one would block every later Save.
    if d.capture.custom_region.is_some_and(|r| r.width == 0 || r.height == 0) {
        d.capture.custom_region = None;
        d.capture.custom_region_monitor = None;
        moved.push(Adjustment::EmptyRegion);
    }
    let o = &mut d.capture.scrolling;
    moved.extend(clamp_number("scrolling.start_delay_ms", &mut o.start_delay_ms, limits::DELAY_MS));
    moved.extend(clamp_number("scrolling.scroll_delay_ms", &mut o.scroll_delay_ms, limits::SCROLL_DELAY_MS));
    moved.extend(clamp_number("scrolling.max_frames", &mut o.max_frames, limits::SCROLL_FRAMES));
    moved.extend(clamp_number("scrolling.scroll_amount", &mut o.scroll_amount, limits::SCROLL_AMOUNT));
    moved.extend(clamp_number("scrolling.ignore_top", &mut o.ignore_top, limits::IGNORE_ROWS));
    moved.extend(clamp_number("scrolling.ignore_bottom", &mut o.ignore_bottom, limits::IGNORE_ROWS));
    match &mut d.recording.quality {
        Quality::Bitrate(kbps) => moved.extend(clamp_number("quality.bitrate", kbps, limits::BITRATE_KBPS)),
        Quality::Crf(crf) => {
            let mut value = u32::from(*crf);
            moved.extend(clamp_number("quality.crf", &mut value, limits::CRF));
            *crf = u8::try_from(value).unwrap_or(u8::MAX);
        }
        _ => {}
    }
    let e = &mut d.recording.encode;
    // Zero means no limit for these two, so only a set number is brought back into range.
    if e.max_height != 0 {
        moved.extend(clamp_number("encode.max_height", &mut e.max_height, limits::MAX_HEIGHT));
    }
    if e.target_size_mb != 0 {
        moved.extend(clamp_number("encode.target_size_mb", &mut e.target_size_mb, limits::TARGET_SIZE_MB));
    }
    moved.extend(clamp_number("encode.keyframe_secs", &mut e.keyframe_secs, limits::KEYFRAME_SECS));
    moved.extend(clamp_number("encode.audio_kbps", &mut e.audio_kbps, limits::AUDIO_KBPS));
    // The clamp works on u32; the two fields below are narrower, and their bounds fit them.
    let mut colors = u32::from(e.gif_colors);
    moved.extend(clamp_number("encode.gif_colors", &mut colors, limits::GIF_COLORS));
    e.gif_colors = u16::try_from(colors).unwrap_or(u16::MAX);
    let mut webp = u32::from(e.webp_quality);
    moved.extend(clamp_number("encode.webp_quality", &mut webp, limits::WEBP_QUALITY));
    e.webp_quality = u8::try_from(webp).unwrap_or(u8::MAX);
    let mut jpeg = u32::from(d.image.jpeg_quality);
    moved.extend(clamp_number("image.jpeg_quality", &mut jpeg, limits::JPEG_QUALITY));
    d.image.jpeg_quality = u8::try_from(jpeg).unwrap_or(u8::MAX);
    let mut camera = u32::from(d.recording.camera.size_percent);
    moved.extend(clamp_number("camera.size_percent", &mut camera, limits::CAMERA_SIZE_PERCENT));
    d.recording.camera.size_percent = u8::try_from(camera).unwrap_or(u8::MAX);
    let shadow = d.beautify.shadow_opacity;
    if !(0.0..=1.0).contains(&shadow) {
        d.beautify.shadow_opacity = if shadow.is_nan() { 0.5 } else { shadow.clamp(0.0, 1.0) };
        let percent = |opacity: f32| (opacity * 100.0).round() as u32;
        moved.push(Adjustment::Number {
            setting: "beautify.shadow_strength",
            was: percent(shadow),
            now: percent(d.beautify.shadow_opacity),
        });
    }
    moved
}

/// Clamps `value` into `bounds`, and says what it was when that changed it.
fn clamp_number(setting: &'static str, value: &mut u32, (min, max): (u32, u32)) -> Option<Adjustment> {
    let was = *value;
    *value = was.clamp(min, max);
    (*value != was).then_some(Adjustment::Number { setting, was, now: *value })
}

/// Which background remover runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BackgroundProvider {
    /// A local model (`models.background`).
    #[default]
    Local,
    /// remove.bg (API key in the secret store under `cloud:remove.bg`).
    RemoveBg,
}

/// An OpenAI-compatible chat endpoint (OpenAI, Gemini's OpenAI API, OpenRouter, Ollama, LM Studio).
/// The API key is in the secret store under `cloud:analyzer`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AnalyzerOptions {
    pub base_url: String,
    pub model: String,
    pub prompt: String,
}

impl Default for AnalyzerOptions {
    fn default() -> Self {
        AnalyzerOptions {
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4.1-mini".into(),
            prompt: "Describe this screenshot in a few sentences. List any text it contains.".into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CloudOptions {
    pub background: BackgroundProvider,
    pub analyzer: AnalyzerOptions,
}

/// Where local models run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ModelProvider {
    /// The GPU when one is usable, else the CPU. No GPU provider ships yet, so this runs on the CPU.
    #[default]
    Auto,
    Cpu,
    Gpu,
}

/// Which engine reads the text in OCR tasks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OcrEngine {
    /// Laqta's downloaded models (PP-OCR).
    #[default]
    Models,
    /// The operating system's OCR (Windows.Media.Ocr); ignored where there is none.
    System,
}

/// A model file the user added for a supported family.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CustomModel {
    /// `custom-…`; the file is `<models>/<id>.onnx`.
    pub id: String,
    pub name: String,
    /// The catalog task name (`ocr-det`, `ocr-rec`, `background`).
    pub task: String,
    pub family: String,
}

/// The model chosen per task (catalog or custom id; `None` = the catalog default).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ModelOptions {
    pub provider: ModelProvider,
    pub ocr_det: Option<String>,
    pub ocr_rec: Option<String>,
    /// The engine for text recognition. `System` is used where the OS has one.
    pub ocr_engine: OcrEngine,
    pub background: Option<String>,
    pub custom: Vec<CustomModel>,
}

/// A folder whose new files run a workflow.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WatchFolder {
    pub enabled: bool,
    pub folder: PathBuf,
    /// Glob on the file name (`*.png`, `*`); several patterns separated by `;` or `|`.
    pub filter: String,
    pub include_subfolders: bool,
    /// Move the file into the screenshots folder (under its naming subfolder) before the workflow runs.
    pub move_to_screenshots: bool,
    /// The workflow whose settings the upload uses; `None` = the defaults.
    pub workflow: Option<crate::workflow::WorkflowId>,
}

impl Default for WatchFolder {
    fn default() -> Self {
        WatchFolder {
            enabled: true,
            folder: PathBuf::new(),
            filter: "*".into(),
            include_subfolders: false,
            move_to_screenshots: false,
            workflow: None,
        }
    }
}

/// Auto capture: run `action` every `interval_ms`, `count` times (0 = until stopped).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AutoCaptureOptions {
    pub action: Action,
    pub interval_ms: u32,
    pub count: u32,
    pub workflow: Option<crate::workflow::WorkflowId>,
}

impl Default for AutoCaptureOptions {
    fn default() -> Self {
        AutoCaptureOptions { action: Action::PrintScreen, interval_ms: 60_000, count: 0, workflow: None }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct HistoryOptions {
    pub enabled: bool,
    /// 0 means unlimited.
    pub max_items: u32,
}

impl Default for HistoryOptions {
    fn default() -> Self {
        HistoryOptions { enabled: true, max_items: 0 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Default for Settings {
    fn default() -> Self {
        Self::default_for(PathBuf::from("Pictures"))
    }
}

impl Settings {
    /// screenshots_dir = `<pictures>/Laqta`, with five default hotkey workflows.
    pub fn default_for(pictures_dir: PathBuf) -> Settings {
        Settings {
            hosts: Vec::new(),
            actions: Vec::new(),
            effect_presets: Vec::new(),
            editor_hidden_tools: Vec::new(),
            capture_marks: Vec::new(),
            version: SETTINGS_VERSION,
            screenshots_dir: pictures_dir.join("Laqta"),
            defaults: TaskSettings::default(),
            workflows: default_workflows(),
            disable_hotkeys: false,
            history: HistoryOptions::default(),
            tray_click: Action::OpenMainWindow,
            theme: Theme::System,
            check_updates: true,
            language: None,
            watch_folders: Vec::new(),
            auto_capture: AutoCaptureOptions::default(),
            models: ModelOptions::default(),
            cloud: CloudOptions::default(),
            lens: crate::lens::LensSettings::default(),
            run_as_admin: false,
            hotkeys_via_hook: false,
        }
    }

    pub fn m0_default(pictures_dir: PathBuf) -> Settings {
        Self::default_for(pictures_dir)
    }

    /// Enabled workflows that have a hotkey, in workflow order. Empty when `disable_hotkeys` is set.
    pub fn hotkey_bindings(&self) -> Vec<(KeyChord, Action)> {
        if self.disable_hotkeys {
            return Vec::new();
        }
        self.workflows.iter().filter(|w| w.enabled).filter_map(|w| w.hotkey.map(|chord| (chord, w.action))).collect()
    }

    pub fn workflow(&self, id: WorkflowId) -> Option<&Workflow> {
        self.workflows.iter().find(|w| w.id == id)
    }

    /// The workflow an action runs under when nothing names one (the tray, a Laqta window, the CLI):
    /// the first enabled workflow for that action.
    pub fn workflow_for_action(&self, action: Action) -> Option<&Workflow> {
        self.workflows.iter().find(|w| w.enabled && w.action == action)
    }

    /// The first enabled workflow with that hotkey.
    pub fn workflow_for_hotkey(&self, chord: KeyChord) -> Option<&Workflow> {
        self.workflows.iter().find(|w| w.enabled && w.hotkey == Some(chord))
    }

    /// Defaults merged with the workflow's patch (defaults alone if `workflow` is `None` or unknown).
    /// `screenshots_dir` is always `Some` in the result.
    pub fn task_settings(&self, workflow: Option<WorkflowId>) -> TaskSettings {
        let patch = workflow.and_then(|id| self.workflow(id)).map(|w| w.patch.clone()).unwrap_or_default();
        let mut ts = TaskSettings::effective(&self.defaults, &patch);
        ts.screenshots_dir = Some(self.screenshots_dir_for(&ts));
        ts
    }

    pub fn screenshots_dir_for(&self, ts: &TaskSettings) -> PathBuf {
        ts.screenshots_dir.clone().unwrap_or_else(|| self.screenshots_dir.clone())
    }
}

impl Settings {
    /// `default_for`, with the hotkeys `os` can type. Mac keyboards have no Print Screen key, and
    /// macOS keeps Command+Shift+3, 4 and 5 for its own screenshots, so there the five workflows
    /// are Control+Option+1 to 5.
    pub fn default_for_os(pictures_dir: PathBuf, os: crate::record::Os) -> Settings {
        let mut settings = Settings::default_for(pictures_dir);
        if os == crate::record::Os::MacOs {
            let digits = [Key::Digit1, Key::Digit2, Key::Digit3, Key::Digit4, Key::Digit5];
            for (workflow, key) in settings.workflows.iter_mut().zip(digits) {
                workflow.hotkey = Some(KeyChord { modifiers: Modifiers::CTRL | Modifiers::ALT, key });
            }
        }
        settings
    }
}

/// The default hotkey workflows, ids 1..=5.
fn default_workflows() -> Vec<Workflow> {
    let entries = [
        (1, Action::PrintScreen, Modifiers::empty()),
        (2, Action::RectangleRegion, Modifiers::CTRL),
        (3, Action::ActiveWindow, Modifiers::ALT),
        (4, Action::ScreenRecorder, Modifiers::SHIFT),
        (5, Action::ScreenRecorderGif, Modifiers::CTRL | Modifiers::SHIFT),
    ];
    entries
        .into_iter()
        .map(|(id, action, modifiers)| Workflow {
            id: WorkflowId(id),
            name: action.label().to_string(),
            action,
            hotkey: Some(KeyChord { modifiers, key: Key::PrintScreen }),
            enabled: true,
            patch: TaskSettingsPatch::default(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::ImageFormat;
    use crate::workflow::ImageSettings;
    use serde::Deserialize;

    #[test]
    fn a_settings_file_without_a_monitor_loads_its_area_with_no_monitor() {
        let area = crate::geometry::PhysRect { x: 200, y: 200, width: 800, height: 600 };
        let mut s = Settings::default_for(PathBuf::from("/p"));
        s.defaults.capture.custom_region = Some(area);
        let mut value = serde_json::to_value(&s).expect("settings serialise");
        let capture = value["defaults"]["capture"].as_object_mut().expect("the capture options are an object");
        capture.remove("custom_region_monitor");
        let old: Settings = serde_json::from_value(value).expect("settings load");
        assert_eq!(old.version, SETTINGS_VERSION);
        assert_eq!(old.defaults.capture.custom_region, Some(area));
        assert_eq!(old.defaults.capture.custom_region_monitor, None);
    }

    #[test]
    fn lens_settings_default_when_missing_and_round_trip() {
        let mut s = Settings::default_for(PathBuf::from("/p"));
        let mut value = serde_json::to_value(&s).expect("settings serialise");
        if let Some(object) = value.as_object_mut() {
            object.remove("lens");
        }
        let old: Settings = serde_json::from_value(value).expect("settings load");
        assert_eq!(old.lens, crate::lens::LensSettings::default());
        s.lens.similar_limit = 7;
        s.lens.upload = crate::lens::SearchUpload::ViaDestination;
        let json = serde_json::to_string(&s).expect("settings serialise");
        let back: Settings = serde_json::from_str(&json).expect("settings load");
        assert_eq!(back.lens, s.lens);
    }

    #[test]
    fn an_action_that_is_on_needs_a_program() {
        let mut s = Settings::default_for(std::env::temp_dir());
        let action = |name: &str, enabled| crate::workflow::ExternalAction { name: name.into(), enabled, ..Default::default() };
        s.actions = vec![action("off", false), action("tidy", true), action(" ", true)];
        let said: Vec<String> = validate(&s).iter().map(ToString::to_string).collect();
        assert_eq!(
            said,
            [
                "The custom action “tidy” has no program. Choose one, or remove the action",
                "A custom action has no program. Choose one, or remove the action",
            ]
        );
    }

    #[test]
    fn a_removed_uploader_leaves_no_destination_naming_it() {
        let dir = std::env::temp_dir();
        let mut s = Settings::default_for(dir.clone());
        let defaults = Settings::default_for(dir).defaults.upload;
        s.defaults.upload.image_destination = "custom:mine".into();
        let mut patch = defaults.clone();
        patch.url_sharer = "custom:mine".into();
        let mut w = s.workflows[0].clone();
        w.patch.upload = Some(patch);
        s.workflows.push(w);

        assert!(s.forget_destination(&defaults, "custom:mine"));
        assert_eq!(s.defaults.upload.image_destination, defaults.image_destination);
        let last = s.workflows.last().and_then(|w| w.patch.upload.clone()).unwrap_or_default();
        assert_eq!(last.url_sharer, defaults.url_sharer);
        assert!(!s.forget_destination(&defaults, "custom:mine"), "nothing names it any more");
    }

    #[test]
    fn validate_accepts_the_defaults_and_names_a_relative_screenshots_folder() {
        assert!(validate(&settings()).is_empty());
        let mut s = settings();
        s.screenshots_dir = PathBuf::from("Pictures/Laqta");
        s.workflows[1].patch.screenshots_dir = Some(PathBuf::from("shots"));
        s.defaults.screenshots_dir = Some(PathBuf::from(""));
        let id = s.workflows[1].id;
        assert_eq!(
            validate(&s),
            vec![
                SettingsIssue::RelativeScreenshotsDir { workflow: None, path: PathBuf::from("Pictures/Laqta") },
                SettingsIssue::RelativeScreenshotsDir { workflow: None, path: PathBuf::new() },
                SettingsIssue::RelativeScreenshotsDir { workflow: Some(id), path: PathBuf::from("shots") },
            ]
        );
        assert!(validate(&s)[0].to_string().contains("full path"));
        assert!(validate(&s)[1].to_string().contains("can't be empty"));
    }

    #[test]
    fn validate_bounds_the_auto_capture_interval() {
        let mut s = settings();
        for (ms, ok) in [(0, false), (999, false), (1_000, true), (86_400_000, true), (86_400_001, false), (u32::MAX, false)] {
            s.auto_capture.interval_ms = ms;
            assert_eq!(validate(&s).is_empty(), ok, "{ms} ms");
        }
        s.auto_capture.interval_ms = 0;
        assert!(validate(&s)[0].to_string().contains("between 1 and 86400 seconds"));
    }

    #[test]
    fn a_tray_click_opens_the_main_window() {
        assert_eq!(Settings::default().tray_click, Action::OpenMainWindow);
    }

    const PICS: &str = if cfg!(windows) { r"C:\pics" } else { "/pics" };

    fn settings() -> Settings {
        // Absolute on every platform: "/pics" has no drive, so Windows calls it relative.
        Settings::default_for(PathBuf::from(PICS))
    }

    #[test]
    fn macos_defaults_avoid_print_screen_and_stay_distinct() {
        use crate::record::Os;
        let mac = Settings::default_for_os("/p".into(), Os::MacOs);
        let chords: Vec<KeyChord> = mac.hotkey_bindings().iter().map(|(chord, _)| *chord).collect();
        assert_eq!(chords.len(), 5);
        assert!(chords.iter().all(|c| c.key != Key::PrintScreen && c.modifiers == Modifiers::CTRL | Modifiers::ALT));
        assert!(crate::hotkey::find_conflicts(&mac.hotkey_bindings()).is_empty());
        assert_eq!(Settings::default_for_os("/p".into(), Os::Linux), Settings::default_for("/p".into()));
    }

    #[test]
    fn default_for_builds_five_hotkey_workflows() {
        let s = settings();
        assert_eq!(s.version, SETTINGS_VERSION);
        assert_eq!(s.screenshots_dir, PathBuf::from(PICS).join("Laqta"));
        let ids: Vec<u32> = s.workflows.iter().map(|w| w.id.0).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5]);
        assert!(s.workflows.iter().all(|w| w.enabled && w.patch.is_empty() && w.hotkey.is_some()));
        assert_eq!(s.hotkey_bindings().len(), 5);
        assert_eq!(s.hotkey_bindings()[0].0, KeyChord { modifiers: Modifiers::empty(), key: Key::PrintScreen });
    }

    #[test]
    fn hotkey_bindings_skip_disabled_and_respect_disable_hotkeys() {
        let mut s = settings();
        s.workflows[1].enabled = false;
        assert_eq!(s.hotkey_bindings().len(), 4);

        s.disable_hotkeys = true;
        assert!(s.hotkey_bindings().is_empty());
    }

    #[test]
    fn workflow_without_hotkey_gets_no_binding() {
        let mut s = settings();
        s.workflows[0].hotkey = None;
        assert_eq!(s.hotkey_bindings().len(), 4);
    }

    #[test]
    fn workflow_for_hotkey_returns_first_enabled_match() {
        let mut s = settings();
        let chord = KeyChord { modifiers: Modifiers::CTRL, key: Key::PrintScreen };
        assert_eq!(s.workflow_for_hotkey(chord).map(|w| w.id), Some(WorkflowId(2)));

        s.workflows[1].enabled = false;
        assert_eq!(s.workflow_for_hotkey(chord), None);
    }

    #[test]
    fn same_action_on_two_chords_resolves_to_each_workflow() {
        let mut s = settings();
        s.workflows[1].action = s.workflows[0].action;
        let plain = KeyChord { modifiers: Modifiers::empty(), key: Key::PrintScreen };
        let ctrl = KeyChord { modifiers: Modifiers::CTRL, key: Key::PrintScreen };
        assert_eq!(s.workflow_for_hotkey(plain).map(|w| w.id), Some(WorkflowId(1)));
        assert_eq!(s.workflow_for_hotkey(ctrl).map(|w| w.id), Some(WorkflowId(2)));
    }

    #[test]
    fn task_settings_resolves_screenshots_dir() {
        let mut s = settings();

        let defaults = s.task_settings(None);
        assert_eq!(defaults.screenshots_dir, Some(PathBuf::from(PICS).join("Laqta")));
        assert_eq!(s.task_settings(Some(WorkflowId(999))).screenshots_dir, Some(PathBuf::from(PICS).join("Laqta")));

        s.workflows[0].patch.screenshots_dir = Some(PathBuf::from("/elsewhere"));
        let ts = s.task_settings(Some(WorkflowId(1)));
        assert_eq!(ts.screenshots_dir, Some(PathBuf::from("/elsewhere")));
        assert_eq!(s.screenshots_dir_for(&ts), PathBuf::from("/elsewhere"));
    }

    #[test]
    fn task_settings_applies_workflow_patch() {
        let mut s = settings();
        s.workflows[0].patch.image = Some(ImageSettings { format: ImageFormat::Jpeg, ..ImageSettings::default() });
        assert_eq!(s.task_settings(Some(WorkflowId(1))).image.format, ImageFormat::Jpeg);
        assert_eq!(s.task_settings(Some(WorkflowId(2))).image.format, ImageFormat::Png);
    }

    #[test]
    fn run_as_admin_is_off_by_default() {
        assert!(!settings().run_as_admin);
        assert!(!Settings::default().run_as_admin);
    }

    #[test]
    fn hotkeys_via_hook_is_off_by_default() {
        assert!(!settings().hotkeys_via_hook);
        assert!(!Settings::default().hotkeys_via_hook);
    }

    #[test]
    fn empty_object_loads_defaults() {
        let empty = serde::de::value::MapDeserializer::<_, serde::de::value::Error>::new(std::iter::empty::<(&str, &str)>());
        let loaded = Settings::deserialize(empty).expect("an empty object is valid settings");
        assert_eq!(loaded, Settings::default());
    }

    #[test]
    fn default_settings_need_no_adjustment() {
        assert!(Settings::default().bring_into_range().is_empty());
    }

    #[test]
    fn every_bounded_number_is_brought_to_its_upper_limit() {
        use crate::record::{EncodeOptions, Quality};
        let mut s = Settings::default();
        let d = &mut s.defaults;
        d.recording.fps = u32::MAX;
        d.recording.gif_fps = u32::MAX;
        d.recording.gif_max_width = u32::MAX;
        d.recording.countdown_secs = u32::MAX;
        d.recording.fixed_duration_secs = u32::MAX;
        d.general.toast.duration_ms = u32::MAX;
        d.general.toast.fade_ms = u32::MAX;
        d.capture.region.magnifier_pixels = u32::MAX;
        d.capture.region.min_size = u32::MAX;
        d.capture.delay_ms = u32::MAX;
        d.image.thumbnail_width = u32::MAX;
        d.image.thumbnail_height = u32::MAX;
        d.upload.retries = u32::MAX;
        d.upload.large_file_warning_bytes = u64::MAX;
        d.beautify.padding = u32::MAX;
        d.beautify.corner_radius = u32::MAX;
        d.beautify.shadow_size = u32::MAX;
        d.capture.scrolling.start_delay_ms = u32::MAX;
        d.capture.scrolling.scroll_delay_ms = u32::MAX;
        d.capture.scrolling.max_frames = u32::MAX;
        d.capture.scrolling.scroll_amount = u32::MAX;
        d.capture.scrolling.ignore_top = u32::MAX;
        d.capture.scrolling.ignore_bottom = u32::MAX;
        d.recording.quality = Quality::Bitrate(u32::MAX);
        d.recording.encode = EncodeOptions {
            max_height: u32::MAX,
            target_size_mb: u32::MAX,
            keyframe_secs: u32::MAX,
            audio_kbps: u32::MAX,
            gif_colors: u16::MAX,
            webp_quality: u8::MAX,
            ..EncodeOptions::default()
        };
        assert_eq!(s.bring_into_range().len(), 30);
        assert_eq!(s.defaults.upload.large_file_warning_bytes, u64::from(limits::LARGE_FILE_MB.1) * 1024 * 1024);
        let d = &s.defaults;
        let e = &d.recording.encode;
        assert_eq!(
            [
                d.recording.fps,
                d.recording.gif_fps,
                d.recording.gif_max_width,
                d.recording.countdown_secs,
                d.recording.fixed_duration_secs,
                d.general.toast.duration_ms,
                d.general.toast.fade_ms,
                d.capture.region.magnifier_pixels,
                d.capture.region.min_size,
                d.capture.delay_ms,
                d.image.thumbnail_width,
                d.image.thumbnail_height,
                d.upload.retries,
                d.beautify.padding,
                d.beautify.corner_radius,
                d.beautify.shadow_size,
                d.capture.scrolling.start_delay_ms,
                d.capture.scrolling.scroll_delay_ms,
                d.capture.scrolling.max_frames,
                d.capture.scrolling.scroll_amount,
                d.capture.scrolling.ignore_top,
                d.capture.scrolling.ignore_bottom,
                e.max_height,
                e.target_size_mb,
                e.keyframe_secs,
                e.audio_kbps,
                u32::from(e.gif_colors),
                u32::from(e.webp_quality),
            ],
            [
                limits::FPS.1,
                limits::GIF_FPS.1,
                limits::GIF_MAX_WIDTH.1,
                limits::COUNTDOWN_SECS.1,
                limits::FIXED_DURATION_SECS.1,
                limits::TOAST_DURATION_MS.1,
                limits::TOAST_FADE_MS.1,
                limits::MAGNIFIER_PIXELS.1,
                limits::MIN_SELECTION.1,
                limits::DELAY_MS.1,
                limits::THUMBNAIL_PX.1,
                limits::THUMBNAIL_PX.1,
                limits::RETRIES.1,
                limits::BEAUTIFY_PADDING.1,
                limits::BEAUTIFY_CORNERS.1,
                limits::BEAUTIFY_SHADOW.1,
                limits::DELAY_MS.1,
                limits::SCROLL_DELAY_MS.1,
                limits::SCROLL_FRAMES.1,
                limits::SCROLL_AMOUNT.1,
                limits::IGNORE_ROWS.1,
                limits::IGNORE_ROWS.1,
                limits::MAX_HEIGHT.1,
                limits::TARGET_SIZE_MB.1,
                limits::KEYFRAME_SECS.1,
                limits::AUDIO_KBPS.1,
                limits::GIF_COLORS.1,
                limits::WEBP_QUALITY.1,
            ]
        );
        assert_eq!(s.defaults.recording.quality, Quality::Bitrate(limits::BITRATE_KBPS.1));
        assert!(s.bring_into_range().is_empty());
    }

    #[test]
    fn a_custom_region_with_no_size_is_dropped_and_reported() {
        use crate::geometry::PhysRect;
        for (width, height) in [(0, 10), (10, 0)] {
            let mut s = Settings::default();
            s.defaults.capture.custom_region = Some(PhysRect { x: 5, y: 5, width, height });
            assert_eq!(s.bring_into_range(), vec![Adjustment::EmptyRegion]);
            assert!(s.defaults.capture.custom_region.is_none());
        }
        let mut s = Settings::default();
        s.defaults.capture.custom_region = Some(PhysRect { x: 5, y: 5, width: 10, height: 10 });
        assert!(s.bring_into_range().is_empty());
        assert!(s.defaults.capture.custom_region.is_some());
    }

    /// Values the window would refuse, in the defaults or in a workflow's own sections, would block every Save.
    #[test]
    fn imported_values_the_window_refuses_are_brought_back() {
        let mut s = Settings::default();
        s.defaults.image.jpeg_quality = 150;
        s.defaults.recording.camera.size_percent = 1;
        s.defaults.beautify.shadow_opacity = 1.5;
        let mut capture = s.defaults.capture.clone();
        capture.delay_ms = 9_000_000;
        s.workflows.push(Workflow {
            patch: TaskSettingsPatch { capture: Some(capture), ..Default::default() },
            id: WorkflowId(1),
            name: "w".into(),
            action: Action::RectangleRegion,
            hotkey: None,
            enabled: true,
        });
        assert_eq!(s.bring_into_range().len(), 4);
        assert_eq!((s.defaults.image.jpeg_quality, s.defaults.recording.camera.size_percent), (100, 5));
        assert_eq!(s.defaults.beautify.shadow_opacity, 1.0);
        let patch = s.workflows.last().map(|w| w.patch.clone()).unwrap_or_default();
        assert_eq!(patch.capture.map(|c| c.delay_ms), Some(limits::DELAY_MS.1));
        assert!(patch.recording.is_none(), "a section the workflow does not set stays unset");
        assert!(s.bring_into_range().is_empty());
    }

    #[test]
    fn encoding_numbers_out_of_range_are_brought_back() {
        use crate::record::{EncodeOptions, Quality};
        let mut s = Settings::default();
        s.defaults.recording.quality = Quality::Bitrate(9_000_000);
        s.defaults.recording.encode = EncodeOptions {
            max_height: 10,
            keyframe_secs: 600,
            audio_kbps: 9_999,
            target_size_mb: 900_000,
            gif_colors: 1,
            webp_quality: 0,
            ..EncodeOptions::default()
        };
        s.bring_into_range();
        let e = s.defaults.recording.encode;
        assert_eq!(s.defaults.recording.quality, Quality::Bitrate(200_000));
        assert_eq!((e.max_height, e.keyframe_secs, e.audio_kbps), (144, 60, 320));
        assert_eq!((e.target_size_mb, e.gif_colors, e.webp_quality), (100_000, 4, 1));

        // Zero is no limit for the height and the target size, so it stays; a Crf above its range is brought back.
        s.defaults.recording.quality = Quality::Crf(200);
        s.defaults.recording.encode = EncodeOptions { max_height: 0, target_size_mb: 0, ..EncodeOptions::default() };
        s.bring_into_range();
        let e = s.defaults.recording.encode;
        assert_eq!(s.defaults.recording.quality, Quality::Crf(63));
        assert_eq!((e.max_height, e.target_size_mb), (0, 0));
        assert_eq!((e.gif_colors, e.webp_quality), (256, 75));
    }
}

#[cfg(test)]
mod json_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn settings_json_round_trip() {
        let s = Settings::default_for(PathBuf::from("/p"));
        let json = serde_json::to_string_pretty(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.workflows[1].name, "Capture region");
        let empty: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.version, SETTINGS_VERSION);
    }

    #[test]
    fn run_as_admin_round_trips_and_old_files_load_without_it() {
        let mut s = Settings::default_for(PathBuf::from("/p"));
        s.run_as_admin = true;
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(back.run_as_admin);
        let mut value = serde_json::to_value(Settings::default_for(PathBuf::from("/p"))).unwrap();
        value.as_object_mut().unwrap().remove("run_as_admin");
        let old: Settings = serde_json::from_value(value).unwrap();
        assert!(!old.run_as_admin);
    }

    #[test]
    fn hotkeys_via_hook_round_trips_and_old_files_load_without_it() {
        let mut s = Settings::default_for(PathBuf::from("/p"));
        s.hotkeys_via_hook = true;
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(back.hotkeys_via_hook);
        let mut value = serde_json::to_value(Settings::default_for(PathBuf::from("/p"))).unwrap();
        value.as_object_mut().unwrap().remove("hotkeys_via_hook");
        let old: Settings = serde_json::from_value(value).unwrap();
        assert!(!old.hotkeys_via_hook);
    }
}
