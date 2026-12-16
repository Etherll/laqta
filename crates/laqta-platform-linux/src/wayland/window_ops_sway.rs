//! Window tools on sway, through its IPC (ADR 019). Borderless sets the window's border to none and
//! puts back the border it had; the inspector reads the window from sway's tree. sway has no
//! always-on-top, so that toggle stays unsupported.

use std::fmt::Display;

use laqta_ports::PortError;
use swayipc::{Connection, Node, NodeBorder, NodeType, ShellType};

fn fail(e: impl Display) -> PortError {
    PortError::Failed(format!("sway ipc: {e}"))
}

/// The border a borderless window had is kept on the window itself, as a mark sway does not draw
/// (it starts with `_`), so it outlives Laqta: a restarted Laqta still puts it back.
#[derive(Debug, Default)]
pub struct SwayWindowOps;

impl SwayWindowOps {
    pub fn set_borderless(&self, con: i64, borderless: bool) -> Result<(), PortError> {
        let mut conn = Connection::new().map_err(fail)?;
        let tree = conn.get_tree().map_err(fail)?;
        let node = find(&tree, con)?;
        let saved = node.marks.iter().find_map(|mark| saved_border(mark, con).map(|style| (mark, style)));
        if borderless {
            // A window with a border keeps it in the mark, replacing one left from before the user gave it
            // a border again. One already without a border keeps the mark it has, or records none.
            let style = border_args(node.border, node.current_border_width);
            if node.border != NodeBorder::None || saved.is_none() {
                if let Some((old, _)) = saved.as_ref().filter(|(_, kept)| *kept != style) {
                    run(&mut conn, &format!("[con_id={con}] unmark {old}"))?;
                }
                run(&mut conn, &format!("[con_id={con}] mark --add {}", border_mark(con, &style)))?;
            }
            return run(&mut conn, &format!("[con_id={con}] border none"));
        }
        let Some((mark, style)) = saved else {
            // Not made borderless by Laqta: give it the border sway gives a new window.
            let style = default_border(&conn.get_config().map_err(fail)?.config, node.node_type == NodeType::FloatingCon);
            return run(&mut conn, &format!("[con_id={con}] border {style}"));
        };
        run(&mut conn, &format!("[con_id={con}] border {style}"))?;
        // Kept until sway took the border, so a failed restore can be tried again.
        run(&mut conn, &format!("[con_id={con}] unmark {mark}"))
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

/// The mark that keeps window `con`'s border `style` (`border` arguments).
fn border_mark(con: i64, style: &str) -> String {
    format!("_laqta_border_{con}_{}", style.replace(' ', "_"))
}

/// The border `style` that `mark` keeps for window `con`, if it is one of `border_mark`'s.
fn saved_border(mark: &str, con: i64) -> Option<String> {
    let style = mark.strip_prefix("_laqta_border_")?.strip_prefix(&con.to_string())?.strip_prefix('_')?;
    Some(style.replace('_', " "))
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

/// The border sway gives a new window, as `border` arguments: the main config file's last
/// `default_border` (`default_floating_border` for a floating window, or the old names `new_window`
/// and `new_float`), else `normal`, sway's own default. A file the config includes is not read.
fn default_border(config: &str, floating: bool) -> String {
    let keys: [&str; 2] = if floating { ["default_floating_border", "new_float"] } else { ["default_border", "new_window"] };
    config
        .lines()
        .rev()
        .find_map(|line| {
            let mut words = line.split_whitespace();
            let key = words.next()?;
            let args = words.collect::<Vec<_>>().join(" ");
            (keys.contains(&key) && !args.is_empty()).then_some(args)
        })
        .unwrap_or_else(|| "normal".to_owned())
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

    #[test]
    fn a_mark_keeps_the_border_for_its_own_window_only() {
        let mark = border_mark(12, "pixel 3");
        assert_eq!(mark, "_laqta_border_12_pixel_3");
        assert_eq!(saved_border(&mark, 12).as_deref(), Some("pixel 3"));
        assert_eq!(saved_border(&border_mark(12, "none"), 12).as_deref(), Some("none"));
        assert_eq!(saved_border(&mark, 1), None);
        assert_eq!(saved_border(&mark, 123), None);
        assert_eq!(saved_border("user mark", 12), None);
    }

    #[test]
    fn a_window_with_no_remembered_border_gets_the_configured_default() {
        let config = "set $mod Mod4\ndefault_border pixel 3\n# default_border none\ndefault_floating_border none\n";
        assert_eq!(default_border(config, false), "pixel 3");
        assert_eq!(default_border(config, true), "none");
        assert_eq!(default_border("new_window pixel 1\n", false), "pixel 1");
        assert_eq!(default_border("bindsym $mod+b border toggle\n", false), "normal");
    }
}
