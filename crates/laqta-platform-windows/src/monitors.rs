//! The `Monitors` port on Windows: the monitors the desktop has, and the one under the pointer
//! (ADR 036). `logical` is the pixel rectangle over the monitor's own scale, where Windows places
//! its windows. The pure part also builds under `test`, so its test runs on Linux.

use laqta_domain::PhysRect;
#[cfg(windows)]
use laqta_domain::{Monitor, MonitorId};
use laqta_ports::LogicalRect;
#[cfg(windows)]
use laqta_ports::{BoxFuture, MonitorLayout, Monitors, PortError};
#[cfg(windows)]
use windows::Win32::Foundation::POINT;
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

#[cfg(windows)]
use crate::capture_gdi::{monitor_from_handle, monitor_handles};

/// Where Windows places a monitor's windows: its pixel rectangle over its own scale, as GPUI places
/// them. Monitors of different scales can overlap there, so `list` answers in pixels.
pub(crate) fn logical_rect(rect: PhysRect, scale: f32) -> LogicalRect {
    LogicalRect { x: rect.x as f32 / scale, y: rect.y as f32 / scale, width: rect.width as f32 / scale, height: rect.height as f32 / scale }
}

/// The monitors as `capture_gdi` describes them, so `list` and the frames agree on ID, pixels and scale.
#[cfg(windows)]
#[derive(Debug)]
pub(crate) struct WindowsMonitors;

#[cfg(windows)]
impl Monitors for WindowsMonitors {
    fn list(&self) -> Result<Vec<MonitorLayout>, PortError> {
        let monitors: Vec<Monitor> = monitor_handles().into_iter().filter_map(monitor_from_handle).collect();
        if monitors.is_empty() {
            return Err(PortError::Failed("no monitors found".into()));
        }
        Ok(monitors
            .into_iter()
            .map(|monitor| MonitorLayout { logical: logical_rect(monitor.rect, monitor.scale), room: monitor.rect, monitor })
            .collect())
    }

    fn in_use(&self) -> BoxFuture<'_, Result<MonitorId, PortError>> {
        Box::pin(blocking::unblock(pointer_monitor))
    }
}

/// The monitor under the pointer, or the nearest one when the pointer is over none of them.
#[cfg(windows)]
fn pointer_monitor() -> Result<MonitorId, PortError> {
    let mut point = POINT::default();
    // SAFETY: `point` is a valid out pointer for the call.
    let got = unsafe { GetCursorPos(&raw mut point) };
    got.map_err(|e| PortError::Failed(format!("GetCursorPos: {e}")))?;
    // SAFETY: a plain call that takes the point by value.
    let handle = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    monitor_from_handle(handle).map(|monitor| monitor.id).ok_or_else(|| PortError::Failed("no monitor under the pointer".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_monitor_is_placed_by_its_pixels_over_its_own_scale() {
        // 2560x1440 at x 1920 with scale 1.25: 2048x1152 logical, at 1536,0.
        let rect = PhysRect { x: 1920, y: 0, width: 2560, height: 1440 };
        assert_eq!(logical_rect(rect, 1.25), LogicalRect { x: 1536.0, y: 0.0, width: 2048.0, height: 1152.0 });
    }
}
