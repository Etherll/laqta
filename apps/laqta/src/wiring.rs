//! Builds the ports for this platform and session, loads settings and history, starts every entry
//! point, and runs the UI loop (ARCHITECTURE §2.5).

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use laqta_app::{App, Dispatched, Ports, UploadSource};
use laqta_domain::action::ActionCategory;
use laqta_domain::settings::{Adjustment, AutoCaptureOptions, SETTINGS_VERSION};
use laqta_domain::{Action, KeyChord, Settings, WorkflowId};
use laqta_library::{History, SettingsStore};
use laqta_ports::{
    ActionCallback, Clipboard, Clock, HotkeyCallback, HotkeyRegistrar, HoverSource, PortError, ScreenSource, Shell, Spawner, Tray, TrayMenu,
};
use laqta_ui::presenters::monitor_placement::DisplayKey;
use laqta_ui::{UiHandle, UiServices};

use crate::spawner::{AppSpawner, SystemClock};
use crate::stubs;

struct Platform {
    screen: Arc<dyn ScreenSource>,
    monitors: Arc<dyn laqta_ports::Monitors>,
    clipboard: Arc<dyn Clipboard>,
    shell: Arc<dyn Shell>,
    hover: Arc<dyn HoverSource>,
    hotkeys: Arc<dyn HotkeyRegistrar>,
    tray: Arc<dyn Tray>,
    secrets: Arc<dyn laqta_ports::SecretStore>,
    stream: Arc<dyn laqta_ports::ScreenStream>,
    window_ops: Arc<dyn laqta_ports::WindowOps>,
    autostart: Arc<dyn laqta_ports::Autostart>,
    integration: Arc<dyn laqta_ports::ShellIntegration>,
    input: Arc<dyn laqta_ports::InputSynth>,
    /// The OS OCR engine, where there is one (Windows).
    os_ocr: Option<Arc<dyn laqta_ports::Ocr>>,
    highlighter: Arc<dyn laqta_ports::PointerHighlighter>,
    native_recorder: Option<Arc<dyn laqta_ports::Media>>,
}

/// Where the Wayland ScreenCast restore token is kept, so the portal asks for permission once,
/// not on every launch (ADR 019).
#[cfg(target_os = "linux")]
fn screencast_token_path(data: &std::path::Path) -> std::path::PathBuf {
    data.join("screencast-token")
}

#[cfg(target_os = "linux")]
fn platform(data: &std::path::Path) -> Result<Platform, String> {
    use laqta_platform_linux::Session;
    let session = Session::detect().ok_or("no display: neither WAYLAND_DISPLAY nor DISPLAY is set")?;
    tracing::info!("session: {session:?}");
    // The portals need an app id before the first portal call (KDE's shortcuts refuse a session
    // without one).
    if session == Session::Wayland
        && let Ok(exe) = std::env::current_exe()
    {
        laqta_platform_linux::app_id::register(&exe);
    }
    let path = screencast_token_path(data);
    let token = std::fs::read_to_string(&path).ok().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
    let save: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |t: String| {
        if let Err(e) = write_private(&path, &t) {
            tracing::warn!("screencast token not saved: {e}");
        }
    });
    let p = laqta_platform_linux::ports_with_token(session, token, save);
    Ok(Platform {
        screen: p.screen,
        monitors: p.monitors,
        clipboard: p.clipboard,
        shell: p.shell,
        hover: p.hover,
        hotkeys: p.hotkeys,
        tray: p.tray,
        secrets: p.secrets,
        stream: p.stream,
        window_ops: p.window_ops,
        autostart: p.autostart,
        integration: p.integration,
        input: p.input,
        os_ocr: None,
        highlighter: p.highlighter,
        native_recorder: None,
    })
}

/// Writes a file only this user can read (the token grants screen access without asking).
#[cfg(target_os = "linux")]
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    file.write_all(text.as_bytes())?;
    std::fs::rename(&tmp, path)
}

#[cfg(windows)]
fn platform(_data: &std::path::Path) -> Result<Platform, String> {
    laqta_platform_windows::set_dpi_awareness();
    let p = laqta_platform_windows::ports();
    Ok(Platform {
        screen: p.screen,
        monitors: p.monitors,
        clipboard: p.clipboard,
        shell: p.shell,
        hover: p.hover,
        hotkeys: p.hotkeys,
        tray: p.tray,
        secrets: p.secrets,
        stream: p.stream,
        window_ops: p.window_ops,
        autostart: p.autostart,
        integration: p.integration,
        input: p.input,
        os_ocr: Some(p.ocr),
        highlighter: p.highlighter,
        native_recorder: Some(p.native_recorder),
    })
}

#[cfg(target_os = "macos")]
fn platform(_data: &std::path::Path) -> Result<Platform, String> {
    let p = laqta_platform_macos::ports();
    Ok(Platform {
        screen: p.screen,
        monitors: p.monitors,
        clipboard: p.clipboard,
        shell: p.shell,
        hover: p.hover,
        hotkeys: p.hotkeys,
        tray: p.tray,
        secrets: p.secrets,
        stream: p.stream,
        window_ops: p.window_ops,
        autostart: p.autostart,
        integration: p.integration,
        input: p.input,
        os_ocr: Some(p.ocr),
        highlighter: p.highlighter,
        native_recorder: None,
    })
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn platform(_data: &std::path::Path) -> Result<Platform, String> {
    Err("this platform is not supported (ADR 001)".into())
}

/// The name of the OS's own OCR engine, on the platforms that have one.
fn system_ocr_name() -> Option<&'static str> {
    if cfg!(windows) {
        Some("Windows OCR")
    } else if cfg!(target_os = "macos") {
        Some("macOS text recognition")
    } else {
        None
    }
}

/// Whether the stored analyzer key may be sent to `requested`: only to the saved analyzer address,
/// so an address typed in settings never receives it. Surrounding spaces and trailing slashes do
/// not count.
fn stored_key_allowed(requested: &str, saved: &str) -> bool {
    let saved = saved.trim().trim_end_matches('/');
    !saved.is_empty() && requested.trim().trim_end_matches('/') == saved
}

/// First-run settings, with the hotkeys this OS can type.
fn default_settings() -> Settings {
    use laqta_domain::record::Os;
    let os = if cfg!(windows) {
        Os::Windows
    } else if cfg!(target_os = "macos") {
        Os::MacOs
    } else {
        Os::Linux
    };
    Settings::default_for_os(pictures_dir(), os)
}

fn pictures_dir() -> std::path::PathBuf {
    dirs::picture_dir().or_else(|| dirs::home_dir().map(|h| h.join("Pictures"))).unwrap_or_else(|| "Pictures".into())
}

/// Where an installed copy keeps its data. A portable or sandboxed copy keeps it elsewhere.
fn default_data_dir() -> std::path::PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| ".".into()).join("Laqta")
}

/// Marks that the first run of this data folder has turned on starting at sign-in (or chose not to).
const AUTOSTART_MARKER: &str = "autostart-default";
/// The marker's contents while a failed attempt waits for the next start.
const AUTOSTART_RETRY: &[u8] = b"retry";

/// Laqta starts at sign-in by default: the first run of a new install turns it on, once. Later runs
/// leave it as the user set it in Settings. Only an `eligible` copy (installed, release build) takes
/// part, so a portable copy or a debug build sharing the default folder can't use up its turn. An
/// existing profile is left alone. An attempt that fails is tried again at the next start, and so is
/// one this copy can't make at all (a macOS binary outside an app bundle): the app installed later
/// in the same folder then turns it on.
fn autostart_first_run(
    autostart: &dyn laqta_ports::Autostart,
    data: &std::path::Path,
    eligible: bool,
    new_profile: bool,
    exe: &std::path::Path,
) {
    if !eligible {
        return;
    }
    let marker = data.join(AUTOSTART_MARKER);
    let retry = match std::fs::read(&marker) {
        Ok(contents) if contents == AUTOSTART_RETRY => true,
        Ok(_) => return,
        Err(_) => false,
    };
    let done = if !new_profile && !retry {
        true
    } else {
        let turned_on = autostart.is_enabled().and_then(|on| {
            if on {
                return Ok(());
            }
            autostart.set_enabled(true, exe)?;
            tracing::info!("Laqta will start at sign-in (turn it off in Settings)");
            Ok(())
        });
        match turned_on {
            Ok(()) => true,
            Err(PortError::Unsupported(why)) => {
                tracing::debug!("this copy can't start at sign-in: {why}");
                false
            }
            Err(error) => {
                tracing::warn!(%error, "could not turn on starting at sign-in; trying again at the next start");
                false
            }
        }
    };
    let contents: &[u8] = if done { b"" } else { AUTOSTART_RETRY };
    if let Err(error) = std::fs::create_dir_all(data).and_then(|()| std::fs::write(&marker, contents)) {
        tracing::warn!(%error, "could not record the sign-in default");
    }
}

/// The sign-in entry as the settings window sees it: a change made there is the user's own, so the
/// first-run default is done and never tried again.
struct UserAutostart {
    inner: Arc<dyn laqta_ports::Autostart>,
    marker: std::path::PathBuf,
}

impl UserAutostart {
    fn settled(&self, result: Result<(), laqta_ports::PortError>) -> Result<(), laqta_ports::PortError> {
        if result.is_ok()
            && let Err(error) = std::fs::write(&self.marker, b"")
        {
            tracing::warn!(%error, "could not record the sign-in choice");
        }
        result
    }
}

impl laqta_ports::Autostart for UserAutostart {
    fn is_enabled(&self) -> Result<bool, laqta_ports::PortError> {
        self.inner.is_enabled()
    }
    fn set_enabled(&self, enabled: bool, executable: &std::path::Path) -> Result<(), laqta_ports::PortError> {
        self.settled(self.inner.set_enabled(enabled, executable))
    }
    fn set_enabled_elevated(&self, enabled: bool, elevated: bool, executable: &std::path::Path) -> Result<(), laqta_ports::PortError> {
        self.settled(self.inner.set_enabled_elevated(enabled, elevated, executable))
    }
    fn migrate(&self, executable: &std::path::Path) -> Result<(), laqta_ports::PortError> {
        self.inner.migrate(executable)
    }
}

/// The file this copy is kept as: the executable, or the AppImage that holds it. An AppImage's mount
/// is read-only and changes on every run, so portable data goes beside the image.
fn own_file() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    #[cfg(target_os = "linux")]
    if let Some(image) = laqta_platform_linux::appimage(&exe) {
        return Some(image);
    }
    Some(exe)
}

/// `-sandbox`: a fresh temporary folder, removed on exit. `-portable`: `LaqtaData` next to the
/// binary, as the `portable` marker file or a "portable" executable name does.
pub(crate) fn data_dir(args: &crate::cli::Args) -> std::path::PathBuf {
    let exe = own_file();
    if args.sandbox {
        return std::env::temp_dir().join(format!("laqta-sandbox-{}", std::process::id()));
    }
    let default = default_data_dir();
    let chosen = own_data_dir(exe.as_deref(), args.portable, &default);
    if chosen != default && !writable(&chosen) {
        // A portable copy on read-only media, or in a folder this account can't write.
        eprintln!("laqta: cannot write {}; keeping data in {}", chosen.display(), default.display());
        return default;
    }
    chosen
}

/// Where the copy kept as `file` has its data, if it can be written there.
fn own_data_dir(file: Option<&std::path::Path>, portable: bool, default: &std::path::Path) -> std::path::PathBuf {
    let chosen = match file.and_then(portable_dir) {
        Some(dir) if portable => dir,
        _ => laqta_library::data_dir(file, default.to_owned()),
    };
    // Up to 0.3.0 a portable AppImage kept its data in the default folder: it goes on with that
    // profile until there is a `LaqtaData` beside it.
    let image = file.and_then(|file| file.extension()).is_some_and(|e| e.eq_ignore_ascii_case("appimage"));
    let has_profile = || ["settings.json", "history.db"].iter().any(|name| default.join(name).exists());
    if cfg!(target_os = "linux") && image && !chosen.exists() && has_profile() { default.to_owned() } else { chosen }
}

/// Where a portable copy kept as `file` has its data.
fn portable_dir(file: &std::path::Path) -> Option<std::path::PathBuf> {
    Some(file.parent()?.join("LaqtaData"))
}

/// True for an installed copy: not `-sandbox`, `-portable` or a portable build. Decided from the
/// copy itself, since a portable copy on read-only media keeps its data in the default folder too.
fn installed_copy(args: &crate::cli::Args, exe: &std::path::Path) -> bool {
    installed_with(args, exe, &default_data_dir())
}

fn installed_with(args: &crate::cli::Args, exe: &std::path::Path, default: &std::path::Path) -> bool {
    !args.sandbox && !args.portable && laqta_library::data_dir(Some(exe), default.to_owned()) == default
}

/// Hands a GPUI window's native handle to the Windows or macOS adapter (the Linux one finds its
/// windows by process). A platform answers false
/// to a call it does not need.
fn native_window(window: &gpui::Window, what: laqta_ui::NativeWindow) -> bool {
    #[cfg(windows)]
    {
        use laqta_ui::NativeWindow;
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            let hwnd = win32.hwnd.get();
            match what {
                NativeWindow::PlainPopup => laqta_platform_windows::plain_popup(hwnd),
                NativeWindow::BringToFront => laqta_platform_windows::bring_to_front(hwnd),
                NativeWindow::HideForCapture => laqta_platform_windows::hide_for_capture(hwnd),
                NativeWindow::CoverScreen => return false,
                NativeWindow::RememberForeground => laqta_platform_windows::remember_foreground(),
                NativeWindow::RestoreForeground => laqta_platform_windows::restore_foreground(),
                // False before Windows 10 2004 and in a Remote Desktop session.
                NativeWindow::ExcludeFromCapture => return laqta_platform_windows::exclude_from_capture(hwnd),
            }
            return true;
        }
    }
    #[cfg(target_os = "macos")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if what == laqta_ui::NativeWindow::CoverScreen
            && let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::AppKit(appkit) = handle.as_raw()
        {
            return laqta_platform_macos::cover_screen(appkit.ns_view);
        }
    }
    // The stream's filter does it.
    #[cfg(target_os = "macos")]
    if what == laqta_ui::NativeWindow::ExcludeFromCapture {
        return true;
    }
    #[cfg(target_os = "linux")]
    if what == laqta_ui::NativeWindow::ExcludeFromCapture {
        return laqta_platform_linux::exclude_from_capture();
    }
    let _ = (window, what);
    false
}

/// Whether a recording leaves the recording windows out on this system.
fn excludes_from_capture() -> bool {
    #[cfg(windows)]
    {
        laqta_platform_windows::excludes_from_capture()
    }
    #[cfg(target_os = "linux")]
    {
        laqta_platform_linux::excludes_from_capture()
    }
    // The stream's filter leaves every window of this process out.
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// The key GPUI gives the display of this monitor, so a window can be opened on the monitor a port names.
/// Only here are both sides known. The recipes are GPUI's own; a GPUI upgrade that changes one fails the
/// tests below or logs "no display matches a monitor".
fn display_key(id: &laqta_domain::MonitorId) -> Option<DisplayKey> {
    #[cfg(target_os = "linux")]
    {
        // GPUI has one display for a whole X11 desktop, so there a key would tell nothing apart.
        (laqta_platform_linux::Session::detect() == Some(laqta_platform_linux::Session::Wayland)).then(|| wayland_key(id))
    }
    #[cfg(windows)]
    {
        Some(windows_key(id))
    }
    #[cfg(target_os = "macos")]
    {
        mac_key(id)
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = id;
        None
    }
}

/// A Wayland output: the UUID made from its name (GPUI's `WaylandDisplay::uuid`).
#[cfg(any(target_os = "linux", test))]
fn wayland_key(id: &laqta_domain::MonitorId) -> DisplayKey {
    DisplayKey::Uuid(uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, id.0.as_bytes()).as_u128())
}

/// A Windows monitor: the UUID made from its device name as `MONITORINFOEXW` holds it, 32 UTF-16
/// units with zeros at the end, each high byte first (GPUI's `generate_uuid`).
#[cfg(any(windows, test))]
fn windows_key(id: &laqta_domain::MonitorId) -> DisplayKey {
    let device: Vec<u8> = id.0.encode_utf16().chain(std::iter::repeat(0)).take(32).flat_map(u16::to_be_bytes).collect();
    DisplayKey::Uuid(uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, &device).as_u128())
}

/// A macOS display: its Core Graphics ID, which is the monitor's ID as text.
#[cfg(any(target_os = "macos", test))]
fn mac_key(id: &laqta_domain::MonitorId) -> Option<DisplayKey> {
    id.0.parse().ok().map(DisplayKey::Id)
}

/// The privacy permissions the onboarding window lists, where the platform has them (macOS).
/// Opens the app bundle again once this copy has quit (the shell waits for its process to end).
#[cfg(target_os = "macos")]
fn relaunch_app() {
    let Ok(exe) = std::env::current_exe() else { return };
    // The new copy starts once this one has exited, or it would find it running and quit. A bundle is
    // opened (…/Laqta.app/Contents/MacOS/laqta); a bare binary (a dev build) is run again.
    let wait = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done";
    let (script, target) = match exe.ancestors().nth(3).filter(|p| p.extension().is_some_and(|e| e == "app")) {
        Some(bundle) => (format!("{wait}; /usr/bin/open \"$0\""), bundle.to_path_buf()),
        None => (format!("{wait}; exec \"$0\""), exe.clone()),
    };
    let spawned = std::process::Command::new("/bin/sh").arg("-c").arg(script).arg(target).arg(std::process::id().to_string()).spawn();
    if let Err(e) = spawned {
        tracing::warn!("relaunch failed: {e}");
    }
}

fn permissions() -> Option<laqta_ui::PermissionHooks> {
    #[cfg(target_os = "macos")]
    {
        Some(laqta_ui::PermissionHooks {
            granted: Arc::new(laqta_platform_macos::permission_granted),
            request: Arc::new(laqta_platform_macos::request_permission),
            relaunch: Arc::new(relaunch_app),
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// True when `dir` exists or can be made, and a file can be created in it.
fn writable(dir: &std::path::Path) -> bool {
    let probe = dir.join(format!(".laqta-write-{}", std::process::id()));
    let ok = std::fs::create_dir_all(dir).is_ok() && std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// What a dispatch means to the caller of a request: the task it started, or `Ok(None)` to quit.
fn dispatched(result: Result<Dispatched, laqta_ports::AppError>) -> Result<Option<Vec<laqta_ports::TaskId>>, String> {
    match result {
        Ok(Dispatched::Exit) => Ok(None),
        Ok(Dispatched::Task(id)) => Ok(Some(vec![id])),
        Ok(Dispatched::Tasks(ids)) => Ok(Some(ids)),
        Ok(_) | Err(laqta_ports::AppError::Cancelled | laqta_ports::AppError::Busy) => Ok(Some(vec![])),
        Err(e) => Err(e.to_string()),
    }
}

/// Runs one request and returns the tasks it started; `Ok(None)` means quit.
async fn run_request(
    app: &Arc<App>,
    importer: &crate::imports::Importer,
    request: laqta_ipc::Request,
) -> Result<Option<Vec<laqta_ports::TaskId>>, String> {
    use crate::requests::Route;
    match crate::requests::route(request, &app.settings())? {
        Route::Dispatch(action, workflow) => {
            let result = app.dispatch(action, workflow).await;
            if matches!(result, Ok(Dispatched::HotkeysToggled(_))) {
                // The save registers or releases the shortcuts, as it does for the tray.
                persist_hotkey_toggle(app.settings(), &importer.save);
            }
            if let Err(e) = &result {
                tell_failure(importer.notifier.as_ref(), app, action, e);
            }
            dispatched(result)
        }
        Route::DispatchFile(action, path, workflow) => {
            let result = app.dispatch_with(action, laqta_app::ActionInput::Files(vec![path]), workflow).await;
            if let Err(e) = &result {
                tell_failure(importer.notifier.as_ref(), app, action, e);
            }
            dispatched(result)
        }
        // Uploads enter through `dispatch` too (ADR 015), as the action with its input.
        Route::Upload(source, workflow) => {
            use laqta_app::ActionInput;
            let (action, input) = match source {
                UploadSource::File(path) | UploadSource::SavedFile(path) => (Action::FileUpload, ActionInput::Files(vec![path])),
                UploadSource::Text(text) => (Action::UploadText, ActionInput::Text(text)),
                UploadSource::Url(url) => (Action::UploadUrl, ActionInput::Url(url)),
                UploadSource::ShortenUrl(url) => (Action::ShortenUrl, ActionInput::Url(url)),
            };
            dispatched(app.dispatch_with(action, input, workflow).await)
        }
        Route::UploadMany(paths) => dispatched(app.dispatch_with(Action::FileUpload, laqta_app::ActionInput::Files(paths), None).await),
        Route::ImportUploader(path) => {
            let added = importer.uploader(&path).map(|id| id.strip_prefix("custom:").unwrap_or(&id).to_owned());
            importer.announce(&path, "Custom uploader added", added)
        }
        Route::ImportBackup(path) => {
            if !importer.may_replace_settings(&path).await {
                return Ok(Some(vec![]));
            }
            importer.announce(&path, "ShareX backup imported", importer.sharex(&path))
        }
        Route::ImportEffect(path) => importer.announce(&path, "Effect preset added", importer.effect(&path)),
    }
}

/// Steps from each older settings version to the next, oldest first (index 0 takes 1 to 2).
const SETTINGS_MIGRATIONS: [laqta_library::Migration; 1] = [settings_v1_to_v2];

/// Version 2: a tray click opens the main window. Version 1 saved the old default, a fullscreen
/// capture, and had no way to change it, so a saved `PrintScreen` moves to the new default.
fn settings_v1_to_v2(mut value: serde_json::Value) -> serde_json::Value {
    if let Some(click) = value.get_mut("tray_click")
        && click == "PrintScreen"
    {
        *click = serde_json::Value::from("OpenMainWindow");
    }
    value
}

pub(crate) fn load_settings(store: &SettingsStore) -> Settings {
    if !store.path().exists() {
        return default_settings();
    }
    match store.load::<Settings>(SETTINGS_VERSION, &SETTINGS_MIGRATIONS) {
        Ok(mut s) => {
            repair_loaded(&mut s);
            s
        }
        Err(e) => {
            tracing::error!("settings could not be loaded ({e}); using defaults");
            default_settings()
        }
    }
}

/// Puts right what `laqta_domain::settings::validate` would refuse in a file read at start-up, so a bad
/// value never blocks a later save that is not the user's own edit. A file without `screenshots_dir` gets
/// the serde default, a relative path that would put captures wherever Laqta was started from, and that
/// becomes the default folder. Any other relative folder is taken from the home folder (the default one
/// when that is not a full path either); an override's or a shortcut's relative or empty folder is
/// dropped. An interval out of bounds goes back to the nearest bound, and so does every number the
/// settings window bounds (`laqta_domain::settings::limits`).
fn repair_loaded(s: &mut Settings) {
    clamp_limits(s);
    let relative = |path: &std::path::Path| !path.is_absolute();
    if relative(&s.screenshots_dir) {
        // The serde default (no folder in the file) becomes the platform default; a folder the user wrote
        // relative stays theirs, taken from the home folder as earlier versions did.
        let home = dirs::home_dir().filter(|_| s.screenshots_dir != Settings::default().screenshots_dir);
        // A drive with no root (`D:pics` on Windows) stays relative when joined, so it takes the default too.
        let fixed = match home.map(|home| home.join(&s.screenshots_dir)) {
            Some(joined) if !s.screenshots_dir.as_os_str().is_empty() && joined.is_absolute() => joined,
            _ => default_settings().screenshots_dir,
        };
        tracing::warn!(was = %s.screenshots_dir.display(), now = %fixed.display(), "the screenshots folder was not a full path");
        s.screenshots_dir = fixed;
    }
    if s.defaults.screenshots_dir.as_deref().is_some_and(relative) {
        tracing::warn!("the default screenshots folder override was not a full path; dropped");
        s.defaults.screenshots_dir = None;
    }
    for w in &mut s.workflows {
        if w.patch.screenshots_dir.as_deref().is_some_and(relative) {
            tracing::warn!(workflow = w.id.0, "a shortcut's screenshots folder was not a full path; dropped");
            w.patch.screenshots_dir = None;
        }
    }
    let interval = &mut s.auto_capture.interval_ms;
    let bounded = (*interval).clamp(AutoCaptureOptions::MIN_INTERVAL_MS, AutoCaptureOptions::MAX_INTERVAL_MS);
    if bounded != *interval {
        tracing::warn!(was = *interval, now = bounded, "the auto-capture interval was out of bounds; adjusted");
        *interval = bounded;
    }
}

/// Stops a running recording, and holds a quit while its file is being made and for a moment after, so Task can
/// record the file. A second quit ends the wait.
fn wait_for_recording(app: &App, quit: &mpsc::Receiver<()>) {
    const STEP: Duration = Duration::from_millis(100);
    const TASK_LIMIT: Duration = Duration::from_secs(10);
    let asked_again = || !matches!(quit.recv_timeout(STEP), Err(mpsc::RecvTimeoutError::Timeout));
    // A recording still running is kept, like one that was stopped first.
    app.recording_stop();
    if !app.is_finishing_recording() {
        return;
    }
    while app.is_finishing_recording() {
        if asked_again() {
            return;
        }
    }
    // The file is a task by now.
    let deadline = Instant::now() + TASK_LIMIT;
    while !asked_again() && !app.unfinished_tasks().is_empty() && Instant::now() < deadline {}
}

/// The recording the encoder check of the settings page asks about: 1280 x 720 at 30 frames a second.
fn encoder_probe_spec(codec: laqta_domain::record::VideoCodec) -> laqta_domain::record::RecordSpec {
    use laqta_domain::geometry::PhysRect;
    use laqta_domain::record::{EncodeOptions, Quality, RecordSpec, RecorderBackend};
    RecordSpec {
        area: PhysRect { x: 0, y: 0, width: 1280, height: 720 },
        codec,
        fps: 30,
        quality: Quality::Default,
        show_cursor: false,
        audio: Vec::new(),
        custom_args: String::new(),
        camera: None,
        gif_max_width: 0,
        backend: RecorderBackend::Ffmpeg,
        encode: EncodeOptions::default(),
    }
}

/// Whether each encoder the settings page lists runs here: `Some(true)` when it runs, `Some(false)` when no
/// encoder does (Unsupported), `None` when the check could not be made.
fn encoder_works(
    media: Arc<dyn laqta_ports::Media>,
) -> Arc<dyn Fn(laqta_domain::record::VideoCodec) -> laqta_ports::BoxFuture<'static, Option<bool>> + Send + Sync> {
    Arc::new(move |codec: laqta_domain::record::VideoCodec| -> laqta_ports::BoxFuture<'static, Option<bool>> {
        let media = media.clone();
        Box::pin(async move {
            match media.pick_encoder(vec![codec], encoder_probe_spec(codec)).await {
                Ok(_) => Some(true),
                Err(laqta_ports::PortError::Unsupported(_)) => Some(false),
                Err(_) => None,
            }
        })
    })
}

/// Brings the bounded numbers of the defaults back inside their `limits` range (see
/// `Settings::bring_into_range`), and logs each one that was moved.
fn clamp_limits(s: &mut Settings) {
    for adjustment in s.bring_into_range() {
        match adjustment {
            Adjustment::Number { setting, was, now } => {
                tracing::warn!(setting, was, now, "a setting was out of bounds; adjusted");
            }
            Adjustment::EmptyRegion => tracing::warn!("the custom region had no size; dropped"),
        }
    }
}

/// The platform's `Processes` port for recording recovery. Where there is none, every recording is taken to run and
/// left alone.
fn processes() -> Box<dyn laqta_ports::Processes> {
    #[cfg(target_os = "linux")]
    return Box::new(laqta_platform_linux::process::LinuxProcesses);
    #[cfg(target_os = "macos")]
    return Box::new(laqta_platform_macos::process::MacProcesses);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Box::new(stubs::NoProcesses)
}

/// Says why `action` failed: a shortcut, the tray or another program (a desktop shortcut running
/// `laqta -CustomRegion`) has nowhere else to say it. A recording tells its own failures, and a
/// cancel or a selection already open is no failure.
fn tell_failure(notifier: &dyn laqta_ports::Notifier, app: &App, action: Action, error: &laqta_ports::AppError) {
    if matches!(error, laqta_ports::AppError::Cancelled | laqta_ports::AppError::Busy) || action.category() == ActionCategory::ScreenRecord
    {
        return;
    }
    let toast = action_failed(action, error, app.settings().defaults.general.toast.clone());
    if let Err(error) = notifier.toast(toast) {
        tracing::warn!(%error, "the failure notice was not shown");
    }
}

/// The toast of an action that could not start.
fn action_failed(action: Action, error: &laqta_ports::AppError, options: laqta_domain::workflow::ToastOptions) -> laqta_ports::Toast {
    laqta_ports::Toast {
        title: format!("{} failed", laqta_ui::i18n::action_label(action)),
        body: laqta_ui::presenters::notice::reason(error),
        image: None,
        path: None,
        url: None,
        options,
    }
}

/// The toast of a saved FFmpeg path that is passed over.
fn ffmpeg_not_used(path: &str, options: laqta_domain::workflow::ToastOptions) -> laqta_ports::Toast {
    laqta_ports::Toast {
        title: "That FFmpeg isn't used".to_owned(),
        body: format!("There is no ffmpeg with an ffprobe beside it at {path}. Laqta uses another one."),
        image: None,
        path: None,
        url: None,
        options,
    }
}

/// Saves the settings after `Action::DisableHotkeys` flipped them in memory. False when the save failed: the
/// caller then registers the shortcuts itself, so the switch still takes effect for this run.
fn persist_hotkey_toggle(settings: Settings, save: &crate::imports::SaveSettings) -> bool {
    match save(settings) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(%error, "could not save the shortcuts switch");
            false
        }
    }
}

/// The bindings last registered with the platform. Registration can take seconds (Wayland's portal), so it runs on a
/// thread that may block, and this lets an unchanged save skip it.
type RegisteredBindings = Arc<Mutex<Option<Vec<(KeyChord, Action)>>>>;

/// What the last registration reported, read by the Shortcuts page.
type HotkeyReports = Arc<Mutex<laqta_ui::HotkeyReport>>;

static HOTKEY_REPORT: std::sync::OnceLock<HotkeyReports> = std::sync::OnceLock::new();
/// Set while the settings window records a shortcut: a fired hotkey is ignored then.
static HOTKEYS_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The UI to tell when the report changes, so the settings window shows the new status at once.
static HOTKEY_WATCHER: std::sync::OnceLock<UiHandle> = std::sync::OnceLock::new();

fn hotkeys_changed() {
    if let Some(ui) = HOTKEY_WATCHER.get() {
        ui.hotkeys_changed();
    }
}

fn hotkey_reports() -> HotkeyReports {
    HOTKEY_REPORT.get_or_init(|| Arc::new(Mutex::new(laqta_ui::HotkeyReport { pending: true, ..Default::default() }))).clone()
}

/// Stores the keys the desktop assigned: each chord in `keys` replaces its old key, and the other chords keep theirs.
fn merge_system_keys(keys: Vec<(KeyChord, String)>) {
    let reports = hotkey_reports();
    let mut report = reports.lock().unwrap_or_else(|e| e.into_inner());
    for (chord, key) in keys {
        match report.system_keys.iter_mut().find(|(known, _)| *known == chord) {
            Some(entry) => entry.1 = key,
            None => report.system_keys.push((chord, key)),
        }
    }
    drop(report);
    hotkeys_changed();
}

/// The desktop turned down chords the last registration reported as registered (all of them, or some
/// that a later re-registration could not take again): they show as failed, and the next sync
/// registers them again. A rejection of an older registration, which a newer one
/// replaced meanwhile, changes nothing. `sync_hotkeys` replaces a registration while holding
/// `registered`, so checking under that lock leaves no gap for a newer one to start.
fn reject_hotkeys(registered: &RegisteredBindings, rejection: &laqta_ports::Rejection) {
    let mut current = registered.lock().unwrap_or_else(|e| e.into_inner());
    let reports = hotkey_reports();
    let mut report = reports.lock().unwrap_or_else(|e| e.into_inner());
    let set = |chords: &[KeyChord]| chords.iter().copied().collect::<std::collections::HashSet<_>>();
    let rejected = set(&rejection.chords);
    if !rejection.is_current() || rejected.is_empty() || !rejected.is_subset(&set(&report.registered)) {
        return;
    }
    let why = rejection.reason.as_str();
    // Not registered after all, so an unchanged save must not skip the next try.
    current.take();
    drop(current);
    report.registered.retain(|chord| !rejected.contains(chord));
    report.failed.extend(rejection.chords.iter().map(|&chord| (chord, why.to_owned())));
    report.system_keys.retain(|(chord, _)| !rejected.contains(chord));
    drop(report);
    hotkeys_changed();
}

/// Marks `bindings` registered if nothing is and the platform has a session for them it did not report
/// before. Returns whether it did.
fn restore_hotkeys(
    current: &mut Option<Vec<(KeyChord, Action)>>,
    bindings: Vec<(KeyChord, Action)>,
    hotkeys: &dyn HotkeyRegistrar,
) -> bool {
    if current.is_some() || !hotkeys.serves(&bindings) {
        return false;
    }
    tracing::info!("the desktop's shortcuts are up");
    let reports = hotkey_reports();
    let mut report = reports.lock().unwrap_or_else(|e| e.into_inner());
    *report = laqta_ui::HotkeyReport {
        registered: bindings.iter().map(|(chord, _)| *chord).collect(),
        system_keys: std::mem::take(&mut report.system_keys),
        ..Default::default()
    };
    drop(report);
    *current = Some(bindings);
    hotkeys_changed();
    true
}

/// Drops every hotkey while a shortcut is being recorded. A partial registration is cached as `None`
/// (so the next save retries it) while its other chords stay grabbed, so the release does not go by
/// the cache.
fn release_for_recording(current: &mut Option<Vec<(KeyChord, Action)>>, hotkeys: &dyn HotkeyRegistrar) {
    current.take();
    hotkeys.unregister_all();
    tracing::info!("hotkeys released while a shortcut is being recorded");
}

/// Makes the platform's hotkeys match the app's current bindings unless they already do. Returns whether the platform
/// refused every chord as unsupported; false when the bindings were already registered. The settings are read under the lock,
/// so the last run to take it leaves the latest bindings registered. While a shortcut is being recorded, a platform that grabs
/// its keys has them released instead, so the settings window sees a bound chord; the next run after the recording ends
/// registers them again.
fn sync_hotkeys(app: &App, hotkeys: &dyn HotkeyRegistrar, registered: &RegisteredBindings, on_fire: HotkeyCallback) -> bool {
    let mut current = registered.lock().unwrap_or_else(|e| e.into_inner());
    if HOTKEYS_HELD.load(std::sync::atomic::Ordering::SeqCst) && hotkeys.grabs_keys() {
        release_for_recording(&mut current, hotkeys);
        return false;
    }
    let bindings = app.settings().hotkey_bindings();
    if current.as_ref() == Some(&bindings) {
        return false;
    }
    // Came up after the last try gave up on it, perhaps with a dialog open: not torn down.
    if restore_hotkeys(&mut current, bindings.clone(), hotkeys) {
        return false;
    }
    hotkeys.unregister_all();
    let results = hotkeys.register(&bindings, on_fire);
    // Only a platform that refuses every chord is "unsupported"; a single refused chord is a failed row.
    let unsupported = !results.is_empty() && results.iter().all(|(_, r)| matches!(r, Err(PortError::Unsupported(_))));
    // A chord that failed, or was unsupported beside registered chords, is retried on the next save.
    let mut retry = false;
    let mut report = laqta_ui::HotkeyReport::default();
    for (chord, result) in results {
        match result {
            Ok(()) => {
                tracing::info!(%chord, "hotkey registered");
                report.registered.push(chord);
            }
            Err(PortError::Unsupported(why)) if unsupported => {
                tracing::warn!(%chord, "global hotkeys unsupported here ({why}); bind `laqta --action <name>` in your desktop's keyboard settings");
                report.unsupported = Some(why);
            }
            Err(e) => {
                retry = true;
                tracing::warn!(%chord, "hotkey registration failed: {e}");
                report.failed.push((chord, e.to_string()));
            }
        }
    }
    // The desktop's keys arrive through `on_assigned`, not this registration, so the new report keeps them.
    // Only chords still bound keep theirs.
    let reports = hotkey_reports();
    let mut shared = reports.lock().unwrap_or_else(|e| e.into_inner());
    report.system_keys = std::mem::take(&mut shared.system_keys);
    report.system_keys.retain(|(chord, _)| report.registered.contains(chord));
    *shared = report;
    drop(shared);
    hotkeys_changed();
    // Refused as a whole is retried too: a portal that wasn't up yet at sign-in is there later.
    *current = if retry || unsupported { None } else { Some(bindings) };
    unsupported
}

/// What refreshes the tray icon once shortcuts that were refused at startup work, run at most once.
type StaleTray = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

fn take_stale(tray: &StaleTray) -> Option<Box<dyn FnOnce() + Send>> {
    tray.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// The waits before each new try at shortcuts the desktop refused as a whole while Laqta started.
const HOTKEY_RETRIES: [std::time::Duration; 3] =
    [std::time::Duration::from_secs(3), std::time::Duration::from_secs(10), std::time::Duration::from_secs(30)];

/// Runs `refused` after each wait until it returns false. Returns whether it did.
fn retry_hotkeys(waits: &[std::time::Duration], mut refused: impl FnMut() -> bool) -> bool {
    waits.iter().any(|wait| {
        std::thread::sleep(*wait);
        !refused()
    })
}

/// Makes the start-at-sign-in entry the kind `run_as_admin` asks for, when starting at sign-in is on:
/// on Windows a logon task with the highest privileges for administrator, the Run value otherwise.
/// Creating the task needs an elevated process, so a failure is only logged; the entry stays as it
/// was and the change applies at the next elevated start.
fn sync_autostart_kind(autostart: &dyn laqta_ports::Autostart, run_as_admin: bool, exe: &std::path::Path) {
    match autostart.is_enabled() {
        Ok(true) => {
            if let Err(error) = autostart.set_enabled_elevated(true, run_as_admin, exe) {
                tracing::warn!(%error, run_as_admin, "could not change the start at sign-in entry; it applies at the next start with administrator rights");
            }
        }
        Ok(false) => {}
        Err(error) => tracing::warn!(%error, "could not read the start at sign-in entry"),
    }
}

/// Starts this copy again with administrator rights and quits it once the user accepts the prompt.
/// The new copy waits for this one to let go of the single-instance pipe.
#[cfg(windows)]
fn restart_elevated(quit_tx: &mpsc::Sender<()>) {
    let mut args = crate::without_startup_delay(crate::arguments().collect());
    args.push("-Elevated".to_owned());
    match laqta_platform_windows::elevation::relaunch_elevated_now(&args) {
        Ok(true) => {
            let _ = quit_tx.send(());
        }
        Ok(false) => tracing::info!("restart as administrator declined"),
        Err(e) => tracing::warn!("cannot restart as administrator: {e}"),
    }
}

/// Reads a setting that the save hook rewrites, so each call sees the latest saved value.
fn shared_reader(cell: Arc<std::sync::RwLock<String>>) -> Arc<dyn Fn() -> String + Send + Sync> {
    Arc::new(move || cell.read().map(|v| v.clone()).unwrap_or_default())
}

/// Applies a backup the settings window staged (ADR 006), before anything opens the settings or the
/// history database. A no-op when nothing is staged; a failure is logged and the profile stays as it was.
pub(crate) fn apply_staged_import(args: &crate::cli::Args) {
    if args.sandbox {
        return;
    }
    match laqta_library::apply_staged_import(&data_dir(args)) {
        Ok(Some(files)) => tracing::info!(files = files.len(), "backup imported"),
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "the staged backup could not be imported"),
    }
}

/// What the Shortcuts page tells people to bind where Laqta can't register global shortcuts: the
/// file that starts this copy, which is the AppImage when it runs from one.
fn bind_command(args: &crate::cli::Args) -> Option<laqta_ui::BindCommand> {
    #[cfg(target_os = "linux")]
    {
        let exe = std::env::current_exe().ok()?;
        let launcher = laqta_platform_linux::launcher(&exe).to_string_lossy().into_owned();
        let sway = std::env::var_os("SWAYSOCK").is_some_and(|s| !s.is_empty());
        Some(laqta_ui::BindCommand { launcher, portable: args.portable, sway })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = args;
        None
    }
}

pub fn run(server: Option<laqta_ipc::Server>, args: crate::cli::Args) -> Result<(), String> {
    // Only the copy that serves the instance: another copy may have these files open. No server means
    // a `-multi` copy, which is not the instance.
    if server.is_some() {
        apply_staged_import(&args);
    }
    let mut startup: Vec<laqta_ipc::Request> = Vec::new();
    // Absolute, as the second instance sends them: the working folder can change before they are read.
    let import = |path: &std::path::PathBuf| laqta_ipc::Request::Upload(std::path::absolute(path).unwrap_or_else(|_| path.clone()));
    startup.extend(args.import_uploaders.iter().map(import));
    startup.extend(args.import_effects.iter().map(import));
    startup.extend(args.requests.iter().cloned());
    // A copy relaunched with administrator rights got its command line from a program running as the
    // user, so it refuses files and URLs exactly as the request server does. main.rs does not relaunch
    // a start that opens files, so this only stops a command line that asked for -Elevated itself.
    #[cfg(windows)]
    if args.relaunched && laqta_platform_windows::elevation::is_elevated() {
        startup.retain(|request| {
            let allowed = crate::requests::allowed_when_elevated(request);
            if !allowed {
                tracing::warn!("startup request refused: Laqta runs as administrator and takes no files or URLs from the command line");
            }
            allowed
        });
    }
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let spawner = AppSpawner::start(clock.clone()).map_err(|e| format!("cannot start the app worker: {e}"))?;
    // Releases the AI models' sessions after 60 s without use (ARCHITECTURE §1.4).
    let releaser = crate::models::ModelReleaser::new(clock.clone(), spawner.clone());
    let data = data_dir(&args);
    let installed = own_file().is_some_and(|file| installed_copy(&args, &file));
    // A debug build leaves the sign-in entry, its default and the other entries to a release build.
    let eligible = installed && !cfg!(debug_assertions);
    #[cfg(target_os = "linux")]
    laqta_platform_linux::app_id::set_installed(eligible);
    let mut platform = platform(&data)?;
    if args.sandbox {
        platform.secrets = Arc::new(stubs::MemorySecrets::default());
    } else {
        // With no keyring, password and key credentials last for the session (ADR 018).
        platform.secrets = Arc::new(stubs::SessionSecrets::new(platform.secrets.clone()));
    }
    let store = Arc::new(SettingsStore::new(data.clone()));
    if let Ok(exe) = std::env::current_exe() {
        if eligible {
            if let Err(error) = platform.autostart.migrate(&exe) {
                tracing::warn!(%error, "could not update the start at sign-in entry");
            }
            if let Err(error) = platform.integration.repair(&exe) {
                tracing::warn!(%error, "could not repair the file manager and browser entries");
            }
        }
        // 0.1.0 had no marker. Its first run creates the history file, and turning history off
        // writes the settings, so a profile with neither is new; one with either was used.
        let new_profile = !store.path().exists() && !data.join("history.db").exists();
        autostart_first_run(platform.autostart.as_ref(), &data, eligible, new_profile, &exe);
    }
    let settings = load_settings(&store);
    // As the request server does: a command line, which any program can write, does not get to start
    // one of the user's external programs with administrator rights.
    #[cfg(windows)]
    if laqta_platform_windows::elevation::is_elevated() {
        startup.retain(|request| {
            let starts = crate::requests::starts_programs(request, &settings);
            if starts {
                tracing::warn!("startup request refused: it would start an external program as administrator");
            }
            !starts
        });
    }
    // Started with administrator rights and asked to: make sure sign-in start is the elevated kind.
    // This is where a change made while not elevated, which could not create the task, lands.
    #[cfg(windows)]
    // Elevated, the entry can be moved either way: this also removes a logon task left from when
    // the setting was turned off without administrator rights.
    if laqta_platform_windows::elevation::is_elevated()
        && let Ok(exe) = std::env::current_exe()
        && installed_copy(&args, &exe)
    {
        // It runs schtasks, so it stays off the way to the first window.
        let (autostart, run_as_admin) = (platform.autostart.clone(), settings.run_as_admin);
        let _ = std::thread::Builder::new()
            .name("laqta-autostart-kind".into())
            .spawn(move || sync_autostart_kind(autostart.as_ref(), run_as_admin, &exe));
    }
    // What the last save held, to see when a save changes it.
    let run_as_admin = Arc::new(std::sync::atomic::AtomicBool::new(settings.run_as_admin));
    // Before the first registration, so the shortcuts start out the way the setting asks.
    #[cfg(windows)]
    laqta_platform_windows::set_hotkeys_via_hook(settings.hotkeys_via_hook);
    let history = if settings.history.enabled && !args.sandbox {
        match History::open(&data.join("history.db")) {
            Ok(h) => Some(Arc::new(h)),
            Err(e) => {
                tracing::error!("history unavailable: {e}");
                None
            }
        }
    } else {
        None
    };

    let (ui, ui_rx) = UiHandle::channel();
    let _ = HOTKEY_WATCHER.set(ui.clone());
    let rng = stubs::system_rng();
    let uploaders = crate::uploads::registry(&data, Arc::new(ui.clone()), rng.clone());
    let host_deps = crate::uploads::host_deps(platform.secrets.clone(), platform.shell.clone());
    // Upload accounts read the system keyring (always, for Imgur's token): a D-Bus round trip, or
    // an unlock prompt that never returns on its own. They load in the startup task below, before
    // the startup requests that may upload, never on the main thread.
    let accounts: Arc<Mutex<()>> = Arc::default();
    let cloud_options: crate::cloud::SharedCloudOptions = Arc::new(std::sync::RwLock::new(settings.cloud.clone()));
    let ffmpeg_path = Arc::new(std::sync::RwLock::new(settings.defaults.recording.ffmpeg_path.clone()));
    let model_options: crate::models::SharedModelOptions = Arc::new(std::sync::RwLock::new(settings.models.clone()));
    let system_ocr = platform.os_ocr.as_ref().and(system_ocr_name()).map(str::to_owned);
    let notifier: Arc<dyn laqta_ports::Notifier> = Arc::new(crate::notifier::AppNotifier { ui: ui.clone() });
    let ports = Ports {
        screen: platform.screen,
        monitors: platform.monitors.clone(),
        clipboard: platform.clipboard,
        shell: platform.shell.clone(),
        clock: clock.clone(),
        spawner: spawner.clone(),
        overlay: Arc::new(ui.clone()),
        tools: Arc::new(ui.clone()),
        prompt: Arc::new(ui.clone()),
        editor: Arc::new(ui.clone()),
        media: Arc::new(crate::media::SwitchingMedia::new(
            Arc::new(crate::media::LazyMedia::new(data.clone(), shared_reader(ffmpeg_path.clone()), Arc::new(ui.clone()))),
            platform.native_recorder.clone(),
            platform.stream.clone(),
        )),
        stream: platform.stream.clone(),
        ocr: Arc::new(crate::ocr::LazyOcr::new(
            data.clone(),
            Arc::new(ui.clone()),
            model_options.clone(),
            platform.os_ocr.clone(),
            releaser.clone(),
        )),
        window_ops: platform.window_ops.clone(),
        input: platform.input.clone(),
        highlighter: platform.highlighter.clone(),
        background: Arc::new(crate::cloud::Background::new(
            cloud_options.clone(),
            Arc::new(crate::local_models::LocalBackground::new(
                data.clone(),
                model_options.clone(),
                Arc::new(ui.clone()),
                releaser.clone(),
            )),
            platform.secrets.clone(),
            spawner.clone(),
            laqta_imaging::Codecs::builtin(),
        )),
        analyzer: Arc::new(crate::cloud::Analyzer {
            options: cloud_options.clone(),
            secrets: platform.secrets.clone(),
            spawner: spawner.clone(),
        }),
        inpainter: Arc::new(crate::local_models::LocalInpainter::new(
            data.clone(),
            model_options.clone(),
            Arc::new(ui.clone()),
            releaser.clone(),
        )),
        watcher: Arc::new(laqta_library::NotifyWatcher::default()),
        uploaders: uploaders.clone(),
        visual_search: Arc::new(laqta_upload::visual_search::VisualSearcher::new(Default::default())),
        hover: platform.hover,
        notifier: notifier.clone(),
        rng,
        host: stubs::host_info(),
        codecs: laqta_imaging::Codecs::builtin(),
    };
    let probe_media = ports.media.clone();
    let app = App::new(ports, settings);
    let (quit_tx, quit_rx) = mpsc::channel::<()>();
    let hotkeys = platform.hotkeys;
    hotkeys.on_assigned(Arc::new(merge_system_keys));
    let registered: RegisteredBindings = Arc::new(Mutex::new(None));
    // Refreshes a tray icon that says there are no shortcuts.
    let stale_tray: StaleTray = Arc::new(Mutex::new(None));
    {
        let registered = registered.clone();
        hotkeys.on_rejected(Arc::new(move |rejection| reject_hotkeys(&registered, &rejection)));
    }
    {
        // Weak, as the registrar keeps the callback.
        let (registered, weak, app, stale_tray) = (registered.clone(), Arc::downgrade(&hotkeys), app.clone(), stale_tray.clone());
        hotkeys.on_restored(Arc::new(move || {
            let Some(hotkeys) = weak.upgrade() else { return };
            let restored = {
                let mut current = registered.lock().unwrap_or_else(|e| e.into_inner());
                restore_hotkeys(&mut current, app.settings().hotkey_bindings(), hotkeys.as_ref())
            };
            if restored && let Some(refresh) = take_stale(&stale_tray) {
                // Off the session's thread, which goes on to bind the shortcuts.
                let _ = std::thread::Builder::new().name("laqta-tray".into()).spawn(refresh);
            }
        }));
    }

    // Task events: the log and the history writer.
    let mut events = app.events();
    spawner.spawn(Box::pin(async move {
        loop {
            match events.recv().await {
                // A tick per second, or per percent of an upload, would bury the rest.
                Ok(event @ (laqta_ports::TaskEvent::Progress { .. } | laqta_ports::TaskEvent::RecordingTick { .. })) => {
                    tracing::debug!(event = crate::event_log::describe(&event), "task event")
                }
                Ok(event) => tracing::info!(event = crate::event_log::describe(&event), "task event"),
                Err(async_broadcast::RecvError::Overflowed(skipped)) => tracing::warn!(skipped, "task events were skipped"),
                Err(async_broadcast::RecvError::Closed) => break,
            }
        }
    }));
    let name_counter = data.join("name-counter");
    app.set_name_counter(crate::name_counter::load(&name_counter));
    spawner.spawn(Box::pin(crate::name_counter::keep(app.clone(), name_counter.clone(), spawner.clone())));
    if let Some(h) = &history {
        h.release_when_idle(clock.clone(), spawner.clone());
        app.attach_history(h.clone());
        app.attach_history_lookup(h.clone());
        let settings = app.clone();
        spawner.spawn(Box::pin(laqta_library::record_task_events(h.clone(), app.events(), clock.clone(), move || {
            settings.settings().history.max_items
        })));
    }
    // One font set for the windows and for the text of drawing effects (ADR 024).
    let fonts = crate::fonts::fonts();
    {
        let fonts = fonts.clone();
        app.attach_effect_text(Arc::new(move |spec: &laqta_domain::effects::TextSpec| {
            let font = laqta_editor::FontStyle {
                family: spec.font_family.clone(),
                size: spec.size,
                bold: spec.bold,
                italic: spec.italic,
                color: spec.color,
                padding: 0.0,
                ..laqta_editor::FontStyle::default()
            };
            fonts.render_text(&spec.text, &font)
        }));
    }

    // Every entry point goes through `dispatch` (ADR 015). The tray runs an action with the first enabled
    // workflow bound to it; a hotkey runs the workflow bound to the chord that fired, so that workflow's
    // settings apply.
    let hotkey_slot: Arc<Mutex<Option<HotkeyCallback>>> = Arc::new(Mutex::new(None));
    // The save path is built after the actions that need it, so it is put here once it exists.
    let save_slot: Arc<Mutex<Option<crate::imports::SaveSettings>>> = Arc::new(Mutex::new(None));
    let run_action: Arc<dyn Fn(Action, Option<WorkflowId>) + Send + Sync> = {
        let spawner = spawner.clone();
        let quit_tx = quit_tx.clone();
        let hotkeys = hotkeys.clone();
        let registered = registered.clone();
        let slot = hotkey_slot.clone();
        let notifier = notifier.clone();
        let save_slot = save_slot.clone();
        let app = app.clone();
        Arc::new(move |action: Action, workflow: Option<WorkflowId>| {
            let app = app.clone();
            let quit_tx = quit_tx.clone();
            let hotkeys = hotkeys.clone();
            let registered = registered.clone();
            let slot = slot.clone();
            let save_slot = save_slot.clone();
            let blocking = spawner.clone();
            let notifier = notifier.clone();
            spawner.spawn(Box::pin(async move {
                match app.dispatch(action, workflow).await {
                    Ok(Dispatched::Exit) => {
                        let _ = quit_tx.send(());
                    }
                    Ok(Dispatched::HotkeysToggled(off)) => {
                        // The toggle is a setting: it goes through the save path, which keeps it across a restart,
                        // tells the settings window, and registers (or releases) the shortcuts.
                        let save = save_slot.lock().ok().and_then(|s| s.clone());
                        let saved = save.is_some_and(|save| persist_hotkey_toggle(app.settings(), &save));
                        let cb = slot.lock().ok().and_then(|s| s.clone());
                        if let (false, Some(cb)) = (saved, cb) {
                            // The portal round trip can take seconds: keep it off the async worker.
                            let app = app.clone();
                            blocking
                                .run_blocking(Box::new(move || {
                                    sync_hotkeys(&app, hotkeys.as_ref(), &registered, cb);
                                }))
                                .await;
                        }
                        tracing::info!(off, "hotkeys toggled");
                    }
                    Ok(d) => tracing::debug!(?action, ?d, "dispatched"),
                    Err(laqta_ports::AppError::Cancelled) => tracing::debug!(?action, "cancelled"),
                    // A second capture key while the selection screen is open: the open one carries on.
                    Err(laqta_ports::AppError::Busy) => tracing::info!(?action, "a selection is already open; request dropped"),
                    Err(e) => {
                        tracing::warn!(?action, "action failed: {e}");
                        tell_failure(notifier.as_ref(), &app, action, &e);
                    }
                }
            }));
        })
    };
    // The tray runs an action with the first enabled workflow bound to it.
    let dispatch: ActionCallback = {
        let app = app.clone();
        let run_action = run_action.clone();
        Arc::new(move |action: Action| {
            // Every action logs where it came from, so a capture nobody asked for can be traced.
            tracing::info!(?action, source = "ui", "action");
            let workflow = app.settings().workflow_for_action(action).map(|w| w.id);
            run_action(action, workflow);
        })
    };
    // A hotkey runs the workflow bound to the chord that fired. A chord with no enabled workflow is dropped.
    let hotkey_dispatch: HotkeyCallback = {
        let app = app.clone();
        let run_action = run_action.clone();
        Arc::new(move |chord: KeyChord| {
            if HOTKEYS_HELD.load(std::sync::atomic::Ordering::SeqCst) {
                tracing::debug!(%chord, "hotkey ignored while a shortcut is being recorded");
                return;
            }
            match app.settings().workflow_for_hotkey(chord) {
                Some(workflow) => {
                    tracing::info!(%chord, action = ?workflow.action, source = "hotkey", "action");
                    run_action(workflow.action, Some(workflow.id))
                }
                None => tracing::debug!(%chord, "no enabled workflow is bound to this hotkey"),
            }
        })
    };
    if let Ok(mut s) = hotkey_slot.lock() {
        *s = Some(hotkey_dispatch.clone());
    }

    // Sandbox mode writes no settings; `-NoHotkeys` registers none.
    let use_hotkeys = !args.no_hotkeys;
    // The settings save tells the update watcher when its switch flips, so the watcher sleeps while it is off.
    let (update_switch, update_watch) = std::sync::mpsc::channel::<()>();
    let save_settings: crate::imports::SaveSettings = {
        let model_options = model_options.clone();
        let cloud_options = cloud_options.clone();
        let ffmpeg_path = ffmpeg_path.clone();
        let app = app.clone();
        let store = store.clone();
        let clock = clock.clone();
        let hotkeys = hotkeys.clone();
        let registered = registered.clone();
        let accounts = accounts.clone();
        let hotkey_dispatch = hotkey_dispatch.clone();
        let uploaders = uploaders.clone();
        let host_deps = host_deps.clone();
        let spawner = spawner.clone();
        let sandbox = args.sandbox;
        // Only an installed copy owns the sign-in entry; a portable or dev copy must not point it at itself.
        let installed = own_file().is_some_and(|file| installed_copy(&args, &file));
        let autostart = platform.autostart.clone();
        let run_as_admin = run_as_admin.clone();
        let notifier = notifier.clone();
        Arc::new(move |s: Settings| {
            // A value no process could read the same way is refused before anything is written or applied.
            // A problem the saved settings already have is not this save's (a theme click, the shortcuts
            // switch, an import of something else), so only what this save introduces blocks it.
            let checked_updates = app.settings().check_updates;
            let before = laqta_domain::settings::validate(&app.settings());
            if let Some(issue) = laqta_domain::settings::validate(&s).into_iter().find(|issue| !before.contains(issue)) {
                return Err(issue.to_string());
            }
            if !sandbox {
                store.save(&s, SETTINGS_VERSION, clock.now()).map_err(|e| e.to_string())?;
            }
            let admin_changed = run_as_admin.swap(s.run_as_admin, std::sync::atomic::Ordering::SeqCst) != s.run_as_admin;
            // Registers the current shortcuts again the other way only when the value flips.
            #[cfg(windows)]
            laqta_platform_windows::set_hotkeys_via_hook(s.hotkeys_via_hook);
            laqta_ui::i18n::set_language(s.language.as_deref());
            if let Ok(mut m) = model_options.write() {
                *m = s.models.clone();
            }
            if let Ok(mut c) = cloud_options.write() {
                *c = s.cloud.clone();
            }
            let mut new_ffmpeg = None;
            if let Ok(mut p) = ffmpeg_path.write()
                && *p != s.defaults.recording.ffmpeg_path
            {
                p.clone_from(&s.defaults.recording.ffmpeg_path);
                new_ffmpeg = Some(p.clone()).filter(|path| !path.trim().is_empty());
            }
            app.set_settings(s.clone());
            if s.check_updates != checked_updates {
                let _ = update_switch.send(());
            }
            // Keyring reads and the hotkey portal can each take seconds; the caller (often the UI
            // thread) returns at once. Hotkeys re-register only when the bindings changed.
            let (app_b, hotkeys, registered, hotkey_dispatch) = (app.clone(), hotkeys.clone(), registered.clone(), hotkey_dispatch.clone());
            let (uploaders, host_deps, accounts) = (uploaders.clone(), host_deps.clone(), accounts.clone());
            let blocking = spawner.clone();
            let autostart = autostart.clone();
            let notifier = notifier.clone();
            spawner.spawn(Box::pin(async move {
                blocking
                    .run_blocking(Box::new(move || {
                        if let Some(path) = new_ffmpeg.filter(|path| !laqta_media::leads_to_ffmpeg(path)) {
                            let toast = ffmpeg_not_used(&path, app_b.settings().defaults.general.toast.clone());
                            if let Err(error) = notifier.toast(toast) {
                                tracing::warn!(%error, "the FFmpeg notice was not shown");
                            }
                        }
                        // Only Windows has an elevated kind of entry. It is a process call, so it stays off the UI thread.
                        // Serialized, and from the latest settings: two quick saves that flip it back and forth
                        // must leave the entry of the last one, whichever thread runs first.
                        if cfg!(windows)
                            && admin_changed
                            && installed
                            && let Ok(exe) = std::env::current_exe()
                        {
                            let _one_at_a_time = accounts.lock().unwrap_or_else(|e| e.into_inner());
                            sync_autostart_kind(autostart.as_ref(), app_b.settings().run_as_admin, &exe);
                        }
                        // Serialized, and from the latest settings, so two quick saves can't leave the older accounts.
                        {
                            let _one_at_a_time = accounts.lock().unwrap_or_else(|e| e.into_inner());
                            crate::uploads::apply_accounts(&uploaders, &app_b.settings().hosts, &host_deps);
                        }
                        // Starting a watch lists the folder's files (all its subfolders' too), so it
                        // stays off the thread that saved the settings.
                        app_b.start_watch_folders();
                        // Last, as a portal that hangs holds it up for seconds.
                        if use_hotkeys {
                            sync_hotkeys(&app_b, hotkeys.as_ref(), &registered, hotkey_dispatch);
                        }
                    }))
                    .await;
            }));
            Ok(())
        })
    };
    if let Ok(mut slot) = save_slot.lock() {
        *slot = Some(save_settings.clone());
    }
    let importer = crate::imports::Importer {
        app: app.clone(),
        save: save_settings.clone(),
        uploaders: uploaders.clone(),
        uploaders_dir: data.join("uploaders"),
        secrets: platform.secrets.clone(),
        history: history.clone(),
        notifier: notifier.clone(),
        prompt: Arc::new(ui.clone()),
        tools: Arc::new(ui.clone()),
    };

    // IPC: secondary instances and the native-messaging host; replies after the request has run.
    if let Some(server) = server {
        let app = app.clone();
        let quit_tx = quit_tx.clone();
        let importer = importer.clone();
        #[cfg(windows)]
        let elevated = laqta_platform_windows::elevation::is_elevated();
        #[cfg(not(windows))]
        let elevated = false;
        server.serve_requests(move |request| {
            let kind = request.describe();
            tracing::info!(request = %kind, source = "ipc", "request");
            if elevated && !crate::requests::allowed_when_elevated(&request) {
                tracing::warn!(request = %kind, "refused: Laqta runs as administrator and takes no files or URLs from other programs");
                return Err(
                    "Laqta runs as administrator, so it takes no files or URLs from other programs. Open the file from Laqta's own window."
                        .to_owned(),
                );
            }
            if elevated && crate::requests::starts_programs(&request, &app.settings()) {
                tracing::warn!(request = %kind, "refused: it would start an external program as administrator");
                return Err("Laqta runs as administrator, so another program can't start a capture that runs your external programs. Use the hotkey or the tray instead.".to_owned());
            }
            match futures_lite::future::block_on(run_request(&app, &importer, request)) {
                Ok(None) => {
                    let _ = quit_tx.send(());
                    Ok(())
                }
                Ok(Some(_)) => Ok(()),
                Err(e) => Err(e),
            }
        });
    }

    // Without administrator rights, a program running with them is out of reach: offer, once per
    // program and session, to restart Laqta with them.
    #[cfg(windows)]
    if !args.sandbox && !laqta_platform_windows::elevation::is_elevated() {
        let offered = Arc::new(Mutex::new(std::collections::HashSet::<String>::new()));
        let (ui, quit_tx) = (ui.clone(), quit_tx.clone());
        laqta_platform_windows::elevated_watch::watch(Arc::new(move |name: String| {
            if !offered.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_ascii_lowercase()) {
                return;
            }
            let quit_tx = quit_tx.clone();
            // The UAC prompt blocks its caller until it is answered: keep it off the UI thread.
            ui.offer_admin_restart(
                name,
                Arc::new(move || {
                    let quit_tx = quit_tx.clone();
                    let _ = std::thread::Builder::new().name("laqta-restart-admin".into()).spawn(move || restart_elevated(&quit_tx));
                }),
            );
        }));
    }

    let settings = app.settings();
    let language = laqta_ui::i18n::set_language(settings.language.as_deref());
    tracing::info!(language, "UI language");
    let mut menu: TrayMenu = laqta_ui::presenters::tray::tray_menu(&settings);
    // Hotkey registration can wait seconds on Wayland's portal, and the tray tooltip depends on its
    // result, so both run on a startup thread while the main thread goes on to the UI.
    let start_shell = {
        let (app, hotkeys, registered, hotkey_dispatch, dispatch, tray) =
            (app.clone(), hotkeys.clone(), registered.clone(), hotkey_dispatch.clone(), dispatch.clone(), platform.tray.clone());
        move || {
            let full_menu = menu.clone();
            let sync = move || use_hotkeys && sync_hotkeys(&app, hotkeys.as_ref(), &registered, hotkey_dispatch.clone());
            let refused = sync();
            if refused {
                menu.tooltip = laqta_ui::presenters::tray::TOOLTIP_NO_HOTKEY.to_string();
            }
            // With no tray icon the main window is the only way in, so it opens even on a silent
            // start. On Windows the icon is added once Explorer is back.
            match tray.show(menu, dispatch.clone()) {
                Ok(()) => tracing::info!("tray icon shown"),
                Err(e) => {
                    tracing::warn!("no tray icon ({e}); opening the main window");
                    dispatch(Action::OpenMainWindow);
                }
            }
            // Linux only: there the shortcuts depend on a desktop service that may still be starting.
            if cfg!(target_os = "linux") && refused {
                let refresh = move || {
                    if let Err(e) = tray.show(full_menu, dispatch.clone()) {
                        tracing::debug!("tray tooltip not updated: {e}");
                    }
                };
                *stale_tray.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(refresh));
                let retry = move || {
                    if retry_hotkeys(&HOTKEY_RETRIES, sync)
                        && let Some(refresh) = take_stale(&stale_tray)
                    {
                        refresh();
                    }
                };
                if let Err(e) = std::thread::Builder::new().name("laqta-hotkey-retry".into()).spawn(retry) {
                    tracing::warn!("shortcuts will not be tried again: {e}");
                }
            }
        }
    };
    let start_shell = Arc::new(Mutex::new(Some(start_shell)));
    let on_thread = start_shell.clone();
    let spawned = std::thread::Builder::new().name("laqta-startup".into()).spawn(move || {
        if let Some(start) = on_thread.lock().ok().and_then(|mut s| s.take()) {
            start();
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("cannot start the startup thread ({e}); registering hotkeys inline");
        if let Some(start) = start_shell.lock().ok().and_then(|mut s| s.take()) {
            start();
        }
    }

    {
        // It lists the folders' files, so it doesn't hold up the window.
        let (app, blocking) = (app.clone(), spawner.clone());
        spawner.spawn(Box::pin(async move { blocking.run_blocking(Box::new(move || app.start_watch_folders())).await }));
    }

    if !args.sandbox {
        let (app, blocking) = (app.clone(), spawner.clone());
        let (data, history, notifier, time) = (data.clone(), history.clone(), notifier.clone(), clock.now());
        spawner.spawn(Box::pin(async move {
            blocking
                .run_blocking(Box::new(move || {
                    let settings = app.settings();
                    let options = settings.defaults.general.toast.clone();
                    crate::recover::run(
                        &data,
                        &settings.screenshots_dir,
                        time,
                        history.as_deref(),
                        notifier.as_ref(),
                        options,
                        processes().as_ref(),
                    );
                }))
                .await;
        }));
    }

    // Startup requests run in order. `-autoclose` quits once they and the tasks they started are done.
    // Without `-silent`, a plain start opens the main window.
    if startup.is_empty() && !args.silent && !args.autoclose {
        dispatch(Action::OpenMainWindow);
    }
    {
        let app = app.clone();
        let importer = importer.clone();
        let quit_tx = quit_tx.clone();
        let autoclose = args.autoclose;
        let mut events = app.events();
        let (uploaders, host_deps, accounts, blocking) = (uploaders.clone(), host_deps.clone(), accounts.clone(), spawner.clone());
        spawner.spawn(Box::pin(async move {
            let settings_app = app.clone();
            blocking
                .run_blocking(Box::new(move || {
                    let _one_at_a_time = accounts.lock().unwrap_or_else(|e| e.into_inner());
                    crate::uploads::apply_accounts(&uploaders, &settings_app.settings().hosts, &host_deps);
                }))
                .await;
            let mut pending: std::collections::HashSet<laqta_ports::TaskId> = Default::default();
            for request in crate::requests::grouped(startup) {
                match run_request(&app, &importer, request).await {
                    Ok(None) => {
                        let _ = quit_tx.send(());
                        return;
                    }
                    Ok(Some(ids)) => pending.extend(ids),
                    Err(e) => tracing::warn!("startup request failed: {e}"),
                }
            }
            if !autoclose {
                return;
            }
            // A recording's file reaches Task as a new task when it stops, so new tasks join the wait.
            while !pending.is_empty() || app.is_recording() {
                match events.recv().await {
                    Ok(laqta_ports::TaskEvent::StatusChanged { id, status }) if status.is_settled() => {
                        pending.remove(&id);
                    }
                    Ok(laqta_ports::TaskEvent::StatusChanged { id, status: laqta_ports::TaskStatus::InQueue }) => {
                        pending.insert(id);
                    }
                    Ok(_) => {}
                    // Events were dropped, so `pending` may hold tasks that ended or miss new ones:
                    // take the list from Task itself.
                    Err(async_broadcast::RecvError::Overflowed(_)) => pending = app.unfinished_tasks().into_iter().collect(),
                    Err(async_broadcast::RecvError::Closed) => break,
                }
            }
            let _ = quit_tx.send(());
        }));
    }

    // On KDE Plasma the highlighter is a KWin script, which would outlive Laqta.
    let highlighter = platform.highlighter.clone();
    if std::env::var_os("LAQTA_NO_GPUI").is_some_and(|v| v == "1") {
        drop(ui_rx);
        let _ = quit_rx.recv();
        let _ = highlighter.set_enabled(false);
        crate::name_counter::save(&app, &name_counter);
    } else {
        // Quit from any source (tray, IPC, hotkey) reaches the GPUI loop.
        let ui_quit = ui.clone();
        let finishing = app.clone();
        let counter = name_counter.clone();
        std::thread::Builder::new()
            .name("laqta-quit".into())
            .spawn(move || {
                let _ = quit_rx.recv();
                wait_for_recording(&finishing, &quit_rx);
                let _ = highlighter.set_enabled(false);
                // The last capture's number may not be written yet.
                crate::name_counter::save(&finishing, &counter);
                ui_quit.quit();
            })
            .map_err(|e| e.to_string())?;
        let updater = Arc::new(crate::updates::Updater::new(data.clone()));
        if !args.sandbox && !args.autoclose {
            let (app, data, notifier) = (app.clone(), data.clone(), notifier.clone());
            let watch = move || {
                let tell = |release: &laqta_update::Release| {
                    let toast = crate::updates::notice(release, app.settings().defaults.general.toast.clone());
                    if let Err(error) = notifier.toast(toast) {
                        tracing::warn!(%error, "the update notice was not shown");
                    }
                };
                crate::updates::watch(&data, || app.settings().check_updates, &update_watch, tell);
            };
            if let Err(error) = std::thread::Builder::new().name("laqta-updates".into()).spawn(watch) {
                tracing::warn!(%error, "no daily update check");
            }
        }
        let quit_ui = quit_tx.clone();
        let services = UiServices {
            encoder_works: encoder_works(probe_media),
            hotkey_report: Arc::new(|| hotkey_reports().lock().unwrap_or_else(|e| e.into_inner()).clone()),
            default_settings: Arc::new(default_settings),
            configure_shortcuts: cfg!(target_os = "linux").then(|| {
                let hotkeys = hotkeys.clone();
                Arc::new(move || {
                    if let Err(e) = hotkeys.configure() {
                        tracing::warn!("cannot open the desktop's shortcut settings: {e}");
                    }
                }) as Arc<dyn Fn() + Send + Sync>
            }),
            bind_command: bind_command(&args),
            free_print_screen: {
                #[cfg(windows)]
                let free: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>> =
                    Some(Arc::new(|| laqta_platform_windows::set_print_screen_for_snipping(false).map_err(|e| e.to_string())));
                #[cfg(not(windows))]
                let free: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>> = None;
                free
            },
            hold_hotkeys: {
                let (app, hotkeys, registered, hotkey_dispatch, spawner) =
                    (app.clone(), hotkeys.clone(), registered.clone(), hotkey_dispatch.clone(), spawner.clone());
                Arc::new(move |held| {
                    if HOTKEYS_HELD.swap(held, std::sync::atomic::Ordering::SeqCst) == held || !use_hotkeys || !hotkeys.grabs_keys() {
                        return;
                    }
                    // Releases the grabs for the recording, or registers them again after it. Each run reads the
                    // flag under the lock, so the last one leaves the right state.
                    let (app, hotkeys, registered, hotkey_dispatch) =
                        (app.clone(), hotkeys.clone(), registered.clone(), hotkey_dispatch.clone());
                    let blocking = spawner.clone();
                    spawner.spawn(Box::pin(async move {
                        blocking
                            .run_blocking(Box::new(move || {
                                sync_hotkeys(&app, hotkeys.as_ref(), &registered, hotkey_dispatch);
                            }))
                            .await;
                    }));
                })
            },
            record_keys: cfg!(windows).then(|| {
                let hotkeys = hotkeys.clone();
                Arc::new(move |on_chord: laqta_ports::ChordCallback| match hotkeys.record_keys(on_chord) {
                    Ok(recording) => Some(recording),
                    Err(e) => {
                        tracing::warn!("cannot record special keys: {e}");
                        None
                    }
                }) as Arc<dyn Fn(laqta_ports::ChordCallback) -> Option<laqta_ports::KeyRecording> + Send + Sync>
            }),
            app: app.clone(),
            history: history.clone(),
            shell: platform.shell.clone(),
            clock: clock.clone(),
            host: stubs::host_info(),
            dispatch: dispatch.clone(),
            save_settings: save_settings.clone(),
            data_dir: data.clone(),
            uploaders: uploaders.clone(),
            secrets: platform.secrets.clone(),
            prompt: Arc::new(ui.clone()),
            native_window: Arc::new(native_window),
            excludes_from_capture: Arc::new(excludes_from_capture),
            monitors: platform.monitors.clone(),
            display_key: Arc::new(display_key),
            permissions: permissions(),
            fonts: fonts.clone(),
            spawner: spawner.clone(),
            codecs: laqta_imaging::Codecs::builtin(),
            import_sharex: {
                let importer = importer.clone();
                Arc::new(move |path: std::path::PathBuf| importer.sharex(&path))
            },
            import_history: {
                let history = history.clone();
                Arc::new(move |path: &std::path::Path| {
                    let history = history.as_deref().ok_or("History is turned off.")?;
                    laqta_library::import_sharex_history_file(history, path).map_err(|e| e.to_string())
                })
            },
            export_backup: {
                let (data, history) = (data.clone(), history.clone());
                Arc::new(move |to: &std::path::Path| {
                    laqta_library::export_archive(&data, to, history.as_deref()).map_err(|e| e.to_string())
                })
            },
            stage_backup: {
                let data = data.clone();
                Arc::new(move |from: &std::path::Path| laqta_library::stage_archive(from, &data).map_err(|e| e.to_string()))
            },
            remote_storages: {
                let app = app.clone();
                let deps = host_deps.clone();
                Arc::new(move || laqta_upload::remote_storages(&app.settings().hosts, &deps))
            },
            models: Arc::new(crate::models::Models { data: data.clone(), options: model_options.clone(), system_ocr }),
            check_update: {
                let updater = updater.clone();
                Arc::new(move || {
                    let updater = updater.clone();
                    Box::pin(async move { updater.check().await })
                })
            },
            install_update: {
                let quit = quit_ui.clone();
                Arc::new(move |progress| {
                    let (updater, quit) = (updater.clone(), quit.clone());
                    Box::pin(async move {
                        updater.install(progress).await?;
                        let _ = quit.send(());
                        Ok(())
                    })
                })
            },
            analyzer_models: {
                let secrets = platform.secrets.clone();
                let cloud_options = cloud_options.clone();
                Arc::new(move |base_url: String, key: Option<String>| {
                    let secrets = secrets.clone();
                    let cloud_options = cloud_options.clone();
                    Box::pin(async move {
                        // The stored key goes only to the saved analyzer address, never to one typed here.
                        let saved = cloud_options.read().map(|o| o.analyzer.base_url.clone()).unwrap_or_default();
                        let key = key.or_else(|| {
                            if stored_key_allowed(&base_url, &saved) { secrets.get(laqta_cloud::ANALYZER_KEY).ok().flatten() } else { None }
                        });
                        let transport = laqta_cloud::http();
                        laqta_http::run(async move { laqta_cloud::list_models(&transport, &base_url, key.as_deref()).await })
                            .await
                            .map_err(|e| e.to_string())
                    })
                })
            },
            sxie_read: {
                let assets = data.join(crate::imports::EFFECTS_DIR);
                Arc::new(move |path: &std::path::Path| {
                    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
                    laqta_import::import_sxie(&bytes, &assets).map_err(|e| e.to_string())
                })
            },
            sxie_write: Arc::new(|preset: &laqta_domain::effects::Preset| laqta_import::write_sxie(preset).map_err(|e| e.to_string())),
            // A switch the user flips settles the first-run default: a retry must not undo their choice.
            autostart: Arc::new(UserAutostart { inner: platform.autostart.clone(), marker: data.join(AUTOSTART_MARKER) }),
            integration: platform.integration.clone(),
            add_custom_uploader: {
                let importer = importer.clone();
                Arc::new(move |path: &std::path::Path| importer.uploader(path))
            },
            remove_custom_uploader: {
                let (uploaders, app, save) = (uploaders.clone(), app.clone(), save_settings.clone());
                let dir = data.join("uploaders");
                Arc::new(move |id: String| {
                    crate::uploads::remove_custom(&uploaders, &dir, &id)?;
                    // Its file is gone, so the saved settings stop sending uploads to it now, saved or not in a window.
                    let mut settings = app.settings();
                    // The removal is done; a save that fails is retried by the window's own save, which forgets it too.
                    if settings.forget_destination(&default_settings().defaults.upload, &id)
                        && let Err(error) = save(settings)
                    {
                        tracing::warn!(%error, "the settings still name a removed uploader");
                    }
                    Ok(())
                })
            },
        };
        laqta_ui::run(services, ui_rx);
    }
    tracing::info!("Laqta exiting");
    #[cfg(windows)]
    laqta_platform_windows::shutdown(); // removes the tray icon, so Explorer leaves no ghost
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use laqta_ports::{HotkeyCallback, HotkeyRegistrar, PortError};

    use super::*;

    #[test]
    fn display_keys_are_the_ones_gpui_makes() {
        let id = |id: &str| laqta_domain::MonitorId(id.into());
        let uuid = |text: &str| DisplayKey::Uuid(uuid::Uuid::parse_str(text).unwrap().as_u128());
        assert_eq!(wayland_key(&id("HEADLESS-1")), uuid("2a7561af-ca51-5fd2-87f5-b2adb357cf87"));
        assert_eq!(windows_key(&id(r"\\.\DISPLAY1")), uuid("78692035-3a04-52f3-a2bf-1133155ae828"));
        assert_eq!(mac_key(&id("69733248")), Some(DisplayKey::Id(69733248)));
        assert_eq!(mac_key(&id("portal")), None);
    }

    #[test]
    fn a_failed_action_says_why_without_the_error_kind() {
        let error = laqta_ports::AppError::Unsupported("clipboard is empty".into());
        let toast = action_failed(Action::ClipboardUpload, &error, Default::default());
        assert_eq!(toast.body, "Clipboard is empty");
    }

    #[derive(Default)]
    struct Grabbing {
        released: AtomicUsize,
    }

    impl HotkeyRegistrar for Grabbing {
        fn register(&self, _: &[(KeyChord, Action)], _: HotkeyCallback) -> Vec<(KeyChord, Result<(), PortError>)> {
            Vec::new()
        }
        fn unregister_all(&self) {
            self.released.fetch_add(1, Ordering::SeqCst);
        }
        fn grabs_keys(&self) -> bool {
            true
        }
    }

    #[derive(Default)]
    struct SignIn {
        on: std::sync::atomic::AtomicBool,
        sets: AtomicUsize,
        /// The `elevated` argument of the last `set_enabled_elevated`.
        elevated: Mutex<Option<bool>>,
        /// Attempts to turn it on that fail before one succeeds.
        failures: AtomicUsize,
        unsupported: std::sync::atomic::AtomicBool,
    }

    impl laqta_ports::Autostart for SignIn {
        fn is_enabled(&self) -> Result<bool, PortError> {
            Ok(self.on.load(Ordering::SeqCst))
        }
        fn set_enabled(&self, enabled: bool, _: &std::path::Path) -> Result<(), PortError> {
            self.sets.fetch_add(1, Ordering::SeqCst);
            if self.unsupported.load(Ordering::SeqCst) {
                return Err(PortError::Unsupported("not an app bundle".into()));
            }
            if self.failures.load(Ordering::SeqCst) > 0 {
                self.failures.fetch_sub(1, Ordering::SeqCst);
                return Err(PortError::Failed("busy".into()));
            }
            self.on.store(enabled, Ordering::SeqCst);
            Ok(())
        }
        fn set_enabled_elevated(&self, enabled: bool, elevated: bool, exe: &std::path::Path) -> Result<(), PortError> {
            *self.elevated.lock().unwrap() = Some(elevated);
            self.set_enabled(enabled, exe)
        }
    }

    /// Turning `run_as_admin` on or off moves an entry that is on to the matching kind, and leaves one that is off alone.
    #[test]
    fn the_sign_in_entry_follows_run_as_admin_only_while_it_is_on() {
        let exe = std::path::Path::new("/opt/laqta/laqta");
        let off = SignIn::default();
        sync_autostart_kind(&off, true, exe);
        assert_eq!(off.sets.load(Ordering::SeqCst), 0);
        assert!(!off.on.load(Ordering::SeqCst));

        let on = SignIn::default();
        on.on.store(true, Ordering::SeqCst);
        sync_autostart_kind(&on, true, exe);
        assert_eq!(*on.elevated.lock().unwrap(), Some(true));
        sync_autostart_kind(&on, false, exe);
        assert_eq!(*on.elevated.lock().unwrap(), Some(false));
        assert!(on.on.load(Ordering::SeqCst), "it stays on");
    }

    /// A change that cannot be made (creating the task needs administrator rights) is only logged.
    #[test]
    fn a_failed_move_of_the_sign_in_entry_leaves_it_on() {
        let sign_in = SignIn::default();
        sign_in.on.store(true, Ordering::SeqCst);
        sign_in.failures.store(1, Ordering::SeqCst);
        sync_autostart_kind(&sign_in, true, std::path::Path::new("/opt/laqta/laqta"));
        assert!(sign_in.on.load(Ordering::SeqCst));
        assert_eq!(sign_in.sets.load(Ordering::SeqCst), 1);
    }

    /// The FFmpeg path is read at each call, so a saved change reaches the next recording.
    #[test]
    fn the_shared_reader_sees_a_later_write() {
        let cell = Arc::new(std::sync::RwLock::new("old".to_owned()));
        let read = shared_reader(cell.clone());
        assert_eq!(read(), "old");
        *cell.write().unwrap() = "new".to_owned();
        assert_eq!(read(), "new");
    }

    /// The first run of a new install turns sign-in start on, once: turned off later, it stays off.
    #[test]
    fn a_new_install_starts_at_sign_in_once() {
        let dir = tempfile::tempdir().unwrap();
        let sign_in = SignIn::default();
        let exe = std::path::Path::new("/opt/laqta/laqta");

        autostart_first_run(&sign_in, dir.path(), true, true, exe);
        assert!(sign_in.on.load(Ordering::SeqCst));
        assert!(dir.path().join(AUTOSTART_MARKER).exists());

        sign_in.on.store(false, Ordering::SeqCst);
        let sets = sign_in.sets.load(Ordering::SeqCst);
        autostart_first_run(&sign_in, dir.path(), true, true, exe);
        assert!(!sign_in.on.load(Ordering::SeqCst), "the user's choice stays");
        assert_eq!(sign_in.sets.load(Ordering::SeqCst), sets);
    }

    fn rejection(chord: KeyChord, current: bool) -> laqta_ports::Rejection {
        laqta_ports::Rejection::new(vec![chord], "cancelled".to_owned(), move || current)
    }

    /// A rejection of a registration that was replaced is stale even with the same chords (a remap
    /// that kept them): it changes nothing.
    #[test]
    fn a_rejection_of_a_replaced_registration_with_the_same_chords_changes_nothing() {
        let _report = REPORT.lock().unwrap_or_else(|e| e.into_inner());
        let chord: KeyChord = "Ctrl+Shift+F6".parse().expect("a chord");
        let registered: RegisteredBindings = Arc::new(Mutex::new(Some(vec![(chord, Action::ActiveWindow)])));
        *hotkey_reports().lock().unwrap() = laqta_ui::HotkeyReport { registered: vec![chord], ..Default::default() };

        reject_hotkeys(&registered, &rejection(chord, false));

        assert!(registered.lock().unwrap().is_some(), "the newer registration stays cached");
        assert_eq!(hotkey_reports().lock().unwrap().registered, vec![chord]);
    }

    /// A re-registration that refused one chord of several marks only that one as failed.
    #[test]
    fn a_rejection_of_some_chords_fails_only_those() {
        let _report = REPORT.lock().unwrap_or_else(|e| e.into_inner());
        let kept: KeyChord = "Ctrl+Shift+F9".parse().expect("a chord");
        let refused: KeyChord = "Ctrl+Shift+F10".parse().expect("a chord");
        let registered: RegisteredBindings = Arc::new(Mutex::new(Some(vec![(kept, Action::PrintScreen), (refused, Action::ActiveWindow)])));
        *hotkey_reports().lock().unwrap() = laqta_ui::HotkeyReport { registered: vec![kept, refused], ..Default::default() };

        reject_hotkeys(&registered, &rejection(refused, true));

        let report = hotkey_reports().lock().unwrap().clone();
        assert_eq!(report.registered, vec![kept]);
        assert_eq!(report.failed, vec![(refused, "cancelled".to_owned())]);
        assert!(registered.lock().unwrap().is_none(), "the next sync tries again");
    }

    /// A rejection that comes after a newer registration with other chords is stale: it changes nothing.
    #[test]
    fn a_stale_rejection_leaves_a_newer_registration_alone() {
        let _report = REPORT.lock().unwrap_or_else(|e| e.into_inner());
        let old: KeyChord = "Ctrl+Shift+F7".parse().expect("a chord");
        let new: KeyChord = "Ctrl+Shift+F8".parse().expect("a chord");
        let registered: RegisteredBindings = Arc::new(Mutex::new(Some(vec![(new, Action::PrintScreen)])));
        *hotkey_reports().lock().unwrap() = laqta_ui::HotkeyReport { registered: vec![new], ..Default::default() };

        reject_hotkeys(&registered, &rejection(old, true));

        assert!(registered.lock().unwrap().is_some(), "the newer registration stays cached");
        assert_eq!(hotkey_reports().lock().unwrap().registered, vec![new]);
    }

    /// Portable copies and existing profiles are left as they are, and so remembered.
    #[test]
    fn portable_copies_and_existing_profiles_keep_their_sign_in_setting() {
        for (installed, new_profile) in [(false, true), (true, false)] {
            let dir = tempfile::tempdir().unwrap();
            let sign_in = SignIn::default();
            autostart_first_run(&sign_in, dir.path(), installed, new_profile, std::path::Path::new("/x"));
            assert_eq!(sign_in.sets.load(Ordering::SeqCst), 0, "installed={installed} new={new_profile}");
            // A portable copy leaves the marker to the installed copy that may share its folder.
            assert_eq!(dir.path().join(AUTOSTART_MARKER).exists(), installed, "installed={installed} new={new_profile}");
        }
    }

    /// A failed attempt is tried again at the next start, by then with a settings file; once it
    /// succeeds the user's later choice stands.
    #[test]
    fn a_failed_sign_in_default_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let sign_in = SignIn { failures: AtomicUsize::new(1), ..Default::default() };
        let exe = std::path::Path::new("/opt/laqta/laqta");

        autostart_first_run(&sign_in, dir.path(), true, true, exe);
        assert!(!sign_in.on.load(Ordering::SeqCst));
        autostart_first_run(&sign_in, dir.path(), true, false, exe);
        assert!(sign_in.on.load(Ordering::SeqCst), "the second start turns it on");

        sign_in.on.store(false, Ordering::SeqCst);
        autostart_first_run(&sign_in, dir.path(), true, false, exe);
        assert!(!sign_in.on.load(Ordering::SeqCst), "the user's choice stays");
        assert_eq!(sign_in.sets.load(Ordering::SeqCst), 2);
    }

    /// A copy that can't start at sign-in (a macOS binary outside the app) leaves the default to
    /// the app installed later in the same folder, even once a profile exists.
    #[test]
    fn an_unsupported_copy_leaves_the_sign_in_default_to_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let exe = std::path::Path::new("/opt/laqta/laqta");
        let bare = SignIn { unsupported: true.into(), ..Default::default() };
        autostart_first_run(&bare, dir.path(), true, true, exe);

        let app = SignIn::default();
        autostart_first_run(&app, dir.path(), true, false, exe);
        assert!(app.on.load(Ordering::SeqCst));
    }

    /// Portable data goes beside the file the copy is kept as; an AppImage's mount is never that file.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_appimage_is_portable_by_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        let plain = crate::cli::Args::default();
        let (image, default) = (dir.path().join("laqta-portable.AppImage"), dir.path().join("default"));
        let own = dir.path().join("LaqtaData");
        assert_eq!(own_data_dir(Some(&image), false, &default), own);
        // Up to 0.3.0 its data went to the default folder: a profile there is kept until it has its own.
        std::fs::create_dir(&default).unwrap();
        std::fs::write(default.join("settings.json"), "{}").unwrap();
        assert_eq!(own_data_dir(Some(&image), false, &default), default);
        assert!(!installed_with(&plain, &image, &default), "portable wherever its data is");
        assert!(installed_with(&plain, &dir.path().join("Laqta.AppImage"), &default));
        assert_eq!(own_data_dir(Some(&dir.path().join("Laqta.AppImage")), true, &default), default);
        assert_eq!(own_data_dir(Some(&dir.path().join("laqta-portable")), false, &default), own, "not an AppImage");
        std::fs::create_dir(&own).unwrap();
        assert_eq!(own_data_dir(Some(&image), false, &default), own);
        assert!(!installed_copy(&plain, &image));
        assert_eq!(portable_dir(&dir.path().join("Laqta.AppImage")), Some(dir.path().join("LaqtaData")));
        assert!(own_file().is_some_and(|file| file == std::env::current_exe().unwrap()), "outside an AppImage, the executable");
    }

    /// A portable copy counts as portable even where its data falls back to the default folder.
    #[test]
    fn only_a_plain_copy_counts_as_installed() {
        let dir = tempfile::tempdir().unwrap();
        let plain = crate::cli::Args::default();
        assert!(installed_copy(&plain, &dir.path().join("laqta")));
        assert!(!installed_copy(&plain, &dir.path().join("laqta-portable.exe")));
        assert!(!installed_copy(&crate::cli::Args { portable: true, ..Default::default() }, &dir.path().join("laqta")));
        assert!(!installed_copy(&crate::cli::Args { sandbox: true, ..Default::default() }, &dir.path().join("laqta")));
        std::fs::write(dir.path().join("portable"), b"").unwrap();
        assert!(!installed_copy(&plain, &dir.path().join("laqta")));
    }

    /// A version 1 profile saved the old tray default, a capture, and moves to opening the window.
    /// Another saved action (set by hand in the file) stays.
    #[test]
    fn a_tray_click_in_an_old_profile_opens_the_main_window() {
        for (saved, loaded) in [("PrintScreen", Action::OpenMainWindow), ("RectangleRegion", Action::RectangleRegion)] {
            let dir = tempfile::tempdir().unwrap();
            let file = format!(r#"{{"version": 1, "tray_click": "{saved}"}}"#);
            std::fs::write(dir.path().join("settings.json"), file).unwrap();
            let settings = load_settings(&SettingsStore::new(dir.path().to_path_buf()));
            assert_eq!(settings.tray_click, loaded, "saved {saved}");
            assert_eq!(settings.version, SETTINGS_VERSION);
        }
    }

    /// Shortcuts refused at sign-in are tried again until the desktop takes them, then no more.
    #[test]
    fn refused_shortcuts_are_tried_again_until_they_register() {
        let waits = [std::time::Duration::ZERO; 3];
        let mut tries = 0;
        assert!(retry_hotkeys(&waits, || {
            tries += 1;
            tries < 2
        }));
        assert_eq!(tries, 2);
        let mut tries = 0;
        assert!(!retry_hotkeys(&waits, || {
            tries += 1;
            true
        }));
        assert_eq!(tries, 3, "a desktop without the portal is not asked forever");
    }

    /// A session that came up late is taken as it is; one for other bindings is not.
    #[test]
    fn a_session_that_came_up_late_is_kept() {
        struct Late(Vec<(KeyChord, Action)>);
        impl HotkeyRegistrar for Late {
            fn register(&self, _: &[(KeyChord, Action)], _: HotkeyCallback) -> Vec<(KeyChord, Result<(), PortError>)> {
                Vec::new()
            }
            fn serves(&self, bindings: &[(KeyChord, Action)]) -> bool {
                self.0 == bindings
            }
        }
        let _report = REPORT.lock().unwrap_or_else(|e| e.into_inner());
        let chord: KeyChord = "Ctrl+1".parse().unwrap();
        let bindings = vec![(chord, Action::PrintScreen)];
        let late = Late(bindings.clone());
        *hotkey_reports().lock().unwrap() = laqta_ui::HotkeyReport {
            unsupported: Some("did not answer".into()),
            failed: vec![(chord, "gone".into())],
            ..Default::default()
        };
        let mut current = None;
        assert!(!restore_hotkeys(&mut current, Vec::new(), &late));
        assert!(restore_hotkeys(&mut current, bindings.clone(), &late));
        assert_eq!(current, Some(bindings.clone()));
        let report = hotkey_reports().lock().unwrap().clone();
        assert_eq!((report.registered, report.failed.len(), report.unsupported), (vec![chord], 0, None));
        assert!(!restore_hotkeys(&mut current, bindings, &late), "already registered");
    }

    /// Turning the shortcuts off from the tray or a hotkey goes through the save path: the next start reads it.
    #[test]
    fn a_toggled_shortcuts_switch_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::new(dir.path().to_path_buf()));
        let saved: crate::imports::SaveSettings = {
            let store = store.clone();
            Arc::new(move |s: Settings| {
                store.save(&s, SETTINGS_VERSION, jiff::civil::date(2026, 11, 14).at(9, 0, 0, 0)).map_err(|e| e.to_string())
            })
        };
        let mut settings = default_settings();
        settings.disable_hotkeys = true;
        assert!(persist_hotkey_toggle(settings, &saved));
        assert!(load_settings(&store).disable_hotkeys, "still off after a restart");

        let failing: crate::imports::SaveSettings = Arc::new(|_| Err("disk full".to_owned()));
        assert!(!persist_hotkey_toggle(default_settings(), &failing), "a failed save is reported so the caller registers itself");
    }

    /// A relative or empty folder, or an interval out of bounds, in an old file is repaired at load, so
    /// the save path's validation never blocks a save that is not the user's own edit.
    #[test]
    fn a_file_that_validation_would_refuse_is_repaired_at_load() {
        let dir = tempfile::tempdir().unwrap();
        let mut bad = default_settings();
        bad.screenshots_dir = "Shots/Laqta".into();
        bad.defaults.screenshots_dir = Some("".into());
        bad.workflows[0].patch.screenshots_dir = Some("shots".into());
        bad.auto_capture.interval_ms = 5;
        let store = SettingsStore::new(dir.path().to_path_buf());
        store.save(&bad, SETTINGS_VERSION, jiff::civil::date(2026, 11, 14).at(9, 0, 0, 0)).unwrap();

        let loaded = load_settings(&store);
        // A folder the user wrote relative is taken from the home folder, as earlier versions did.
        assert_eq!(loaded.screenshots_dir, dirs::home_dir().unwrap().join("Shots/Laqta"));
        assert_eq!(loaded.defaults.screenshots_dir, None);
        assert_eq!(loaded.workflows[0].patch.screenshots_dir, None);
        assert_eq!(loaded.auto_capture.interval_ms, AutoCaptureOptions::MIN_INTERVAL_MS);
        assert!(laqta_domain::settings::validate(&loaded).is_empty());
    }

    /// The tests that set the shared hotkey report take turns.
    static REPORT: Mutex<()> = Mutex::new(());

    /// A bind the desktop turned down after `register` said yes: the chords show as failed, and the
    /// cache is cleared so the next save registers them again.
    #[test]
    fn a_rejected_bind_shows_the_chords_as_failed() {
        let _report = REPORT.lock().unwrap_or_else(|e| e.into_inner());
        let chord: KeyChord = "Ctrl+Shift+F9".parse().expect("a chord");
        let registered: RegisteredBindings = Arc::new(Mutex::new(Some(vec![(chord, Action::PrintScreen)])));
        *hotkey_reports().lock().unwrap() = laqta_ui::HotkeyReport { registered: vec![chord], ..Default::default() };

        reject_hotkeys(&registered, &rejection(chord, true));

        assert!(registered.lock().unwrap().is_none(), "the next sync registers again");
        let report = hotkey_reports().lock().unwrap().clone();
        assert!(report.registered.is_empty());
        assert_eq!(report.failed, vec![(chord, "cancelled".to_owned())]);
    }

    /// A partial registration is cached as `None`, yet its other chords are still grabbed: recording
    /// releases them all the same.
    #[test]
    fn recording_releases_a_partial_registration() {
        let hotkeys = Grabbing::default();
        let mut current = None;
        release_for_recording(&mut current, &hotkeys);
        assert_eq!(hotkeys.released.load(Ordering::SeqCst), 1);
        assert!(current.is_none());
    }

    /// The stored analyzer key goes only to the saved address, however the address is typed.
    #[test]
    fn the_stored_analyzer_key_goes_only_to_the_saved_address() {
        let saved = "https://api.example.com/v1";
        assert!(stored_key_allowed("https://api.example.com/v1", saved));
        assert!(stored_key_allowed("https://api.example.com/v1/", saved));
        assert!(!stored_key_allowed("https://evil.example.com/v1", saved));
        assert!(!stored_key_allowed("https://api.example.com.evil.net/v1", saved));
        assert!(!stored_key_allowed("https://api.example.com/v1", ""));
        assert!(!stored_key_allowed("", ""));
    }
}
