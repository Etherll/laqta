//! "Reset to default" for the settings window: which settings a page owns, how many of them
//! differ from the defaults, and putting them back. User data (accounts, custom uploaders and
//! actions, effect presets, watch folders, custom models, added workflows) is never reset.

use laqta_domain::Settings;
use laqta_domain::workflow::Workflow;
use serde::Serialize;

/// The settings a reset covers: one settings page, or everything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    General,
    AfterCapture,
    Image,
    Naming,
    Capture,
    Shortcuts,
    Uploads,
    Recording,
    Automation,
    Models,
    /// The Windows start-up options (run as administrator, shortcuts through a keyboard hook).
    /// Start at sign-in is not a setting: it is the OS entry itself, so no reset touches it.
    Integration,
    All,
}

const PAGES: [Scope; 11] = [
    Scope::General,
    Scope::AfterCapture,
    Scope::Image,
    Scope::Naming,
    Scope::Capture,
    Scope::Shortcuts,
    Scope::Uploads,
    Scope::Recording,
    Scope::Automation,
    Scope::Models,
    Scope::Integration,
];

/// The settings other windows write that a reset in the settings window made its own, until the
/// next save: Save writes them as the window has them, whatever they were before.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Claimed {
    pub capture_marks: bool,
    pub editor_hidden_tools: bool,
    /// The shortcuts switch, which the tray and the "disable shortcuts" key also flip.
    pub disable_hotkeys: bool,
}

/// Puts back into `draft` the settings other windows write while the settings window is open (the
/// capture toolbar's colours, the editor's hidden tools), unless the window changed them itself
/// (edited, or `claimed` by a reset): `opened` is what the window started from and `live` what is
/// saved now.
pub fn keep_outside_edits(draft: &mut Settings, opened: &Settings, live: &Settings, claimed: Claimed) {
    if !claimed.capture_marks && draft.capture_marks == opened.capture_marks {
        draft.capture_marks.clone_from(&live.capture_marks);
    }
    if !claimed.editor_hidden_tools && draft.editor_hidden_tools == opened.editor_hidden_tools {
        draft.editor_hidden_tools.clone_from(&live.editor_hidden_tools);
    }
    if !claimed.disable_hotkeys && draft.disable_hotkeys == opened.disable_hotkeys {
        draft.disable_hotkeys = live.disable_hotkeys;
    }
}

/// A reset of `scope` is the window's own change to the settings other windows write, even when
/// it leaves them as they opened: they stop following the saved ones, so Save writes the reset.
pub fn claim_reset(scope: Scope, claimed: &mut Claimed) {
    if matches!(scope, Scope::Capture | Scope::All) {
        claimed.capture_marks = true;
    }
    if scope == Scope::All {
        claimed.editor_hidden_tools = true;
    }
    if matches!(scope, Scope::Shortcuts | Scope::All) {
        claimed.disable_hotkeys = true;
    }
}

/// How many settings in `scope` differ from `defaults`.
pub fn changed(scope: Scope, draft: &Settings, defaults: &Settings) -> usize {
    if scope == Scope::All {
        return PAGES.iter().map(|s| changed(*s, draft, defaults)).sum::<usize>()
            + differ(&draft.tray_click, &defaults.tray_click)
            + differ(&draft.editor_hidden_tools, &defaults.editor_hidden_tools)
            + differ(&draft.history.max_items, &defaults.history.max_items)
            + differ(&draft.defaults.effect_preset, &defaults.defaults.effect_preset)
            + differ(&draft.defaults.screenshots_dir, &defaults.defaults.screenshots_dir)
            + draft
                .workflows
                .iter()
                .filter_map(|w| default_workflow(w, defaults).map(|d| (w, d)))
                .map(|(w, d)| usize::from(w.name != d.name) + differ(&w.patch, &d.patch))
                .sum::<usize>();
    }
    if scope == Scope::Shortcuts {
        // A key is one setting, however many fields it serializes to.
        let keys = draft.workflows.iter().filter_map(|w| default_workflow(w, defaults).map(|d| (w, d)));
        return keys.map(|(w, d)| usize::from(w.hotkey != d.hotkey) + usize::from(w.enabled != d.enabled)).sum::<usize>()
            + usize::from(draft.disable_hotkeys != defaults.disable_hotkeys)
            + missing_workflows(draft, defaults);
    }
    let mut probe = draft.clone();
    reset(scope, &mut probe, defaults);
    differ(draft, &probe)
}

/// Puts the settings in `scope` back to `defaults`.
pub fn reset(scope: Scope, draft: &mut Settings, defaults: &Settings) {
    let (d, f) = (&mut draft.defaults, &defaults.defaults);
    match scope {
        Scope::General => {
            draft.theme = defaults.theme;
            draft.check_updates = defaults.check_updates;
            draft.language.clone_from(&defaults.language);
            draft.screenshots_dir.clone_from(&defaults.screenshots_dir);
            draft.history.enabled = defaults.history.enabled;
            d.general.clone_from(&f.general);
        }
        Scope::AfterCapture => d.after_capture = f.after_capture,
        Scope::Image => {
            d.image.clone_from(&f.image);
            d.beautify.clone_from(&f.beautify);
        }
        Scope::Naming => d.naming.clone_from(&f.naming),
        Scope::Capture => {
            let scrolling = d.capture.scrolling.clone();
            d.capture.clone_from(&f.capture);
            d.capture.scrolling = scrolling;
            // The capture toolbar's colours and sizes belong to the capture page too.
            draft.capture_marks.clone_from(&defaults.capture_marks);
        }
        Scope::Shortcuts => {
            draft.disable_hotkeys = defaults.disable_hotkeys;
            for workflow in &mut draft.workflows {
                if let Some(default) = default_workflow(workflow, defaults) {
                    reset_shortcut(workflow, default);
                }
            }
            restore_workflows(draft, defaults);
        }
        Scope::Uploads => {
            d.upload.clone_from(&f.upload);
            d.after_upload = f.after_upload;
        }
        Scope::Recording => d.recording.clone_from(&f.recording),
        Scope::Automation => {
            draft.auto_capture.clone_from(&defaults.auto_capture);
            d.capture.scrolling.clone_from(&f.capture.scrolling);
        }
        Scope::Models => {
            let custom = std::mem::take(&mut draft.models.custom);
            draft.models.clone_from(&defaults.models);
            draft.models.custom = custom;
            draft.cloud.clone_from(&defaults.cloud);
            // The Lens section sits on the AI features page.
            draft.lens.clone_from(&defaults.lens);
        }
        Scope::Integration => {
            draft.run_as_admin = defaults.run_as_admin;
            draft.hotkeys_via_hook = defaults.hotkeys_via_hook;
        }
        Scope::All => {
            for page in PAGES {
                reset(page, draft, defaults);
            }
            let (d, f) = (&mut draft.defaults, &defaults.defaults);
            d.effect_preset.clone_from(&f.effect_preset);
            d.screenshots_dir.clone_from(&f.screenshots_dir);
            draft.tray_click = defaults.tray_click;
            draft.editor_hidden_tools.clone_from(&defaults.editor_hidden_tools);
            draft.history.max_items = defaults.history.max_items;
            for workflow in &mut draft.workflows {
                if let Some(default) = default_workflow(workflow, defaults) {
                    workflow.name.clone_from(&default.name);
                    workflow.patch = default.patch.clone();
                }
            }
        }
    }
}

/// How many built-in workflows the draft no longer has (the Workflows page can remove one).
fn missing_workflows(draft: &Settings, defaults: &Settings) -> usize {
    defaults.workflows.iter().filter(|d| !has_workflow(draft, d)).count()
}

/// Brings back each removed built-in workflow, where it was in the defaults.
fn restore_workflows(draft: &mut Settings, defaults: &Settings) {
    for (index, default) in defaults.workflows.iter().enumerate() {
        if !has_workflow(draft, default) {
            let at = index.min(draft.workflows.len());
            draft.workflows.insert(at, default.clone());
        }
    }
}

/// Whether `draft` still has the built-in workflow `default`.
fn has_workflow(draft: &Settings, default: &Workflow) -> bool {
    draft.workflows.iter().any(|w| w.id == default.id && w.action == default.action)
}

/// The built-in workflow `workflow` started as (same id and action), if it is one.
pub fn default_workflow<'a>(workflow: &Workflow, defaults: &'a Settings) -> Option<&'a Workflow> {
    defaults.workflows.iter().find(|d| d.id == workflow.id && d.action == workflow.action)
}

/// True when a built-in workflow's key or on/off state differs from its default.
pub fn shortcut_changed(workflow: &Workflow, defaults: &Settings) -> bool {
    default_workflow(workflow, defaults).is_some_and(|d| d.hotkey != workflow.hotkey || d.enabled != workflow.enabled)
}

/// Puts a built-in workflow's key and on/off state back.
pub fn reset_shortcut(workflow: &mut Workflow, default: &Workflow) {
    workflow.hotkey = default.hotkey;
    workflow.enabled = default.enabled;
}

/// The text each settings field shows for a value of the settings, so a field can tell whether
/// it differs from the default and what its reset puts back. The settings window fills its fields
/// from this too, so the two can't drift apart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputTexts {
    pub dir: String,
    pub pattern: String,
    pub window_pattern: String,
    pub subfolder: String,
    pub jpeg_quality: String,
    pub auto_jpeg: String,
    pub thumb_w: String,
    pub thumb_h: String,
    pub delay: String,
    pub toast_ms: String,
    pub toast_fade: String,
    pub thumb_suffix: String,
    pub magnifier_pixels: String,
    pub min_size: String,
    pub custom_region: String,
    pub window_title: String,
    pub sound_capture: String,
    pub sound_task: String,
    pub sound_error: String,
    pub clipboard_format: String,
    pub retries: String,
    /// Megabytes; empty when no file is asked about.
    pub large_file: String,
    pub rec_fps: String,
    pub rec_gif_fps: String,
    pub rec_gif_max_width: String,
    pub rec_crf: String,
    pub rec_bitrate: String,
    pub rec_target_size: String,
    pub rec_keyframe: String,
    pub rec_webp_quality: String,
    pub rec_countdown: String,
    pub rec_duration: String,
    pub rec_microphone: String,
    pub rec_args: String,
    pub rec_ffmpeg: String,
    pub rec_camera_device: String,
    pub rec_camera_size: String,
    pub auto_interval: String,
    pub auto_count: String,
    /// Start delay, scroll delay, max frames, scroll amount, ignore top, ignore bottom.
    pub scroll: [String; 6],
    /// Background and padding: padding, background, second background, corner radius, shadow size, shadow percent.
    pub beautify: [String; 6],
    /// The analyzer's base URL, model and prompt.
    pub cloud: [String; 3],
}

fn path_text(p: &Option<std::path::PathBuf>) -> String {
    p.as_ref().map(|p| p.display().to_string()).unwrap_or_default()
}

/// Bytes as the whole megabytes a field shows, at least one.
pub fn megabytes(bytes: u64) -> u64 {
    (bytes / (1024 * 1024)).max(1)
}

/// A shadow's opacity as the whole percent its field shows.
pub fn shadow_percent(opacity: f32) -> u32 {
    (opacity.clamp(0.0, 1.0) * 100.0).round() as u32
}

impl InputTexts {
    pub fn of(s: &Settings) -> Self {
        let d = &s.defaults;
        let o = &d.capture.scrolling;
        let a = &s.cloud.analyzer;
        InputTexts {
            dir: s.screenshots_dir.display().to_string(),
            pattern: d.naming.pattern.clone(),
            window_pattern: d.naming.window_pattern.clone(),
            subfolder: d.naming.subfolder.clone(),
            jpeg_quality: d.image.jpeg_quality.to_string(),
            auto_jpeg: d.image.auto_jpeg_above_bytes.map(|b| (b / 1024).to_string()).unwrap_or_default(),
            thumb_w: d.image.thumbnail_width.to_string(),
            thumb_h: d.image.thumbnail_height.to_string(),
            delay: d.capture.delay_ms.to_string(),
            toast_ms: d.general.toast.duration_ms.to_string(),
            toast_fade: d.general.toast.fade_ms.to_string(),
            thumb_suffix: d.image.thumbnail_suffix.clone(),
            magnifier_pixels: d.capture.region.magnifier_pixels.to_string(),
            min_size: d.capture.region.min_size.to_string(),
            custom_region: d.capture.custom_region.map(|r| format!("{}, {}, {}, {}", r.x, r.y, r.width, r.height)).unwrap_or_default(),
            window_title: d.capture.custom_window_title.clone(),
            sound_capture: path_text(&d.general.custom_capture_sound),
            sound_task: path_text(&d.general.custom_task_sound),
            sound_error: path_text(&d.general.custom_error_sound),
            clipboard_format: d.upload.clipboard_format.clone(),
            retries: d.upload.retries.to_string(),
            large_file: match d.upload.large_file_warning_bytes {
                0 => String::new(),
                bytes => megabytes(bytes).to_string(),
            },
            beautify: [
                d.beautify.padding.to_string(),
                d.beautify.background.to_hex(),
                d.beautify.background_end.map(|c| c.to_hex()).unwrap_or_default(),
                d.beautify.corner_radius.to_string(),
                d.beautify.shadow_size.to_string(),
                shadow_percent(d.beautify.shadow_opacity).to_string(),
            ],
            rec_fps: d.recording.fps.to_string(),
            rec_gif_fps: d.recording.gif_fps.to_string(),
            rec_gif_max_width: d.recording.gif_max_width.to_string(),
            rec_crf: match d.recording.quality {
                laqta_domain::record::Quality::Crf(c) => c.to_string(),
                _ => String::new(),
            },
            rec_bitrate: match d.recording.quality {
                laqta_domain::record::Quality::Bitrate(kbps) => kbps.to_string(),
                _ => String::new(),
            },
            rec_target_size: d.recording.encode.target_size_mb.to_string(),
            rec_keyframe: d.recording.encode.keyframe_secs.to_string(),
            rec_webp_quality: d.recording.encode.webp_quality.to_string(),
            rec_countdown: d.recording.countdown_secs.to_string(),
            rec_duration: d.recording.fixed_duration_secs.to_string(),
            rec_microphone: d.recording.microphone.clone().unwrap_or_default(),
            rec_args: d.recording.custom_args.clone(),
            rec_ffmpeg: d.recording.ffmpeg_path.clone(),
            rec_camera_device: d.recording.camera.device.clone(),
            rec_camera_size: d.recording.camera.size_percent.to_string(),
            auto_interval: (s.auto_capture.interval_ms / 1000).to_string(),
            auto_count: s.auto_capture.count.to_string(),
            scroll: [o.start_delay_ms, o.scroll_delay_ms, o.max_frames, o.scroll_amount, o.ignore_top, o.ignore_bottom]
                .map(|v| v.to_string()),
            cloud: [a.base_url.clone(), a.model.clone(), a.prompt.clone()],
        }
    }
}

/// Whether a field's text differs from its default. Spaces at the ends don't count.
pub fn text_changed(current: &str, default: &str) -> bool {
    current.trim() != default.trim()
}

/// Leaf values that differ between two serializable values (1 for a changed scalar, or a list that
/// changed length).
/// Whether `draft` holds an edit that is not saved: something other than what the window `opened`
/// with, and other than what is `live` (the choices that save at once).
pub fn unsaved(draft: &Settings, opened: &Settings, live: &Settings) -> bool {
    match [draft, opened, live].map(serde_json::to_value) {
        [Ok(draft), Ok(opened), Ok(live)] => edited(&draft, &opened, &live),
        _ => false,
    }
}

fn edited(draft: &serde_json::Value, opened: &serde_json::Value, live: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (draft, opened, live) {
        (Value::Object(d), Value::Object(o), Value::Object(l)) => {
            let null = Value::Null;
            let keys: std::collections::BTreeSet<&String> = d.keys().chain(o.keys()).collect();
            keys.into_iter().any(|k| edited(d.get(k).unwrap_or(&null), o.get(k).unwrap_or(&null), l.get(k).unwrap_or(&null)))
        }
        _ => draft != opened && draft != live,
    }
}

fn differ<T: Serialize>(a: &T, b: &T) -> usize {
    match (serde_json::to_value(a), serde_json::to_value(b)) {
        (Ok(a), Ok(b)) => leaves(&a, &b),
        _ => 0,
    }
}

fn leaves(a: &serde_json::Value, b: &serde_json::Value) -> usize {
    use serde_json::Value;
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            let null = Value::Null;
            let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            keys.into_iter().map(|k| leaves(a.get(k).unwrap_or(&null), b.get(k).unwrap_or(&null))).sum()
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => a.iter().zip(b).map(|(a, b)| leaves(a, b)).sum(),
        (a, b) => usize::from(a != b),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use laqta_domain::hotkey::KeyChord;
    use laqta_domain::settings::Theme;

    #[test]
    fn only_what_is_neither_opened_nor_live_is_unsaved() {
        let opened = defaults();
        let mut live = opened.clone();
        live.theme = if opened.theme == Theme::Dark { Theme::Light } else { Theme::Dark };
        assert!(!unsaved(&opened, &opened, &live), "another window's change is no edit");
        let mut draft = live.clone();
        assert!(!unsaved(&draft, &opened, &live), "the theme saves at once");
        draft.history.enabled = !opened.history.enabled;
        assert!(unsaved(&draft, &opened, &live));
    }

    fn defaults() -> Settings {
        Settings::default_for("/home/u/Pictures".into())
    }

    #[test]
    fn defaults_have_nothing_to_reset() {
        let d = defaults();
        for scope in PAGES.into_iter().chain([Scope::All]) {
            assert_eq!(changed(scope, &d, &d), 0, "{scope:?}");
        }
    }

    #[test]
    fn the_integration_page_owns_the_windows_start_up_options() {
        let d = defaults();
        let mut s = d.clone();
        s.run_as_admin = true;
        s.hotkeys_via_hook = true;
        assert_eq!(changed(Scope::Integration, &s, &d), 2);
        assert_eq!(changed(Scope::All, &s, &d), 2, "Reset all counts them too");
        reset(Scope::All, &mut s, &d);
        assert!(!s.run_as_admin && !s.hotkeys_via_hook);
    }

    #[test]
    fn the_ai_page_owns_the_lens_settings() {
        let d = defaults();
        let mut s = d.clone();
        s.lens.similar_limit = 7;
        s.lens.identify_objects = !d.lens.identify_objects;
        assert_eq!(changed(Scope::Models, &s, &d), 2);
        assert_eq!(changed(Scope::All, &s, &d), 2, "Reset all counts them too");
        reset(Scope::All, &mut s, &d);
        assert_eq!(s.lens, d.lens);
    }

    #[test]
    fn the_capture_page_owns_the_toolbar_colours() {
        let d = defaults();
        let mut s = d.clone();
        s.capture_marks.push(laqta_domain::capture::MarkStyle {
            tool: "Freehand".into(),
            color: laqta_domain::color::Rgba::rgb(1, 2, 3),
            size: 2,
        });
        assert_eq!(changed(Scope::Capture, &s, &d), 1);
        assert_eq!(changed(Scope::All, &s, &d), 1, "counted once");
        reset(Scope::Capture, &mut s, &d);
        assert!(s.capture_marks.is_empty());
    }

    #[test]
    fn a_save_keeps_what_other_windows_wrote_since_it_opened() {
        let opened = defaults();
        let mut draft = opened.clone();
        draft.theme = Theme::Dark;
        let mut live = opened.clone();
        live.capture_marks.push(laqta_domain::capture::MarkStyle {
            tool: "Arrow".into(),
            color: laqta_domain::color::Rgba::rgb(1, 2, 3),
            size: 0,
        });
        live.editor_hidden_tools.push("Spotlight".into());
        keep_outside_edits(&mut draft, &opened, &live, Claimed::default());
        assert_eq!(draft.capture_marks, live.capture_marks);
        assert_eq!(draft.editor_hidden_tools, live.editor_hidden_tools);
        assert_eq!(draft.theme, Theme::Dark, "the window's own edits stay");

        let mut reset_here = opened.clone();
        reset_here.editor_hidden_tools.clear();
        let mut opened_with = opened.clone();
        opened_with.editor_hidden_tools.push("Blur".into());
        keep_outside_edits(&mut reset_here, &opened_with, &live, Claimed::default());
        assert!(reset_here.editor_hidden_tools.is_empty(), "a change made in the window wins");
    }

    #[test]
    fn a_reset_wins_over_colours_picked_since_the_window_opened() {
        // The colours were at their defaults at the reset, and another window picked one after it.
        let d = defaults();
        let opened = d.clone();
        let mut draft = d.clone();
        let mut claimed = Claimed::default();
        reset(Scope::Capture, &mut draft, &d);
        claim_reset(Scope::Capture, &mut claimed);
        let mut live = d.clone();
        live.capture_marks.push(laqta_domain::capture::MarkStyle {
            tool: "Arrow".into(),
            color: laqta_domain::color::Rgba::rgb(1, 2, 3),
            size: 0,
        });
        keep_outside_edits(&mut draft, &opened, &live, claimed);
        assert!(draft.capture_marks.is_empty(), "Save writes the reset");
        assert_eq!(draft.editor_hidden_tools, live.editor_hidden_tools, "a Capture reset claims only its own");
    }

    #[test]
    fn a_shortcuts_switch_flipped_elsewhere_survives_a_save_unless_the_window_changed_it() {
        let d = defaults();
        let (opened, mut live) = (d.clone(), d.clone());
        live.disable_hotkeys = true;

        let mut untouched = opened.clone();
        keep_outside_edits(&mut untouched, &opened, &live, Claimed::default());
        assert!(untouched.disable_hotkeys, "the tray's switch is kept");

        let mut changed_here = opened.clone();
        changed_here.disable_hotkeys = true;
        let live_off = opened.clone();
        keep_outside_edits(&mut changed_here, &opened, &live_off, Claimed::default());
        assert!(changed_here.disable_hotkeys, "the window's own change wins");

        let mut claimed = Claimed::default();
        claim_reset(Scope::Shortcuts, &mut claimed);
        let mut reset_draft = opened.clone();
        keep_outside_edits(&mut reset_draft, &opened, &live, claimed);
        assert!(!reset_draft.disable_hotkeys, "a Shortcuts reset claims the switch");
    }

    #[test]
    fn reset_all_counts_a_renamed_built_in_workflow() {
        let d = defaults();
        let mut s = d.clone();
        s.workflows[0].name = "Mine".into();
        assert_eq!(changed(Scope::All, &s, &d), 1, "the Reset all button would do nothing");
        reset(Scope::All, &mut s, &d);
        assert_eq!(changed(Scope::All, &s, &d), 0);
    }

    #[test]
    fn reset_all_brings_back_a_removed_built_in_workflow() {
        let d = defaults();
        let mut s = d.clone();
        let removed = s.workflows.remove(1);
        assert_eq!(changed(Scope::All, &s, &d), 1, "the Reset all button would do nothing");
        reset(Scope::All, &mut s, &d);
        assert_eq!(s.workflows[1], removed, "back where it was");
        assert_eq!(changed(Scope::All, &s, &d), 0);
    }

    #[test]
    fn the_shortcuts_reset_brings_back_a_removed_built_in_workflow() {
        let d = defaults();
        let mut s = d.clone();
        let removed = s.workflows.remove(2);
        assert_eq!(changed(Scope::Shortcuts, &s, &d), 1, "the page would hide its reset button");
        reset(Scope::Shortcuts, &mut s, &d);
        assert_eq!(s.workflows[2], removed);
        assert_eq!(changed(Scope::Shortcuts, &s, &d), 0);
    }

    #[test]
    fn a_page_counts_and_resets_only_its_own_settings() {
        let d = defaults();
        let mut s = d.clone();
        s.defaults.image.jpeg_quality = 42;
        s.defaults.image.thumbnail_width += 1;
        s.theme = Theme::Dark;
        assert_eq!(changed(Scope::Image, &s, &d), 2);
        assert_eq!(changed(Scope::General, &s, &d), 1);
        reset(Scope::Image, &mut s, &d);
        assert_eq!(changed(Scope::Image, &s, &d), 0);
        assert_eq!(s.theme, Theme::Dark, "another page's setting was reset");
    }

    #[test]
    fn capture_and_automation_split_the_capture_options() {
        let d = defaults();
        let mut s = d.clone();
        s.defaults.capture.scrolling.max_frames += 1;
        s.defaults.capture.delay_ms += 1;
        reset(Scope::Capture, &mut s, &d);
        assert_eq!(s.defaults.capture.delay_ms, d.defaults.capture.delay_ms);
        assert_ne!(s.defaults.capture.scrolling.max_frames, d.defaults.capture.scrolling.max_frames);
        reset(Scope::Automation, &mut s, &d);
        assert_eq!(s, d);
    }

    #[test]
    fn shortcuts_reset_built_in_keys_and_keep_added_workflows() {
        let d = defaults();
        let mut s = d.clone();
        s.workflows[0].hotkey = Some("Ctrl+W".parse::<KeyChord>().unwrap());
        s.workflows[1].enabled = false;
        let mut added = s.workflows[0].clone();
        added.id = laqta_domain::workflow::WorkflowId(99);
        added.hotkey = Some("Alt+B".parse().unwrap());
        s.workflows.push(added);
        assert!(shortcut_changed(&s.workflows[0], &d));
        assert!(!shortcut_changed(&s.workflows[5], &d), "an added workflow has no default");
        assert_eq!(changed(Scope::Shortcuts, &s, &d), 2);
        reset(Scope::Shortcuts, &mut s, &d);
        assert_eq!(s.workflows.len(), 6);
        assert_eq!(s.workflows[..5], d.workflows[..]);
        assert_eq!(s.workflows[5].hotkey, Some("Alt+B".parse().unwrap()));
    }

    #[test]
    fn reset_all_keeps_user_data() {
        let d = defaults();
        let mut s = d.clone();
        s.models.custom.push(laqta_domain::settings::CustomModel {
            id: "custom-1".into(),
            name: "Mine".into(),
            task: "background".into(),
            family: "matting".into(),
        });
        s.watch_folders.push(Default::default());
        s.models.provider = laqta_domain::settings::ModelProvider::Cpu;
        s.defaults.effect_preset = "Shadow".into();
        assert_eq!(changed(Scope::All, &s, &d), 2);
        reset(Scope::All, &mut s, &d);
        assert_eq!(changed(Scope::All, &s, &d), 0);
        assert_eq!(s.models.custom.len(), 1);
        assert_eq!(s.watch_folders.len(), 1);
    }
}
