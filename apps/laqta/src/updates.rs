//! "Check for updates": the latest GitHub release, installed in place where this copy can replace
//! itself (`laqta_update::install::Installer`). This module runs what the crate decides: the downloads
//! on the HTTP runtime, the file work and the commands on the caller's executor. Laqta quits after a
//! successful install and the new version opens in its place.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use laqta_domain::workflow::{ToastClickAction, ToastOptions};
use laqta_ports::Toast;
use laqta_update::install::{self, Installer, Platform, Staging};
use laqta_update::{HttpFetcher, ProgressCallback, Release, UpdateError, Version};

fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| unreachable!("the crate version parses"))
}

/// What the last check found: the release, and how this copy installs it (`None`: it can't).
#[derive(Clone, Debug)]
struct Found {
    release: Release,
    installer: Option<Installer>,
}

/// The settings window's "Check for updates" and "Install and restart": what the last check found,
/// and one install at a time (a second would clear the first one's staging folder).
#[derive(Debug)]
pub struct Updater {
    data: PathBuf,
    found: Mutex<Option<Found>>,
    installing: AtomicBool,
}

impl Updater {
    pub fn new(data: PathBuf) -> Updater {
        Updater { data, found: Mutex::new(None), installing: AtomicBool::new(false) }
    }

    /// The settings line, and whether this copy can install what was found.
    pub async fn check(&self) -> Result<(String, bool), String> {
        let release = laqta_http::run(check()).await?;
        let installer = installer();
        let line = describe(release.as_ref(), installer.is_some(), runs_from_appimage());
        let installable = release.is_some() && installer.is_some();
        if let Ok(mut slot) = self.found.lock() {
            *slot = release.map(|release| Found { release, installer });
        }
        Ok((line, installable))
    }

    /// Installs what the last check found, the way that check said it would. `progress` gets the download's bytes so
    /// far and the total when known. The caller quits Laqta on `Ok`.
    pub async fn install(&self, progress: ProgressCallback) -> Result<(), String> {
        let found = self.found.lock().ok().and_then(|slot| slot.clone()).ok_or("check for updates first")?;
        let installer = found.installer.ok_or("this copy doesn't update itself; download the new version instead")?;
        let _installing = self.begin().ok_or("an update is already being installed")?;
        install(found.release, self.data.clone(), installer, progress).await
    }

    /// Claims the one install slot; the guard frees it on every way out, a panic included.
    fn begin(&self) -> Option<Installing<'_>> {
        (!self.installing.swap(true, Ordering::AcqRel)).then_some(Installing(&self.installing))
    }
}

struct Installing<'a>(&'a AtomicBool);

impl Drop for Installing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Where the daily check is noted (`laqta_update::CheckNote`).
const NOTE: &str = "update-check";
/// The first check waits for start-up to be over.
const FIRST_LOOK: Duration = Duration::from_secs(60);
/// A check that failed is tried again after this.
const RETRY: Duration = Duration::from_secs(3600);

/// Checks for an update once a day while `on` answers true, and passes each newer release to `tell` once. It wakes
/// only when a check is due: while checks are off it waits for `changed`, which the settings save signals. Returns when
/// `changed` has no sender left; until then it needs a thread of its own.
pub fn watch(data: &Path, on: impl Fn() -> bool, changed: &std::sync::mpsc::Receiver<()>, tell: impl Fn(&Release)) {
    use std::sync::mpsc::RecvTimeoutError;
    let note = data.join(NOTE);
    let mut wait = FIRST_LOOK;
    loop {
        if !on() {
            if changed.recv().is_err() {
                return;
            }
            continue;
        }
        let due = Duration::from_secs(read(&note).due_in(jiff::Timestamp::now().as_second()));
        match changed.recv_timeout(wait.max(due)) {
            Ok(()) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if !on() {
            continue;
        }
        let now = jiff::Timestamp::now().as_second();
        let checked = daily(&note, now, || futures_lite::future::block_on(laqta_http::run(check())), &tell);
        wait = if checked { Duration::ZERO } else { RETRY };
    }
}

fn read(note: &Path) -> laqta_update::CheckNote {
    laqta_update::CheckNote::parse(&std::fs::read_to_string(note).unwrap_or_default())
}

/// The daily check, when it is due. False when it failed, or its note can't be kept, to be tried again later: a
/// check whose note is lost would otherwise be due again at once.
fn daily(note: &Path, now: i64, check: impl FnOnce() -> Result<Option<Release>, String>, tell: &dyn Fn(&Release)) -> bool {
    let mut noted = read(note);
    if noted.due_in(now) > 0 {
        return true;
    }
    let release = match check() {
        Ok(release) => release,
        Err(error) => {
            tracing::info!(%error, "the daily update check failed");
            return false;
        }
    };
    let new = noted.record(now, release.as_ref()).cloned();
    // Noted first: a note that can't be kept would tell of the same release at every check.
    if let Err(error) = std::fs::write(note, noted.to_text()) {
        tracing::warn!(%error, "the daily update check can't be noted");
        return false;
    }
    if let Some(release) = new {
        tell(&release);
    }
    true
}

/// The notice that `release` is out.
pub fn notice(release: &Release, options: ToastOptions) -> Toast {
    Toast {
        title: format!("Laqta {} is available", release.tag),
        body: "Click to see what's new. Settings has the update, under General.".to_owned(),
        image: None,
        path: None,
        url: Some(release.url.clone()),
        options: ToastOptions { duration_ms: options.duration_ms.max(8000), left_click: ToastClickAction::OpenUrl, ..options },
    }
}

/// The latest release, if it is newer than this copy.
pub async fn check() -> Result<Option<Release>, String> {
    let current = current();
    let fetcher = HttpFetcher::new(&current);
    laqta_update::check(&fetcher, &current).await.map_err(|e| e.to_string())
}

/// The settings line for what the check found. `can_install`: this copy replaces itself.
/// `appimage`: it runs from an AppImage (one in a folder this user can't write to lands here).
fn describe(release: Option<&Release>, can_install: bool, appimage: bool) -> String {
    match release {
        None => format!("Laqta {} is up to date.", env!("CARGO_PKG_VERSION")),
        Some(r) if can_install => format!("Laqta {} is available ({}). Install it from here.", r.tag, r.url),
        Some(r) if cfg!(any(windows, target_os = "macos")) || appimage => {
            format!("Laqta {} is available. This copy doesn't update itself: download it from {}", r.tag, r.url)
        }
        Some(r) => format!("Laqta {} is available: {}. Update through your package manager or download it there.", r.tag, r.url),
    }
}

fn var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from)
}

/// How this copy updates itself; `None` when something else updates it.
fn installer() -> Option<Installer> {
    let exe = std::env::current_exe().ok()?;
    Installer::detect(Platform::current(), &exe, var("APPIMAGE").as_deref(), var("APPDIR").as_deref())
}

fn runs_from_appimage() -> bool {
    std::env::current_exe().is_ok_and(|exe| install::runs_from_appimage(&exe, var("APPDIR").as_deref()))
}

/// Downloads `release` and puts it in place. Only the downloads run on the HTTP runtime
/// (`laqta_http::run`, which needs owned, `'static` work); staging, unpacking, swapping and the
/// process starts block, so they stay on the caller's executor and never hold up uploads.
async fn install(release: Release, data: PathBuf, installer: Installer, progress: ProgressCallback) -> Result<(), String> {
    let text = |e: UpdateError| e.to_string();
    match installer {
        Installer::Velopack { update_exe } => {
            let dir = data.join("updates");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let package = laqta_http::run(async move { laqta_update::download_windows_update(&fetcher(), &release, &dir, progress).await })
                .await
                .map_err(text)?;
            let (program, args) = laqta_update::velopack_apply_command(&update_exe, &package);
            Command::new(program).args(args).spawn().map_err(|e| format!("can't start the installer: {e}"))?;
        }
        Installer::AppImage { image } => {
            let staging = Staging::beside(&image).map_err(text)?;
            let new = download(release, laqta_update::APPIMAGE_ASSET, staging.path(), progress).await?;
            install::replace_appimage(&new, &image).map_err(text)?;
            drop(staging);
            restart_after_exit(&image, None, false);
        }
        Installer::MacApp { bundle } => {
            let staging = Staging::beside(&bundle).map_err(text)?;
            let zip = download(release, laqta_update::MAC_APP_ASSET, staging.path(), progress).await?;
            let (program, args) = install::unpack_command(&zip, staging.path());
            match Command::new(program).args(args).status() {
                Ok(status) if status.success() => {}
                Ok(status) => return Err(format!("can't unpack the update (ditto {status})")),
                Err(e) => return Err(format!("can't unpack the update: {e}")),
            }
            let old = install::replace_mac_app(&staging, &bundle).map_err(text)?;
            drop(staging);
            restart_after_exit(&bundle, Some(&old), true);
        }
    }
    Ok(())
}

/// Downloads the release's `asset` into `dir` on the HTTP runtime, checked against `SHA256SUMS`.
async fn download(release: Release, asset: &'static str, dir: &Path, progress: ProgressCallback) -> Result<PathBuf, String> {
    let dir = dir.to_path_buf();
    laqta_http::run(async move { laqta_update::download_asset(&fetcher(), &release, asset, &dir, progress).await })
        .await
        .map_err(|e| e.to_string())
}

fn fetcher() -> HttpFetcher {
    HttpFetcher::new(&current())
}

/// Starts the updated copy once this process has exited.
/// The new version is already in place, so a restart that can't start is not an install failure:
/// Laqta still quits, and the next start runs the new version.
fn restart_after_exit(target: &Path, remove: Option<&Path>, bundle: bool) {
    let (program, args) = install::restart_command(target, std::process::id(), remove, bundle);
    let mut command = Command::new(program);
    command.args(args);
    for var in install::APPIMAGE_RUNTIME_VARS {
        command.env_remove(var);
    }
    if let Err(error) = command.spawn() {
        tracing::warn!(%error, "the update is installed, but Laqta can't restart itself");
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn release() -> Release {
        Release {
            version: Version::parse("9.0.0").unwrap_or_else(|_| unreachable!()),
            tag: "v9.0.0".into(),
            notes: String::new(),
            url: "https://example.invalid/v9".into(),
            assets: Vec::new(),
        }
    }

    #[test]
    fn a_release_is_told_once_and_a_failed_check_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let note = dir.path().join(NOTE);
        let told = std::cell::RefCell::new(Vec::new());
        let look = |now: i64, found: Result<Option<&str>, String>| {
            let mut asked = false;
            let found = found.map(|tag| tag.map(|tag| Release { tag: tag.into(), ..release() }));
            let check = || {
                asked = true;
                found
            };
            let done = daily(&note, now, check, &|release| told.borrow_mut().push(release.tag.clone()));
            (asked, done)
        };
        assert_eq!(look(1_000, Err("offline".into())), (true, false), "a failed check is tried again later");
        let unwritable = dir.path().join("a-folder");
        std::fs::create_dir(&unwritable).unwrap();
        assert!(!daily(&unwritable, 1_000, || Ok(None), &|_| {}), "a note that can't be kept waits like a failure");
        let look = |now, found| look(now, found).0;
        assert!(look(2_000, Ok(Some("v9.0.0"))), "the failed check counted");
        assert!(!look(2_000 + 3_600, Ok(Some("v9.0.0"))), "checked twice in a day");
        assert!(look(2_000 + 86_400, Ok(Some("v9.0.0"))));
        assert!(look(2_000 + 2 * 86_400, Ok(None)));
        assert!(look(2_000 + 3 * 86_400, Ok(Some("v9.1.0"))));
        assert_eq!(*told.borrow(), ["v9.0.0", "v9.1.0"]);
        assert_eq!(notice(&release(), ToastOptions::default()).url.as_deref(), Some("https://example.invalid/v9"));
    }

    #[test]
    fn the_settings_line_says_how_to_get_the_release() {
        let r = release();
        assert!(describe(None, false, false).ends_with("is up to date."));
        assert!(describe(Some(&r), true, false).ends_with("Install it from here."));
        let appimage = describe(Some(&r), false, true);
        assert!(appimage.contains("download it from"), "{appimage}");
        if cfg!(target_os = "linux") {
            assert!(describe(Some(&r), false, false).contains("package manager"), "a .deb, archive or Nix copy");
        }
    }

    #[test]
    fn an_install_follows_what_the_check_found() {
        let updater = Updater::new(PathBuf::from("data"));
        let none = futures_lite_block_on(updater.install(std::sync::Arc::new(|_, _| {})));
        assert_eq!(none, Err("check for updates first".to_owned()));
        *updater.found.lock().unwrap_or_else(|e| e.into_inner()) = Some(Found { release: release(), installer: None });
        let refused = futures_lite_block_on(updater.install(std::sync::Arc::new(|_, _| {})));
        assert_eq!(refused, Err("this copy doesn't update itself; download the new version instead".to_owned()));
    }

    /// Polls a future that finishes without waiting (these calls return before any I/O).
    fn futures_lite_block_on<F: std::future::Future>(future: F) -> F::Output {
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        let mut future = std::pin::pin!(future);
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(output) => output,
            std::task::Poll::Pending => unreachable!("the call returned before any I/O"),
        }
    }

    #[test]
    fn one_install_runs_at_a_time_and_the_slot_frees_when_it_ends() {
        let updater = Updater::new(PathBuf::from("data"));
        let first = updater.begin();
        assert!(first.is_some());
        assert!(updater.begin().is_none(), "a second install is refused while one runs");
        drop(first);
        assert!(updater.begin().is_some(), "the slot is free again");
    }

    #[test]
    fn the_slot_frees_when_an_install_panics() {
        let updater = Updater::new(PathBuf::from("data"));
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _installing = updater.begin();
            panic!("install failed");
        }));
        assert!(caught.is_err());
        assert!(updater.begin().is_some());
    }
}
