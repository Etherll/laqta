//! The Lens window's work lives as long as the window: closing it stops the sections still running.

use std::sync::Arc;

use gpui::{AppContext as _, TestAppContext};
use laqta_domain::{Bitmap, PixelFormat};
use laqta_ports::fakes::FakeHistoryLookup;

use super::{QueuedSpawner, install, services};

fn image() -> Bitmap {
    let pixels: Vec<u8> = (0..16u32 * 16).flat_map(|i| [(i * 7) as u8, (i * 3) as u8, (i * 11) as u8, 255]).collect();
    Bitmap::new(16, 16, PixelFormat::Rgba8, pixels.into()).unwrap()
}

/// Opens a Lens window over a history with one image that has no fingerprint yet, closes it first when `close`,
/// then runs all the queued work. Returns the fingerprint the history entry ended with.
fn fingerprint_after(cx: &mut TestAppContext, close: bool) -> Option<u64> {
    let dir = tempfile::tempdir().unwrap();
    let png = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| laqta_imaging::encode_png(&image()).unwrap());
    let path = dir.path().join("old.png");
    std::fs::write(&path, png).unwrap();
    let lookup = Arc::new(FakeHistoryLookup::default());
    lookup.entries.lock().unwrap().push((1, path, None));
    let spawner = QueuedSpawner::default();
    let ui = services(spawner.clone(), dir.path());
    ui.app.attach_history_lookup(lookup.clone());
    install(cx, ui);

    cx.update(|cx| crate::lens_window::open(image(), None, cx));
    let window = *cx.windows().last().expect("the Lens window");
    cx.run_until_parked();
    assert!(spawner.calls() > 0, "the sections are waiting on the compute pool");
    if close {
        cx.update_window(window, |_, window, _| window.remove_window()).unwrap();
        cx.run_until_parked();
        assert!(!cx.windows().contains(&window));
    }
    while spawner.run_all() > 0 {
        cx.run_until_parked();
    }
    lookup.entries.lock().unwrap()[0].2
}

#[gpui::test]
fn an_open_lens_window_fingerprints_the_history(cx: &mut TestAppContext) {
    assert!(fingerprint_after(cx, false).is_some(), "the similar section ran to the history");
}

#[gpui::test]
fn closing_the_lens_window_stops_its_work(cx: &mut TestAppContext) {
    assert_eq!(fingerprint_after(cx, true), None, "nothing ran after the window closed");
}
