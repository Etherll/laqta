use laqta_domain::geometry::{Monitor, MonitorId, PhysRect};

use crate::{BoxFuture, PortError};

/// A rectangle in the desktop's logical space, where windows are placed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// One connected monitor and where the desktop puts it.
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorLayout {
    /// The same ID, pixel rect and scale a captured frame of this monitor carries.
    pub monitor: Monitor,
    /// Where the desktop places this monitor's windows.
    pub logical: LogicalRect,
    /// The pixel rect this monitor would have at the largest scale of any monitor. Equals the pixel
    /// rect on Windows and X11.
    pub room: PhysRect,
}

/// The connected monitors, and the one the user is on (ADR 036).
pub trait Monitors: Send + Sync {
    /// Every monitor, read fresh. Blocking: on Wayland one compositor round trip.
    fn list(&self) -> Result<Vec<MonitorLayout>, PortError>;

    /// The monitor in use: the focused output on sway and KWin, the one under the pointer on Windows,
    /// X11 and macOS. `Unsupported` where the desktop cannot say. The caller then takes
    /// `fallback_monitor`.
    fn in_use(&self) -> BoxFuture<'_, Result<MonitorId, PortError>>;
}

/// The monitor to take when none is known to be in use: the primary one, else the first by position
/// (smallest x, then smallest y). It does not depend on the order of the list.
pub fn fallback_monitor<'a>(monitors: impl IntoIterator<Item = &'a Monitor>) -> Option<&'a Monitor> {
    monitors.into_iter().min_by_key(|m| (!m.primary, m.rect.x, m.rect.y))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(id: &str, x: i32, y: i32, primary: bool) -> Monitor {
        let rect = PhysRect { x, y, width: 1920, height: 1080 };
        Monitor { id: MonitorId(id.into()), name: id.into(), rect, scale: 1.0, primary }
    }

    fn picked(monitors: &[Monitor]) -> Option<&str> {
        fallback_monitor(monitors).map(|m| m.id.0.as_str())
    }

    #[test]
    fn the_primary_monitor_wins() {
        assert_eq!(picked(&[monitor("left", -1920, 0, false), monitor("main", 0, 0, true)]), Some("main"));
    }

    #[test]
    fn without_a_primary_the_first_by_position_is_taken_in_any_order() {
        let (above, below, right) =
            (monitor("above", 0, -1080, false), monitor("below", 0, 0, false), monitor("right", 1920, -2000, false));
        assert_eq!(picked(&[above.clone(), below.clone(), right.clone()]), Some("above"));
        assert_eq!(picked(&[right, below, above]), Some("above"));
    }

    #[test]
    fn no_monitors_give_none() {
        assert_eq!(picked(&[]), None);
    }
}
