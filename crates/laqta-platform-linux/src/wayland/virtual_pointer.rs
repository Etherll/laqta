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
use super::layout::{OutputLayout, to_logical};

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
        let outputs = capture_wayshot::layout().unwrap_or_default();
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
/// top left corner, and the layout's size. The physical point is mapped through the output it lies on (see
/// `to_logical`), so each output's own scale applies. `None` when there is no layout.
fn layout_point(x: i32, y: i32, outputs: &[OutputLayout]) -> Option<(u32, u32, u32, u32)> {
    let union = outputs.iter().map(|o| o.logical).reduce(PhysRect::union)?;
    if union.width == 0 || union.height == 0 {
        return None;
    }
    let (lx, ly) = to_logical(x, y, outputs)?;
    let local = |value: f64, origin: i32, extent: u32| (value - f64::from(origin)).round().clamp(0.0, f64::from(extent - 1)) as u32;
    Some((local(lx, union.x, union.width), local(ly, union.y, union.height), union.width, union.height))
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
    use wayland_client::protocol::wl_output::Transform;

    use super::super::layout::OutputLayout;
    use super::layout_point;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PhysRect {
        PhysRect { x, y, width, height }
    }

    fn output(logical: PhysRect, pixels: (u32, u32), transform: Transform) -> OutputLayout {
        OutputLayout {
            name: String::new(),
            description: String::new(),
            logical,
            pixels,
            scale: pixels.0 as f32 / logical.width as f32,
            transform,
        }
    }

    #[test]
    fn a_point_on_one_output_is_its_pixel() {
        let outputs = [output(rect(0, 0, 1920, 1080), (1920, 1080), Transform::Normal)];
        assert_eq!(layout_point(960, 540, &outputs), Some((960, 540, 1920, 1080)));
    }

    #[test]
    fn a_point_is_mapped_through_the_output_it_is_on() {
        // A 2x laptop panel left of a 1x monitor: the monitor's pixels start at 2880, its logical 1440.
        let outputs = [
            output(rect(0, 0, 1440, 900), (2880, 1800), Transform::Normal),
            output(rect(1440, 0, 1920, 1080), (1920, 1080), Transform::Normal),
        ];
        assert_eq!(layout_point(3000, 400, &outputs), Some((1560, 400, 3360, 1080)));
    }

    #[test]
    fn a_turned_output_keeps_its_scale() {
        // Portrait at 2x: the mode shows 2160x3840 for a logical 1080x1920.
        let outputs = [output(rect(0, 0, 1080, 1920), (2160, 3840), Transform::_90)];
        assert_eq!(layout_point(1000, 2000, &outputs), Some((500, 1000, 1080, 1920)));
    }

    #[test]
    fn the_point_is_measured_from_the_layouts_corner_and_kept_inside_it() {
        let outputs = [
            output(rect(-1920, 0, 1920, 1080), (1920, 1080), Transform::Normal),
            output(rect(0, 0, 1920, 1080), (1920, 1080), Transform::Normal),
        ];
        assert_eq!(layout_point(-1000, 100, &outputs), Some((920, 100, 3840, 1080)));
        assert_eq!(layout_point(5000, -50, &outputs), Some((3839, 0, 3840, 1080)));
    }

    #[test]
    fn no_outputs_is_no_point() {
        assert_eq!(layout_point(0, 0, &[]), None);
        assert_eq!(layout_point(0, 0, &[output(rect(0, 0, 0, 0), (0, 0), Transform::Normal)]), None);
    }
}
