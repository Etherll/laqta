//! Recording sources (ADR 016). X11 hands `laqta-media` a target it captures itself. Wayland pulls
//! frames from a ScreenCast portal stream through PipeWire. Audio devices come from `pactl`.

mod audio;
mod hdr_white;
mod pipewire_frames;
mod screencast;
mod x11;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use laqta_domain::PhysRect;
use laqta_domain::record::AudioDevice;
use laqta_ports::{BoxFuture, PortError, RecordingInput, ScreenStream, VideoSource};

use self::hdr_white::HdrWhite;
use self::pipewire_frames::{Shown, StartError};
use crate::session::Session;
use crate::wayland::capture_wayshot;
use crate::wayland::layout::placed;

/// The `ScreenStream` of the detected session. It keeps the portal's restore token (ADR 019): the
/// token it starts with is the one `main` saved, and each new one goes to `on_token` for saving.
pub struct LinuxScreenStream {
    session: Session,
    token: Mutex<Option<String>>,
    on_token: Arc<dyn Fn(String) + Send + Sync>,
    hdr_tonemap: AtomicBool,
}

impl LinuxScreenStream {
    pub fn new(session: Session, restore_token: Option<String>, on_token: Arc<dyn Fn(String) + Send + Sync>) -> Self {
        Self { session, token: Mutex::new(restore_token), on_token, hdr_tonemap: AtomicBool::new(true) }
    }

    fn restore_token(&self) -> Option<String> {
        self.token.lock().ok().and_then(|token| token.clone())
    }

    /// Drops the token, so that the next start asks the portal which screen to share. Only the copy
    /// in memory goes: `on_token` has no way to clear what `main` saved.
    fn forget_token(&self) {
        if let Ok(mut current) = self.token.lock() {
            *current = None;
        }
    }

    fn remember(&self, token: String) {
        if let Ok(mut current) = self.token.lock() {
            *current = Some(token.clone());
        }
        (self.on_token)(token);
    }

    async fn open_wayland(&self, area: PhysRect, show_cursor: bool, fps: u32, audio: &[AudioDevice]) -> Result<RecordingInput, PortError> {
        let area = even_area(area)?;
        // A stream takes one monitor's pixels, so an area over several is refused as Unsupported: the
        // recording then takes the part on the monitor that holds most of it. With an unreadable or empty
        // monitor list the stream is placed by what the portal says of it.
        let outputs = blocking::unblock(capture_wayshot::layout).await.unwrap_or_default();
        let placed = placed(&outputs);
        let rects: Vec<PhysRect> = placed.iter().map(|(monitor, _)| monitor.rect).collect();
        let holding = holding_monitor(area, &rects);
        if !rects.is_empty() && holding.is_none() {
            return Err(PortError::Unsupported("the area is not on one monitor".into()));
        }
        let monitor = holding.and_then(|i| {
            let output = outputs.get(i)?;
            Some(Shown { rect: rects[i], logical: (output.logical.x, output.logical.y), transform: output.transform })
        });
        // The portal on a wlroots compositor passes on the same pixels a screenshot gets.
        let hdr_white = if self.hdr_tonemap.load(Ordering::Relaxed) {
            blocking::unblock(move || HdrWhite::following(area)).await
        } else {
            HdrWhite::default()
        };
        let (frames, next) = loop {
            let token = self.restore_token();
            let mut cast = screencast::start(token.as_deref(), show_cursor).await?;
            // Saved only once the stream holds the area, so a token for the wrong screen is not kept.
            let next = cast.restore_token.take();
            let hdr_white = hdr_white.clone();
            // Connecting to PipeWire blocks (and so does dropping the frames), so it runs off the async worker.
            match blocking::unblock(move || pipewire_frames::PipeWireFrames::start(cast, area, monitor, fps, hdr_white)).await {
                Ok(frames) => break (frames, next),
                Err(StartError::AreaOffStream(message)) => {
                    // The remembered screen is not the one the area is on: ask, unless the user just chose it.
                    self.forget_token();
                    if token.is_none() {
                        return Err(PortError::Failed(message));
                    }
                }
                Err(StartError::Other(e)) => return Err(e),
            }
        };
        if let Some(next) = next {
            self.remember(next);
        }
        Ok(RecordingInput { video: VideoSource::Frames(Box::new(frames)), audio: audio::inputs(audio) })
    }
}

impl ScreenStream for LinuxScreenStream {
    fn open(&self, area: PhysRect, show_cursor: bool, fps: u32, audio: &[AudioDevice]) -> BoxFuture<'_, Result<RecordingInput, PortError>> {
        let audio = audio.to_vec();
        Box::pin(async move {
            match self.session {
                Session::X11 => Ok(RecordingInput { video: x11::open(area)?, audio: audio::inputs(&audio) }),
                Session::Wayland => self.open_wayland(area, show_cursor, fps, &audio).await,
            }
        })
    }

    fn set_hdr_tonemap(&self, on: bool) {
        self.hdr_tonemap.store(on, Ordering::Relaxed);
    }

    fn audio_devices(&self) -> BoxFuture<'_, Result<Vec<AudioDevice>, PortError>> {
        Box::pin(blocking::unblock(audio::list_devices))
    }
}

/// The index of the monitor that holds `area`, cut to the monitors' bounding box. A stream takes one
/// monitor's pixels, so no monitor holds an area across two of them, in the gap between them or off the
/// desktop.
fn holding_monitor(area: PhysRect, monitors: &[PhysRect]) -> Option<usize> {
    let cut = area.intersection(monitors.iter().copied().reduce(PhysRect::union)?)?;
    monitors.iter().position(|m| m.x <= cut.x && m.y <= cut.y && cut.right() <= m.right() && cut.bottom() <= m.bottom())
}

/// The area with width and height rounded down to even numbers, because 4:2:0 encoders need them.
fn even_area(area: PhysRect) -> Result<PhysRect, PortError> {
    let rounded = PhysRect { width: area.width & !1, height: area.height & !1, ..area };
    if rounded.width == 0 || rounded.height == 0 {
        return Err(PortError::Failed(format!("area {}x{} is too small to record", area.width, area.height)));
    }
    Ok(rounded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgetting_the_token_keeps_the_saved_one_alone() {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let on_token: Arc<dyn Fn(String) + Send + Sync> = {
            let saved = Arc::clone(&saved);
            Arc::new(move |token| saved.lock().expect("lock").push(token))
        };
        let stream = LinuxScreenStream::new(Session::Wayland, Some("old".into()), on_token);
        assert_eq!(stream.restore_token().as_deref(), Some("old"));
        stream.forget_token();
        assert_eq!(stream.restore_token(), None);
        assert!(saved.lock().expect("lock").is_empty(), "clearing does not call on_token");
        stream.remember("new".into());
        assert_eq!(stream.restore_token().as_deref(), Some("new"));
    }

    #[test]
    fn a_new_token_is_kept_for_the_next_start_and_handed_to_the_saver() {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let on_token: Arc<dyn Fn(String) + Send + Sync> = {
            let saved = Arc::clone(&saved);
            Arc::new(move |token| saved.lock().expect("lock").push(token))
        };
        let stream = LinuxScreenStream::new(Session::Wayland, None, on_token);
        assert_eq!(stream.restore_token(), None, "no saved token: the first start asks the portal");
        stream.remember("first".into());
        stream.remember("second".into());
        assert_eq!(stream.restore_token().as_deref(), Some("second"), "the next start in this run reuses the newest token");
        assert_eq!(*saved.lock().expect("lock"), ["first", "second"], "each token reaches `main` for saving");
    }

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PhysRect {
        PhysRect { x, y, width, height }
    }

    #[test]
    fn the_monitor_an_area_is_on_holds_it() {
        let two = [rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
        assert_eq!(holding_monitor(rect(100, 100, 800, 600), &two), Some(0));
        assert_eq!(holding_monitor(rect(1920, 100, 800, 600), &two), Some(1));
    }

    #[test]
    fn an_area_across_two_monitors_does_not_hold() {
        let two = [rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
        assert_eq!(holding_monitor(rect(1800, 100, 400, 600), &two), None);
    }

    #[test]
    fn an_area_off_the_edge_of_one_monitor_holds_on_its_part() {
        assert_eq!(holding_monitor(rect(1500, 0, 1000, 500), &[rect(0, 0, 1920, 1080)]), Some(0));
    }

    #[test]
    fn an_area_in_the_gap_between_monitors_does_not_hold() {
        let apart = [rect(0, 0, 1920, 1080), rect(2000, 0, 1920, 1080)];
        assert_eq!(holding_monitor(rect(1930, 100, 50, 50), &apart), None);
    }

    #[test]
    fn an_area_off_the_desktop_does_not_hold() {
        let two = [rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
        assert_eq!(holding_monitor(rect(-500, -500, 100, 100), &two), None);
        assert_eq!(holding_monitor(rect(100, 100, 100, 100), &[]), None, "no monitors");
    }

    #[test]
    fn even_area_rounds_down() {
        let area = PhysRect { x: -3, y: 5, width: 1921, height: 1081 };
        assert_eq!(even_area(area).ok(), Some(PhysRect { x: -3, y: 5, width: 1920, height: 1080 }));
    }

    #[test]
    fn even_area_rejects_an_empty_side() {
        assert!(even_area(PhysRect { x: 0, y: 0, width: 1, height: 100 }).is_err());
        assert!(even_area(PhysRect { x: 0, y: 0, width: 100, height: 0 }).is_err());
    }
}
