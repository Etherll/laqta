//! Wheel input for scrolling capture on wlroots compositors (sway, Hyprland, river, Wayfire) through
//! `zwlr_virtual_pointer_v1`: the pointer moves to the point, then wheel notches go to the window under it.
//! A compositor without the protocol, such as GNOME's or KDE's, answers `Unsupported`, and scrolling capture
//! asks the user to scroll instead.

use std::sync::OnceLock;
use std::time::Instant;

use laqta_domain::PhysRect;
use laqta_ports::PortError;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_pointer::{Axis, AxisSource};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

use super::capture_wayshot;

/// One wheel notch in wl_pointer axis units, what a mouse wheel sends on most compositors.
const NOTCH: f64 = 15.0;

/// A virtual pointer device, kept for the next scroll: a device made for each scroll would be the
/// seat's only pointer on a desktop without a mouse, and the window under it would get no `enter` for the
/// new device, so it would ignore the wheel.
pub struct VirtualPointer {
    queue: EventQueue<State>,
    manager: ZwlrVirtualPointerManagerV1,
    pointer: ZwlrVirtualPointerV1,
}

impl std::fmt::Debug for VirtualPointer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VirtualPointer")
    }
}

impl VirtualPointer {
    /// Connects to the compositor and makes the device; `Unsupported` when the compositor has no virtual pointer.
    pub fn connect() -> Result<Self, PortError> {
        let conn = Connection::connect_to_env().map_err(|e| unsupported(e.to_string()))?;
        let (globals, queue) = registry_queue_init::<State>(&conn).map_err(|e| unsupported(e.to_string()))?;
        let qh = queue.handle();
        let manager: ZwlrVirtualPointerManagerV1 =
            globals.bind(&qh, 1..=1, ()).map_err(|_| unsupported("the compositor has no wlr-virtual-pointer".into()))?;
        let seat: WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|_| unsupported("no seat".into()))?;
        let pointer = manager.create_virtual_pointer(Some(&seat), &qh, ());
        Ok(Self { queue, manager, pointer })
    }

    /// Moves the pointer to (`x`, `y`) in physical desktop pixels and turns the wheel down `notches` times.
    pub fn scroll_wheel(&mut self, x: i32, y: i32, notches: u32) -> Result<(), PortError> {
        let outputs: Vec<_> = capture_wayshot::outputs().into_iter().map(|(_, logical, mode)| (logical, mode)).collect();
        let (px, py, width, height) = layout_point(x, y, &outputs).ok_or_else(|| unsupported("no output layout".into()))?;
        let time = now_ms();
        self.pointer.motion_absolute(time, px, py, width, height);
        self.pointer.frame();
        for _ in 0..notches {
            self.pointer.axis_source(AxisSource::Wheel);
            self.pointer.axis_discrete(time, Axis::VerticalScroll, NOTCH, 1);
            self.pointer.frame();
        }
        // The compositor has handled every request once it answers the round trip.
        self.queue.roundtrip(&mut State).map_err(|e| PortError::Failed(format!("virtual pointer: {e}")))?;
        Ok(())
    }
}

impl Drop for VirtualPointer {
    fn drop(&mut self) {
        self.pointer.destroy();
        self.manager.destroy();
        let _ = self.queue.flush();
    }
}

fn unsupported(why: String) -> PortError {
    PortError::Unsupported(format!("virtual pointer: {why}"))
}

/// The point in the compositor's logical layout, as `motion_absolute` takes it: `(x, y)` from the layout's
/// top left corner, and the layout's size. `outputs` holds each output's logical rect and its mode in pixels.
/// The physical desktop is the logical one at the largest output scale (see `layout`), so the point is
/// divided by that scale. `None` when there is no layout.
fn layout_point(x: i32, y: i32, outputs: &[(PhysRect, (u32, u32))]) -> Option<(u32, u32, u32, u32)> {
    let union = outputs.iter().map(|(logical, _)| *logical).reduce(PhysRect::union)?;
    if union.width == 0 || union.height == 0 {
        return None;
    }
    // Width over width for an output turned 90 degrees compares its mode's width with its logical height,
    // so the longer sides are compared.
    let scale = outputs
        .iter()
        .filter(|(logical, _)| logical.width.max(logical.height) > 0)
        .map(|(logical, (w, h))| f64::from((*w).max(*h)) / f64::from(logical.width.max(logical.height)))
        .filter(|s| s.is_finite() && *s > 0.0)
        .reduce(f64::max)
        .unwrap_or(1.0);
    let local = |value: i32, origin: i32, extent: u32| {
        let logical = (f64::from(value) / scale).round() - f64::from(origin);
        logical.clamp(0.0, f64::from(extent - 1)) as u32
    };
    Some((local(x, union.x, union.width), local(y, union.y, union.height), union.width, union.height))
}

/// Milliseconds on a clock of this process, for the events' timestamps.
fn now_ms() -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u32
}

struct State;

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(State: ignore WlSeat);
wayland_client::delegate_noop!(State: ZwlrVirtualPointerManagerV1);
wayland_client::delegate_noop!(State: ZwlrVirtualPointerV1);

#[cfg(test)]
mod tests {
    use laqta_domain::PhysRect;

    use super::layout_point;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PhysRect {
        PhysRect { x, y, width, height }
    }

    #[test]
    fn a_point_on_one_output_is_its_pixel() {
        assert_eq!(layout_point(960, 540, &[(rect(0, 0, 1920, 1080), (1920, 1080))]), Some((960, 540, 1920, 1080)));
    }

    #[test]
    fn a_physical_point_is_divided_by_the_largest_scale() {
        // A 2x laptop panel left of a 1x monitor: the physical desktop is the logical one at 2x.
        let outputs = [(rect(0, 0, 1440, 900), (2880, 1800)), (rect(1440, 0, 1920, 1080), (1920, 1080))];
        assert_eq!(layout_point(3000, 400, &outputs), Some((1500, 200, 3360, 1080)));
    }

    #[test]
    fn a_turned_output_keeps_its_scale() {
        // Portrait at 1x: the mode is 1920x1080, the logical rect 1080x1920.
        assert_eq!(layout_point(500, 1500, &[(rect(0, 0, 1080, 1920), (1920, 1080))]), Some((500, 1500, 1080, 1920)));
    }

    #[test]
    fn the_point_is_measured_from_the_layouts_corner_and_kept_inside_it() {
        let outputs = [(rect(-1920, 0, 1920, 1080), (1920, 1080)), (rect(0, 0, 1920, 1080), (1920, 1080))];
        assert_eq!(layout_point(-1000, 100, &outputs), Some((920, 100, 3840, 1080)));
        assert_eq!(layout_point(5000, -50, &outputs), Some((3839, 0, 3840, 1080)));
    }

    #[test]
    fn no_outputs_is_no_point() {
        assert_eq!(layout_point(0, 0, &[]), None);
        assert_eq!(layout_point(0, 0, &[(rect(0, 0, 0, 0), (0, 0))]), None);
    }
}
