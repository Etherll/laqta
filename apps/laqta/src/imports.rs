//! Imports from ShareX: a configuration folder or `.sxb` backup, a `.sxcu` custom uploader and
//! a `.sxie` effect preset. Settings go through the same save path as the settings window.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use laqta_app::App;
use laqta_domain::Settings;
use laqta_library::History;
use laqta_ports::{Notifier, Prompt, SecretStore, TaskId, Toast, ToolHost};
use laqta_upload::uploaders::SharedRegistry;

/// Where the image files of imported effects lie, beside the settings.
pub const EFFECTS_DIR: &str = "effects";

pub type SaveSettings = Arc<dyn Fn(Settings) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct Importer {
    pub app: Arc<App>,
    pub save: SaveSettings,
    pub uploaders: Arc<SharedRegistry>,
    pub uploaders_dir: PathBuf,
    pub secrets: Arc<dyn SecretStore>,
    pub history: Option<Arc<History>>,
    pub notifier: Arc<dyn Notifier>,
    pub prompt: Arc<dyn Prompt>,
    pub tools: Arc<dyn ToolHost>,
}

impl Importer {
    /// Says what opening the file at `path` did: `title` with what was added, or why nothing was.
    pub fn announce(&self, path: &Path, title: &str, done: Result<String, String>) -> Result<Option<Vec<TaskId>>, String> {
        let (title, body) = match &done {
            Ok(what) => {
                tracing::info!(%what, "{title}");
                (title.to_owned(), what.clone())
            }
            Err(error) => (format!("Couldn't import {}", path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()), error.clone()),
        };
        let options = self.app.settings().defaults.general.toast;
        if let Err(error) = self.notifier.toast(Toast { title, body, image: None, path: None, url: None, options }) {
            tracing::warn!(%error, "the import notice was not shown");
        }
        done.map(|_| Some(vec![]))
    }

    /// Asks before the backup at `path`, opened from the desktop, replaces the settings.
    pub async fn may_replace_settings(&self, path: &Path) -> bool {
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        match self.prompt.confirm("Import from ShareX", &format!("Import {name}? Its shortcuts and settings replace yours.")).await {
            Ok(confirmed) => confirmed,
            // With no way to ask, the settings stay: replacing them is not undone by anything the user sees.
            Err(error) => {
                tracing::warn!(%error, backup = %name, "the backup was not imported: Laqta could not ask first");
                false
            }
        }
    }

    pub fn uploader(&self, path: &Path) -> Result<String, String> {
        let json = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        crate::uploads::add_custom(&self.uploaders, &self.uploaders_dir, &json)
    }

    /// Adds the preset, replacing one with the same name.
    pub fn effect(&self, path: &Path) -> Result<String, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let assets = self.uploaders_dir.with_file_name(EFFECTS_DIR);
        let preset = laqta_import::import_sxie(&bytes, &assets).map_err(|e| e.to_string())?;
        let name = preset.name.clone();
        let mut s = self.app.settings();
        s.effect_presets.retain(|p| p.name != name);
        s.effect_presets.push(preset);
        (self.save)(s)?;
        Ok(name)
    }

    /// SQLite reads a file, so the database from the folder or backup lies beside Laqta's own for the import.
    fn history_db(&self, history: &History, bytes: &[u8]) -> Result<u32, String> {
        import_history_db(history, &self.uploaders_dir.with_file_name("sharex-history.db"), bytes)
    }

    /// A ShareX folder (with `ApplicationConfig.json` and friends) or a `.sxb` backup.
    pub fn sharex(&self, path: &Path) -> Result<String, String> {
        let base = self.app.settings();
        let result = if path.is_dir() { laqta_import::import_dir(path, base) } else { laqta_import::import_backup(path, base) }
            .map_err(|e| e.to_string())?;
        let mut warnings = result.warnings.clone();
        let mut uploaders = 0;
        for json in &result.custom_uploaders {
            match crate::uploads::add_custom(&self.uploaders, &self.uploaders_dir, json) {
                Ok(_) => uploaders += 1,
                Err(e) => warnings.push(format!("custom uploader skipped: {e}")),
            }
        }
        let workflows = result.settings.workflows.len();
        let mut settings = result.settings;
        // ShareX allows values the settings window refuses, and one of those would block the next Save.
        settings.bring_into_range();
        (self.save)(settings)?;
        // After the save: a refused save keeps the old accounts, which go with the passwords already kept.
        for key in &result.stale_secrets {
            if let Err(e) = self.secrets.delete(key) {
                warnings.push(format!("secret {key} not removed: {e}"));
            }
        }
        for (key, secret) in &result.secrets {
            if let Err(e) = self.secrets.set(key, secret) {
                warnings.push(format!("secret {key} not saved: {e}"));
            }
        }
        // The history too: an import that failed to save adds nothing to it.
        let mut items = None;
        if let (Some(json), Some(h)) = (&result.history_json, &self.history) {
            match laqta_library::import_sharex_history(h, json) {
                Ok(rep) => items = Some(rep.imported),
                Err(e) => warnings.push(format!("history not imported: {e}")),
            }
        }
        if let (Some(bytes), Some(h)) = (&result.history_db, &self.history) {
            match self.history_db(h, bytes) {
                Ok(imported) => items = Some(items.unwrap_or(0) + imported),
                Err(e) => warnings.push(format!("history not imported: {e}")),
            }
        }
        for w in &warnings {
            tracing::warn!("ShareX import: {w}");
        }
        if !warnings.is_empty()
            && let Err(error) = self.tools.show_text("Not brought over from ShareX", &warnings.join("\n\n"))
        {
            tracing::warn!(%error, "the list of what was not imported was not shown");
        }
        Ok(import_summary(workflows, uploaders, result.presets.len(), items, warnings.len()))
    }
}

/// Imports the ShareX database `bytes` into `history` through a file made beside `first`, and removes that file
/// with its SQLite side files afterwards. The file is new, so a database the user keeps there is never read or changed.
fn import_history_db(history: &History, first: &Path, bytes: &[u8]) -> Result<u32, String> {
    let (path, mut file) = create_fresh(first)?;
    let written = file.write_all(bytes);
    // Windows cannot remove a file that is still open.
    drop(file);
    let result = written
        .map_err(|e| e.to_string())
        .and_then(|()| laqta_library::import_sharex_history_file(history, &path).map_err(|e| e.to_string()));
    for side in std::iter::once(path.clone()).chain(side_files(&path)) {
        let _ = std::fs::remove_file(side);
    }
    result.map(|report| report.imported)
}

/// Creates an empty file at the first of `first`, `stem-2.ext`, `stem-3.ext`, … that is free. A name is free when
/// no file of that name and no SQLite side file of it exists, since SQLite would read those as part of the database.
fn create_fresh(first: &Path) -> Result<(PathBuf, File), String> {
    let stem = first.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let ext = first.extension().unwrap_or_default().to_string_lossy().into_owned();
    for n in 1u32.. {
        let path = if n == 1 { first.to_path_buf() } else { first.with_file_name(format!("{stem}-{n}.{ext}")) };
        if side_files(&path).iter().any(|side| side.exists()) {
            continue;
        }
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("no free name for the history database".to_owned())
}

/// The `-wal` and `-shm` files SQLite keeps beside a database.
fn side_files(path: &Path) -> [PathBuf; 2] {
    ["-wal", "-shm"].map(|suffix| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    })
}

/// "Imported 3 workflows, 1 custom uploader, 2 presets, 40 history items. 1 item could not be brought over."
fn import_summary(workflows: usize, uploaders: usize, presets: usize, history: Option<u32>, skipped: usize) -> String {
    use laqta_ui::presenters::copy::count;
    let history = history.map(|n| format!(", {}", count(n as usize, "history item", "history items"))).unwrap_or_default();
    let skipped = if skipped == 0 { String::new() } else { format!(" {} could not be brought over.", count(skipped, "item", "items")) };
    format!(
        "Imported {}, {}, {}{history}.{skipped}",
        count(workflows, "workflow", "workflows"),
        count(uploaders, "custom uploader", "custom uploaders"),
        count(presets, "preset", "presets")
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn an_import_summary_counts_one_of_a_kind_in_the_singular() {
        assert_eq!(
            import_summary(1, 1, 1, Some(1), 1),
            "Imported 1 workflow, 1 custom uploader, 1 preset, 1 history item. 1 item could not be brought over."
        );
        assert_eq!(import_summary(3, 0, 2, None, 0), "Imported 3 workflows, 0 custom uploaders, 2 presets.");
    }

    #[test]
    fn a_history_import_never_touches_the_users_own_database() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("sharex-history.db");
        std::fs::write(&first, b"the user's own database").unwrap();
        let history = History::open_in_memory().unwrap();

        // An empty JSON list is a history file with no entries.
        assert_eq!(import_history_db(&history, &first, b"[]").unwrap(), 0);

        assert_eq!(std::fs::read(&first).unwrap(), b"the user's own database");
        let names: Vec<String> =
            std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["sharex-history.db"]);
    }
}
