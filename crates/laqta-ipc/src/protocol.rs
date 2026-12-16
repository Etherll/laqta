//! The wire format and the text names of actions. One UTF-8 line per request and per reply.

use laqta_domain::Action;
use std::io::{self, BufRead};

/// Longest request or reply line, in bytes, including its line break.
const MAX_LINE_BYTES: usize = 1024 * 1024;

const REQUEST_PREFIX: &str = "action ";

/// The text name of an action, as used by `--action` and the protocol: the variant name in
/// kebab-case, except `ExitLaqta`, which is `exit`.
pub fn action_name(action: Action) -> &'static str {
    match action {
        Action::FileUpload => "file-upload",
        Action::FolderUpload => "folder-upload",
        Action::ClipboardUpload => "clipboard-upload",
        Action::ClipboardUploadWithContentViewer => "clipboard-upload-with-content-viewer",
        Action::UploadText => "upload-text",
        Action::UploadUrl => "upload-url",
        Action::DragDropUpload => "drag-drop-upload",
        Action::ShortenUrl => "shorten-url",
        Action::StopUploads => "stop-uploads",
        Action::PrintScreen => "print-screen",
        Action::ActiveWindow => "active-window",
        Action::CustomWindow => "custom-window",
        Action::ActiveMonitor => "active-monitor",
        Action::RectangleRegion => "rectangle-region",
        Action::RectangleLight => "rectangle-light",
        Action::RectangleTransparent => "rectangle-transparent",
        Action::CustomRegion => "custom-region",
        Action::LastRegion => "last-region",
        Action::ScrollingCapture => "scrolling-capture",
        Action::AutoCapture => "auto-capture",
        Action::StartAutoCapture => "start-auto-capture",
        Action::StopAutoCapture => "stop-auto-capture",
        Action::ScreenRecorder => "screen-recorder",
        Action::ScreenRecorderActiveWindow => "screen-recorder-active-window",
        Action::ScreenRecorderCustomRegion => "screen-recorder-custom-region",
        Action::StartScreenRecorder => "start-screen-recorder",
        Action::ScreenRecorderGif => "screen-recorder-gif",
        Action::ScreenRecorderGifActiveWindow => "screen-recorder-gif-active-window",
        Action::ScreenRecorderGifCustomRegion => "screen-recorder-gif-custom-region",
        Action::StartScreenRecorderGif => "start-screen-recorder-gif",
        Action::StopScreenRecording => "stop-screen-recording",
        Action::PauseScreenRecording => "pause-screen-recording",
        Action::AbortScreenRecording => "abort-screen-recording",
        Action::ToggleRecordingMicrophone => "toggle-recording-microphone",
        Action::ToggleRecordingSystemAudio => "toggle-recording-system-audio",
        Action::ColorPicker => "color-picker",
        Action::ScreenColorPicker => "screen-color-picker",
        Action::Ruler => "ruler",
        Action::PinToScreen => "pin-to-screen",
        Action::PinToScreenFromScreen => "pin-to-screen-from-screen",
        Action::PinToScreenFromClipboard => "pin-to-screen-from-clipboard",
        Action::PinToScreenFromFile => "pin-to-screen-from-file",
        Action::PinToScreenCloseAll => "pin-to-screen-close-all",
        Action::ImageEditor => "image-editor",
        Action::ImageBeautifier => "image-beautifier",
        Action::ImageEffects => "image-effects",
        Action::ImageViewer => "image-viewer",
        Action::ImageCombiner => "image-combiner",
        Action::ImageSplitter => "image-splitter",
        Action::ImageThumbnailer => "image-thumbnailer",
        Action::ImageResizer => "image-resizer",
        Action::ImageConverter => "image-converter",
        Action::ImageWatermark => "image-watermark",
        Action::ImageComparer => "image-comparer",
        Action::IconConverter => "icon-converter",
        Action::VideoConverter => "video-converter",
        Action::VideoTrimmer => "video-trimmer",
        Action::VideoThumbnailer => "video-thumbnailer",
        Action::GifMaker => "gif-maker",
        Action::GifTrimmer => "gif-trimmer",
        Action::AnalyzeImage => "analyze-image",
        Action::Lens => "lens",
        Action::RemoveBackground => "remove-background",
        Action::Ocr => "ocr",
        Action::QrCode => "qr-code",
        Action::QrCodeDecodeFromScreen => "qr-code-decode-from-screen",
        Action::QrCodeScanRegion => "qr-code-scan-region",
        Action::HashCheck => "hash-check",
        Action::Metadata => "metadata",
        Action::StripMetadata => "strip-metadata",
        Action::IndexFolder => "index-folder",
        Action::ClipboardViewer => "clipboard-viewer",
        Action::BorderlessWindow => "borderless-window",
        Action::ActiveWindowBorderless => "active-window-borderless",
        Action::ActiveWindowTopMost => "active-window-top-most",
        Action::InspectWindow => "inspect-window",
        Action::MonitorTest => "monitor-test",
        Action::NetworkMonitor => "network-monitor",
        Action::MouseHighlighter => "mouse-highlighter",
        Action::PhotoEditor => "photo-editor",
        Action::DisableHotkeys => "disable-hotkeys",
        Action::OpenMainWindow => "open-main-window",
        Action::OpenScreenshotsFolder => "open-screenshots-folder",
        Action::OpenHistory => "open-history",
        Action::OpenImageHistory => "open-image-history",
        Action::OpenSettings => "open-settings",
        Action::ToggleActionsToolbar => "toggle-actions-toolbar",
        Action::ToggleTrayMenu => "toggle-tray-menu",
        Action::ExitLaqta => "exit",
        _ => "unknown",
    }
}

/// The action with this name, ignoring ASCII case. Only the names `action_name` returns match.
pub fn parse_action(name: &str) -> Option<Action> {
    Action::ALL.iter().copied().find(|&action| action_name(action).eq_ignore_ascii_case(name))
}

/// Reads one line without its line break. `Ok(None)` means the stream ended. A line that is too
/// long, or not UTF-8, is an `InvalidData` error.
pub(crate) fn read_line(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut line = String::new();
    let mut limited = io::Read::take(&mut *reader, MAX_LINE_BYTES as u64);
    let read = limited.read_line(&mut line)?;
    if read == 0 {
        return Ok(None);
    }
    if !line.ends_with('\n') && read >= MAX_LINE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
    }
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned()))
}

/// One request from a secondary instance or the native-messaging host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Action(Action),
    /// Upload a file (bare paths on the command line, Send To, shell menus).
    Upload(std::path::PathBuf),
    /// Upload several files sent together, as one upload of many files.
    UploadMany(Vec<std::path::PathBuf>),
    /// Run a workflow by name (`-workflow`).
    Workflow(String),
    UploadText(String),
    /// Download a URL and upload it again.
    UploadUrl(String),
    ShortenUrl(String),
    /// Run an action on a file (`-ImageEditor shot.png` opens it in the editor).
    ActionFile(Action, std::path::PathBuf),
    /// Upload a file with a workflow's settings, without running the workflow (`-task <name> <file>`).
    UploadWith {
        workflow: String,
        path: std::path::PathBuf,
    },
    /// Download a URL and upload it again with a workflow's settings (`-task <name> <url>`).
    UploadUrlWith {
        workflow: String,
        url: String,
    },
}

impl Request {
    /// The request for a log line: the action or workflow it names, and only the kind of the others,
    /// whose file paths, text and URLs (tokens included) don't belong in a log.
    pub fn describe(&self) -> String {
        match self {
            Request::Action(action) => format!("Action({action:?})"),
            Request::Workflow(name) => format!("Workflow({name:?})"),
            Request::Upload(_) => "Upload".to_owned(),
            Request::UploadMany(paths) => format!("UploadMany({})", paths.len()),
            Request::UploadText(_) => "UploadText".to_owned(),
            Request::UploadUrl(_) => "UploadUrl".to_owned(),
            Request::ShortenUrl(_) => "ShortenUrl".to_owned(),
            Request::ActionFile(action, _) => format!("ActionFile({action:?})"),
            Request::UploadWith { workflow, .. } => format!("UploadWith({workflow:?})"),
            Request::UploadUrlWith { workflow, .. } => format!("UploadUrlWith({workflow:?})"),
        }
    }
}

#[cfg(test)]
mod describe_tests {
    use super::*;

    #[test]
    fn describe_names_the_kind_and_leaves_paths_text_and_urls_out() {
        assert_eq!(Request::Upload("C:/secret.docx".into()).describe(), "Upload");
        assert_eq!(Request::UploadUrl("https://h/x?token=SECRET".into()).describe(), "UploadUrl");
        assert_eq!(Request::UploadText("private".into()).describe(), "UploadText");
        let with = Request::UploadUrlWith { workflow: "Imgur".into(), url: "https://h/?t=SECRET".into() }.describe();
        assert!(!with.contains("SECRET"), "{with}");
        assert_eq!(Request::Workflow("Region".into()).describe(), "Workflow(\"Region\")");
    }

    #[test]
    fn an_empty_entry_in_a_list_of_uploads_is_malformed() {
        assert_eq!(parse("uploads \t"), Err("malformed request".to_owned()));
        assert_eq!(parse("uploads /a.png\t\t/b.png"), Err("malformed request".to_owned()));
        assert!(matches!(parse("uploads /a.png\t/b.png"), Ok(Request::UploadMany(paths)) if paths.len() == 2));
    }
}

/// Escapes a payload so it stays on one line: `\` → `\\`, line breaks → `\n` / `\r`.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

pub(crate) fn encode_request(action: Action) -> String {
    format!("{REQUEST_PREFIX}{}\n", action_name(action))
}

pub(crate) fn encode(request: &Request) -> String {
    match request {
        Request::Action(a) => encode_request(*a),
        Request::Upload(p) => format!("upload {}\n", escape(&p.to_string_lossy())),
        // A tab separates the paths, as it does the fields below.
        Request::UploadMany(paths) => {
            let paths: Vec<String> = paths.iter().map(|path| escape(&path.to_string_lossy())).collect();
            format!("uploads {}\n", paths.join("\t"))
        }
        Request::Workflow(n) => format!("workflow {}\n", escape(n)),
        Request::UploadText(t) => format!("text {}\n", escape(t)),
        Request::UploadUrl(u) => format!("url {}\n", escape(u)),
        Request::ShortenUrl(u) => format!("shorten {}\n", escape(u)),
        Request::ActionFile(a, p) => format!("actionfile {} {}\n", action_name(*a), escape(&p.to_string_lossy())),
        // A tab separates the two fields; `escape` writes a tab inside either as `\t`.
        Request::UploadWith { workflow, path } => format!("uploadwith {}\t{}\n", escape(workflow), escape(&path.to_string_lossy())),
        Request::UploadUrlWith { workflow, url } => format!("urlwith {}\t{}\n", escape(workflow), escape(url)),
    }
}

/// Encodes a request as one line, or refuses one longer than the line limit the reader enforces.
pub(crate) fn encode_checked(request: &Request) -> Result<String, String> {
    let line = encode(request);
    if line.len() > MAX_LINE_BYTES {
        return Err(format!("request is {} bytes, over the {MAX_LINE_BYTES}-byte line limit", line.len()));
    }
    Ok(line)
}

pub(crate) fn parse(line: &str) -> Result<Request, String> {
    let (verb, rest) = line.split_once(' ').ok_or_else(|| "malformed request".to_owned())?;
    if rest.is_empty() {
        return Err("malformed request".to_owned());
    }
    let payload = unescape(rest);
    Ok(match verb {
        "action" => Request::Action(parse_action(rest).ok_or_else(|| format!("unknown action {rest}"))?),
        "upload" => Request::Upload(payload.into()),
        "uploads" => {
            // encode never writes an empty entry: one here is a malformed request, not a path.
            if rest.split('\t').any(str::is_empty) {
                return Err("malformed request".to_owned());
            }
            Request::UploadMany(rest.split('\t').map(|path| unescape(path).into()).collect())
        }
        "workflow" => Request::Workflow(payload),
        "text" => Request::UploadText(payload),
        "url" => Request::UploadUrl(payload),
        "shorten" => Request::ShortenUrl(payload),
        "actionfile" => {
            let (name, path) = rest.split_once(' ').ok_or_else(|| "malformed request".to_owned())?;
            Request::ActionFile(parse_action(name).ok_or_else(|| format!("unknown action {name}"))?, unescape(path).into())
        }
        "uploadwith" => {
            let (workflow, path) = rest.split_once('\t').ok_or_else(|| "malformed request".to_owned())?;
            Request::UploadWith { workflow: unescape(workflow), path: unescape(path).into() }
        }
        "urlwith" => {
            let (workflow, url) = rest.split_once('\t').ok_or_else(|| "malformed request".to_owned())?;
            Request::UploadUrlWith { workflow: unescape(workflow), url: unescape(url) }
        }
        _ => return Err("malformed request".to_owned()),
    })
}

/// Longest error message sent. Keeps a reply within the line limit the reader enforces.
const MAX_MESSAGE_BYTES: usize = 1024;

/// Encodes a reply as one line. Line breaks in an error message become spaces, and a long message
/// is cut at a character boundary.
pub(crate) fn encode_reply(result: &Result<(), String>) -> String {
    match result {
        Ok(()) => "ok\n".to_owned(),
        Err(message) => {
            let mut flat = message.replace(['\r', '\n'], " ");
            let mut end = flat.len().min(MAX_MESSAGE_BYTES);
            while !flat.is_char_boundary(end) {
                end -= 1;
            }
            flat.truncate(end);
            format!("err {flat}\n")
        }
    }
}

/// Parses a reply line (without its line break). An `err` reply becomes `Err` with its message.
pub(crate) fn parse_reply(line: &str) -> Result<(), String> {
    if line == "ok" {
        Ok(())
    } else if let Some(message) = line.strip_prefix("err ") {
        Err(message.to_owned())
    } else {
        Err(format!("malformed reply: {line}"))
    }
}

#[cfg(test)]
mod request_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn requests_round_trip() {
        for r in [
            Request::Action(Action::PrintScreen),
            Request::Upload("/tmp/a b\\c.png".into()),
            Request::UploadMany(vec!["/tmp/a b\\c.png".into(), "/tmp/d\te.png".into(), "/tmp/f\ng.png".into()]),
            Request::Workflow("Region to Imgur".into()),
            Request::UploadText("line 1\nline 2\\".into()),
            Request::ActionFile(Action::ImageEditor, "/tmp/a b.png".into()),
            Request::UploadWith { workflow: "To\tFTP".into(), path: "/tmp/c\td.png".into() },
            Request::UploadUrlWith { workflow: "To\tFTP".into(), url: "https://x/a\tb".into() },
            Request::UploadUrl("https://x/y".into()),
            Request::ShortenUrl("https://x/z".into()),
        ] {
            let line = encode(&r);
            assert_eq!(line.matches('\n').count(), 1, "{line:?}");
            assert_eq!(parse(line.trim_end_matches('\n')).unwrap(), r);
        }
        assert!(parse("bogus x").is_err());
        assert!(parse("upload ").is_err());
    }

    #[test]
    fn encode_checked_refuses_a_line_over_the_limit() {
        let overhead = encode(&Request::UploadText(String::new())).len();
        let fits = encode_checked(&Request::UploadText("a".repeat(MAX_LINE_BYTES - overhead))).unwrap();
        assert_eq!(fits.len(), MAX_LINE_BYTES);
        let err = encode_checked(&Request::UploadText("a".repeat(MAX_LINE_BYTES - overhead + 1))).unwrap_err();
        assert!(err.contains(&MAX_LINE_BYTES.to_string()), "{err}");
    }

    #[test]
    fn read_line_accepts_a_line_at_the_limit_and_refuses_one_over() {
        let mut at_limit = io::Cursor::new(format!("{}\n", "a".repeat(MAX_LINE_BYTES - 1)).into_bytes());
        assert_eq!(read_line(&mut at_limit).unwrap(), Some("a".repeat(MAX_LINE_BYTES - 1)));
        let mut over = io::Cursor::new(format!("{}\n", "a".repeat(MAX_LINE_BYTES)).into_bytes());
        assert_eq!(read_line(&mut over).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
