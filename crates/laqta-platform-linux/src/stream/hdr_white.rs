//! The white level of an HDR screen while it is recorded.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use laqta_domain::PhysRect;

use crate::wayland::capture_wayshot;

/// How often the level is looked up again while a recording runs.
const CHECK_EVERY: Duration = Duration::from_secs(1);

/// The cd/m² of SDR white on the recorded screen while its stream holds raw HDR pixels, and nothing
/// while it does not. Clones share one level.
#[derive(Clone, Debug, Default)]
pub struct HdrWhite(Arc<AtomicU32>);

impl HdrWhite {
    /// The level of the screen under `area` (physical desktop pixels). It is looked up now, and again
    /// every `CHECK_EVERY` until the last clone is dropped: HDR can be switched on or off while a
    /// recording runs.
    pub fn following(area: PhysRect) -> Self {
        let white = Self::default();
        white.set(capture_wayshot::raw_hdr_white_at(area, true));
        let level = Arc::downgrade(&white.0);
        let follow = move || {
            loop {
                thread::sleep(CHECK_EVERY);
                let Some(level) = level.upgrade() else { return };
                // A failed measurement is not tried again here: its dot would be in the recording.
                Self(level).set(capture_wayshot::raw_hdr_white_at(area, false));
            }
        };
        if let Err(e) = thread::Builder::new().name("laqta-hdr-white".into()).spawn(follow) {
            tracing::debug!("cannot follow the HDR white level: {e}");
        }
        white
    }

    pub fn set(&self, white: Option<f32>) {
        self.0.store(white.map_or(0, f32::to_bits), Ordering::Relaxed);
    }

    pub fn get(&self) -> Option<f32> {
        let bits = self.0.load(Ordering::Relaxed);
        (bits != 0).then(|| f32::from_bits(bits))
    }
}
