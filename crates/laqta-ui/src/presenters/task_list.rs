//! Task-list rows built from task events.

use std::path::PathBuf;

use laqta_domain::record::VideoCodec;
use laqta_ports::{AppError, TaskEvent, TaskId, TaskStatus};

/// Rows kept in the main window's task list.
pub const MAX_ROWS: usize = 100;

/// The title of a row before its task names it (a file name, or "Recording").
const NEW_ROW_TITLE: &str = "Capture";

#[derive(Clone, Debug, PartialEq)]
pub struct TaskRow {
    pub id: TaskId,
    pub status: TaskStatus,
    pub title: String,
    pub detail: String,
    pub path: Option<PathBuf>,
    pub url: Option<String>,
    pub error: Option<String>,
    /// Its upload is being sent.
    pub uploading: bool,
    /// A recording that can still be stopped, with its length so far in seconds.
    pub recording: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct TaskList {
    rows: Vec<TaskRow>,
    /// Counts the events that can change the history library, so a view reloads it only then.
    library_generation: u64,
    /// Tasks whose settled row the user dismissed: a late event for one (a delete, say) must not bring
    /// it back as a new row. The newest few are kept.
    dismissed: Vec<TaskId>,
}

/// How many dismissed tasks are remembered.
const MAX_DISMISSED: usize = 64;

/// Whether `event` can change what the history library holds: a save (the history writer records
/// it), a delete, or a task settling. Progress, recording ticks and the rest only repaint.
pub fn changes_library(event: &TaskEvent) -> bool {
    match event {
        TaskEvent::Saved { .. } | TaskEvent::Deleted { .. } => true,
        TaskEvent::StatusChanged { status, .. } => matches!(status, TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Stopped),
        _ => false,
    }
}

pub fn status_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::InQueue => "In queue",
        TaskStatus::Preparing => "Preparing",
        TaskStatus::Working => "Working",
        TaskStatus::Stopping => "Stopping",
        TaskStatus::Stopped => "Stopped",
        TaskStatus::Failed => "Failed",
        TaskStatus::Completed => "Completed",
    }
}

/// Whether `detail` only names an earlier status, so the next status replaces it.
fn is_status_word(detail: &str) -> bool {
    use TaskStatus::*;
    [InQueue, Preparing, Working, Stopping, Stopped, Failed, Completed].into_iter().any(|s| status_label(s) == detail)
}

/// A recording's length as a clock: "4:05", and past an hour "1:15:12".
pub fn clock(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The format of an animated recording, as its bar and row name it: none for a video.
pub fn animation_name(codec: VideoCodec) -> Option<&'static str> {
    match codec {
        VideoCodec::Gif => Some("GIF"),
        VideoCodec::WebP => Some("WebP"),
        VideoCodec::Apng => Some("APNG"),
        _ => None,
    }
}

/// A recording row's title: what it records, so a GIF and a video started by neighbouring shortcuts are told apart.
fn recording_title(codec: VideoCodec) -> String {
    format!("{} recording", animation_name(codec).unwrap_or("Video"))
}

/// How a status reads at a glance: the view picks a colour per tone and always shows the label too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
    Neutral,
    Busy,
    Success,
    Danger,
}

pub fn status_tone(status: TaskStatus) -> StatusTone {
    match status {
        TaskStatus::InQueue | TaskStatus::Stopped => StatusTone::Neutral,
        TaskStatus::Preparing | TaskStatus::Working | TaskStatus::Stopping => StatusTone::Busy,
        TaskStatus::Completed => StatusTone::Success,
        TaskStatus::Failed => StatusTone::Danger,
    }
}

impl TaskList {
    /// Newest first.
    pub fn rows(&self) -> &[TaskRow] {
        &self.rows
    }

    /// Goes up by one for each applied event where `changes_library` holds.
    pub fn library_generation(&self) -> u64 {
        self.library_generation
    }

    pub fn is_running(&self) -> bool {
        self.rows
            .iter()
            .any(|r| matches!(r.status, TaskStatus::InQueue | TaskStatus::Preparing | TaskStatus::Working | TaskStatus::Stopping))
    }

    /// Removes a settled row. A running one stays, since its task still reports to it.
    pub fn dismiss(&mut self, id: TaskId) {
        if let Some(pos) = self
            .rows
            .iter()
            .position(|r| r.id == id && matches!(r.status, TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Stopped))
        {
            self.rows.remove(pos);
            if self.dismissed.len() == MAX_DISMISSED {
                self.dismissed.remove(0);
            }
            self.dismissed.push(id);
        }
    }

    fn row(&mut self, id: TaskId) -> &mut TaskRow {
        let pos = match self.rows.iter().position(|r| r.id == id) {
            Some(p) => p,
            None => {
                self.rows.insert(
                    0,
                    TaskRow {
                        id,
                        status: TaskStatus::InQueue,
                        title: NEW_ROW_TITLE.into(),
                        detail: String::new(),
                        path: None,
                        url: None,
                        error: None,
                        uploading: false,
                        recording: None,
                    },
                );
                self.rows.truncate(MAX_ROWS);
                0
            }
        };
        &mut self.rows[pos]
    }

    pub fn apply(&mut self, event: &TaskEvent) {
        if changes_library(event) {
            self.library_generation += 1;
        }
        if self.dismissed.contains(&event.id()) {
            return;
        }
        // A recording cancelled before it began (Esc on its area) leaves no row, as a cancelled capture leaves none.
        if matches!(event, TaskEvent::RecordingFailed { error: AppError::Cancelled, .. }) && !self.rows.iter().any(|r| r.id == event.id()) {
            return;
        }
        let row = self.row(event.id());
        match event {
            TaskEvent::StatusChanged { status, .. } => {
                row.status = *status;
                let settled = matches!(status, TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Stopped);
                row.uploading &= !settled;
                if (row.detail.is_empty() || settled || is_status_word(&row.detail))
                    && (row.error.is_none() || *status != TaskStatus::Failed)
                {
                    row.detail = status_label(*status).to_string();
                }
            }
            TaskEvent::Saved { path, .. } => {
                row.title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| row.title.clone());
                row.path = Some(path.clone());
                row.detail = "Saved".into();
            }
            TaskEvent::Copied { .. } => row.detail = "Copied to clipboard".into(),
            TaskEvent::CopyFailed { reason, .. } => row.detail = format!("Copy failed: {reason}"),
            TaskEvent::Failed { error, .. } => {
                row.error = Some(super::notice::reason(error));
                row.detail = super::notice::reason(error);
            }
            TaskEvent::UploadStarted { destination, file_name, .. } => {
                // A file picked for upload is not saved first, so no event named it yet.
                if row.path.is_none() {
                    row.title.clone_from(file_name);
                }
                row.uploading = true;
                row.detail = format!("Uploading to {destination}");
            }
            TaskEvent::Progress { sent, total, .. } => {
                row.detail = match total {
                    Some(t) if *t > 0 => format!("Uploading {}%", sent * 100 / t),
                    _ => format!("Uploading {}", crate::presenters::history::format_size(*sent)),
                }
            }
            TaskEvent::UploadRetry { attempt, reason, .. } => row.detail = format!("Retry {attempt}: {reason}"),
            TaskEvent::Uploaded { url, .. } => {
                row.uploading = false;
                row.detail = url.clone();
                row.url = Some(url.clone());
            }
            TaskEvent::Shortened { url, .. } => row.url = Some(url.clone()),
            TaskEvent::RecordingCountdown { seconds_left, codec, .. } => {
                row.title = recording_title(*codec);
                row.status = TaskStatus::Preparing;
                row.detail = format!("Starting in {seconds_left}");
                row.recording = Some(0);
            }
            // The title says it records, so the detail is the clock, as on the recording bar.
            TaskEvent::RecordingStarted { .. } | TaskEvent::RecordingResumed { .. } => {
                let elapsed = row.recording.unwrap_or(0);
                if let TaskEvent::RecordingStarted { codec, .. } = event {
                    row.title = recording_title(*codec);
                }
                row.status = TaskStatus::Working;
                row.detail = clock(elapsed);
                row.recording = Some(elapsed);
            }
            TaskEvent::RecordingTick { elapsed_secs, .. } => {
                row.status = TaskStatus::Working;
                row.detail = clock(*elapsed_secs);
                row.recording = Some(*elapsed_secs);
            }
            TaskEvent::RecordingPaused { .. } => row.detail = format!("Paused · {}", clock(row.recording.unwrap_or(0))),
            // Still working until the file is done, but nothing is recorded or left to stop.
            TaskEvent::RecordingFinishing { .. } => {
                row.detail = "Saving…".into();
                row.recording = None;
            }
            TaskEvent::RecordingStopped { path, .. } => {
                row.recording = None;
                row.title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                row.path = Some(path.clone());
                row.status = TaskStatus::Completed;
                row.detail = "Recorded".into();
            }
            TaskEvent::RecordingFailed { error, partial, .. } => {
                row.recording = None;
                if row.title == NEW_ROW_TITLE {
                    row.title = "Recording".into();
                }
                if matches!(error, AppError::Cancelled) {
                    row.status = TaskStatus::Stopped;
                    row.detail = status_label(TaskStatus::Stopped).to_string();
                } else {
                    row.status = TaskStatus::Failed;
                    row.error = Some(super::notice::reason(error));
                    row.detail = super::notice::reason(error);
                    row.path = partial.clone().or(row.path.take());
                }
            }
            // Name and folder, as the toasts say it, not the full path.
            TaskEvent::SaveSkipped { path, .. } => {
                let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                row.detail = match path.parent().and_then(|p| p.file_name()) {
                    Some(dir) => format!("Skipped: “{name}” already exists in {}", dir.to_string_lossy()),
                    None => format!("Skipped: a file named “{name}” already exists"),
                };
            }
            TaskEvent::StepFailed { step, reason, .. } => row.detail = format!("{step} failed: {reason}"),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dismissed_row_stays_gone_when_a_late_event_arrives() {
        let mut list = TaskList::default();
        let id = TaskId(7);
        list.apply(&TaskEvent::StatusChanged { id, status: TaskStatus::Completed });
        list.dismiss(id);
        list.apply(&TaskEvent::Deleted { id, path: PathBuf::from("a.png") });
        assert!(list.rows.is_empty());
        assert!(!list.is_running());
    }

    #[test]
    fn tones_cover_every_status() {
        assert_eq!(status_tone(TaskStatus::Working), StatusTone::Busy);
        assert_eq!(status_tone(TaskStatus::Completed), StatusTone::Success);
        assert_eq!(status_tone(TaskStatus::Failed), StatusTone::Danger);
        assert_eq!(status_tone(TaskStatus::InQueue), StatusTone::Neutral);
    }

    #[test]
    fn only_saves_deletes_and_settling_change_the_library() {
        let mut list = TaskList::default();
        let id = TaskId(1);
        list.apply(&TaskEvent::StatusChanged { id, status: TaskStatus::Working });
        list.apply(&TaskEvent::Progress { id, sent: 10, total: Some(100) });
        assert_eq!(list.library_generation(), 0);
        list.apply(&TaskEvent::Saved { id, path: "/s/a.png".into() });
        list.apply(&TaskEvent::StatusChanged { id, status: TaskStatus::Completed });
        list.apply(&TaskEvent::Deleted { id, path: "/s/a.png".into() });
        assert_eq!(list.library_generation(), 3);
    }

    #[test]
    fn rows_follow_events() {
        let mut list = TaskList::default();
        let id = TaskId(1);
        list.apply(&TaskEvent::StatusChanged { id, status: TaskStatus::InQueue });
        assert!(list.is_running());
        list.apply(&TaskEvent::Saved { id, path: "/s/a.png".into() });
        list.apply(&TaskEvent::StatusChanged { id, status: TaskStatus::Completed });
        let r = &list.rows()[0];
        assert_eq!(r.title, "a.png");
        assert_eq!(r.detail, "Completed");
        assert!(!list.is_running());
        list.apply(&TaskEvent::StatusChanged { id: TaskId(2), status: TaskStatus::InQueue });
        assert_eq!(list.rows()[0].id, TaskId(2));
    }

    #[test]
    fn failure_keeps_error() {
        let mut list = TaskList::default();
        let id = TaskId(3);
        list.apply(&TaskEvent::Failed { id, error: laqta_ports::AppError::Io("disk full".into()) });
        list.apply(&TaskEvent::StatusChanged { id, status: TaskStatus::Failed });
        assert_eq!(list.rows()[0].detail, "Disk full");
    }

    #[test]
    fn a_newer_status_replaces_an_older_one_but_not_progress() {
        let mut list = TaskList::default();
        let id = TaskId(6);
        for status in [TaskStatus::InQueue, TaskStatus::Preparing, TaskStatus::Working] {
            list.apply(&TaskEvent::StatusChanged { id, status });
        }
        assert_eq!(list.rows()[0].detail, "Working");
        list.apply(&TaskEvent::Copied { id });
        list.apply(&TaskEvent::StatusChanged { id, status: TaskStatus::Working });
        assert_eq!(list.rows()[0].detail, "Copied to clipboard");
    }

    #[test]
    fn a_long_recording_counts_hours() {
        assert_eq!(clock(5), "0:05");
        assert_eq!(clock(59 * 60 + 59), "59:59");
        assert_eq!(clock(75 * 60 + 12), "1:15:12");
    }

    #[test]
    fn a_failure_reads_without_its_kind() {
        let mut list = TaskList::default();
        let id = TaskId(5);
        list.apply(&TaskEvent::Failed { id, error: AppError::Auth("Add an Imgur account in Settings → Uploads".into()) });
        assert_eq!(list.rows()[0].error.as_deref(), Some("Add an Imgur account in Settings → Uploads"));
        list.apply(&TaskEvent::Failed { id, error: AppError::TimedOut });
        assert_eq!(list.rows()[0].detail, "The service took too long to answer.");
    }

    #[test]
    fn new_rows_are_titled_capture_until_named() {
        let mut list = TaskList::default();
        list.apply(&TaskEvent::StatusChanged { id: TaskId(4), status: TaskStatus::InQueue });
        assert_eq!(list.rows()[0].title, "Capture");
        list.apply(&TaskEvent::RecordingFailed { id: TaskId(4), error: AppError::Io("no mic".into()), partial: None });
        assert_eq!(list.rows()[0].title, "Recording");
        assert_eq!(list.rows()[0].detail, "No mic");
    }

    #[test]
    fn a_skipped_save_names_the_file() {
        let mut list = TaskList::default();
        list.apply(&TaskEvent::SaveSkipped { id: TaskId(5), path: "/s/a.png".into() });
        assert_eq!(list.rows()[0].detail, "Skipped: “a.png” already exists in s");
    }

    #[test]
    fn dismiss_removes_a_settled_row_only() {
        let mut list = TaskList::default();
        list.apply(&TaskEvent::Failed { id: TaskId(1), error: AppError::Io("disk full".into()) });
        list.apply(&TaskEvent::StatusChanged { id: TaskId(1), status: TaskStatus::Failed });
        list.apply(&TaskEvent::StatusChanged { id: TaskId(2), status: TaskStatus::Working });
        list.dismiss(TaskId(2));
        assert_eq!(list.rows().len(), 2, "a running row stays");
        list.dismiss(TaskId(1));
        assert_eq!(list.rows().iter().map(|r| r.id).collect::<Vec<_>>(), vec![TaskId(2)]);
        list.dismiss(TaskId(99));
        assert_eq!(list.rows().len(), 1);
    }

    #[test]
    fn upload_progress() {
        let mut list = TaskList::default();
        let id = TaskId(9);
        list.apply(&TaskEvent::UploadStarted { id, destination: "imgur".into(), file_name: "notes.pdf".into() });
        assert_eq!(list.rows()[0].title, "notes.pdf");
        list.apply(&TaskEvent::Progress { id, sent: 50, total: Some(200) });
        assert_eq!(list.rows()[0].detail, "Uploading 25%");
        assert!(list.rows()[0].uploading);
        list.apply(&TaskEvent::Uploaded {
            id,
            url: "https://x/y".into(),
            thumbnail_url: None,
            deletion_url: None,
            path: None,
            file_name: "y".into(),
        });
        assert!(!list.rows()[0].uploading, "nothing is left to stop");
        assert_eq!(list.rows()[0].url.as_deref(), Some("https://x/y"));
    }

    #[test]
    fn capped() {
        let mut list = TaskList::default();
        for i in 0..(MAX_ROWS as u64 + 5) {
            list.apply(&TaskEvent::StatusChanged { id: TaskId(i), status: TaskStatus::InQueue });
        }
        assert_eq!(list.rows().len(), MAX_ROWS);
    }

    #[test]
    fn a_recording_row_follows_its_events_and_settles() {
        let mut list = TaskList::default();
        let id = TaskId(7);
        list.apply(&TaskEvent::RecordingCountdown {
            id,
            seconds_left: 2,
            area: laqta_domain::geometry::PhysRect { x: 0, y: 0, width: 10, height: 10 },
            codec: VideoCodec::Gif,
        });
        assert_eq!(list.rows()[0].status, TaskStatus::Preparing);
        assert_eq!(list.rows()[0].recording, Some(0), "a countdown can be stopped");
        list.apply(&TaskEvent::RecordingStarted {
            id,
            area: laqta_domain::geometry::PhysRect::default(),
            show_border: true,
            hide_bar_in_video: false,
            codec: VideoCodec::Gif,
        });
        list.apply(&TaskEvent::RecordingTick { id, elapsed_secs: 65 });
        assert_eq!(
            (list.rows()[0].status, list.rows()[0].title.as_str(), list.rows()[0].detail.as_str()),
            (TaskStatus::Working, "GIF recording", "1:05"),
            "named by what it records"
        );
        assert!(list.is_running());
        list.apply(&TaskEvent::RecordingPaused { id });
        assert_eq!(list.rows()[0].detail, "Paused · 1:05", "a pause keeps the clock, as the bar does");
        list.apply(&TaskEvent::RecordingResumed { id });
        assert_eq!((list.rows()[0].detail.as_str(), list.rows()[0].recording), ("1:05", Some(65)));
        list.apply(&TaskEvent::RecordingFinishing { id });
        assert_eq!(
            (list.rows()[0].status, list.rows()[0].detail.as_str(), list.rows()[0].recording),
            (TaskStatus::Working, "Saving…", None),
            "the file is still being made, as the bar says, and there is nothing left to stop"
        );
        list.apply(&TaskEvent::RecordingStopped { id, path: "/v/a.gif".into() });
        assert_eq!((list.rows()[0].status, list.rows()[0].title.as_str()), (TaskStatus::Completed, "a.gif"));
        assert!(!list.is_running());
    }

    #[test]
    fn a_cancelled_recording_is_stopped_and_a_failed_one_shows_its_error() {
        let mut list = TaskList::default();
        list.apply(&TaskEvent::RecordingFailed { id: TaskId(9), error: AppError::Cancelled, partial: None });
        assert!(list.rows().is_empty(), "cancelled while its area was drawn: nothing to list");
        list.apply(&TaskEvent::RecordingCountdown {
            id: TaskId(1),
            seconds_left: 3,
            area: laqta_domain::geometry::PhysRect::default(),
            codec: VideoCodec::X264,
        });
        list.apply(&TaskEvent::RecordingFailed { id: TaskId(1), error: AppError::Cancelled, partial: None });
        assert_eq!((list.rows()[0].status, list.rows()[0].title.as_str()), (TaskStatus::Stopped, "Video recording"));
        let error = AppError::Unsupported("no active window".into());
        list.apply(&TaskEvent::RecordingFailed { id: TaskId(2), error, partial: Some("/v/p.mkv".into()) });
        let row = &list.rows()[0];
        assert_eq!((row.status, row.recording), (TaskStatus::Failed, None));
        assert_eq!(row.detail, "No active window");
        assert_eq!(row.path.as_deref(), Some(std::path::Path::new("/v/p.mkv")));
        assert!(!list.is_running());
    }
}
