//! The recordings a crash or a kill left unfinished, brought into the screenshots folder at start.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use laqta_domain::history::{HistoryKind, NewHistoryItem};
use laqta_domain::workflow::ToastOptions;
use laqta_library::History;
use laqta_ports::{Notifier, Toast};

/// Where FFmpeg recordings are written until they are finished, under the data folder.
pub const WORK_DIR: &str = "recordings-tmp";

/// Recovers what is left in `data` into `out`, lists it in the history and says so.
pub fn run(
    data: &Path,
    out: &Path,
    time: jiff::civil::DateTime,
    history: Option<&History>,
    notifier: &dyn Notifier,
    options: ToastOptions,
    processes: &Processes,
) {
    stop_orphans(&data.join(WORK_DIR), processes);
    let files = laqta_media::recover(&data.join(WORK_DIR), out, "Recovered recording", &processes.alive);
    let Some(toast) = notice(&files, out, options) else { return };
    tracing::info!(count = files.len(), "recordings recovered");
    for file in &files {
        if let Some(history) = history
            && let Err(error) = history.add(&entry(file, time))
        {
            tracing::warn!(%error, "the recovered recording is not in the history");
        }
    }
    if let Err(error) = notifier.toast(toast) {
        tracing::warn!(%error, "the recovery notice was not shown");
    }
}

/// What the platform says of the processes on this machine.
pub struct Processes {
    pub alive: fn(u32) -> bool,
    pub running: fn() -> Vec<(u32, Vec<OsString>)>,
    pub interrupt: fn(u32),
}

/// Ends the FFmpegs of recordings whose Laqta is gone. The interrupt lets each finish its file.
fn stop_orphans(work: &Path, processes: &Processes) {
    let orphans = laqta_media::orphans(work, &(processes.running)(), &processes.alive);
    for pid in &orphans {
        tracing::warn!(pid, "stopping a recording that outlived Laqta");
        (processes.interrupt)(*pid);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while orphans.iter().any(|pid| (processes.alive)(*pid)) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn notice(files: &[PathBuf], out: &Path, options: ToastOptions) -> Option<Toast> {
    let first = files.first()?;
    let title = if files.len() == 1 { "Recording recovered".to_owned() } else { format!("{} recordings recovered", files.len()) };
    let body = format!("Laqta closed before the recording was finished. What it had is in {}.", out.display());
    Some(Toast { title, body, image: None, path: Some(first.clone()), url: None, options })
}

fn entry(file: &Path, time: jiff::civil::DateTime) -> NewHistoryItem {
    NewHistoryItem {
        time,
        kind: HistoryKind::File,
        file_name: file.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        path: Some(file.to_path_buf()),
        url: None,
        thumbnail_url: None,
        deletion_url: None,
        short_url: None,
        host: None,
        width: None,
        height: None,
        size_bytes: std::fs::metadata(file).ok().map(|meta| meta.len()),
        thumbnail_path: None,
        tags: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_dead_recording_is_saved_listed_and_told_once() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("shots");
        let history = History::open(&dir.path().join("history.db")).unwrap();
        let processes = Processes { alive: |pid| pid == 7, running: Vec::new, interrupt: |_| {} };
        for pid in [42, 7] {
            let session = dir.path().join(WORK_DIR).join(format!("rec-{pid}-0"));
            std::fs::create_dir_all(&session).unwrap();
            std::fs::write(session.join("seg-000.mkv"), b"video").unwrap();
        }
        let notifier = laqta_ports::fakes::FakeNotifier::default();
        let time = jiff::civil::date(2026, 12, 1).at(9, 0, 0, 0);
        for _ in 0..2 {
            run(dir.path(), &out, time, Some(&history), &notifier, ToastOptions::default(), &processes);
        }

        let toasts = notifier.toasts.lock().unwrap().clone();
        let saved = out.join("Recovered recording.mkv");
        assert_eq!(
            toasts.iter().map(|t| (t.title.as_str(), t.path.clone())).collect::<Vec<_>>(),
            [("Recording recovered", Some(saved.clone()))]
        );
        assert_eq!(std::fs::read(&saved).unwrap(), b"video");
        let listed = history.query(&laqta_domain::history::HistoryQuery::default()).unwrap();
        assert_eq!(listed.iter().map(|item| item.path.clone()).collect::<Vec<_>>(), [Some(saved)]);
        let ours = dir.path().join(WORK_DIR).join("rec-7-0");
        assert!(ours.join("seg-000.mkv").exists(), "a recording of a running process was taken");
    }
}
