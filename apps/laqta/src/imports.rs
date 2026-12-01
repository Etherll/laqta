//! Imports from ShareX: a configuration folder or `.sxb` backup, a `.sxcu` custom uploader and
//! a `.sxie` effect preset. Settings go through the same save path as the settings window.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use laqta_app::App;
use laqta_domain::Settings;
use laqta_library::History;
use laqta_ports::{Notifier, PortError, Prompt, SecretStore, TaskId, Toast, ToolHost};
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
            // No way to ask.
            Err(PortError::Unsupported(_)) => true,
            Err(_) => false,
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
        let path = self.uploaders_dir.with_file_name("sharex-history.db");
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        let report = laqta_library::import_sharex_history_file(history, &path).map_err(|e| e.to_string());
        let _ = std::fs::remove_file(&path);
        report.map(|report| report.imported)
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
        for (key, secret) in &result.secrets {
            if let Err(e) = self.secrets.set(key, secret) {
                warnings.push(format!("secret {key} not saved: {e}"));
            }
        }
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
        let history = items.map(|items| format!(", {items} history items")).unwrap_or_default();
        let workflows = result.settings.workflows.len();
        (self.save)(result.settings)?;
        for w in &warnings {
            tracing::warn!("ShareX import: {w}");
        }
        if !warnings.is_empty()
            && let Err(error) = self.tools.show_text("Not brought over from ShareX", &warnings.join("\n\n"))
        {
            tracing::warn!(%error, "the list of what was not imported was not shown");
        }
        Ok(format!(
            "Imported {workflows} workflows, {uploaders} custom uploaders, {} presets{history}.{}",
            result.presets.len(),
            if warnings.is_empty() { String::new() } else { format!(" {} items could not be brought over.", warnings.len()) }
        ))
    }
}
