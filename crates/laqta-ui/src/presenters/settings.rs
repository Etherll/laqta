//! Settings shown as differences from defaults, option labels, and the name-pattern preview.

use laqta_domain::hotkey::{KeyChord, find_conflicts};
use laqta_domain::naming::{self, NameContext};
use laqta_domain::workflow::{AfterCaptureTasks, AfterUploadTasks, ExternalAction, FileExistsAction, TaskSettingsPatch};
use laqta_domain::{ImageFormat, Settings};
use laqta_ports::HostInfo;

/// One after-capture option for the settings page. `available` is false for steps whose feature
/// is not built yet; the UI shows them disabled. `group` is the heading it is listed under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskOption {
    pub flag: AfterCaptureTasks,
    pub label: String,
    pub available: bool,
    pub group: &'static str,
}

/// The after-capture steps in the order the settings page lists them, grouped by what they do.
pub fn after_capture_options() -> Vec<TaskOption> {
    let o = |group, flag: AfterCaptureTasks, label: &str| {
        // ShareX's text names Windows' file manager.
        let own = flag == AfterCaptureTasks::SHOW_IN_EXPLORER && !cfg!(windows);
        let label =
            if own { label.to_owned() } else { flag_label("AfterCaptureTasks", flag.iter_names().next().map(|(name, _)| name), label) };
        TaskOption { flag, label, available: true, group }
    };
    vec![
        o("Save", AfterCaptureTasks::SAVE_IMAGE_TO_FILE, "Save to the screenshots folder"),
        o("Save", AfterCaptureTasks::SAVE_IMAGE_TO_FILE_WITH_DIALOG, "Ask where to save"),
        o("Save", AfterCaptureTasks::SAVE_THUMBNAIL_IMAGE_TO_FILE, "Also save a thumbnail"),
        o("Save", AfterCaptureTasks::DELETE_FILE, "Delete the saved file afterwards"),
        o("Copy", AfterCaptureTasks::COPY_IMAGE_TO_CLIPBOARD, "Copy the image"),
        o("Copy", AfterCaptureTasks::COPY_FILE_TO_CLIPBOARD, "Copy the file"),
        o("Copy", AfterCaptureTasks::COPY_FILE_PATH_TO_CLIPBOARD, "Copy the file path"),
        o("Copy", AfterCaptureTasks::COPY_FOLDER_PATH_TO_CLIPBOARD, "Copy the folder path"),
        o("Edit", AfterCaptureTasks::ANNOTATE_IMAGE, "Open in the image editor"),
        o("Edit", AfterCaptureTasks::OPEN_IN_PHOTO_EDITOR, "Open in the photo editor"),
        o("Edit", AfterCaptureTasks::BEAUTIFY_IMAGE, "Add a background and padding"),
        o("Edit", AfterCaptureTasks::ADD_IMAGE_EFFECTS, "Apply image effects"),
        o("Edit", AfterCaptureTasks::REMOVE_BACKGROUND, "Remove the background"),
        o("Share", AfterCaptureTasks::SHOW_BEFORE_UPLOAD_WINDOW, "Ask before uploading"),
        o("Share", AfterCaptureTasks::UPLOAD_IMAGE_TO_HOST, "Upload"),
        o("Share", AfterCaptureTasks::SEND_IMAGE_TO_PRINTER, "Print"),
        o("Other", AfterCaptureTasks::SHOW_AFTER_CAPTURE_WINDOW, "Show the after-capture window"),
        o("Other", AfterCaptureTasks::SHOW_QUICK_TASK_MENU, "Show the quick task menu"),
        o("Other", AfterCaptureTasks::SHOW_IN_EXPLORER, "Show the file in the file manager"),
        o("Other", AfterCaptureTasks::PIN_TO_SCREEN, "Pin to the screen"),
        o("Other", AfterCaptureTasks::DO_OCR, "Recognize text (OCR)"),
        o("Other", AfterCaptureTasks::SCAN_QR_CODE, "Scan QR codes"),
        o("Other", AfterCaptureTasks::ANALYZE_IMAGE, "Describe the image with AI"),
        o("Other", AfterCaptureTasks::PERFORM_ACTIONS, "Run custom actions"),
    ]
}

pub fn after_upload_options() -> Vec<(AfterUploadTasks, String)> {
    let options = [
        (AfterUploadTasks::COPY_URL_TO_CLIPBOARD, "Copy the link"),
        (AfterUploadTasks::USE_URL_SHORTENER, "Shorten the link"),
        (AfterUploadTasks::SHARE_URL, "Share the link"),
        (AfterUploadTasks::OPEN_URL, "Open the link"),
        (AfterUploadTasks::SHOW_QR_CODE, "Show a QR code"),
        (AfterUploadTasks::SHOW_AFTER_UPLOAD_WINDOW, "Show the after-upload window"),
    ];
    let label = |flag: AfterUploadTasks, english| flag_label("AfterUploadTasks", flag.iter_names().next().map(|(name, _)| name), english);
    options.map(|(flag, english)| (flag, label(flag, english))).into()
}

/// What the switch of the custom actions says.
pub fn run_actions_label() -> String {
    after_capture_options().into_iter().find(|o| o.flag == AfterCaptureTasks::PERFORM_ACTIONS).map(|o| o.label).unwrap_or_default()
}

/// The translation of a task flag: ShareX names it `<kind>_SaveImageToFile` for `SAVE_IMAGE_TO_FILE`.
fn flag_label(kind: &str, flag: Option<&str>, english: &str) -> String {
    crate::i18n::t(&format!("{kind}_{}", flag.unwrap_or_default().replace('_', "")), english)
}

/// What a save does when the file is there already.
pub fn file_exists_label(action: FileExistsAction, english: &str) -> String {
    let name = match action {
        FileExistsAction::AppendNumber => "UniqueName",
        FileExistsAction::Overwrite => "Overwrite",
        FileExistsAction::Skip => "Cancel",
        FileExistsAction::Ask => "Ask",
    };
    crate::i18n::t(&format!("FileExistAction_{name}"), english)
}

/// Copied-text templates (upload-info tokens) offered as presets.
pub const CLIPBOARD_FORMATS: [(&str, &str); 6] = [
    ("URL", "$url"),
    ("Short URL", "$shorturl"),
    ("Markdown", "![$filenamenoext]($url)"),
    ("HTML", "<a href=\"$url\"><img src=\"$thumbnailurl\" alt=\"$filename\"/></a>"),
    ("Forum (BBCode)", "[url=$url][img]$thumbnailurl[/img][/url]"),
    ("Wiki", "[$url $filename]"),
];

/// The URL sharing services (`laqta-upload` sharer ids).
pub const SHARERS: [(&str, &str); 10] = [
    ("email", "Email"),
    ("pushbullet", "Pushbullet"),
    ("facebook", "Facebook"),
    ("reddit", "Reddit"),
    ("pinterest", "Pinterest"),
    ("tumblr", "Tumblr"),
    ("linkedin", "LinkedIn"),
    ("vk", "VK"),
    ("google-lens", "Google Lens"),
    ("bing-visual-search", "Bing Visual Search"),
];

/// Shorteners: the catalog's shortener entries plus Bitly when an account exists.
pub fn shortener_choices(custom: &[(String, String)], hosts: &[laqta_domain::hosts::HostAccount]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = SHORTENERS.iter().map(|(id, n)| (id.to_string(), n.to_string())).collect();
    if hosts.iter().any(|h| h.kind == laqta_domain::hosts::HostKind::Bitly) {
        out.insert(0, ("bitly".into(), "Bitly".into()));
    }
    out.extend_from_slice(custom);
    out
}

/// What a destination row says in place of its description when uploads there can't work yet: Imgur
/// refuses every upload until an Imgur account has a client id (as `laqta_app`'s upload task checks).
pub fn destination_note(id: &str, hosts: &[laqta_domain::hosts::HostAccount]) -> Option<&'static str> {
    let imgur_ready =
        hosts.iter().find(|h| h.kind == laqta_domain::hosts::HostKind::Imgur).is_some_and(|h| !h.get("client_id").trim().is_empty());
    (id == "imgur" && !imgur_ready).then_some("Needs an Imgur account. Add one under Accounts.")
}

/// What a connected AI service's model list means for the typed `model`: `known` when the list has it.
pub fn models_note(count: usize, known: bool, model: &str) -> String {
    use super::copy::count as n;
    match (count, known, model.is_empty()) {
        (0, _, _) => "Connected. The service lists no models.".to_owned(),
        (c, true, _) => format!("Connected. {} available.", n(c, "model", "models")),
        (1, false, true) => "Connected. Pick its model below, or type a name.".to_owned(),
        (c, false, true) => format!("Connected. Pick one of its {c} models below, or type a name."),
        (c, false, false) => format!("Connected, but it has no model named \"{model}\" ({}).", n(c, "other", "others")),
    }
}

/// The user's own uploaders as (id, name), each once whatever it uploads.
pub fn custom_uploaders(uploaders: &dyn laqta_ports::Uploaders) -> Vec<(String, String)> {
    let destinations = uploaders.destination_list().into_iter().filter(|(id, _)| id.starts_with("custom:"));
    let others = uploaders.custom_shortener_list().into_iter().chain(uploaders.custom_sharer_list());
    let mut all: Vec<_> = destinations.map(|(id, _)| id).chain(others.map(|(id, _)| id)).collect();
    all.sort();
    all.dedup();
    all.into_iter().map(|id| (id.clone(), id.trim_start_matches("custom:").to_owned())).collect()
}

/// The kinds that can still be added: an account's keys are stored under its kind, so a second one of a kind would
/// share them.
pub fn addable_accounts(hosts: &[laqta_domain::hosts::HostAccount]) -> Vec<laqta_domain::hosts::HostKind> {
    laqta_domain::hosts::HostKind::ALL.into_iter().filter(|kind| hosts.iter().all(|host| host.kind != *kind)).collect()
}

/// The bundled sharing services, then the user's own `.sxcu` ones.
pub fn sharer_choices(custom: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = SHARERS.iter().map(|(id, n)| (id.to_string(), n.to_string())).collect();
    out.extend_from_slice(custom);
    out
}

/// The catalog's shorteners (`laqta-upload/catalog`).
pub const SHORTENERS: [(&str, &str); 12] = [
    ("sxcu:is-gd", "is.gd"),
    ("sxcu:v-gd", "v.gd"),
    ("sxcu:tinyurl", "TinyURL"),
    ("sxcu:yourls", "YOURLS"),
    ("sxcu:polr", "Polr"),
    ("sxcu:kutt", "Kutt"),
    ("sxcu:zero-width", "Zero Width"),
    ("sxcu:turl", "TURL"),
    ("sxcu:2-gp", "2.gp"),
    ("sxcu:qr-net", "qr.net"),
    ("sxcu:vurl", "vurl"),
    ("sxcu:nlcm", "nlcm"),
];

pub fn format_label(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::Gif => "GIF",
        ImageFormat::Bmp => "BMP",
        ImageFormat::Tiff => "TIFF",
        ImageFormat::WebP => "WebP (lossless)",
        #[allow(unreachable_patterns)]
        _ => "Other",
    }
}

fn section_label(name: &str) -> &'static str {
    match name {
        "after_capture" => "After capture",
        "after_upload" => "After upload",
        "upload" => "Destinations",
        "general" => "General",
        "image" => "Image",
        "capture" => "Capture",
        "naming" => "File naming",
        "screenshots_dir" => "Screenshots folder",
        "beautify" => "Background and padding",
        "effects" => "Image effects",
        "recording" => "Recording",
        _ => "Other",
    }
}

/// Labels of the sections a workflow overrides, for "differences from defaults".
pub fn overridden_labels(patch: &TaskSettingsPatch) -> Vec<&'static str> {
    patch.overridden_sections().into_iter().map(section_label).collect()
}

/// The overridden sections the Shortcuts page has no editor for (all but after-capture steps), as
/// labels. ShareX imports set these; the page lists them so they can be seen and removed.
pub fn hidden_override_labels(patch: &TaskSettingsPatch) -> Vec<&'static str> {
    patch.overridden_sections().into_iter().filter(|s| *s != "after_capture").map(section_label).collect()
}

/// Drops every override but the after-capture steps, so the workflow uses the default settings.
pub fn clear_hidden_overrides(patch: &mut TaskSettingsPatch) {
    *patch = TaskSettingsPatch { after_capture: patch.after_capture, ..TaskSettingsPatch::default() };
}

/// A preview of a name pattern with fixed sample values.
pub fn name_preview(pattern: &str, now: jiff::civil::DateTime, host: &HostInfo) -> String {
    with_sample(now, host, |ctx| naming::file_name(pattern, ctx))
}

/// A preview of a subfolder pattern, whose slashes make folders.
pub fn subfolder_preview(pattern: &str, now: jiff::civil::DateTime, host: &HostInfo) -> String {
    let expanded = with_sample(now, host, |ctx| naming::expand(pattern, ctx));
    let folders: Vec<&str> = expanded.split(['/', '\\']).map(str::trim).filter(|s| !s.is_empty()).collect();
    if folders.is_empty() { "No subfolder".into() } else { format!("Preview: {}", folders.join("/")) }
}

fn with_sample(now: jiff::civil::DateTime, host: &HostInfo, work: impl FnOnce(&mut NameContext<'_>) -> String) -> String {
    let mut n = 7u64;
    let mut rng = || {
        n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        n >> 11
    };
    let no_files = |_: &str| -> Vec<String> { Vec::new() };
    let mut ctx = NameContext {
        now,
        unix_seconds: 0,
        window_title: "Untitled - Editor",
        process_name: "editor",
        width: Some(1920),
        height: Some(1080),
        counter: 1,
        user_name: &host.user_name,
        user_login: &host.user_login,
        computer_name: &host.computer_name,
        read_lines: &no_files,
        rng: &mut rng,
    };
    work(&mut ctx)
}

/// Text for each hotkey bound more than once, e.g. "Ctrl+PrintScreen is used by 2 workflows".
pub fn hotkey_conflicts(settings: &Settings) -> Vec<String> {
    let bindings: Vec<(KeyChord, usize)> =
        settings.workflows.iter().enumerate().filter(|(_, w)| w.enabled).filter_map(|(i, w)| w.hotkey.map(|h| (h, i))).collect();
    find_conflicts(&bindings).into_iter().map(|(chord, idx)| format!("{chord} is used by {} shortcuts", idx.len())).collect()
}

/// The update row while the update downloads.
pub fn downloading(done: u64, total: Option<u64>) -> String {
    match total.filter(|total| *total > 0) {
        Some(total) => format!("Downloading the update… {}%", (done.min(total) as f64 / total as f64 * 100.0) as u32),
        None => "Downloading the update…".to_owned(),
    }
}

/// The custom action a picked program starts as: its own name, given the saved file.
pub fn new_action(program: std::path::PathBuf) -> ExternalAction {
    let name = program.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    ExternalAction { name, program, args: "\"%input\"".into(), enabled: true, hidden: true, ..ExternalAction::default() }
}

/// The extensions in a typed list such as "png, .JPG; gif".
pub fn extensions(text: &str) -> Vec<String> {
    text.split([',', ';', ' ']).map(|ext| ext.trim_start_matches(['*', '.'])).filter(|ext| !ext.is_empty()).map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_with_one_model_says_it_in_the_singular() {
        assert_eq!(models_note(1, true, "llava"), "Connected. 1 model available.");
        assert_eq!(models_note(1, false, ""), "Connected. Pick its model below, or type a name.");
        assert_eq!(models_note(1, false, "x"), "Connected, but it has no model named \"x\" (1 other).");
        assert_eq!(models_note(3, true, "llava"), "Connected. 3 models available.");
    }

    #[test]
    fn imgur_without_a_client_id_says_it_needs_an_account() {
        use laqta_domain::hosts::{HostAccount, HostKind};
        assert!(destination_note("imgur", &[]).is_some());
        let mut account = HostAccount::new(HostKind::Imgur);
        assert!(destination_note("imgur", std::slice::from_ref(&account)).is_some());
        account.values.insert("client_id".into(), "abc".into());
        assert_eq!(destination_note("imgur", &[account]), None);
        assert_eq!(destination_note("uguu", &[]), None);
    }

    #[test]
    fn a_custom_action_starts_with_the_program_and_the_saved_file() {
        let action = new_action("/usr/bin/pngquant".into());
        assert_eq!((action.name.as_str(), action.output_extension.as_str()), ("pngquant", ""));
        let (argv, output) = action.argv(std::path::Path::new("/a/my shot.png"));
        assert_eq!((argv, output), (vec!["/a/my shot.png".to_owned()], None));
        assert!(action.applies_to(std::path::Path::new("/a/x.mp4")));
        assert_eq!(extensions(" png, .JPG;*.gif "), ["png", "JPG", "gif"]);
        assert!(extensions("").is_empty());
    }

    #[test]
    fn the_update_row_counts_what_has_come() {
        assert_eq!(downloading(5, None), "Downloading the update…");
        assert_eq!(downloading(0, Some(0)), "Downloading the update…");
        assert_eq!(downloading(50, Some(200)), "Downloading the update… 25%");
        assert_eq!(downloading(300, Some(200)), "Downloading the update… 100%");
    }

    #[test]
    fn the_tasks_are_named_in_the_ui_language() {
        let labels = || {
            let capture = after_capture_options().into_iter().map(|o| (o.flag.bits(), o.label));
            capture.chain(after_upload_options().into_iter().map(|(flag, label)| (flag.bits(), label))).collect::<Vec<_>>()
        };
        let english = labels();
        crate::i18n::set_language(Some("de"));
        let german = labels();
        let skip = file_exists_label(FileExistsAction::Skip, "Skip");
        crate::i18n::set_language(Some("en"));
        let same: Vec<&String> = english.iter().zip(&german).filter(|(e, g)| e == g).map(|(e, _)| &e.1).collect();
        // ShareX has no text for the first one. The second is Laqta's own words except on Windows, where ShareX's
        // text (which names Explorer) fits.
        let untranslated: &[&str] =
            if cfg!(windows) { &["Remove the background"] } else { &["Remove the background", "Show the file in the file manager"] };
        assert_eq!(same, untranslated);
        assert_eq!(skip, "Nicht speichern");
        assert_eq!(english, labels(), "English keeps Laqta's own words");
    }

    #[test]
    fn options_cover_all_flags() {
        let all = after_capture_options().iter().fold(AfterCaptureTasks::empty(), |a, o| a | o.flag);
        assert_eq!(all, AfterCaptureTasks::all());
    }

    #[test]
    fn a_kind_with_an_account_is_not_offered_again() {
        use laqta_domain::hosts::{HostAccount, HostKind};
        assert_eq!(addable_accounts(&[]), HostKind::ALL);
        let left = addable_accounts(&[HostAccount::new(HostKind::Ftp)]);
        assert_eq!(left.len(), HostKind::ALL.len() - 1);
        assert!(!left.contains(&HostKind::Ftp));
    }

    #[test]
    fn preview_uses_pattern() {
        let now = jiff::civil::date(2026, 11, 7).at(14, 3, 22, 0);
        assert_eq!(name_preview("Laqta_%y-%mo-%d", now, &HostInfo::default()), "Laqta_2026-11-07");
        assert_eq!(subfolder_preview("%y/%mo", now, &HostInfo::default()), "Preview: 2026/11");
        assert_eq!(subfolder_preview("", now, &HostInfo::default()), "No subfolder");
    }

    #[test]
    fn conflicts_detected() {
        let mut s = Settings::default_for("/p".into());
        assert!(hotkey_conflicts(&s).is_empty());
        s.workflows[1].hotkey = s.workflows[0].hotkey;
        assert_eq!(hotkey_conflicts(&s), vec!["PrintScreen is used by 2 shortcuts".to_string()]);
    }

    #[test]
    fn hidden_overrides_leave_after_capture_alone() {
        let mut patch = TaskSettingsPatch {
            after_capture: Some(AfterCaptureTasks::SAVE_IMAGE_TO_FILE),
            image: Some(Default::default()),
            effect_preset: Some("Shadow".into()),
            ..Default::default()
        };
        assert_eq!(hidden_override_labels(&patch), vec!["Image effects", "Image"]);
        clear_hidden_overrides(&mut patch);
        assert!(hidden_override_labels(&patch).is_empty());
        assert_eq!(patch.after_capture, Some(AfterCaptureTasks::SAVE_IMAGE_TO_FILE));
    }

    #[test]
    fn overridden_sections_labelled() {
        let patch = TaskSettingsPatch { image: Some(Default::default()), ..Default::default() };
        assert_eq!(overridden_labels(&patch), vec!["Image"]);
    }
}
