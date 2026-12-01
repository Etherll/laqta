//! Which encoders this machine can run (ADR 018). Each candidate runs once with the encoder arguments a
//! recording would use, at its output size and rate, and the first that finishes in time wins. Outcomes are
//! kept for a while, so the settings page and each recording do not run the same check again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use laqta_domain::record::{EncodeOptions, HwVendor, RecordSpec, VideoCodec};
use laqta_ports::PortError;

use crate::argv::{self, Host};
use crate::ffmpeg_command;

/// How long one check may run before it is killed and its encoder counts as refused.
const PROBE_LIMIT: Duration = Duration::from_secs(10);
/// How long an outcome is kept. Either can change: a busy GPU, a full set of encoder sessions, a driver update.
const OUTCOME_KEPT: Duration = Duration::from_secs(60);
/// How often a running check is looked at.
const POLL: Duration = Duration::from_millis(20);
/// The folder whose `renderD<number>` entries are the VA-API render nodes.
const DRI_DIR: &str = "/dev/dri";

/// What a check depends on. The render node is not part of it: an outcome records the node that worked.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ProbeKey {
    codec: VideoCodec,
    width: u32,
    height: u32,
    fps: u32,
    /// `Quality` does not implement `Hash`; its debug text names each value uniquely.
    quality: String,
    encode: EncodeOptions,
}

impl ProbeKey {
    fn new(codec: VideoCodec, spec: &RecordSpec) -> Self {
        let (width, height) = spec.encode.output_size(spec.area.width, spec.area.height);
        ProbeKey { codec, width, height, fps: spec.fps, quality: format!("{:?}", spec.quality), encode: spec.encode }
    }
}

/// The result of checking one encoder at one set of settings.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    /// The encoder ran. A VA-API encoder names the render node it ran on.
    Works(Option<String>),
    /// It was not finished in time, exited with an error, or no render node of it worked.
    Refused,
}

/// The encoder checks of one FFmpeg: their outcomes, and the VA-API render node each encoder last ran on.
#[derive(Debug)]
pub(crate) struct Encoders {
    /// How long one check may run before it is killed.
    limit: Duration,
    /// How long an outcome is kept.
    kept: Duration,
    /// Checked outcomes, refusals included. Locked only for a lookup or an insert, never while FFmpeg runs.
    outcomes: Mutex<HashMap<ProbeKey, (Outcome, Instant)>>,
    /// The render node each VA-API encoder last ran on, whatever the size it was checked at.
    nodes: Mutex<HashMap<VideoCodec, String>>,
}

impl Encoders {
    pub(crate) fn new() -> Self {
        Encoders { limit: PROBE_LIMIT, kept: OUTCOME_KEPT, outcomes: Mutex::default(), nodes: Mutex::default() }
    }

    /// The first of `candidates` that runs `spec` on `host`, with `nodes` as the VA-API render nodes to try.
    /// A codec `host` lacks is never run. `Unsupported` when none runs; `Failed` when a check cannot be started.
    pub(crate) fn pick(
        &self,
        ffmpeg: &Path,
        host: Host,
        nodes: &[String],
        candidates: &[VideoCodec],
        spec: &RecordSpec,
    ) -> Result<VideoCodec, PortError> {
        for &codec in candidates {
            if !codec.available_on(host.os()) {
                continue;
            }
            if let Outcome::Works(node) = self.outcome(ffmpeg, nodes, codec, spec)? {
                if let Some(node) = node {
                    locked(&self.nodes).insert(codec, node);
                }
                return Ok(codec);
            }
        }
        Err(PortError::Unsupported("none of the encoders runs with these settings".into()))
    }

    /// The render node `spec` ran on when it was checked. For a spec that was not, the node its codec last ran on.
    pub(crate) fn node_for(&self, spec: &RecordSpec) -> Option<String> {
        match locked(&self.outcomes).get(&ProbeKey::new(spec.codec, spec)) {
            Some((Outcome::Works(Some(node)), _)) => Some(node.clone()),
            _ => locked(&self.nodes).get(&spec.codec).cloned(),
        }
    }

    /// The outcome for `codec` at `spec`: from the cache when it was checked before, otherwise by running the
    /// check and caching what it found. A check that could not start is not cached.
    fn outcome(&self, ffmpeg: &Path, nodes: &[String], codec: VideoCodec, spec: &RecordSpec) -> Result<Outcome, PortError> {
        let key = ProbeKey::new(codec, spec);
        if let Some((found, at)) = locked(&self.outcomes).get(&key)
            && at.elapsed() < self.kept
        {
            return Ok(found.clone());
        }
        let outcome = self.run(ffmpeg, nodes, codec, spec)?;
        locked(&self.outcomes).insert(key, (outcome.clone(), Instant::now()));
        Ok(outcome)
    }

    fn run(&self, ffmpeg: &Path, nodes: &[String], codec: VideoCodec, spec: &RecordSpec) -> Result<Outcome, PortError> {
        // The candidate's own codec, whatever codec `spec` names.
        let probe = RecordSpec { codec, ..spec.clone() };
        if codec.vendor() != Some(HwVendor::Vaapi) {
            let ran = self.check(ffmpeg, &argv::encoder_probe_args(argv::VAAPI_DEVICE, &probe))?;
            return Ok(if ran { Outcome::Works(None) } else { Outcome::Refused });
        }
        // Each render node in turn, the first that runs wins. With none listed, the default node is tried.
        let default = [argv::VAAPI_DEVICE.to_owned()];
        let devices = if nodes.is_empty() { &default[..] } else { nodes };
        for node in devices {
            if self.check(ffmpeg, &argv::encoder_probe_args(node, &probe))? {
                return Ok(Outcome::Works(Some(node.clone())));
            }
        }
        Ok(Outcome::Refused)
    }

    /// Runs one check and reports whether FFmpeg exited successfully in time. A check still running at the limit
    /// is killed and reaped. `Err` only when FFmpeg cannot be started at all.
    fn check(&self, ffmpeg: &Path, args: &[String]) -> Result<bool, PortError> {
        let mut child = ffmpeg_command(ffmpeg)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| PortError::Failed(format!("could not run {}: {err}", ffmpeg.display())))?;
        let deadline = Instant::now() + self.limit;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status.success()),
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(false);
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(PortError::Failed(format!("could not check {}: {err}", ffmpeg.display())));
                }
            }
        }
    }
}

fn locked<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The VA-API render nodes of `host`, in numeric order. Only Linux has them, so other hosts read nothing and get
/// none; VA-API then tries its default node.
pub(crate) fn render_nodes(host: Host) -> Vec<String> {
    if host == Host::Linux { render_nodes_in(Path::new(DRI_DIR)) } else { Vec::new() }
}

/// The `renderD<number>` entries of `dir` as paths, sorted by number. A folder that cannot be read has none.
fn render_nodes_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut nodes: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let digits = name.to_str()?.strip_prefix("renderD")?;
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            Some((digits.parse::<u32>().ok()?, entry.path()))
        })
        .collect();
    nodes.sort_by_key(|(number, _)| *number);
    nodes.into_iter().map(|(_, path)| path.to_string_lossy().into_owned()).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use laqta_domain::geometry::PhysRect;
    use laqta_domain::record::{Quality, QualityLevel, RecorderBackend};

    use super::*;

    fn spec(codec: VideoCodec) -> RecordSpec {
        RecordSpec {
            area: PhysRect { x: 0, y: 0, width: 1280, height: 720 },
            codec,
            fps: 30,
            quality: Quality::Level(QualityLevel::Balanced),
            show_cursor: true,
            audio: Vec::new(),
            custom_args: String::new(),
            camera: None,
            gif_max_width: 0,
            backend: RecorderBackend::Ffmpeg,
            encode: EncodeOptions::default(),
        }
    }

    /// A FFmpeg stand-in: a shell script running `body`.
    #[cfg(unix)]
    fn fake_ffmpeg(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("ffmpeg");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// How many lines a check appended to `path`, one per run.
    #[cfg(unix)]
    fn runs(path: &Path) -> usize {
        std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
    }

    #[test]
    fn a_codec_the_host_lacks_is_not_run() {
        // The FFmpeg path does not exist. A check that ran would fail to start, not come back Unsupported.
        let missing = Path::new("/nonexistent/laqta-ffmpeg");
        let cache = Encoders::new();
        let mac = cache.pick(missing, Host::MacOs, &[], &[VideoCodec::Nvenc, VideoCodec::Vaapi], &spec(VideoCodec::Nvenc));
        assert!(matches!(mac, Err(PortError::Unsupported(_))), "{mac:?}");
        let windows = cache.pick(missing, Host::Windows, &[], &[VideoCodec::Vaapi], &spec(VideoCodec::Vaapi));
        assert!(matches!(windows, Err(PortError::Unsupported(_))), "{windows:?}");
        // On Linux the same codec is run, and the missing FFmpeg shows.
        let linux = cache.pick(missing, Host::Linux, &[], &[VideoCodec::Vaapi], &spec(VideoCodec::Vaapi));
        assert!(matches!(linux, Err(PortError::Failed(_))), "{linux:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_check_is_killed_at_its_limit() {
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(dir.path(), "exec sleep 30");
        let cache = Encoders { limit: Duration::from_millis(200), ..Encoders::new() };
        let started = Instant::now();
        let result = cache.pick(&ffmpeg, Host::Linux, &[], &[VideoCodec::X264], &spec(VideoCodec::X264));
        assert!(matches!(result, Err(PortError::Unsupported(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "the hung check was not killed in time");
    }

    #[cfg(unix)]
    #[test]
    fn the_second_render_node_is_used_when_the_first_fails() {
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(dir.path(), "case \"$*\" in *renderD128*) exit 1 ;; esac\nexit 0");
        let nodes = ["/dev/dri/renderD128".to_owned(), "/dev/dri/renderD129".to_owned()];
        let cache = Encoders::new();
        let picked = cache.pick(&ffmpeg, Host::Linux, &nodes, &[VideoCodec::Vaapi], &spec(VideoCodec::Vaapi));
        assert_eq!(picked.unwrap(), VideoCodec::Vaapi);
        assert_eq!(cache.node_for(&spec(VideoCodec::Vaapi)).as_deref(), Some("/dev/dri/renderD129"));
        assert_eq!(cache.node_for(&spec(VideoCodec::Nvenc)), None);
    }

    /// The first node takes no 640 pixel wide video, so each size has a node of its own.
    #[cfg(unix)]
    #[test]
    fn a_later_check_at_another_size_leaves_a_recordings_node() {
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(dir.path(), "case \"$*\" in *renderD128*s=640x*) exit 1 ;; esac\nexit 0");
        let nodes = ["/dev/dri/renderD128".to_owned(), "/dev/dri/renderD129".to_owned()];
        let cache = Encoders::new();
        let large = spec(VideoCodec::Vaapi);
        let small = RecordSpec { area: PhysRect { x: 0, y: 0, width: 640, height: 360 }, ..large.clone() };
        for s in [&small, &large] {
            cache.pick(&ffmpeg, Host::Linux, &nodes, &[VideoCodec::Vaapi], s).unwrap();
        }
        assert_eq!(cache.node_for(&small).as_deref(), Some("/dev/dri/renderD129"));
        assert_eq!(cache.node_for(&large).as_deref(), Some("/dev/dri/renderD128"));
        let unchecked = RecordSpec { fps: 24, ..small };
        assert_eq!(cache.node_for(&unchecked).as_deref(), Some("/dev/dri/renderD128"), "the last one");
    }

    #[cfg(unix)]
    #[test]
    fn with_no_render_node_listed_the_default_node_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let ffmpeg = fake_ffmpeg(dir.path(), "exit 0");
        let cache = Encoders::new();
        cache.pick(&ffmpeg, Host::Linux, &[], &[VideoCodec::Vaapi], &spec(VideoCodec::Vaapi)).unwrap();
        assert_eq!(cache.node_for(&spec(VideoCodec::Vaapi)).as_deref(), Some(argv::VAAPI_DEVICE));
    }

    #[cfg(unix)]
    #[test]
    fn a_second_call_does_not_run_the_check_again() {
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("runs");
        let ffmpeg = fake_ffmpeg(dir.path(), &format!("echo run >> '{}'\nexit 0", count.display()));
        let cache = Encoders::new();
        let s = spec(VideoCodec::X264);
        for _ in 0..2 {
            assert_eq!(cache.pick(&ffmpeg, Host::Linux, &[], &[VideoCodec::X264], &s).unwrap(), VideoCodec::X264);
        }
        assert_eq!(runs(&count), 1);
        // Another quality is another check.
        let crf = RecordSpec { quality: Quality::Crf(20), ..s };
        cache.pick(&ffmpeg, Host::Linux, &[], &[VideoCodec::X264], &crf).unwrap();
        assert_eq!(runs(&count), 2);
    }

    /// Another program can take the GPU's encoder after it worked here.
    #[cfg(unix)]
    #[test]
    fn an_encoder_that_worked_is_checked_again_after_a_while() {
        let dir = tempfile::tempdir().unwrap();
        let busy = dir.path().join("busy");
        let ffmpeg = fake_ffmpeg(dir.path(), &format!("test ! -e '{}'", busy.display()));
        let cache = Encoders { kept: Duration::ZERO, ..Encoders::new() };
        let pick = || cache.pick(&ffmpeg, Host::Linux, &[], &[VideoCodec::Nvenc], &spec(VideoCodec::Nvenc));
        assert_eq!(pick().unwrap(), VideoCodec::Nvenc);
        std::fs::write(&busy, b"").unwrap();
        assert!(matches!(pick(), Err(PortError::Unsupported(_))));
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_encoder_is_cached_too() {
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("runs");
        let ffmpeg = fake_ffmpeg(dir.path(), &format!("echo run >> '{}'\nexit 1", count.display()));
        let cache = Encoders::new();
        for _ in 0..2 {
            let result = cache.pick(&ffmpeg, Host::Linux, &[], &[VideoCodec::X264], &spec(VideoCodec::X264));
            assert!(matches!(result, Err(PortError::Unsupported(_))), "{result:?}");
        }
        assert_eq!(runs(&count), 1);
    }

    #[test]
    fn render_nodes_are_listed_in_numeric_order() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["renderD129", "renderD10", "renderD128", "card0", "renderD", "renderDx"] {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        let expected: Vec<String> =
            ["renderD10", "renderD128", "renderD129"].iter().map(|name| dir.path().join(name).to_string_lossy().into_owned()).collect();
        assert_eq!(render_nodes_in(dir.path()), expected);
        assert!(render_nodes_in(&dir.path().join("missing")).is_empty());
        assert!(render_nodes(Host::Windows).is_empty());
        assert!(render_nodes(Host::MacOs).is_empty());
    }
}
