//! The recordings a crash or a kill left unfinished, brought into the screenshots folder at start.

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
) {
    #[cfg(target_os = "linux")]
    stop_orphans(&data.join(WORK_DIR));
    let files = laqta_media::recover(&data.join(WORK_DIR), out, "Recovered recording", &alive);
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

/// Ends the FFmpegs of recordings whose Laqta is gone. One that grabs the screen itself doesn't notice that and goes on
/// recording. The interrupt lets it finish its file.
#[cfg(target_os = "linux")]
fn stop_orphans(work: &Path) {
    let orphans: Vec<i32> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|line| is_orphan(&line, work, &alive)))
        .collect();
    for pid in &orphans {
        tracing::warn!(pid, "stopping a recording that outlived Laqta");
        // SAFETY: `kill` takes plain numbers. The process was just seen to be a recording of this data folder.
        unsafe { libc::kill(*pid, libc::SIGINT) };
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while orphans.iter().any(|pid| alive(pid.unsigned_abs())) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Whether the NUL-separated command line is an FFmpeg that writes into a `rec-<pid>-<n>` folder of `work` whose `pid`
/// is gone.
#[cfg(target_os = "linux")]
fn is_orphan(line: &[u8], work: &Path, alive: &dyn Fn(u32) -> bool) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut args = line.split(|byte| *byte == 0).map(|arg| Path::new(std::ffi::OsStr::from_bytes(arg)));
    let is_ffmpeg = args.next().and_then(Path::file_name).is_some_and(|name| name == "ffmpeg");
    let owner = |arg: &Path| -> Option<u32> {
        let session = arg.strip_prefix(work).ok()?.components().next()?.as_os_str().to_str()?;
        session.strip_prefix("rec-")?.split_once('-')?.0.parse().ok()
    };
    is_ffmpeg && args.filter_map(owner).any(|pid| !alive(pid))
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

/// Whether a process runs under `pid`. Where that can't be told the recording is left alone.
#[cfg(unix)]
fn alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return true };
    // SAFETY: signal 0 only checks that the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn alive(_pid: u32) -> bool {
    true
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn only_an_ffmpeg_of_a_dead_recording_is_an_orphan() {
        let work = Path::new("/data/recordings-tmp");
        let orphan = |line: &str| is_orphan(line.replace(' ', "\0").as_bytes(), work, &|pid| pid == 7);
        assert!(orphan("/usr/bin/ffmpeg -y -i :0 /data/recordings-tmp/rec-42-0/seg-0001.mkv"));
        assert!(!orphan("/usr/bin/ffmpeg -y -i :0 /data/recordings-tmp/rec-7-0/seg-0001.mkv"), "its Laqta runs");
        assert!(!orphan("/usr/bin/vim /data/recordings-tmp/rec-42-0/seg-0001.mkv"));
        assert!(!orphan("/usr/bin/ffmpeg -i /home/me/in.mkv /home/me/out.mkv"));
    }

    #[test]
    fn a_dead_recording_is_saved_listed_and_told_once() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("shots");
        let history = History::open(&dir.path().join("history.db")).unwrap();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        for pid in [child.id(), std::process::id()] {
            let session = dir.path().join(WORK_DIR).join(format!("rec-{pid}-0"));
            std::fs::create_dir_all(&session).unwrap();
            std::fs::write(session.join("seg-000.mkv"), b"video").unwrap();
        }
        let notifier = laqta_ports::fakes::FakeNotifier::default();
        let time = jiff::civil::date(2026, 12, 1).at(9, 0, 0, 0);
        for _ in 0..2 {
            run(dir.path(), &out, time, Some(&history), &notifier, ToastOptions::default());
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
        let ours = dir.path().join(WORK_DIR).join(format!("rec-{}-0", std::process::id()));
        assert!(ours.join("seg-000.mkv").exists(), "a recording of a running process was taken");
    }
}
