//! The recordings a crash or a kill left unfinished, brought into the screenshots folder at start.

use std::path::{Path, PathBuf};

use laqta_domain::workflow::ToastOptions;
use laqta_library::History;
use laqta_ports::{Notifier, PortError, Processes, Toast};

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
    processes: &dyn Processes,
) {
    let writing = stop_orphans(&data.join(WORK_DIR), processes);
    if !writing.is_empty() {
        // Moving a segment FFmpeg still writes would lose its end; that session waits for the next start.
        tracing::warn!("a recording that outlived Laqta is still running; its recovery waits for the next start");
    }
    let left = |pid: u32| processes.alive(pid) || writing.contains(&pid);
    let files = laqta_media::recover(&data.join(WORK_DIR), out, "Recovered recording", &left);
    let Some(toast) = notice(&files, out, options) else { return };
    tracing::info!(count = files.len(), "recordings recovered");
    for file in &files {
        if let Some(history) = history
            && let Err(error) = history.add_recovered(file, time)
        {
            tracing::warn!(%error, "the recovered recording is not in the history");
        }
    }
    if let Err(error) = notifier.toast(toast) {
        tracing::warn!(%error, "the recovery notice was not shown");
    }
}

/// Ends the FFmpegs of recordings whose Laqta is gone. The interrupt lets each finish its file. Returns the process
/// ids in the names of the sessions an FFmpeg still writes after the wait.
fn stop_orphans(work: &Path, processes: &dyn Processes) -> Vec<u32> {
    let running = match processes.running() {
        Ok(running) => running,
        // Where processes can't be listed, a live Laqta's sessions are told apart by `alive` alone.
        Err(PortError::Unsupported(_)) => return Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "the running recordings could not be listed");
            return Vec::new();
        }
    };
    let orphans = laqta_media::orphans(work, &running, &|pid| processes.alive(pid));
    for pid in &orphans {
        tracing::warn!(pid, "stopping a recording that outlived Laqta");
        if let Err(error) = processes.interrupt(*pid) {
            tracing::warn!(pid, %error, "the recording could not be stopped");
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while orphans.iter().any(|pid| processes.alive(*pid)) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let still = orphans.iter().filter(|pid| processes.alive(**pid));
    still.filter_map(|pid| running.iter().find(|(p, _)| p == pid)).flat_map(|(_, line)| laqta_media::sessions_written(work, line)).collect()
}

fn notice(files: &[PathBuf], out: &Path, options: ToastOptions) -> Option<Toast> {
    let first = files.first()?;
    let title = if files.len() == 1 { "Recording recovered".to_owned() } else { format!("{} recordings recovered", files.len()) };
    let body = format!("Laqta closed before the recording was finished. What it had is in {}.", out.display());
    Some(Toast { title, body, image: None, path: Some(first.clone()), url: None, options })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::ffi::OsString;

    use super::*;

    /// A machine whose processes are `alive` says, with `running` command lines. Interrupts change nothing.
    struct Machine {
        alive: fn(u32) -> bool,
        running: Vec<(u32, Vec<OsString>)>,
    }

    impl Processes for Machine {
        fn alive(&self, pid: u32) -> bool {
            (self.alive)(pid)
        }
        fn running(&self) -> Result<Vec<(u32, Vec<OsString>)>, PortError> {
            Ok(self.running.clone())
        }
        fn interrupt(&self, _: u32) -> Result<(), PortError> {
            Ok(())
        }
    }

    #[test]
    fn a_dead_recording_is_saved_listed_and_told_once() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("shots");
        let history = History::open(&dir.path().join("history.db")).unwrap();
        let processes = Machine { alive: |pid| pid == 7, running: Vec::new() };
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

    /// An FFmpeg that outlived its Laqta and does not stop keeps its folder: its segment is still being written.
    #[test]
    fn a_recording_still_written_is_left_for_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join(WORK_DIR).join("rec-42-0");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(session.join("seg-000.mkv"), b"video").unwrap();
        // Another session whose FFmpeg is gone is recovered all the same.
        let done = dir.path().join(WORK_DIR).join("rec-43-0");
        std::fs::create_dir_all(&done).unwrap();
        std::fs::write(done.join("seg-000.mkv"), b"video").unwrap();
        let running = vec![(99, vec!["/usr/bin/ffmpeg".into(), session.join("seg-000.mkv").into()])];
        let processes = Machine { alive: |pid| pid == 99, running };
        let notifier = laqta_ports::fakes::FakeNotifier::default();
        let out = dir.path().join("shots");
        run(dir.path(), &out, jiff::civil::date(2026, 12, 1).at(9, 0, 0, 0), None, &notifier, ToastOptions::default(), &processes);

        assert!(session.join("seg-000.mkv").exists(), "the one still written stays");
        assert!(!done.exists(), "the other is recovered");
        assert_eq!(notifier.toasts.lock().unwrap().len(), 1);
    }
}
