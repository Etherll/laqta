//! Fit to a target size: the Recording session's step after the encoder stops. A finished recording over the target
//! size is encoded again in software at the bitrate that fits, and replaces the recording. A recording that cannot be
//! fitted is kept as it was, and the reason is reported. Only the file is touched, so the step works the same after
//! FFmpeg and after the Windows native recorder.

use std::path::{Path, PathBuf};

use laqta_domain::record::{FitPlan, Recorded, VideoCodec, fit_plan};
use laqta_domain::workflow::TaskSettings;
use laqta_ports::TranscodeSpec;

use super::notices;
use crate::dispatcher::App;
use crate::files;

/// Bytes in a megabyte of the target size. The settings say megabytes, and the decimal one is what the domain uses.
const MEGABYTE: u64 = 1_000_000;
/// The share of the target a retry aims at, below the target by the same margin `fit_plan` keeps.
const RETRY_MARGIN: f64 = 0.95;

/// Fits the finished `recording` to the target it was recorded with. A recording already under the target, and an
/// animation, are left alone. A fit that fails keeps the recording and gives the reason.
pub(super) async fn fit_to_target(app: &App, ts: &TaskSettings, codec: VideoCodec, recording: &Path) -> Option<&'static str> {
    let megabytes = ts.recording.encode.target_size_mb;
    if megabytes == 0 || codec.is_animation() {
        return None;
    }
    fit(app, ts, codec, recording, u64::from(megabytes) * MEGABYTE).await.err()
}

/// Encodes `recording` to at most `target` bytes and replaces it. `Err` gives the reason; the recording is untouched then.
async fn fit(app: &App, ts: &TaskSettings, codec: VideoCodec, recording: &Path, target: u64) -> Result<(), &'static str> {
    if size_of(app, recording).await? <= target {
        return Ok(());
    }
    let temp = free_name(app, recording).await?;
    let made = match encode_to_target(app, ts, codec, recording, &temp, target).await {
        Ok(()) => files::replace(app.ports.spawner.as_ref(), temp.clone(), recording.to_path_buf()).await.map_err(failed),
        Err(reason) => Err(reason),
    };
    if made.is_err() {
        // The half-made file goes; the recording stays.
        let _ = files::remove(app.ports.spawner.as_ref(), temp).await;
    }
    made
}

/// Writes the fit of `recording` into `temp`: at the bitrate for `target`, and once more with the bitrate scaled by
/// `target / first` when that first result is still over.
async fn encode_to_target(
    app: &App,
    ts: &TaskSettings,
    codec: VideoCodec,
    recording: &Path,
    temp: &Path,
    target: u64,
) -> Result<(), &'static str> {
    let info = app.ports.media.probe(recording).await.map_err(failed)?;
    if info.duration_secs.is_nan() || info.duration_secs <= 0.0 || info.width == 0 || info.height == 0 {
        return Err(failed("the recording has no known length or size"));
    }
    let recorded = Recorded {
        duration_secs: info.duration_secs,
        width: info.width,
        height: info.height,
        // An AVI joined from segments probes at 1000 frames a second.
        fps: info.fps.min(f64::from(ts.recording.fps)),
        audio_kbps: if info.audio_codec.is_some() { ts.recording.encode.audio_kbps } else { 0 },
    };
    let plan = fit_plan(target, recorded).ok_or(notices::FIT_IMPOSSIBLE)?;
    transcode(app, ts, codec, recording, temp, plan).await?;
    let first = size_of(app, temp).await?;
    if first <= target {
        return Ok(());
    }
    let scaled = (target as f64 * target as f64 / first as f64 * RETRY_MARGIN) as u64;
    let plan = fit_plan(scaled, recorded).ok_or(notices::FIT_STILL_OVER)?;
    let _ = files::remove(app.ports.spawner.as_ref(), temp.to_path_buf()).await;
    transcode(app, ts, codec, recording, temp, plan).await?;
    if size_of(app, temp).await? <= target { Ok(()) } else { Err(notices::FIT_STILL_OVER) }
}

/// One software encode of `from` into `to` at `plan`. The output keeps the format of `codec`.
async fn transcode(app: &App, ts: &TaskSettings, codec: VideoCodec, from: &Path, to: &Path, plan: FitPlan) -> Result<(), &'static str> {
    let spec = TranscodeSpec {
        codec: Some(codec.software()),
        fit: Some(plan),
        audio_mono: ts.recording.encode.audio_mono,
        ..TranscodeSpec::default()
    };
    app.ports.media.transcode(from, to, spec).await.map_err(failed)
}

/// The reason shown for any failed step; its cause is logged.
fn failed(error: impl std::fmt::Display) -> &'static str {
    tracing::warn!(%error, "recording: fit to size");
    notices::FIT_ERROR
}

async fn size_of(app: &App, path: &Path) -> Result<u64, &'static str> {
    files::size(app.ports.spawner.as_ref(), path.to_path_buf()).await.map_err(failed)
}

/// A name for the fitted file beside `recording`: the same folder and extension, so the encoder writes the same format
/// and the rename stays on one volume. A name that is taken is skipped, never overwritten.
async fn free_name(app: &App, recording: &Path) -> Result<PathBuf, &'static str> {
    let stem = recording.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let ext = recording.extension().unwrap_or_default().to_string_lossy().into_owned();
    let candidates = (1..=99).map(|n| recording.with_file_name(format!("{stem} (fit {n}).{ext}"))).collect();
    files::first_free(app.ports.spawner.as_ref(), candidates).await.map_err(failed)
}
