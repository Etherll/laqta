//! sway tiles every toplevel window, and GPUI opens Laqta's pop-ups (pins, the actions toolbar, the
//! tray menu, and dialogs when no Laqta window has focus) as toplevels with no parent and no fixed
//! size, the two hints sway floats on. On sway,
//! Laqta adds a rule that floats this process's pop-ups. A rule, unlike a command run once a window
//! is open, applies before sway sizes the window, so the pop-up keeps its own size. Other
//! compositors are left to their own rules.

use swayipc::{Connection, Event, EventType, WorkspaceChange};

/// The app id prefix of the windows that are pop-ups, as `laqta-ui` sets it (`laqta-pin`, …).
const POPUP_PREFIX: &str = "laqta-";

/// Adds the rule when sway's IPC socket is set, and again after each reload of sway's config,
/// which drops rules added over IPC. The thread ends when sway closes the connection.
pub fn start() {
    if std::env::var_os("SWAYSOCK").is_none_or(|s| s.is_empty()) {
        return;
    }
    let spawned = std::thread::Builder::new().name("laqta-sway-float".into()).spawn(|| {
        if let Err(e) = follow(&rule(std::process::id())) {
            tracing::info!("sway pop-up rule: {e}");
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("cannot add the sway pop-up rule: {e}");
    }
}

fn follow(rule: &str) -> Result<(), swayipc::Error> {
    let mut commands = Connection::new()?;
    add(&mut commands, rule)?;
    for event in Connection::new()?.subscribe([EventType::Workspace])? {
        if let Event::Workspace(workspace) = event?
            && workspace.change == WorkspaceChange::Reload
        {
            add(&mut commands, rule)?;
        }
    }
    Ok(())
}

/// Runs `rule`, failing when sway refuses it as well as when the connection does.
fn add(commands: &mut Connection, rule: &str) -> Result<(), swayipc::Error> {
    commands.run_command(rule)?.into_iter().collect()
}

/// The rule for process `pid`. The pid keeps a rule left by an earlier run of Laqta from matching
/// anything else.
fn rule(pid: u32) -> String {
    format!(r#"for_window [app_id="^{POPUP_PREFIX}" pid={pid}] floating enable"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_floats_this_process_s_pop_ups_only() {
        assert_eq!(rule(42), r#"for_window [app_id="^laqta-" pid=42] floating enable"#);
    }
}
