pub mod capture_kwin;
pub mod capture_portal;
pub mod capture_wayshot;
pub mod exclude_kwin;
pub mod float_sway;
pub mod hdr;
mod hdr_probe;
pub mod highlight_kwin;
pub mod hover_kwin;
pub mod hover_sway;
pub mod layout;
pub mod monitors;
pub mod shortcuts_portal;
pub mod virtual_pointer;
pub mod window_ops_sway;

use laqta_domain::Frame;
use laqta_ports::{BoxFuture, CaptureRequest, PortError, ScreenSource};

/// KWin on Plasma, else `libwayshot` per output, then the Screenshot portal.
#[derive(Debug)]
pub struct WaylandScreen;

impl ScreenSource for WaylandScreen {
    fn capture_all(&self) -> BoxFuture<'_, Result<Vec<Frame>, PortError>> {
        self.capture(CaptureRequest::default())
    }

    /// The portal takes no request: it draws the pointer or not as the desktop does.
    fn capture(&self, request: CaptureRequest) -> BoxFuture<'_, Result<Vec<Frame>, PortError>> {
        let CaptureRequest { show_cursor: cursor, hdr_tonemap, .. } = request;
        Box::pin(async move {
            // Plasma's portal draws the pointer into the picture; KWin itself can leave it out.
            if hover_kwin::is_kde(std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref()) {
                match capture_kwin::capture_all(cursor).await {
                    Ok(frames) => return Ok(frames),
                    Err(e) => tracing::info!("KWin capture failed ({e}); trying the other sources"),
                }
            }
            match blocking::unblock(move || capture_wayshot::capture_all(cursor, hdr_tonemap)).await {
                Ok(frames) => Ok(frames),
                Err(e) => {
                    tracing::info!("wayshot capture failed ({e}); trying the Screenshot portal");
                    capture_portal::capture_all().await
                }
            }
        })
    }
}
