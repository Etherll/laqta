//! Keeps the `%i` counter of file names across starts, in `<data>/name-counter`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use laqta_app::App;
use laqta_ports::Spawner;

/// The number the next file gets: 1 without a file, or with one that holds no number.
pub fn load(path: &Path) -> u64 {
    std::fs::read_to_string(path).ok().and_then(|text| text.trim().parse().ok()).map_or(1, |next: u64| next.max(1))
}

/// One write at a time: the write at quit and one still queued after an event share the `.part` file.
static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn store(path: &Path, next: u64) -> std::io::Result<()> {
    let _one = WRITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // The counter only goes up while Laqta runs: a write queued earlier never takes it back.
    if load(path) > next {
        return Ok(());
    }
    let part = path.with_extension("part");
    std::fs::write(&part, next.to_string())?;
    std::fs::rename(part, path)
}

/// Writes the counter now, at quit: the last write after an event may not have run.
pub fn save(app: &App, path: &Path) {
    if let Err(error) = store(path, app.name_counter()) {
        tracing::warn!(%error, "the name counter was not saved");
    }
}

/// Writes the counter after each event that moved it, until the app ends.
pub async fn keep(app: Arc<App>, path: PathBuf, spawner: Arc<dyn Spawner>) {
    let mut events = app.events();
    let mut stored = app.name_counter();
    while !matches!(events.recv().await, Err(async_broadcast::RecvError::Closed)) {
        let next = app.name_counter();
        if next == stored {
            continue;
        }
        stored = next;
        let path = path.clone();
        spawner
            .run_blocking(Box::new(move || {
                if let Err(error) = store(&path, next) {
                    tracing::warn!(%error, "the name counter was not saved");
                }
            }))
            .await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_write_queued_earlier_never_takes_the_counter_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("name-counter");
        store(&path, 7).unwrap();
        store(&path, 5).unwrap();
        assert_eq!(load(&path), 7);
        store(&path, 8).unwrap();
        assert_eq!(load(&path), 8);
        assert!(!path.with_extension("part").exists());
    }

    #[test]
    fn the_counter_goes_on_where_it_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("name-counter");
        assert_eq!(load(&path), 1);
        store(&path, 42).unwrap();
        assert_eq!(load(&path), 42);
        for broken in ["", "x", "0"] {
            std::fs::write(&path, broken).unwrap();
            assert_eq!(load(&path), 1, "{broken:?}");
        }
    }
}
