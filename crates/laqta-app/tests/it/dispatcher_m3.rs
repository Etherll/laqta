#![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::unwrap_used)]

//! Dispatcher routes: the image editor, the effects window and drag-and-drop open their windows, and the image
//! beautifier picks one image and submits it as a capture. The jobs themselves are traced in `task_golden.rs`.

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use futures_lite::future::block_on;
use laqta_app::{App, Dispatched, Ports};
use laqta_domain::{Action, Bitmap, ImageFormat, PixelFormat, Settings};
use laqta_imaging::{Codecs, EncodeOptions};
use laqta_ports::fakes::{ClipboardBehaviour, FakeClipboard, FakePrompt, FakeToolHost, InlineSpawner};
use laqta_ports::{AppError, PortError, TaskId, ToolWindow};
use tempfile::TempDir;

struct H {
    app: Arc<App>,
    clipboard: Arc<FakeClipboard>,
    prompt: Arc<FakePrompt>,
    tools: Arc<FakeToolHost>,
    spawner: Arc<InlineSpawner>,
}

fn harness(dir: &Path) -> H {
    let clipboard = Arc::new(FakeClipboard::new(ClipboardBehaviour::Succeed));
    let prompt = Arc::new(FakePrompt::default());
    let tools = Arc::new(FakeToolHost::default());
    let spawner = Arc::new(InlineSpawner::default());
    let ports =
        Ports { clipboard: clipboard.clone(), spawner: spawner.clone(), tools: tools.clone(), prompt: prompt.clone(), ..Ports::fakes() };
    let settings = Settings { screenshots_dir: dir.to_path_buf(), ..Settings::default_for(dir.to_path_buf()) };
    H { app: App::new(ports, settings), clipboard, prompt, tools, spawner }
}

/// Dispatches `action` and runs the jobs it submits. Imaging needs the compute pool, so the work runs in one.
fn run(h: &H, action: Action) -> Result<Dispatched, AppError> {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    pool.install(|| {
        let result = block_on(h.app.dispatch(action, None));
        loop {
            let jobs = h.spawner.take_spawned();
            if jobs.is_empty() {
                break;
            }
            for job in jobs {
                block_on(job);
            }
        }
        result
    })
}

#[test]
fn editor_effects_and_drag_drop_open_their_windows() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path());

    for action in [Action::ImageEditor, Action::ImageEffects, Action::DragDropUpload] {
        assert_eq!(run(&h, action).unwrap(), Dispatched::Done, "{action:?}");
    }
    assert_eq!(*h.tools.opened.lock().unwrap(), vec![ToolWindow::Editor(None), ToolWindow::Effects(None), ToolWindow::Main]);
    assert!(h.spawner.spawned.lock().unwrap().is_empty(), "opening a window submits no job");
}

#[test]
fn image_beautifier_saves_and_copies_the_beautified_picture() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path());
    let picture = tmp.path().join("picture.png");
    let image = Bitmap::new(4, 2, PixelFormat::Rgba8, vec![90; 4 * 2 * 4].into()).unwrap();
    // Encoding must run inside the compute pool (ADR 024), so the fixture is encoded there too.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let bytes = pool.install(|| Codecs::builtin().encode(&image, &EncodeOptions { format: ImageFormat::Png, jpeg_quality: 90 }).unwrap());
    std::fs::write(&picture, bytes).unwrap();
    h.prompt.files.lock().unwrap().push_back(Ok(vec![picture]));

    assert_eq!(run(&h, Action::ImageBeautifier).unwrap(), Dispatched::Task(TaskId(1)));

    // The default padding is 64 on each side, and the job saves and copies the result.
    let saved = tmp.path().join("2026-11/Laqta_2026-11-07_14-03-22.png");
    let reader = png::Decoder::new(Cursor::new(std::fs::read(&saved).unwrap())).read_info().unwrap();
    assert_eq!((reader.info().width, reader.info().height), (4 + 2 * 64, 2 + 2 * 64));
    let copied = copied_image(&h);
    assert_eq!((copied.width(), copied.height()), (4 + 2 * 64, 2 + 2 * 64));
}

/// `-ImageBeautifier picture.png` beautifies that file: no picker is shown.
#[test]
fn image_beautifier_takes_a_given_file() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path());
    let picture = tmp.path().join("picture.png");
    let image = Bitmap::new(4, 2, PixelFormat::Rgba8, vec![90; 4 * 2 * 4].into()).unwrap();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let bytes = pool.install(|| Codecs::builtin().encode(&image, &EncodeOptions { format: ImageFormat::Png, jpeg_quality: 90 }).unwrap());
    std::fs::write(&picture, bytes).unwrap();
    // A picker would cancel.
    h.prompt.files.lock().unwrap().push_back(Err(PortError::Cancelled));

    let input = laqta_app::ActionInput::Files(vec![picture]);
    let ended = pool.install(|| {
        let result = block_on(h.app.dispatch_with(Action::ImageBeautifier, input, None));
        while let jobs = h.spawner.take_spawned()
            && !jobs.is_empty()
        {
            for job in jobs {
                block_on(job);
            }
        }
        result
    });

    assert_eq!(ended.unwrap(), Dispatched::Task(TaskId(1)));
    assert_eq!(h.prompt.files.lock().unwrap().len(), 1, "the picker was not asked");
    let copied = copied_image(&h);
    assert_eq!((copied.width(), copied.height()), (4 + 2 * 64, 2 + 2 * 64));
}

#[test]
fn image_beautifier_cancelled_in_the_picker_submits_nothing() {
    let tmp = TempDir::new().unwrap();
    let h = harness(tmp.path());
    h.prompt.files.lock().unwrap().push_back(Err(PortError::Cancelled));

    assert_eq!(run(&h, Action::ImageBeautifier).unwrap(), Dispatched::Done);
    assert!(h.spawner.spawned.lock().unwrap().is_empty());
    assert!(h.clipboard.images.lock().unwrap().is_empty());
}

/// The one image the job put on the clipboard.
fn copied_image(h: &H) -> Bitmap {
    let copied = h.clipboard.images.lock().unwrap();
    assert_eq!(copied.len(), 1, "one image was copied");
    copied[0].clone()
}
