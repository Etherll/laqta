//! The X11 monitors port: the RandR monitors on the root window, and the one under the pointer.
//! X11 has no scale of its own: each monitor is at scale 1.0 and its logical rect is its pixel rect.

use laqta_domain::{Monitor, MonitorId, PhysRect};
use laqta_ports::{BoxFuture, LogicalRect, MonitorLayout, Monitors, PortError};
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{ConnectionExt as _, Screen};
use x11rb::rust_connection::RustConnection;

use super::fail;

/// The scale of every X11 monitor.
pub(crate) const SCALE: f32 = 1.0;

/// The RandR monitors, and the monitor holding the pointer.
#[derive(Debug, Default)]
pub struct X11Monitors;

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
                    scale: SCALE,
                    primary: m.primary,
                }
            })
            .collect::<Vec<_>>(),
        _ => vec![Monitor {
            id: MonitorId("screen".into()),
            name: "screen".into(),
            rect: PhysRect { x: 0, y: 0, width: screen.width_in_pixels.into(), height: screen.height_in_pixels.into() },
            scale: SCALE,
            primary: true,
        }],
    };
    for m in &monitors {
        tracing::debug!(target: "laqta::monitors", id = %m.id.0, rect = ?m.rect, scale = SCALE, primary = m.primary, "x11 monitor");
    }
    Ok(monitors)
}

fn layout_of(monitor: Monitor) -> MonitorLayout {
    let r = monitor.rect;
    let logical = LogicalRect { x: r.x as f32, y: r.y as f32, width: r.width as f32, height: r.height as f32 };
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
