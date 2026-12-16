//! The driver of one recording: it owns the encoder, takes control commands, ticks every second while the recording
//! runs, and ends the recording on stop, abort, the fixed duration, or when the encoder exits on its own. It runs as
//! a spawned future, so it never holds a lock across an await.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_lite::{StreamExt, future};
use laqta_domain::record::AudioSource;
use laqta_ports::{AppError, TaskEvent, TaskId};

use super::{Control, Live, SECOND};
use super::{fit, notices};
use crate::dispatcher::App;
use crate::files;
use crate::task::{TaskJob, UploadSource};

/// What the driver waits for: a command, or the next second.
enum Next {
    Command(Option<Control>),
    Second,
}

/// Runs one recording until it ends. Pause and resume toggle the encoder, and each second of running emits a
/// tick. A failed encoder keeps its partial file.
pub(super) async fn run(app: Arc<App>, id: TaskId, live: Live) {
    // "Highlight the mouse while recording": on for this recording only, unless it was already on.
    let highlight = live.ts.recording.highlight_mouse && !app.ports.highlighter.is_enabled();
    if highlight && let Err(error) = app.ports.highlighter.set_enabled(true) {
        tracing::warn!("mouse highlighter unavailable: {error}");
    }
    drive(&app, id, live).await;
    if highlight {
        let _ = app.ports.highlighter.set_enabled(false);
    }
}

async fn drive(app: &Arc<App>, id: TaskId, mut live: Live) {
    let mut elapsed = 0u32;
    let mut paused = false;
    // The sources the recording can mute, and the muted ones. The bar shows a switch for each source.
    let sources = live.handle.audio_sources();
    let mut muted: Vec<AudioSource> = Vec::new();
    // A source muted during the countdown is muted now.
    for source in std::mem::take(&mut live.muted) {
        if !sources.contains(&source) {
            continue;
        }
        match live.handle.set_muted(source, true).await {
            Ok(()) => muted.push(source),
            Err(error) => tracing::warn!(?source, "could not mute: {error}"),
        }
    }
    if !sources.is_empty() {
        app.emit(TaskEvent::RecordingSound { id, sources: sources.clone(), muted: muted.clone() });
    }
    loop {
        let next = if paused {
            Next::Command(live.commands.next().await)
        } else {
            future::or(async { Next::Command(live.commands.next().await) }, async {
                app.ports.clock.sleep(SECOND).await;
                Next::Second
            })
            .await
        };
        match next {
            Next::Command(None | Some(Control::Abort)) => return abort_recording(app, id, live).await,
            Next::Command(Some(Control::Stop)) => return stop_recording(app, id, live).await,
            Next::Command(Some(Control::ToggleMute(source))) => {
                if !sources.contains(&source) {
                    continue;
                }
                let mute = !muted.contains(&source);
                // A mute that did not apply leaves the recording as it was. Had it ended the encoder, the next
                // second's check reports that.
                if let Err(error) = live.handle.set_muted(source, mute).await {
                    tracing::warn!(?source, "could not change the mute: {error}");
                    continue;
                }
                if mute {
                    muted.push(source);
                } else {
                    muted.retain(|s| *s != source);
                }
                app.emit(TaskEvent::RecordingSound { id, sources: sources.clone(), muted: muted.clone() });
            }
            Next::Command(Some(control)) => {
                let want_pause = match control {
                    Control::Pause => true,
                    Control::Resume => false,
                    Control::TogglePause => !paused,
                    // Stop, abort and mutes are handled above. Nothing changes for them here.
                    Control::Stop | Control::Abort | Control::ToggleMute(_) => paused,
                };
                if want_pause == paused {
                    continue;
                }
                let result = if want_pause { live.handle.pause().await } else { live.handle.resume().await };
                match result {
                    Ok(()) => {
                        paused = want_pause;
                        let event = if want_pause { TaskEvent::RecordingPaused { id } } else { TaskEvent::RecordingResumed { id } };
                        app.emit(event);
                    }
                    Err(error) => return fail_recording(app, id, live, AppError::from(error)).await,
                }
            }
            Next::Second => {
                if !live.handle.is_alive() {
                    let reason = live.handle.failure().unwrap_or_else(|| "the recorder stopped unexpectedly".to_owned());
                    return fail_recording(app, id, live, AppError::Io(reason)).await;
                }
                elapsed += 1;
                app.emit(TaskEvent::RecordingTick { id, elapsed_secs: elapsed });
                if live.fixed_secs > 0 && elapsed >= live.fixed_secs {
                    return stop_recording(app, id, live).await;
                }
                future::yield_now().await;
            }
        }
    }
}

/// Finishes the file, reports it and hands it to Task with the settings the recording started with.
async fn stop_recording(app: &App, id: TaskId, live: Live) {
    let Live { handle, output, ts, codec, encoder_fell_back, .. } = live;
    // Held until the file is a task, so a quit in between waits for it.
    let _finishing = app.finishing();
    // Finishing a GIF, WebP or APNG converts the whole recording and takes a while, so say so before it starts.
    app.emit(TaskEvent::RecordingFinishing { id });
    match handle.stop().await {
        Ok(path) => {
            // The fit runs before the slot is freed: the file is final once it is, and only then is it reported.
            let unfitted = fit::fit_to_target(app, &ts, codec, &path).await;
            app.release(id);
            app.emit(TaskEvent::RecordingStopped { id, path: path.clone() });
            // Shown now and not at the start, where the notice would be in the picture.
            if encoder_fell_back {
                app.show_notice(notices::ENCODER_TITLE, notices::ENCODER_FALLBACK, &ts.general.toast);
            }
            if let Some(reason) = unfitted {
                app.emit(TaskEvent::StepFailed { id, step: notices::FIT_STEP, reason: reason.to_owned() });
                app.show_notice(notices::FIT_TITLE, reason, &ts.general.toast);
            }
            app.task.submit(TaskJob::Upload { source: UploadSource::SavedFile(path), settings: ts });
        }
        Err(error) => {
            let partial = salvaged(app, output).await;
            app.release(id);
            app.emit_failed(id, AppError::from(error), Some(partial), &ts.general.toast);
        }
    }
}

/// The file to report when the encoder could not finish `output`. A GIF, WebP or APNG whose conversion failed leaves
/// the lossless recording next to the output, named by `kept_intermediate`. Any other failure reports `output`.
async fn salvaged(app: &App, output: PathBuf) -> PathBuf {
    let kept = kept_intermediate(&output);
    if files::exists(app.ports.spawner.as_ref(), kept.clone()).await { kept } else { output }
}

/// Where the media adapter leaves the intermediate of a failed animation: `<output name>.mkv` (laqta-media
/// `process.rs`, `kept_path`). `RecordingHandle::stop` returns only an error, so the path is found by this name.
fn kept_intermediate(output: &Path) -> PathBuf {
    let mut name = output.as_os_str().to_owned();
    name.push(".mkv");
    PathBuf::from(name)
}

/// Discards the recording: the encoder deletes its output.
async fn abort_recording(app: &App, id: TaskId, live: Live) {
    let Live { handle, ts, .. } = live;
    let result = handle.abort().await;
    app.release(id);
    let error = match result {
        Ok(()) => AppError::Cancelled,
        Err(error) => AppError::from(error),
    };
    app.emit_failed(id, error, None, &ts.general.toast);
}

/// The encoder failed or a command could not be applied. The encoder is stopped to finish the segments it has, and
/// the failure is reported with that partial file. Task gets nothing.
async fn fail_recording(app: &App, id: TaskId, live: Live, error: AppError) {
    let Live { handle, output, ts, .. } = live;
    let partial = match handle.stop().await {
        Ok(path) => path,
        Err(_) => salvaged(app, output).await,
    };
    app.release(id);
    app.emit_failed(id, error, Some(partial), &ts.general.toast);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kept_intermediate_is_the_output_name_plus_mkv() {
        assert_eq!(kept_intermediate(Path::new("/v/Screencast 1.gif")), Path::new("/v/Screencast 1.gif.mkv"));
    }
}
