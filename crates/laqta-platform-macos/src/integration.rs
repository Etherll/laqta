//! Finder and browser integration (`ShellIntegration`). The Finder entries ("Open With", the
//! Services menu) are declared by the app's Info.plist, so there is nothing to install; the
//! right-click menu would need a Finder Sync extension and is `Unsupported`. Browser manifests are
//! files under `~/Library/Application Support`, written here.

use std::fs;
use std::path::{Path, PathBuf};

use laqta_ports::{PortError, ShellIntegration};

use crate::autostart::running_from_bundle;
use crate::manifest;

const NO_FINDER_MENU: &str = "Finder menu entries come with the app; drag a file onto Laqta or use Open With";

#[derive(Debug, Default)]
pub struct MacIntegration;

impl ShellIntegration for MacIntegration {
    fn is_installed(&self) -> Result<bool, PortError> {
        Ok(running_from_bundle())
    }

    fn install(&self, _executable: &Path) -> Result<(), PortError> {
        Err(PortError::Unsupported(NO_FINDER_MENU.into()))
    }

    fn uninstall(&self) -> Result<(), PortError> {
        Err(PortError::Unsupported(NO_FINDER_MENU.into()))
    }

    fn install_native_messaging(&self, nmh: &Path) -> Result<(), PortError> {
        if !nmh.is_absolute() {
            return Err(PortError::Failed(format!("the native host path must be absolute: {}", nmh.display())));
        }
        if manifest::is_translocated(nmh) {
            return Err(PortError::Failed(
                "macOS runs Laqta from a temporary copy; move Laqta to the Applications folder, open it from there and try again".into(),
            ));
        }
        let home = home()?;
        let files = manifest::manifest_files(&home, nmh, Path::is_dir);
        if files.is_empty() {
            return Err(PortError::Failed(
                "no supported browser found; open Chrome, Edge, Brave, Vivaldi, Chromium or Firefox once, then try again".into(),
            ));
        }
        files.iter().try_for_each(|(path, text)| write_manifest(path, text))?;
        // The manifests of an older Laqta go once the new ones are written.
        remove_old_manifests(&home)
    }

    /// Points browser manifests whose host is gone (the app was moved) at this app. Each is tried, and
    /// the first failure is reported.
    fn repair(&self, executable: &Path) -> Result<(), PortError> {
        let nmh = executable.with_file_name("laqta-nmh");
        if !running_from_bundle() || manifest::is_translocated(&nmh) || !nmh.is_file() {
            return Ok(());
        }
        let home = home()?;
        // An install from before the ShareX names: write those, which also removes the old ones.
        if manifest::old_manifests(&home).iter().any(|path| path.is_file()) {
            return self.install_native_messaging(&nmh);
        }
        let stale = manifest::stale_manifests(&home, &nmh, |path| fs::read_to_string(path).ok(), is_gone);
        let results: Vec<_> = stale.iter().map(|(path, text)| write_manifest(path, text)).collect();
        results.into_iter().collect()
    }
}

/// Whether `program` was moved or removed. The app it was in is removed as a whole, so the folder that
/// held the app is looked at; without it the app may be on a disk that is not connected now.
fn is_gone(program: &Path) -> bool {
    let missing = fs::metadata(program).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let app = program.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).unwrap_or(program);
    missing && app.parent().is_some_and(Path::is_dir)
}

/// Removes the manifests an older Laqta wrote. One that is not there is not an error.
fn remove_old_manifests(home: &Path) -> Result<(), PortError> {
    for path in manifest::old_manifests(home) {
        match fs::remove_file(&path) {
            Ok(()) => tracing::debug!(path = %path.display(), "removed an old native messaging manifest"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(PortError::Failed(format!("could not remove {}: {e}", path.display()))),
        }
    }
    Ok(())
}

fn home() -> Result<PathBuf, PortError> {
    std::env::home_dir().filter(|home| home.is_absolute()).ok_or_else(|| PortError::Failed("could not find the home folder".into()))
}

fn write_manifest(path: &Path, text: &str) -> Result<(), PortError> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| PortError::Failed(format!("could not create {}: {e}", dir.display())))?;
    }
    fs::write(path, text).map_err(|e| PortError::Failed(format!("could not write {}: {e}", path.display())))?;
    tracing::debug!(path = %path.display(), "wrote native messaging manifest");
    Ok(())
}
