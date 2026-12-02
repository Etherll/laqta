//! Laqta's application id for the desktop portals. A host (unsandboxed) app has no id the
//! portals can see, and KDE's GlobalShortcuts portal refuses a session without one ("An app id is
//! required"). So, before any other portal call, Laqta makes sure a desktop entry named after
//! its id exists and registers the id with `org.freedesktop.host.portal.Registry`. It also installs
//! the app icon into the user's hicolor theme under the same id, which the desktop entry, the
//! windows (their Wayland app id) and the tray all name.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ashpd::zbus::names::OwnedUniqueName;
use futures_lite::{StreamExt, future};

use crate::autostart::{cannot_start, exec_value, launcher, remove_if_exists, with_program, write_file, xdg_dir};

/// The reverse-DNS id: the desktop entry's file name and the id the portals key permissions on.
pub const APP_ID: &str = "io.github.etherll.Laqta";

/// The app icon, installed as `icons/hicolor/<size>/apps/<APP_ID>.png` (and `.svg` under
/// `scalable`).
const ICONS: [(&str, &[u8]); 7] = [
    ("16x16", include_bytes!("../../../assets/icon/laqta-16.png")),
    ("32x32", include_bytes!("../../../assets/icon/laqta-32.png")),
    ("64x64", include_bytes!("../../../assets/icon/laqta-64.png")),
    ("128x128", include_bytes!("../../../assets/icon/laqta-128.png")),
    ("256x256", include_bytes!("../../../assets/icon/laqta-256.png")),
    ("512x512", include_bytes!("../../../assets/icon/laqta-512.png")),
    ("scalable", include_bytes!("../../../assets/icon/laqta.svg")),
];

/// The directory the tray adds to its icon search path, so it finds the icon before the
/// desktop's icon cache knows about it.
pub fn icon_theme_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share").join("icons")
}

/// Writes each icon size that is missing or out of date. Returns whether it wrote any.
fn install_icons(data_home: &Path) -> bool {
    let mut wrote = false;
    for (size, bytes) in ICONS {
        let ext = if size == "scalable" { "svg" } else { "png" };
        let path = data_home.join("icons/hicolor").join(size).join("apps").join(format!("{APP_ID}.{ext}"));
        if std::fs::read(&path).is_ok_and(|old| old == bytes) {
            continue;
        }
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, bytes));
        match written {
            Ok(()) => wrote = true,
            Err(e) => tracing::warn!("icon {} not written: {e}", path.display()),
        }
    }
    wrote
}

/// Points an existing entry (written by an older version, or the shell integration) at the app
/// icon. Returns the new text, or `None` when it already names it.
fn with_icon(entry: &str) -> Option<String> {
    let line = format!("Icon={APP_ID}");
    if entry.lines().any(|l| l == line) {
        return None;
    }
    let mut out = String::with_capacity(entry.len() + line.len() + 1);
    let mut placed = false;
    for l in entry.lines().filter(|l| !l.starts_with("Icon=")) {
        out.push_str(l);
        out.push('\n');
        if !placed && l == "[Desktop Entry]" {
            out.push_str(&line);
            out.push('\n');
            placed = true;
        }
    }
    placed.then_some(out)
}

/// How long registration may take before startup carries on without it.
pub(crate) const BUDGET: Duration = Duration::from_secs(2);

/// The desktop entry for `APP_ID`. Hidden from menus: it only names the app for the portals.
/// The shell integration writes a full, visible entry to the same file when the user turns it on.
pub(crate) fn desktop_file_path(data_home: &Path) -> PathBuf {
    data_home.join("applications").join(format!("{APP_ID}.desktop"))
}

const MINIMAL_COMMENT: &str = "Comment=Screen capture, recording and upload";

fn minimal_entry(executable: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Laqta\n{MINIMAL_COMMENT}\nExec={}\nIcon={APP_ID}\nTerminal=false\nNoDisplay=true\nCategories=Graphics;Utility;\nStartupWMClass={APP_ID}\nX-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\n",
        exec_value(executable, "")
    )
}

/// Whether a package installed an entry for the id in one of `data_dirs` (`XDG_DATA_DIRS`, colon
/// separated). The user's hidden entry would shadow it, so none is written then. Some setups list
/// `data_home` there too; the entry in it is the user's, not a package's.
fn system_entry(data_home: &Path, data_dirs: &str) -> bool {
    let own = std::fs::canonicalize(desktop_file_path(data_home)).ok();
    data_dirs
        .split(':')
        .filter(|d| d.starts_with('/'))
        .map(|d| desktop_file_path(Path::new(d)))
        .any(|entry| entry.is_file() && (own.is_none() || std::fs::canonicalize(&entry).ok() != own))
}

/// Whether `entry` is the hidden one `minimal_entry` makes, whichever program it starts.
/// `entry` with the minimal entry's window class and KWin screenshot keys added where missing, or `None` when
/// it has both.
fn with_minimal_keys(entry: &str) -> Option<String> {
    let mut out = entry.to_owned();
    for (key, value) in [("StartupWMClass", APP_ID), ("X-KDE-DBUS-Restricted-Interfaces", "org.kde.KWin.ScreenShot2")] {
        if !entry.lines().any(|line| line.split_once('=').is_some_and(|(k, _)| k.trim() == key)) {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("{key}={value}\n"));
        }
    }
    (out != entry).then_some(out)
}

fn is_minimal(entry: &str) -> bool {
    let has = |line: &str| entry.lines().any(|l| l == line);
    has("NoDisplay=true") && has(MINIMAL_COMMENT) && !entry.contains("[Desktop Action ")
}

/// Writes the minimal entry unless an entry for the id is already there, in which case it only
/// makes sure the entry names the app icon and a program that exists. Returns whether it wrote
/// anything (the desktop's application cache then needs a refresh). Only an `installed` copy takes
/// over the entry the shell integration made, as that one also opens the user's files.
fn ensure_entry(data_home: &Path, executable: &Path, data_dirs: &str, installed: bool) -> bool {
    let path = desktop_file_path(data_home);
    if !path.is_file() && system_entry(data_home, data_dirs) {
        return false;
    }
    if let Ok(old) = std::fs::read_to_string(&path) {
        // Written before the package was installed: it would keep hiding the package's entry.
        if is_minimal(&old) && system_entry(data_home, data_dirs) {
            return remove_if_exists(&path).is_ok();
        }
        let iconed = with_icon(&old);
        // A minimal entry from an older build gains the keys added since.
        let keyed = is_minimal(&old).then(|| with_minimal_keys(iconed.as_deref().unwrap_or(&old))).flatten();
        let current = keyed.as_deref().or(iconed.as_deref()).unwrap_or(&old);
        let takes_over = installed || is_minimal(&old);
        let repaired = takes_over.then(|| with_program(current, executable, cannot_start)).flatten();
        let Some(new) = repaired.or(keyed).or(iconed) else { return false };
        return match write_file(&path, &new, 0o644) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("desktop entry {} not updated: {e}", path.display());
                false
            }
        };
    }
    match write_file(&path, &minimal_entry(executable), 0o644) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("desktop entry {} not written: {e}", path.display());
            false
        }
    }
}

/// Whether this copy is an installed release build, which owns the visible entry.
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Says whether this copy is an installed release build. Call before `register`.
pub fn set_installed(installed: bool) {
    INSTALLED.store(installed, Ordering::SeqCst);
}

/// Makes sure the desktop entry and the icons exist. Best effort.
pub(crate) fn ensure_installed(executable: &Path) {
    let data_home = xdg_dir("XDG_DATA_HOME", ".local/share");
    let icons = install_icons(&data_home);
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_owned());
    if ensure_entry(&data_home, &launcher(executable), &data_dirs, INSTALLED.load(Ordering::SeqCst)) | icons {
        // KDE looks entries up in its service cache; refresh it so the new one is found now.
        for tool in ["kbuildsycoca6", "kbuildsycoca5"] {
            if std::process::Command::new(tool).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok() {
                break;
            }
        }
    }
}

/// Makes sure the desktop entry exists and registers `APP_ID` with the portals. Best effort and
/// bounded: on failure the portals behave as before and the reason is logged.
pub fn register(executable: &Path) {
    ensure_installed(executable);
    let Ok(id) = ashpd::AppID::try_from(APP_ID) else {
        tracing::warn!("{APP_ID} is not a valid app id");
        return;
    };
    let before = portal_owner();
    let done = future::block_on(registered(ashpd::register_host_app(id.clone())));
    // The portal that has the id. One that replaces it before it is watched counts as a restart.
    let known = before.or_else(portal_owner);
    // A portal that restarts has forgotten the id, and would treat screenshots as another app's.
    let spawned = std::thread::Builder::new().name("laqta-portal-id".into()).spawn(move || {
        let watch = async {
            if !done {
                // The portal may not have seen a desktop entry that was just written.
                register_later(&REGISTER_AGAIN, async || registered(ashpd::register_host_app(id.clone())).await).await;
            }
            let connection = ashpd::zbus::Connection::session().await?;
            keep_registered(&connection, known, COMES_BACK_WITHIN, async || {
                registered(ashpd::register_host_app(id.clone())).await;
            })
            .await
        };
        if let Err(e) = async_io::block_on(watch) {
            tracing::warn!("a portal restart will not be noticed: {e}");
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("a portal restart will not be noticed: {e}");
    }
}

/// The waits before each new try at a first registration that failed.
const REGISTER_AGAIN: [Duration; 3] = [Duration::from_secs(3), Duration::from_secs(10), Duration::from_secs(30)];

/// Runs `register` after each wait until it succeeds.
pub(crate) async fn register_later(waits: &[Duration], register: impl AsyncFn() -> bool) {
    for wait in waits {
        async_io::Timer::after(*wait).await;
        if register().await {
            return;
        }
    }
}

const PORTAL: &str = "org.freedesktop.portal.Desktop";

/// The process that has the portal's name now, if that can be told soon.
fn portal_owner() -> Option<OwnedUniqueName> {
    let owner = async {
        let connection = ashpd::zbus::Connection::session().await.ok()?;
        owner_of(&ashpd::zbus::fdo::DBusProxy::new(&connection).await.ok()?).await
    };
    async_io::block_on(future::or(owner, async {
        async_io::Timer::after(BUDGET).await;
        None
    }))
}

async fn owner_of(bus: &ashpd::zbus::fdo::DBusProxy<'_>) -> Option<OwnedUniqueName> {
    bus.get_name_owner(ashpd::zbus::names::BusName::try_from(PORTAL).ok()?).await.ok()
}

/// How long a portal that went away gets to come back by itself. After that it is started by
/// registering, so that the first call it sees carries the id.
const COMES_BACK_WITHIN: Duration = Duration::from_millis(500);

/// A portal that lasted this long is not one that registering crashes.
const STABLE_AFTER: Duration = Duration::from_secs(60);

/// How often in a row a portal that does not last is registered with, before it is left alone.
const QUICK_RESTARTS: u32 = 5;

/// Runs `register` each time another process takes over the portal, until the bus goes away or the
/// portal keeps going down. `connection` is only watched through, never used to call the portal.
/// `known` is the process that has the id already; without one, it is the one there now.
/// `pause` is how long a portal gets to come back, doubled each time it does not last.
pub(crate) async fn keep_registered(
    connection: &ashpd::zbus::Connection,
    known: Option<OwnedUniqueName>,
    pause: Duration,
    register: impl AsyncFn(),
) -> ashpd::zbus::Result<()> {
    let bus = ashpd::zbus::fdo::DBusProxy::new(connection).await?;
    let mut changes = bus.receive_name_owner_changed_with_args(&[(0, PORTAL)]).await?;
    let owner = async || owner_of(&bus).await;
    // It may have been replaced before this subscribed.
    let mut unseen = known.is_some();
    let mut known = match known {
        None => owner().await,
        known => known,
    };
    let mut quick = 0;
    let mut last: Option<Instant> = None;
    while std::mem::take(&mut unseen) || changes.next().await.is_some() {
        if owner().await.is_none() {
            async_io::Timer::after(pause).await;
        }
        // The change that starting it here brings about is not another restart.
        let now = owner().await;
        if now.is_none() || now != known {
            quick = if last.is_some_and(|last| last.elapsed() < STABLE_AFTER) { quick + 1 } else { 0 };
            if quick > QUICK_RESTARTS {
                tracing::warn!("the desktop portal keeps going down; the app id is not registered again");
                return Ok(());
            }
            if quick > 0 {
                async_io::Timer::after(pause * (1 << quick)).await;
            }
            register().await;
            last = Some(Instant::now());
            known = owner().await;
        }
    }
    Ok(())
}

/// Registers `APP_ID` for `connection`, which must not have called a portal yet: the portal settles
/// a connection's id on its first call and keeps it. Returns whether it succeeded.
pub(crate) async fn register_on(connection: ashpd::zbus::Connection) -> bool {
    match ashpd::AppID::try_from(APP_ID) {
        Ok(id) => registered(ashpd::register_host_app_with_connection(connection, id)).await,
        Err(_) => false,
    }
}

/// Runs a registration within `BUDGET` and logs how it went. Returns whether it succeeded.
async fn registered(registration: impl Future<Output = ashpd::Result<()>>) -> bool {
    let result = future::or(async { Some(registration.await) }, async {
        async_io::Timer::after(BUDGET).await;
        None
    })
    .await;
    match &result {
        Some(Ok(())) => tracing::info!("registered with the portals as {APP_ID}"),
        Some(Err(e)) => tracing::warn!("portal app id registration failed: {e}"),
        None => tracing::warn!("portal app id registration timed out"),
    }
    matches!(result, Some(Ok(())))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_entry_is_named_after_the_id_and_kept_if_present() {
        let dir = std::env::temp_dir().join(format!("laqta-{}-app-id", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exe = Path::new("/opt/laqta/laqta");
        assert!(ensure_entry(&dir, exe, "", true));
        let path = desktop_file_path(&dir);
        assert!(path.ends_with("applications/io.github.etherll.Laqta.desktop"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("/opt/laqta/laqta") && text.contains("NoDisplay=true"), "{text}");
        assert!(text.contains("X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\n"), "{text}");
        assert!(!ensure_entry(&dir, exe, "", true), "an existing entry is left alone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn icons_are_installed_once_and_an_old_entry_gets_the_icon() {
        let dir = std::env::temp_dir().join(format!("laqta-{}-icons", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(install_icons(&dir));
        assert!(dir.join("icons/hicolor/scalable/apps/io.github.etherll.Laqta.svg").is_file());
        assert!(dir.join("icons/hicolor/16x16/apps/io.github.etherll.Laqta.png").is_file());
        assert!(!install_icons(&dir), "up-to-date icons are left alone");

        let old = "[Desktop Entry]\nType=Application\nName=Laqta\nIcon=camera-photo\nExec=laqta\n";
        let path = desktop_file_path(&dir);
        write_file(&path, old, 0o644).unwrap();
        assert!(ensure_entry(&dir, Path::new("/opt/laqta/laqta"), "", true));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "[Desktop Entry]\nIcon=io.github.etherll.Laqta\nType=Application\nName=Laqta\nExec=laqta\n");
        assert!(!ensure_entry(&dir, Path::new("/opt/laqta/laqta"), "", true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_minimal_entry_from_an_older_build_gains_the_new_keys() {
        let dir = std::env::temp_dir().join(format!("laqta-{}-old-minimal", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exe = Path::new("/bin/sh");
        let old = format!(
            "[Desktop Entry]\nType=Application\nName=Laqta\n{MINIMAL_COMMENT}\nExec=/bin/sh\nIcon={APP_ID}\nTerminal=false\nNoDisplay=true\n"
        );
        let path = desktop_file_path(&dir);
        write_file(&path, &old, 0o644).unwrap();
        assert!(ensure_entry(&dir, exe, "", false));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(&old), "{text}");
        assert!(text.contains(&format!("StartupWMClass={APP_ID}\n")), "{text}");
        assert!(text.contains("X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\n"), "{text}");
        assert!(!ensure_entry(&dir, exe, "", false), "once is enough");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The portals can't see an entry whose program is gone, so registration (and with it every
    /// shortcut) fails until the entry starts a program that exists.
    #[test]
    fn an_entry_whose_program_is_gone_starts_this_one() {
        let dir = std::env::temp_dir().join(format!("laqta-{}-stale-entry", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (gone, program) = (dir.join("old build").join("laqta"), dir.join("App $1").join("laqta"));
        write_file(&program, "", 0o755).unwrap();
        let path = desktop_file_path(&dir);
        let entry = |exe: &Path| {
            let (exec, quoted) = (exec_value(exe, " %F"), exec_value(exe, ""));
            format!("[Desktop Entry]\nName=Mine\nIcon={APP_ID}\nExec={exec}\n\n[Desktop Action upload]\nExec={quoted}\n")
        };
        let stale = entry(&gone).replace("Name=Mine\n", &format!("Name=Mine\nTryExec={}\n", gone.display()));
        write_file(&path, &stale, 0o644).unwrap();
        assert!(ensure_entry(&dir, &program, "", true));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), entry(&program));
        assert!(!ensure_entry(&dir, &program, "", true), "the repaired entry is kept");

        // An entry that works is kept, whichever Laqta it starts.
        let other = dir.join("other").join("laqta");
        write_file(&other, "", 0o755).unwrap();
        assert!(!ensure_entry(&dir, &other, "", true));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), entry(&program));

        // A copy that is not installed leaves the visible entry to the one that is, and takes over
        // the hidden one, which only names the app.
        write_file(&path, &stale, 0o644).unwrap();
        assert!(!ensure_entry(&dir, &program, "", false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stale);
        write_file(&path, &minimal_entry(&gone), 0o644).unwrap();
        assert!(ensure_entry(&dir, &program, "", false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), minimal_entry(&program));

        // Kept too: a bare command, which the desktop looks up on its own `PATH`.
        write_file(&path, &format!("[Desktop Entry]\nIcon={APP_ID}\nExec=laqta %F\n"), 0o644).unwrap();
        assert!(!ensure_entry(&dir, &program, "", true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_packaged_entry_is_not_shadowed() {
        let dir = std::env::temp_dir().join(format!("laqta-{}-system-entry", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (home, system) = (dir.join("home"), dir.join("usr-share"));
        write_file(&desktop_file_path(&system), "[Desktop Entry]\nName=Laqta\n", 0o644).unwrap();
        let dirs = format!("/nowhere:{}", system.display());
        assert!(!ensure_entry(&home, Path::new("/usr/bin/laqta"), &dirs, true));
        assert!(!desktop_file_path(&home).exists(), "no hidden user entry over the packaged one");
        assert!(ensure_entry(&home, Path::new("/usr/bin/laqta"), "/nowhere", true));

        // A package installed later is not hidden by the entry written before it.
        assert!(ensure_entry(&home, Path::new("/usr/bin/laqta"), &dirs, true));
        assert!(!desktop_file_path(&home).exists());
        // A search path that lists the user's own folder is not a package.
        assert!(ensure_entry(&home, Path::new("/usr/bin/laqta"), &home.display().to_string(), true));
        assert!(!ensure_entry(&home, Path::new("/usr/bin/laqta"), &format!("{}/", home.display()), true));
        assert!(desktop_file_path(&home).exists(), "Laqta's own entry is kept");
        assert!(ensure_entry(&home, Path::new("/usr/bin/laqta"), &dirs, true));
        // The shell integration's own visible entry stays.
        let visible = format!("[Desktop Entry]\nIcon={APP_ID}\nExec=laqta\n\n[Desktop Action upload]\nExec=laqta\n");
        write_file(&desktop_file_path(&home), &visible, 0o644).unwrap();
        assert!(!ensure_entry(&home, Path::new("/usr/bin/laqta"), &dirs, true));
        assert!(desktop_file_path(&home).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_id_is_a_valid_portal_app_id() {
        assert!(ashpd::AppID::try_from(APP_ID).is_ok());
    }
}
