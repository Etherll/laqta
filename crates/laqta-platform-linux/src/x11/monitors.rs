//! The X11 monitors port: the RandR monitors on the root window, and the one under the pointer.
//! X11 has no scale per monitor. GPUI draws every window at one scale, worked out when it starts, and places
//! windows in pixels divided by it. Each monitor is reported at that scale, its logical rect being its pixels
//! over it.

use std::sync::OnceLock;

use laqta_domain::{Monitor, MonitorId, PhysRect};
use laqta_ports::{BoxFuture, LogicalRect, MonitorLayout, Monitors, PortError};
use x11rb::connection::Connection;
use x11rb::protocol::randr::{ConnectionExt as _, MonitorInfo};
use x11rb::protocol::xproto::{ConnectionExt as _, Screen};
use x11rb::rust_connection::RustConnection;

use super::fail;

/// The RandR monitors, and the monitor holding the pointer.
#[derive(Debug)]
pub struct X11Monitors;

impl X11Monitors {
    /// Reads the scale at once: GPUI reads its own when the app starts, and keeps it.
    pub fn new() -> Self {
        if let Ok((conn, screen_num)) = x11rb::connect(None) {
            scale(&conn, &conn.setup().roots[screen_num]);
        }
        Self
    }
}

/// GPUI's one scale on X11, read once.
fn scale(conn: &RustConnection, screen: &Screen) -> f32 {
    static SCALE: OnceLock<f32> = OnceLock::new();
    *SCALE.get_or_init(|| {
        let dpi = || x11rb::resource_manager::new_from_default(conn).ok()?.get_value("Xft.dpi", "Xft.dpi").ok()?;
        let sizes = || match conn.randr_get_monitors(screen.root, true).ok().and_then(|c| c.reply().ok()) {
            Some(reply) => reply.monitors.iter().map(Size::of).collect(),
            None => Vec::new(),
        };
        gpui_scale(std::env::var("GPUI_X11_SCALE_FACTOR").ok().as_deref(), dpi, sizes)
    })
}

/// A monitor's size in pixels and in millimetres.
#[derive(Clone, Copy, Debug)]
struct Size {
    pixels: (u16, u16),
    millimetres: (u32, u32),
    primary: bool,
}

impl Size {
    fn of(m: &MonitorInfo) -> Size {
        Size { pixels: (m.width, m.height), millimetres: (m.width_in_millimeters, m.height_in_millimeters), primary: m.primary }
    }

    /// The scale GPUI guesses from the monitor's density: in twelfths, from 1 to 20. None without a size
    /// in millimetres.
    fn guess(&self) -> Option<f32> {
        let area = |(w, h): (f64, f64)| w * h;
        let millimetres = area((self.millimetres.0.into(), self.millimetres.1.into()));
        if millimetres == 0.0 {
            return None;
        }
        let per_mm = (area((self.pixels.0.into(), self.pixels.1.into())) / millimetres).sqrt();
        let scale = ((per_mm * 12.0 * 25.4 / 96.0).round() / 12.0).max(1.0);
        Some(if scale <= 20.0 { scale as f32 } else { 1.0 })
    }
}

/// The scale GPUI works out, asked in its order (`get_scale_factor` in gpui's X11 client): its own variable (a
/// number, or `randr` for the guess), `Xft.dpi`, then the guess from the primary monitor, else from the first one
/// that says how large it is.
fn gpui_scale(variable: Option<&str>, dpi: impl FnOnce() -> Option<f32>, monitors: impl FnOnce() -> Vec<Size>) -> f32 {
    let usable = |scale: &f32| scale.is_normal() && *scale > 0.0;
    let guessed = || {
        let monitors = monitors();
        let primary = monitors.iter().filter(|m| m.primary).find_map(Size::guess);
        primary.or_else(|| monitors.iter().find_map(Size::guess))
    };
    let variable = variable.unwrap_or_default();
    if variable.eq_ignore_ascii_case("randr") {
        return guessed().unwrap_or(1.0);
    }
    // GPUI does not start on a variable that is neither.
    let set = variable.parse().ok().filter(usable);
    set.or_else(|| dpi().map(|dpi| dpi / 96.0).filter(usable)).or_else(guessed).unwrap_or(1.0)
}

impl Monitors for X11Monitors {
    fn list(&self) -> Result<Vec<MonitorLayout>, PortError> {
        let (conn, screen_num) = x11rb::connect(None).map_err(fail)?;
        let monitors = randr_monitors(&conn, &conn.setup().roots[screen_num])?;
        Ok(monitors.into_iter().map(layout_of).collect())
    }

    fn in_use(&self) -> BoxFuture<'_, Result<MonitorId, PortError>> {
        Box::pin(blocking::unblock(pointer_monitor))
    }
}

/// The monitors RandR reports on the root window, named by their output name (the atom number when
/// a monitor has none). When RandR reports none, or fails to reply, the whole screen is one monitor.
/// A request that cannot be sent is an error.
pub(crate) fn randr_monitors(conn: &RustConnection, screen: &Screen) -> Result<Vec<Monitor>, PortError> {
    let scale = scale(conn, screen);
    let monitors = match conn.randr_get_monitors(screen.root, true).map_err(fail)?.reply() {
        Ok(r) if !r.monitors.is_empty() => r
            .monitors
            .iter()
            .map(|m| {
                let name = conn
                    .get_atom_name(m.name)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| String::from_utf8_lossy(&r.name).into_owned())
                    .unwrap_or_default();
                Monitor {
                    id: MonitorId(if name.is_empty() { format!("{}", m.name) } else { name.clone() }),
                    name,
                    rect: PhysRect { x: m.x.into(), y: m.y.into(), width: m.width.into(), height: m.height.into() },
                    scale,
                    primary: m.primary,
                }
            })
            .collect::<Vec<_>>(),
        _ => vec![Monitor {
            id: MonitorId("screen".into()),
            name: "screen".into(),
            rect: PhysRect { x: 0, y: 0, width: screen.width_in_pixels.into(), height: screen.height_in_pixels.into() },
            scale,
            primary: true,
        }],
    };
    for m in &monitors {
        tracing::debug!(target: "laqta::monitors", id = %m.id.0, rect = ?m.rect, scale, primary = m.primary, "x11 monitor");
    }
    Ok(monitors)
}

fn layout_of(monitor: Monitor) -> MonitorLayout {
    let (r, s) = (monitor.rect, monitor.scale);
    let logical = LogicalRect { x: r.x as f32 / s, y: r.y as f32 / s, width: r.width as f32 / s, height: r.height as f32 / s };
    MonitorLayout { monitor, logical, room: r }
}

/// The monitor holding the pointer. Unsupported when the pointer is on no monitor.
fn pointer_monitor() -> Result<MonitorId, PortError> {
    let (conn, screen_num) = x11rb::connect(None).map_err(fail)?;
    let screen = &conn.setup().roots[screen_num];
    let pointer = conn.query_pointer(screen.root).map_err(fail)?.reply().map_err(fail)?;
    let (px, py) = (i32::from(pointer.root_x), i32::from(pointer.root_y));
    randr_monitors(&conn, screen)?
        .into_iter()
        .find(|m| {
            let r = m.rect;
            px >= r.x && px < r.x + r.width as i32 && py >= r.y && py < r.y + r.height as i32
        })
        .map(|m| m.id)
        .ok_or_else(|| PortError::Unsupported("x11: the pointer is on no monitor".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DENSE: Size = Size { pixels: (3840, 2160), millimetres: (600, 340), primary: false };
    const PLAIN: Size = Size { pixels: (1920, 1080), millimetres: (510, 290), primary: true };
    const UNSIZED: Size = Size { millimetres: (0, 0), ..PLAIN };

    fn scale_of(variable: &str, dpi: Option<f32>, monitors: &[Size]) -> f32 {
        gpui_scale(Some(variable), || dpi, || monitors.to_vec())
    }

    #[test]
    fn the_scale_is_asked_in_gpuis_order() {
        assert_eq!(scale_of("2.5", Some(144.0), &[DENSE]), 2.5);
        assert_eq!(scale_of("", Some(144.0), &[DENSE]), 1.5);
        assert_eq!(gpui_scale(None, || Some(192.0), Vec::new), 2.0);
        assert_eq!(scale_of("randr", Some(192.0), &[PLAIN]), 1.0);
        assert_eq!(scale_of("", None, &[]), 1.0);
    }

    #[test]
    fn the_guess_takes_the_primary_monitor_then_the_first_with_a_size() {
        // 163 dots per inch: 1.6931 to the nearest twelfth.
        let dense = 20.0 / 12.0;
        assert_eq!(scale_of("", None, &[DENSE]), dense);
        assert_eq!(scale_of("", None, &[DENSE, PLAIN]), 1.0);
        assert_eq!(scale_of("", None, &[UNSIZED, DENSE]), dense);
    }

    #[test]
    fn a_monitor_is_placed_in_pixels_over_the_scale() {
        let rect = PhysRect { x: 1920, y: 0, width: 2560, height: 1440 };
        let monitor = Monitor { id: MonitorId("B".into()), name: "B".into(), rect, scale: 1.5, primary: false };
        let layout = layout_of(monitor);
        assert_eq!(layout.logical, LogicalRect { x: 1280.0, y: 0.0, width: 2560.0 / 1.5, height: 960.0 });
        assert_eq!(layout.room, rect);
    }
}
