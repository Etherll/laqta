//! The Wayland monitors port: the outputs as the compositor lays them out, and the output in use.
//! The layout is read through wayshot from the wl_output globals; sway and KWin say which output is in use.

use laqta_domain::MonitorId;
use laqta_ports::{BoxFuture, LogicalRect, MonitorLayout, Monitors, PortError};

use super::capture_wayshot;
use super::hover_kwin;
use super::layout::{OutputLayout, placed};

/// The outputs the compositor lays out, and the one in use.
#[derive(Debug, Default)]
pub struct WaylandMonitors;

impl Monitors for WaylandMonitors {
    fn list(&self) -> Result<Vec<MonitorLayout>, PortError> {
        read()
    }

    fn in_use(&self) -> BoxFuture<'_, Result<MonitorId, PortError>> {
        Box::pin(in_use())
    }
}

/// Every output, read fresh. The stream check reads the same list.
pub(crate) fn read() -> Result<Vec<MonitorLayout>, PortError> {
    Ok(monitor_layouts(&capture_wayshot::layout()?))
}

/// Each output as a monitor, its pixel rect at its own scale. `room` is its logical area at the largest scale
/// from the same origin, and `logical` is where the desktop places the output (see layout::placed).
fn monitor_layouts(outputs: &[OutputLayout]) -> Vec<MonitorLayout> {
    outputs
        .iter()
        .zip(placed(outputs))
        .map(|(o, (monitor, room))| {
            tracing::debug!(target: "laqta::monitors", id = %monitor.id.0, rect = ?monitor.rect, room = ?room, scale = monitor.scale, primary = monitor.primary, "monitor listed");
            let l = o.logical;
            MonitorLayout {
                logical: LogicalRect { x: l.x as f32, y: l.y as f32, width: l.width as f32, height: l.height as f32 },
                room,
                monitor,
            }
        })
        .collect()
}

/// The output in use: sway's focused output where sway runs, else KWin's active output on Plasma.
/// Unsupported where neither can say.
async fn in_use() -> Result<MonitorId, PortError> {
    if std::env::var_os("SWAYSOCK").is_some_and(|s| !s.is_empty()) {
        return blocking::unblock(sway_focused).await;
    }
    if hover_kwin::is_kde(std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref()) {
        return kwin_active().await;
    }
    Err(PortError::Unsupported("no sway or KWin to name the output in use".into()))
}

fn sway_focused() -> Result<MonitorId, PortError> {
    let mut conn = swayipc::Connection::new().map_err(sway_fail)?;
    let outputs = conn.get_outputs().map_err(sway_fail)?;
    outputs
        .into_iter()
        .find(|o| o.focused)
        .map(|o| MonitorId(o.name))
        .ok_or_else(|| PortError::Unsupported("sway: no output is focused".into()))
}

fn sway_fail(e: impl std::fmt::Display) -> PortError {
    PortError::Failed(format!("sway ipc: {e}"))
}

/// KWin's activeOutputName. An empty name, or a KWin without the method, says nothing: Unsupported.
async fn kwin_active() -> Result<MonitorId, PortError> {
    use ashpd::zbus::{Connection, Error};
    let conn = Connection::session().await.map_err(hover_kwin::fail)?;
    let reply = conn.call_method(Some(hover_kwin::KWIN), "/KWin", Some(hover_kwin::KWIN), "activeOutputName", &()).await;
    let name: String = match reply {
        Ok(message) => message.body().deserialize().map_err(hover_kwin::fail)?,
        Err(Error::MethodError(name, _, _)) if name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod" => {
            return Err(PortError::Unsupported("KWin has no activeOutputName".into()));
        }
        Err(e) => return Err(hover_kwin::fail(e)),
    };
    if name.is_empty() {
        return Err(PortError::Unsupported("KWin names no active output".into()));
    }
    Ok(MonitorId(name))
}

#[cfg(test)]
mod tests {
    use laqta_domain::PhysRect;
    use laqta_ports::fallback_monitor;
    use wayland_client::protocol::wl_output::Transform;

    use super::*;

    fn output(name: &str, x: i32, y: i32) -> OutputLayout {
        OutputLayout {
            name: name.into(),
            description: String::new(),
            logical: PhysRect { x, y, width: 1920, height: 1080 },
            pixels: (1920, 1080),
            scale: 1.0,
            transform: Transform::Normal,
        }
    }

    fn primary_ids(outputs: &[OutputLayout]) -> Vec<String> {
        monitor_layouts(outputs).into_iter().filter(|l| l.monitor.primary).map(|l| l.monitor.id.0).collect()
    }

    #[test]
    fn the_output_at_the_origin_is_the_primary_one_in_any_order() {
        let (main, right) = (output("main", 0, 0), output("right", 1920, 0));
        assert_eq!(primary_ids(&[right.clone(), main.clone()]), ["main"]);
        assert_eq!(primary_ids(&[main, right]), ["main"]);
    }

    #[test]
    fn no_output_at_the_origin_means_no_primary() {
        let outputs = [output("above", 0, -1080), output("right", 1920, 0)];
        assert!(primary_ids(&outputs).is_empty());
        let layouts = monitor_layouts(&outputs);
        let picked = fallback_monitor(layouts.iter().map(|l| &l.monitor)).map(|m| m.id.0.as_str());
        assert_eq!(picked, Some("above"));
    }
}
