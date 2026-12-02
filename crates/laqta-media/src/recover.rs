//! Recovery of recordings that a crash or a kill left behind. A recording writes its segments into a
//! session folder `rec-<pid>-<n>` under the work folder and joins them only when it stops. A folder
//! whose process is gone holds segments that nothing joined, so each one is moved out as a file.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::process::move_file;

/// Moves the segments of every session in `work_dir` whose process `alive` reports as gone to
/// `out_dir`. The first segment becomes `<name>.mkv`, the next `<name>_2.mkv`, and so on, each at the
/// first free name. A session folder is removed once all its segments are moved, with its empty
/// segments and logs. A segment that cannot be moved keeps its folder, and the others still go on.
/// Returns the files written.
pub fn recover(work_dir: &Path, out_dir: &Path, name: &str, alive: &dyn Fn(u32) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(work_dir) else {
        return Vec::new();
    };
    let mut sessions: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| entry.file_name().to_str().and_then(session_pid).is_some_and(|pid| !alive(pid)))
        .map(|entry| entry.path())
        .collect();
    sessions.sort();
    sessions.iter().flat_map(|session| recover_session(session, out_dir, name)).collect()
}

/// The process id of a session folder named `rec-<pid>-<n>`, when the name has that form.
fn session_pid(name: &str) -> Option<u32> {
    let (pid, number) = name.strip_prefix("rec-")?.split_once('-')?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if digits(pid) && digits(number) { pid.parse().ok() } else { None }
}

/// The FFmpegs among the `running` processes that write into a session of `work_dir` whose process is gone. One that
/// grabs the screen itself doesn't notice that and goes on recording.
pub fn orphans(work_dir: &Path, running: &[(u32, Vec<OsString>)], alive: &dyn Fn(u32) -> bool) -> Vec<u32> {
    let orphan = |line: &[OsString]| {
        let is_ffmpeg = line.first().and_then(|program| Path::new(program).file_name()).is_some_and(|name| name == "ffmpeg");
        is_ffmpeg && sessions_written(work_dir, line).into_iter().any(|pid| !alive(pid))
    };
    running.iter().filter(|(_, line)| orphan(line)).map(|(pid, _)| *pid).collect()
}

/// The process ids in the names of the sessions of `work_dir` that a command line writes into: `rec-<pid>-<n>`, the
/// first folder below `work_dir` in each of its arguments.
pub fn sessions_written(work_dir: &Path, line: &[OsString]) -> Vec<u32> {
    let owner = |arg: &OsString| -> Option<u32> {
        let session = Path::new(arg).strip_prefix(work_dir).ok()?.components().next()?;
        session_pid(session.as_os_str().to_str()?)
    };
    line.iter().skip(1).filter_map(owner).collect()
}

/// Moves the finished segments of one session folder. The folder is removed only when all of them moved.
fn recover_session(session: &Path, out_dir: &Path, name: &str) -> Vec<PathBuf> {
    let entries = match fs::read_dir(session) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::warn!(%err, folder = %session.display(), "could not read the recording folder");
            return Vec::new();
        }
    };
    let mut segments: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(|file| file.starts_with("seg-") && file.ends_with(".mkv")))
        .filter(|entry| entry.metadata().is_ok_and(|meta| meta.is_file() && meta.len() > 0))
        .map(|entry| entry.path())
        .collect();
    segments.sort();
    if !segments.is_empty()
        && let Err(err) = fs::create_dir_all(out_dir)
    {
        tracing::warn!(%err, to = %out_dir.display(), "could not create the folder for the recovered recording");
        return Vec::new();
    }
    let mut recovered = Vec::new();
    let mut complete = true;
    for segment in &segments {
        match move_to_free_name(segment, out_dir, name) {
            Ok(to) => recovered.push(to),
            Err(err) => {
                tracing::warn!(%err, segment = %segment.display(), "could not recover the segment");
                complete = false;
            }
        }
    }
    if complete && let Err(err) = fs::remove_dir_all(session) {
        tracing::warn!(%err, folder = %session.display(), "could not remove the recording folder");
    }
    recovered
}

/// Moves `from` to the first of `<name>.mkv`, `<name>_2.mkv`, … in `out_dir` that is free. The name is
/// claimed with `create_new` before the move, so a file that appears in the meantime is never overwritten.
fn move_to_free_name(from: &Path, out_dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let mut number = 1u32;
    loop {
        let stem = if number == 1 { name.to_owned() } else { format!("{name}_{number}") };
        let to = out_dir.join(format!("{stem}.mkv"));
        match OpenOptions::new().write(true).create_new(true).open(&to) {
            Ok(claim) => {
                drop(claim);
                return move_file(from, &to).map(|()| to);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => number += 1,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::fs;
    use std::path::Path;

    use super::{orphans, recover};

    fn put(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn only_an_ffmpeg_of_a_dead_recording_is_an_orphan() {
        let orphan = |line: &str| {
            let running = [(5, line.split(' ').map(Into::into).collect())];
            orphans(Path::new("/data/recordings-tmp"), &running, &|pid| pid == 7) == [5]
        };
        assert!(orphan("/usr/bin/ffmpeg -y -i :0 /data/recordings-tmp/rec-42-0/seg-0001.mkv"));
        assert!(!orphan("/usr/bin/ffmpeg -y -i :0 /data/recordings-tmp/rec-7-0/seg-0001.mkv"), "its Laqta runs");
        assert!(!orphan("/usr/bin/vim /data/recordings-tmp/rec-42-0/seg-0001.mkv"));
        assert!(!orphan("/usr/bin/ffmpeg -i /home/me/in.mkv /home/me/out.mkv"));
        assert!(!orphan("/usr/bin/ffmpeg /data/recordings-tmp/rec-42x-0/a.mkv /data/recordings-tmp/rec-42-/a.mkv"));
    }

    #[test]
    fn recover_moves_the_segments_of_a_dead_session() {
        let root = tempfile::tempdir().unwrap();
        let (work, out) = (root.path().join("work"), root.path().join("out"));
        let session = work.join("rec-100-1");
        put(&session.join("seg-0002.mkv"), b"second");
        put(&session.join("seg-0001.mkv"), b"first");
        put(&session.join("list.txt"), b"file 'seg-0001.mkv'");

        let moved = recover(&work, &out, "Clip", &|_: u32| false);

        assert_eq!(moved, vec![out.join("Clip.mkv"), out.join("Clip_2.mkv")]);
        assert_eq!(fs::read(out.join("Clip.mkv")).unwrap(), b"first");
        assert_eq!(fs::read(out.join("Clip_2.mkv")).unwrap(), b"second");
        assert!(!session.exists());
    }

    #[test]
    fn recover_drops_empty_segments_with_the_folder() {
        let root = tempfile::tempdir().unwrap();
        let (work, out) = (root.path().join("work"), root.path().join("out"));
        let session = work.join("rec-100-1");
        put(&session.join("seg-0001.mkv"), b"");
        put(&session.join("seg-0002.mkv"), b"kept");

        let moved = recover(&work, &out, "Clip", &|_: u32| false);

        assert_eq!(moved, vec![out.join("Clip.mkv")]);
        assert_eq!(fs::read(out.join("Clip.mkv")).unwrap(), b"kept");
        assert!(!out.join("Clip_2.mkv").exists());
        assert!(!session.exists());
    }

    #[test]
    fn recover_leaves_a_live_session_alone() {
        let root = tempfile::tempdir().unwrap();
        let (work, out) = (root.path().join("work"), root.path().join("out"));
        let session = work.join("rec-200-1");
        put(&session.join("seg-0001.mkv"), b"live");

        let moved = recover(&work, &out, "Clip", &|pid: u32| pid == 200);

        assert!(moved.is_empty());
        assert_eq!(fs::read(session.join("seg-0001.mkv")).unwrap(), b"live");
        assert!(!out.exists());
    }

    #[test]
    fn recover_never_overwrites_an_existing_name() {
        let root = tempfile::tempdir().unwrap();
        let (work, out) = (root.path().join("work"), root.path().join("out"));
        put(&out.join("Clip.mkv"), b"old");
        put(&out.join("Clip_2.mkv"), b"older");
        put(&work.join("rec-100-1").join("seg-0001.mkv"), b"new");

        let moved = recover(&work, &out, "Clip", &|_: u32| false);

        assert_eq!(moved, vec![out.join("Clip_3.mkv")]);
        assert_eq!(fs::read(out.join("Clip.mkv")).unwrap(), b"old");
        assert_eq!(fs::read(out.join("Clip_2.mkv")).unwrap(), b"older");
        assert_eq!(fs::read(out.join("Clip_3.mkv")).unwrap(), b"new");
    }

    #[test]
    fn recover_ignores_folders_with_other_names() {
        let root = tempfile::tempdir().unwrap();
        let (work, out) = (root.path().join("work"), root.path().join("out"));
        let names = ["rec-x-1", "rec-100", "rec-100-1-extra", "rec--1", "other-100-1"];
        for name in names {
            put(&work.join(name).join("seg-0001.mkv"), b"untouched");
        }

        let moved = recover(&work, &out, "Clip", &|_: u32| false);

        assert!(moved.is_empty());
        for name in names {
            assert_eq!(fs::read(work.join(name).join("seg-0001.mkv")).unwrap(), b"untouched");
        }
        assert!(!out.exists());
    }

    #[test]
    fn recover_keeps_segments_when_the_output_folder_is_blocked() {
        let root = tempfile::tempdir().unwrap();
        let (work, out) = (root.path().join("work"), root.path().join("out"));
        let session = work.join("rec-100-1");
        put(&session.join("seg-0001.mkv"), b"stuck");
        put(&out, b"a file, not a folder");

        let moved = recover(&work, &out, "Clip", &|_: u32| false);

        assert!(moved.is_empty());
        assert_eq!(fs::read(session.join("seg-0001.mkv")).unwrap(), b"stuck");
    }

    #[test]
    fn recover_without_a_work_folder_finds_nothing() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("out");

        let moved = recover(&root.path().join("missing"), &out, "Clip", &|_: u32| false);

        assert!(moved.is_empty());
        assert!(!out.exists());
    }
}
