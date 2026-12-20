//! The `Monitors` port on macOS: the active displays, and the one under the pointer (ADR 036).
//! Core Graphics gives the pointer and the displays in one space of points, which `displays` reads.

use laqta_domain::geometry::MonitorId;
use laqta_ports::{BoxFuture, MonitorLayout, Monitors, PortError};
use objc2_core_graphics::CGEvent;

use crate::displays;

#[derive(Debug)]
pub(crate) struct MacMonitors;

impl Monitors for MacMonitors {
    fn list(&self) -> Result<Vec<MonitorLayout>, PortError> {
        let displays = displays::list();
        if displays.is_empty() {
            return Err(PortError::Failed("no active display".into()));
        }
        Ok(displays.iter().map(displays::layout).collect())
    }

    fn in_use(&self) -> BoxFuture<'_, Result<MonitorId, PortError>> {
        Box::pin(blocking::unblock(pointer_display))
    }
}

/// The display under the pointer, or the primary one when the pointer is over none of them.
fn pointer_display() -> Result<MonitorId, PortError> {
    let event = CGEvent::new(None).ok_or_else(|| PortError::Failed("no pointer event".into()))?;
    let at = CGEvent::location(Some(&event));
    let displays = displays::list();
    displays::display_at(&displays, at.x, at.y)
        .map(|display| displays::monitor(display).id)
        .ok_or_else(|| PortError::Failed("no active display".into()))
}
