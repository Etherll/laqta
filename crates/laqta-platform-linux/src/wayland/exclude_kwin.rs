//! KDE Plasma: the recording windows left out of the video, through KWin's scripting API (Plasma 6.6
//! or later). A client cannot ask for this itself on Wayland.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use ashpd::zbus::Connection;
use laqta_ports::PortError;

use super::hover_kwin::{KWIN, fail, is_kde, script_dir, within, write_private};

/// How long the script stays loaded after the last call. A window is mapped some time after the
/// call made for it, so the script also waits for new windows.
const WATCH: Duration = Duration::from_secs(3);

/// Laqta's layer surfaces with the "utility" scope: the recording bar, its border and the countdown.
/// KWin keeps the property after the script is unloaded.
const SCRIPT: &str = r#"(function () {
  const exclude = (w) => {
    if (w.pid === @PID@ && w.utility && "excludeFromCapture" in w) w.excludeFromCapture = true;
  };
  workspace.windowList().forEach(exclude);
  workspace.windowAdded.connect(exclude);
})();
"#;

/// How long KWin may take to load the script. The UI thread waits `LOAD_WAIT` of it, so it knows
/// whether the window it opens is left out.
const LOAD_BUDGET: Duration = Duration::from_secs(2);
const LOAD_WAIT: Duration = Duration::from_millis(300);

/// The running watch.
#[derive(Clone, Copy)]
struct Watch {
    until: Instant,
    /// KWin has run the script.
    loaded: bool,
}

/// `None` when no watch runs.
static RUNNING: Mutex<Option<Watch>> = Mutex::new(None);

fn running() -> MutexGuard<'static, Option<Watch>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How long KWin may take to tell its version. The UI thread waits for it.
const VERSION_BUDGET: Duration = Duration::from_millis(300);

/// How long a failed probe counts as "no".
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// The first KWin with the property.
const SINCE: (u32, u32) = (6, 6);

/// Whether `exclude_from_capture` works here: KWin 6.6 or later, on Wayland. Nowhere else can a client
/// be left out of a capture: X11 and GNOME have no way, and the rules of Hyprland and niri paint a
/// black box in its place.
pub fn excludes_from_capture() -> bool {
    static KNOWN: OnceLock<bool> = OnceLock::new();
    // When a probe last failed: the windows of one recording do not each wait for KWin again.
    static FAILED: Mutex<Option<Instant>> = Mutex::new(None);
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    if std::env::var_os("WAYLAND_DISPLAY").is_none_or(|d| d.is_empty()) || !is_kde(desktop.as_deref()) {
        return false;
    }
    if let Some(known) = KNOWN.get() {
        return *known;
    }
    let mut failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
    if failed.is_some_and(|at| at.elapsed() < RETRY_AFTER) {
        return false;
    }
    match async_io::block_on(within(VERSION_BUDGET, support_information())) {
        Ok(text) => *KNOWN.get_or_init(|| version(&text).is_some_and(|v| v >= SINCE)),
        Err(e) => {
            tracing::info!("{e}");
            *failed = Some(Instant::now());
            false
        }
    }
}

async fn support_information() -> Result<String, PortError> {
    let conn = Connection::session().await.map_err(fail)?;
    let reply = conn.call_method(Some(KWIN), "/KWin", Some("org.kde.KWin"), "supportInformation", &()).await.map_err(fail)?;
    reply.body().deserialize().map_err(fail)
}

/// The major and minor number in KWin's "KWin version: 6.8.3" line.
fn version(text: &str) -> Option<(u32, u32)> {
    let line = text.lines().find_map(|line| line.trim().strip_prefix("KWin version:"))?;
    let mut numbers = line.trim().split('.').map(|n| n.parse().ok());
    Some((numbers.next()??, numbers.next()??))
}

/// Leaves the recording windows that are open, or open in the next moments, out of screen captures.
/// False where the compositor cannot do it or did not in time.
pub fn exclude_from_capture() -> bool {
    if !excludes_from_capture() {
        return false;
    }
    {
        let mut watch = running();
        let until = Instant::now() + WATCH;
        if let Some(watch) = watch.as_mut() {
            watch.until = until;
            return watch.loaded;
        }
        *watch = Some(Watch { until, loaded: false });
    }
    let (loaded, wait) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("laqta-exclude".into()).spawn(move || {
        // A watch that ended has cleared itself, and the next one may run already.
        if let Err(e) = async_io::block_on(keep_loaded(&loaded)) {
            tracing::warn!("the recording bar is not left out of the video: {e}");
            *running() = None;
        }
    });
    if spawned.is_err() {
        *running() = None;
        return false;
    }
    wait.recv_timeout(LOAD_WAIT).is_ok()
}

/// Loads the script, keeps it until the watch ends, and unloads it.
async fn keep_loaded(loaded: &mpsc::Sender<()>) -> Result<(), PortError> {
    // A name per watch: the next one may load before this one has unloaded.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let plugin = format!("laqta-exclude-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let path = script_dir().join(format!("{plugin}.js"));
    let conn = within(LOAD_BUDGET, async { Connection::session().await.map_err(fail) }).await?;
    // Left by a copy that was killed with the same process id.
    let _ = std::fs::remove_file(&path);
    write_private(&path, &SCRIPT.replace("@PID@", &std::process::id().to_string())).map_err(fail)?;
    let result = within(LOAD_BUDGET, run(&conn, &path, &plugin)).await;
    let _ = std::fs::remove_file(&path);
    if result.is_ok() {
        if let Some(watch) = running().as_mut() {
            watch.loaded = true;
        }
        let _ = loaded.send(());
        while let Some(end) = remaining() {
            async_io::Timer::at(end).await;
        }
    }
    let unload =
        async { conn.call_method(Some(KWIN), "/Scripting", Some("org.kde.kwin.Scripting"), "unloadScript", &plugin).await.map_err(fail) };
    let _ = within(LOAD_BUDGET, unload).await;
    result
}

/// The watch's end while it lies ahead; once past, the watch is over and the next call starts one.
fn remaining() -> Option<Instant> {
    let mut watch = running();
    *watch = watch.filter(|w| w.until > Instant::now());
    watch.map(|w| w.until)
}

async fn run(conn: &Connection, path: &std::path::Path, plugin: &str) -> Result<(), PortError> {
    let script = path.to_str().ok_or_else(|| fail("script path is not UTF-8"))?;
    let reply =
        conn.call_method(Some(KWIN), "/Scripting", Some("org.kde.kwin.Scripting"), "loadScript", &(script, plugin)).await.map_err(fail)?;
    let id: i32 = reply.body().deserialize().map_err(fail)?;
    conn.call_method(Some(KWIN), format!("/Scripting/Script{id}").as_str(), Some("org.kde.kwin.Script"), "run", &()).await.map_err(fail)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_read_from_the_support_information() {
        assert_eq!(version("KWin Support Information:\n\nVersion\n=======\nKWin version: 6.8.3\nQt Version: 6.11.0\n"), Some((6, 8)));
        assert_eq!(version("KWin version: 6.10.80"), Some((6, 10)));
        assert!(version("KWin version: 6.10.80") >= Some(SINCE) && version("KWin version: 6.5.5") < Some(SINCE));
        assert_eq!(version("KWin version: unknown"), None);
        assert_eq!(version(""), None);
    }
}
