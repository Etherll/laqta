//! Window tools on sway, through its IPC (ADR 019). Borderless sets the window's border to none and
//! puts back the border it had; the inspector reads the window from sway's tree. sway has no
//! always-on-top, so that toggle stays unsupported.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::{Mutex, PoisonError};

use laqta_ports::PortError;
use swayipc::{Connection, Node, NodeBorder, NodeType, ShellType};

fn fail(e: impl Display) -> PortError {
    PortError::Failed(format!("sway ipc: {e}"))
}

#[derive(Debug, Default)]
pub struct SwayWindowOps {
    /// The `border` arguments each borderless window had before, by container id.
    borders: Mutex<HashMap<i64, String>>,
}

impl SwayWindowOps {
    pub fn set_borderless(&self, con: i64, borderless: bool) -> Result<(), PortError> {
        let mut conn = Connection::new().map_err(fail)?;
        let mut borders = self.borders.lock().unwrap_or_else(PoisonError::into_inner);
        let style = if borderless {
            let tree = conn.get_tree().map_err(fail)?;
            let node = find(&tree, con)?;
            borders.entry(con).or_insert_with(|| border_args(node.border, node.current_border_width));
            "none".to_owned()
        } else {
            borders.remove(&con).unwrap_or_else(|| "normal".to_owned())
        };
        run(&mut conn, &format!("[con_id={con}] border {style}"))
    }

    pub fn inspect(&self, con: i64) -> Result<Vec<(String, String)>, PortError> {
        let tree = Connection::new().map_err(fail)?.get_tree().map_err(fail)?;
        Ok(rows(find(&tree, con)?))
    }
}

fn find(tree: &Node, con: i64) -> Result<&Node, PortError> {
    tree.find_as_ref(|n| n.id == con).ok_or_else(|| PortError::Failed("the window is gone".into()))
}

fn run(conn: &mut Connection, command: &str) -> Result<(), PortError> {
    conn.run_command(command).map_err(fail)?.into_iter().try_for_each(|outcome| outcome.map_err(fail))
}

/// The `border` command's arguments that give a window `border` at `width` pixels back.
fn border_args(border: NodeBorder, width: i32) -> String {
    match border {
        NodeBorder::Normal => format!("normal {width}"),
        NodeBorder::Pixel => format!("pixel {width}"),
        NodeBorder::Csd => "csd".to_owned(),
        _ => "none".to_owned(),
    }
}

/// The inspector's rows for a sway window. Geometry is in sway's logical pixels.
fn rows(node: &Node) -> Vec<(String, String)> {
    let r = node.rect;
    let props = node.window_properties.as_ref();
    let shell = match node.shell {
        Some(ShellType::XdgShell) => "xdg_shell",
        Some(ShellType::Xwayland) => "xwayland",
        _ => "unknown",
    };
    let fullscreen = match node.fullscreen_mode {
        Some(1) => "workspace",
        Some(2) => "global",
        _ => "no",
    };
    let mut rows = vec![("id".to_owned(), node.id.to_string())];
    match props {
        Some(p) => rows.push((
            "WM_CLASS".to_owned(),
            format!("{}, {}", p.instance.as_deref().unwrap_or_default(), p.class.as_deref().unwrap_or_default()),
        )),
        None => rows.push(("app_id".to_owned(), node.app_id.clone().unwrap_or_else(|| "none".to_owned()))),
    }
    rows.extend([
        ("title".to_owned(), node.name.clone().unwrap_or_default()),
        ("pid".to_owned(), node.pid.map_or_else(|| "none".to_owned(), |pid| pid.to_string())),
        ("geometry".to_owned(), format!("{}, {}, {}x{}", r.x, r.y, r.width, r.height)),
        ("shell".to_owned(), shell.to_owned()),
        ("floating".to_owned(), (node.node_type == NodeType::FloatingCon).to_string()),
        ("border".to_owned(), border_args(node.border, node.current_border_width)),
        ("fullscreen".to_owned(), fullscreen.to_owned()),
        ("sticky".to_owned(), node.sticky.to_string()),
    ]);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_border_goes_back_as_it_was() {
        assert_eq!(border_args(NodeBorder::Normal, 2), "normal 2");
        assert_eq!(border_args(NodeBorder::Pixel, 3), "pixel 3");
        assert_eq!(border_args(NodeBorder::Csd, 0), "csd");
        assert_eq!(border_args(NodeBorder::None, 0), "none");
    }
}
