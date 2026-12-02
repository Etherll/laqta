//! The remote storage window: what it asks before it deletes, and whose files it lists.

use std::sync::{Arc, Mutex};

use gpui::{Modifiers, TestAppContext, VisualTestContext};
use laqta_ports::{BoxFuture, PortError, RemoteEntry, RemoteStorage};

use super::{QueuedSpawner, install, services};

#[derive(Default)]
struct Store {
    deleted: Mutex<Vec<String>>,
    fails: bool,
}

impl RemoteStorage for Store {
    fn list(&self, _: String) -> BoxFuture<'_, Result<Vec<RemoteEntry>, PortError>> {
        let entry = RemoteEntry { name: "a.png".into(), path: "shots/a.png".into(), is_dir: false, size: None, modified: None };
        let listed = if self.fails { Err(PortError::TimedOut) } else { Ok(vec![entry]) };
        Box::pin(async move { listed })
    }
    fn download(&self, _: String, _: std::path::PathBuf) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
    fn upload(&self, _: std::path::PathBuf, _: String) -> BoxFuture<'_, Result<String, PortError>> {
        Box::pin(async { Ok(String::new()) })
    }
    fn rename(&self, _: String, _: String) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete(&self, path: String) -> BoxFuture<'_, Result<(), PortError>> {
        self.deleted.lock().unwrap().push(path);
        Box::pin(async { Ok(()) })
    }
    fn mkdir(&self, _: String) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async { Ok(()) })
    }
}

fn open(cx: &mut TestAppContext, store: Arc<Store>) -> (VisualTestContext, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut ui = services(QueuedSpawner::default(), dir.path());
    ui.remote_storages = Arc::new(move || {
        let store: Arc<dyn RemoteStorage> = store.clone();
        vec![("SFTP".to_owned(), store)]
    });
    install(cx, ui);
    cx.update(crate::remote_window::open);
    let window = *cx.windows().last().expect("the remote window");
    let mut vcx = VisualTestContext::from_window(window, cx);
    draw(&mut vcx);
    (vcx, dir)
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
}

#[gpui::test]
fn delete_asks_first(cx: &mut TestAppContext) {
    let store = Arc::new(Store::default());
    let (mut vcx, _dir) = open(cx, store.clone());
    for (answer, deleted) in [("Cancel", 0), ("Delete", 1)] {
        let button = vcx.debug_bounds("rm-0").expect("the row's Delete");
        vcx.simulate_click(button.center(), Modifiers::default());
        draw(&mut vcx);
        assert!(vcx.has_pending_prompt());
        vcx.simulate_prompt_answer(answer);
        draw(&mut vcx);
        assert_eq!(store.deleted.lock().unwrap().len(), deleted, "{answer}");
    }
}

#[gpui::test]
fn a_folder_that_cannot_be_listed_is_not_called_empty(cx: &mut TestAppContext) {
    let (mut vcx, _dir) = open(cx, Arc::new(Store { fails: true, ..Store::default() }));
    assert!(vcx.debug_bounds("rm-0").is_none());
    assert!(vcx.debug_bounds("list-retry").is_some(), "it offers to try again");
}
