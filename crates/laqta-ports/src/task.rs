//! Types carried by task events, shared with laqta-library and laqta-ui.

use std::path::PathBuf;

use crate::PortError;

#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum AppError {
    #[error("cancelled")]
    Cancelled,
    /// A region session is already open; the request was dropped.
    #[error("busy: a region session is already open")]
    Busy,
    #[error("permission denied")]
    PermissionDenied,
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("i/o: {0}")]
    Io(String),
    #[error("network: {0}")]
    Network(String),
    /// The service couldn't be reached: nothing listening, no route, a name that doesn't resolve.
    #[error("unreachable: {0}")]
    Unreachable(String),
    /// The service took too long to answer.
    #[error("timed out")]
    TimedOut,
    #[error("authentication: {0}")]
    Auth(String),
    #[error("quota: {0}")]
    Quota(String),
    #[error("internal error: {0}")]
    Panic(String),
}

impl From<PortError> for AppError {
    fn from(e: PortError) -> Self {
        match e {
            PortError::Unsupported(s) => AppError::Unsupported(s),
            PortError::PermissionDenied => AppError::PermissionDenied,
            PortError::Cancelled => AppError::Cancelled,
            PortError::Unreachable(s) => AppError::Unreachable(s),
            PortError::TimedOut => AppError::TimedOut,
            PortError::Failed(s) => AppError::Io(s),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    InQueue,
    Preparing,
    Working,
    Stopping,
    Stopped,
    Failed,
    Completed,
}

impl TaskStatus {
    /// Stopped, Failed or Completed: the task will send no more events.
    pub fn is_settled(self) -> bool {
        matches!(self, TaskStatus::Stopped | TaskStatus::Failed | TaskStatus::Completed)
    }
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum TaskEvent {
    StatusChanged {
        id: TaskId,
        status: TaskStatus,
    },
    Saved {
        id: TaskId,
        path: PathBuf,
    },
    Copied {
        id: TaskId,
    },
    CopyFailed {
        id: TaskId,
        reason: String,
    },
    Failed {
        id: TaskId,
        error: AppError,
    },
    /// After-capture steps.
    ThumbnailSaved {
        id: TaskId,
        path: PathBuf,
    },
    /// The file itself (as a file list) or its path (as text) went to the clipboard.
    FileCopied {
        id: TaskId,
    },
    PathCopied {
        id: TaskId,
        path: PathBuf,
    },
    Revealed {
        id: TaskId,
        path: PathBuf,
    },
    Notified {
        id: TaskId,
    },
    Deleted {
        id: TaskId,
        path: PathBuf,
    },
    /// The save was skipped because the file exists (`FileExistsAction::Skip`).
    SaveSkipped {
        id: TaskId,
        path: PathBuf,
    },
    /// `SEND_IMAGE_TO_PRINTER`: the saved file was sent to the printer.
    Printed {
        id: TaskId,
        path: PathBuf,
    },
    /// `REMOVE_BACKGROUND`: the background was removed.
    BackgroundRemoved {
        id: TaskId,
    },
    /// `OPEN_IN_PHOTO_EDITOR`: the photo editor opened on the capture.
    PhotoEditorOpened {
        id: TaskId,
    },
    /// `PIN_TO_SCREEN`: the capture is pinned.
    Pinned {
        id: TaskId,
    },
    /// `SCAN_QR_CODE` or `DO_OCR` finished; `text` is empty when nothing was found.
    TextFound {
        id: TaskId,
        step: &'static str,
        text: String,
    },
    /// A step that failed without failing the task (reveal, toast, thumbnail, …).
    StepFailed {
        id: TaskId,
        step: &'static str,
        reason: String,
    },
    /// Upload phase.
    UploadStarted {
        id: TaskId,
        destination: String,
        file_name: String,
    },
    Progress {
        id: TaskId,
        sent: u64,
        total: Option<u64>,
    },
    UploadRetry {
        id: TaskId,
        attempt: u32,
        reason: String,
    },
    Uploaded {
        id: TaskId,
        url: String,
        thumbnail_url: Option<String>,
        deletion_url: Option<String>,
        /// The file on disk the upload came from, when it had one (a capture's saved file, or a file
        /// uploaded from disk).
        path: Option<PathBuf>,
        /// The name the upload was sent under.
        file_name: String,
    },
    Shortened {
        id: TaskId,
        url: String,
    },
    UrlCopied {
        id: TaskId,
        text: String,
    },
    UrlOpened {
        id: TaskId,
        url: String,
    },
    Shared {
        id: TaskId,
        url: String,
    },
    /// Asks the UI to show the after-upload window or a QR code for the URL.
    ShowUrl {
        id: TaskId,
        url: String,
        qr: bool,
    },
    /// Recording session (the id is the recording's own task id).
    RecordingCountdown {
        id: TaskId,
        seconds_left: u32,
        /// The area about to be recorded, so the countdown shows on its monitor.
        area: laqta_domain::geometry::PhysRect,
    },
    /// The recording is under way: the countdown is over and its window can go. It comes before the stream opens,
    /// so a start that fails after it ends in `RecordingFailed`. When the stream records only the part of the area
    /// on one monitor, a second one follows once the stream is open, with that part as `area`.
    RecordingStarted {
        id: TaskId,
        area: laqta_domain::geometry::PhysRect,
        /// Whether to draw the border around `area`: the started task's own setting, not the defaults.
        show_border: bool,
        /// Whether to show no bar where it would be in the video; the started task's own setting too.
        hide_bar_in_video: bool,
    },
    RecordingPaused {
        id: TaskId,
    },
    RecordingResumed {
        id: TaskId,
    },
    RecordingTick {
        id: TaskId,
        elapsed_secs: u32,
    },
    /// A stop is under way: the encoder is finishing the file, which can take a while for a GIF. `RecordingStopped`
    /// follows when the file is done.
    RecordingFinishing {
        id: TaskId,
    },
    RecordingStopped {
        id: TaskId,
        path: PathBuf,
    },
    RecordingFailed {
        id: TaskId,
        error: AppError,
        partial: Option<PathBuf>,
    },
}

impl TaskEvent {
    /// The event for a log line. Text that was read and links that were made don't belong in a log people
    /// attach to bug reports: a QR code can hold a password, a deletion link deletes the upload.
    pub fn describe(&self) -> String {
        let name = match self {
            TaskEvent::TextFound { step, text, .. } => {
                return format!("TextFound {{ id: {:?}, step: {step:?}, characters: {} }}", self.id(), text.chars().count());
            }
            TaskEvent::Uploaded { .. } => "Uploaded",
            TaskEvent::Shortened { .. } => "Shortened",
            TaskEvent::UrlCopied { .. } => "UrlCopied",
            TaskEvent::UrlOpened { .. } => "UrlOpened",
            TaskEvent::Shared { .. } => "Shared",
            TaskEvent::ShowUrl { .. } => "ShowUrl",
            // A reason can quote the link that failed, with a key in its query.
            other => return hide_links(&format!("{other:?}")),
        };
        format!("{name} {{ id: {:?} }}", self.id())
    }

    pub fn id(&self) -> TaskId {
        match self {
            TaskEvent::StatusChanged { id, .. }
            | TaskEvent::Saved { id, .. }
            | TaskEvent::Copied { id }
            | TaskEvent::CopyFailed { id, .. }
            | TaskEvent::Failed { id, .. }
            | TaskEvent::ThumbnailSaved { id, .. }
            | TaskEvent::FileCopied { id }
            | TaskEvent::PathCopied { id, .. }
            | TaskEvent::Revealed { id, .. }
            | TaskEvent::Notified { id }
            | TaskEvent::Deleted { id, .. }
            | TaskEvent::SaveSkipped { id, .. }
            | TaskEvent::StepFailed { id, .. }
            | TaskEvent::Pinned { id }
            | TaskEvent::PhotoEditorOpened { id }
            | TaskEvent::BackgroundRemoved { id }
            | TaskEvent::Printed { id, .. }
            | TaskEvent::TextFound { id, .. }
            | TaskEvent::UploadStarted { id, .. }
            | TaskEvent::Progress { id, .. }
            | TaskEvent::UploadRetry { id, .. }
            | TaskEvent::Uploaded { id, .. }
            | TaskEvent::Shortened { id, .. }
            | TaskEvent::UrlCopied { id, .. }
            | TaskEvent::UrlOpened { id, .. }
            | TaskEvent::Shared { id, .. }
            | TaskEvent::ShowUrl { id, .. }
            | TaskEvent::RecordingCountdown { id, .. }
            | TaskEvent::RecordingStarted { id, .. }
            | TaskEvent::RecordingPaused { id }
            | TaskEvent::RecordingResumed { id }
            | TaskEvent::RecordingTick { id, .. }
            | TaskEvent::RecordingFinishing { id }
            | TaskEvent::RecordingStopped { id, .. }
            | TaskEvent::RecordingFailed { id, .. } => *id,
        }
    }
}

/// `text` with every http(s) link in it replaced by `<link>`. A link ends at white space, a quote or a bracket.
fn hide_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("http://").into_iter().chain(rest.find("https://")).min() {
        out.push_str(&rest[..at]);
        let link = &rest[at..];
        let end = link.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>' | '\\')).unwrap_or(link.len());
        out.push_str("<link>");
        rest = &link[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_keeps_its_links_out_of_the_log() {
        let id = TaskId(1);
        let reason = || "error sending request for url (https://h.example/up?key=SECRET): timed out".to_owned();
        for event in [
            TaskEvent::StepFailed { id, step: "upload", reason: reason() },
            TaskEvent::UploadRetry { id, attempt: 2, reason: reason() },
            TaskEvent::CopyFailed { id, reason: format!("see http://x/?t=SECRET and {}", reason()) },
        ] {
            let line = event.describe();
            assert!(!line.contains("SECRET") && line.contains("<link>") && line.contains("timed out"), "{line}");
        }
    }

    #[test]
    fn describe_leaves_read_text_and_links_out() {
        let id = TaskId(1);
        let secret = || "SECRET".to_owned();
        let events = [
            TaskEvent::TextFound { id, step: "qr", text: secret() },
            TaskEvent::Uploaded {
                id,
                url: secret(),
                thumbnail_url: Some(secret()),
                deletion_url: Some(secret()),
                path: None,
                file_name: secret(),
            },
            TaskEvent::Shortened { id, url: secret() },
            TaskEvent::UrlCopied { id, text: secret() },
            TaskEvent::UrlOpened { id, url: secret() },
            TaskEvent::Shared { id, url: secret() },
            TaskEvent::ShowUrl { id, url: secret(), qr: true },
        ];
        for event in events {
            let line = event.describe();
            assert!(line.contains("TaskId(1)") && !line.contains("SECRET"), "{line}");
        }
        assert_eq!(TaskEvent::Copied { id }.describe(), "Copied { id: TaskId(1) }");
    }
}
