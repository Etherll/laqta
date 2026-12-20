//! Windows without a title bar: one way to open them, with the Windows quirks handled.
//!
//! [`open`] is how a popup opens. It corrects the placement drift described below and removes the
//! outline the OS draws around a borderless popup. A popup shorter than [`min_height`] is not
//! possible on Windows, so a caller that sizes a window from content clamps to it. The region
//! overlay is the one exception: it may open fullscreen, so it calls `placed` and `observe` itself.
//!
//! GPUI's Windows backend centres a window's frame around the bounds it is given, but a window
//! without a title bar keeps a frame only at its bottom. So the window lands above the place asked
//! for, by half that frame: 4 logical pixels with a standard frame. The region overlay then shows
//! the frozen screen shifted, and the recording border cuts into the recorded area. `placed` asks
//! for a position lower by that drift, and `observe` measures the drift a window really had, so
//! the correction ends once GPUI places such windows where asked. A frame is a whole number of pixels
//! at each scale, so the drift is kept per scale.

use std::sync::Mutex;

use gpui::{App, Bounds, DisplayId, Entity, Pixels, Render, Window, WindowBounds, WindowHandle, WindowOptions, px};

use crate::runtime::{NativeWindow, UiState};

/// The drift in logical pixels of a window at each scale one was seen at.
static DRIFTS: Mutex<Drifts> = Mutex::new(Drifts(Vec::new()));

struct Drifts(Vec<(f32, f32)>);

impl Drifts {
    /// The drift at `scale`: that of a standard frame until a window at this scale showed its own.
    fn at(&self, scale: f32) -> f32 {
        self.0.iter().find(|(s, _)| (s - scale).abs() < 0.01).map_or(4.0, |(_, drift)| *drift)
    }

    /// A window at `scale` opened `off` pixels above the place wanted, with the drift known so far allowed for.
    fn add(&mut self, scale: f32, off: f32) {
        let drift = self.at(scale) + off;
        self.0.retain(|(s, _)| (s - scale).abs() >= 0.01);
        self.0.push((scale, drift));
    }
}

/// The shortest window GPUI opens on Windows, in logical pixels. Zero elsewhere.
pub(crate) fn min_height() -> f32 {
    if cfg!(windows) { 31.0 } else { 0.0 }
}

/// Opens a window without a title bar exactly at the bounds in `options`, with no outline or
/// shadow from the OS. `options.window_bounds` holds the bounds wanted; do not pass them through
/// `placed` first.
pub(crate) fn open<V: 'static + Render>(
    mut options: WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
) -> gpui::Result<WindowHandle<V>> {
    options.titlebar = None;
    if cfg!(windows)
        && let Some(WindowBounds::Windowed(bounds)) = options.window_bounds
    {
        let scale = scale_on(options.display_id, cx);
        options.window_bounds = Some(WindowBounds::Windowed(placed(bounds, scale)));
    }
    cx.open_window(options, |window, cx| {
        (cx.global::<UiState>().services.native_window)(window, NativeWindow::PlainPopup);
        build(window, cx)
    })
}

/// The scale of the display a window opens on: the named one, else the primary.
fn scale_on(display: Option<DisplayId>, cx: &App) -> f32 {
    let named = cx.displays().into_iter().find(|d| Some(d.id()) == display);
    let display = named.or_else(|| crate::placement::home(cx).map(|home| home.display));
    display.and_then(|d| crate::placement::monitor_of(d.as_ref(), cx)).map_or(1.0, |monitor| monitor.monitor.scale)
}

/// `bounds`, moved so that a window without a title bar opens exactly at `bounds` on a display of `scale`.
pub(crate) fn placed(mut bounds: Bounds<Pixels>, scale: f32) -> Bounds<Pixels> {
    if cfg!(windows)
        && let Ok(drifts) = DRIFTS.lock()
    {
        bounds.origin.y += px(drifts.at(scale));
    }
    bounds
}

/// Corrects the drift from a window opened with `placed`, which was meant to open at `wanted_y`.
pub(crate) fn observe(window: &Window, wanted_y: Pixels) {
    let off = f32::from(wanted_y - window.bounds().origin.y);
    // A larger gap is the window manager moving the window, not the frame.
    if cfg!(windows)
        && off.abs() > 0.4
        && off.abs() < 16.0
        && let Ok(mut drifts) = DRIFTS.lock()
    {
        drifts.add(window.scale_factor(), off);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_scale_keeps_its_own_drift() {
        let mut drifts = Drifts(Vec::new());
        drifts.add(1.5, -0.7);
        assert_eq!((drifts.at(1.5), drifts.at(1.0)), (3.3, 4.0), "a window at 150% says nothing about one at 100%");
        drifts.add(1.0, 1.0);
        drifts.add(1.5, 0.5);
        assert_eq!((drifts.at(1.5), drifts.at(1.0)), (3.8, 5.0));
    }
}
