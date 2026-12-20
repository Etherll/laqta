//! Pin to screen. A pin is a borderless pop-up window showing an image:
//! drag to move, scroll to zoom, double-click, right-click or Escape to close.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, ParentElement as _, Render, RenderImage, ScrollEvent, Styled as _, Window, WindowDecorations, WindowKind,
    WindowOptions, div, img, px, size,
};
use laqta_domain::Bitmap;

/// Open pins, so "close all" can find them.
#[derive(Default)]
pub(crate) struct Pins(Vec<AnyWindowHandle>);

impl gpui::Global for Pins {}

use crate::gpu_image::render_image;
use crate::placement::is_wayland;

pub(crate) fn pin(image: Bitmap, cx: &mut App) {
    let Some(render) = render_image(&image) else { return };
    let pixels = (image.width().max(16) as f32, image.height().max(16) as f32);
    // Where the pin opens. On Wayland the compositor chooses that, so this is a first guess, and `PinView`
    // fits the pin again once its window knows its monitor.
    let home = crate::placement::home(cx);
    let monitor = home.as_ref().and_then(|home| crate::placement::monitor_of(home.display.as_ref(), cx));
    let scale = monitor.as_ref().map_or(1.0, |monitor| monitor.monitor.scale);
    let (w, h) = (pixels.0 / scale, pixels.1 / scale);
    // A capture as large as the screen starts small enough to be seen whole; scrolling zooms it.
    let room = match &monitor {
        Some(monitor) if is_wayland() => Some(room_on(monitor)),
        _ => home.map(|home| room_in(home.work.size)),
    };
    let zoom = room.map_or(1.0, |room| fit_zoom((w, h), room));
    let mut bounds = crate::chrome::centered(w * zoom, window_height(h * zoom), cx);
    // Each pin already open moves a new one down and right, so none opens hidden under another.
    if let gpui::WindowBounds::Windowed(b) = &mut bounds {
        let step = crate::theme::space::S6 * open_pins(cx) as f32;
        b.origin = gpui::point(b.origin.x + step, b.origin.y + step);
    }
    let options = WindowOptions {
        window_bounds: Some(bounds),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: true,
        is_movable: true,
        is_resizable: false,
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some("laqta-pin".into()),
        ..Default::default()
    };
    let open = |_: &mut Window, cx: &mut App| {
        cx.new(|cx| {
            cx.spawn(async |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_secs(HINT_SECONDS)).await;
                let _ = this.update(cx, |this: &mut PinView, cx| {
                    this.hint = false;
                    cx.notify();
                });
            })
            .detach();
            PinView { image: render, pixels, scale, zoom, focus: cx.focus_handle(), hint: true, seeks: is_wayland(), found: None }
        })
    };
    match crate::popup::open(options, cx, open) {
        Ok(handle) => {
            cx.default_global::<Pins>().0.push(handle.into());
        }
        Err(e) => tracing::warn!("pin window failed: {e:#}"),
    }
}

/// How long a new pin says how to use it.
const HINT_SECONDS: u64 = 3;

/// The room a pin may fill on a screen of this size, clear of its edges.
fn room_in(screen: gpui::Size<gpui::Pixels>) -> (f32, f32) {
    let margin = crate::chrome::SCREEN_MARGIN;
    (f32::from(screen.width) - margin, f32::from(screen.height) - margin)
}

/// As `room_in`, for a Wayland monitor: GPUI has the right size of one only at whole scales.
fn room_on(monitor: &laqta_ports::MonitorLayout) -> (f32, f32) {
    room_in(size(px(monitor.logical.width), px(monitor.logical.height)))
}

/// The zoom that fits `image` into `room`, never above one.
fn fit_zoom(image: (f32, f32), room: (f32, f32)) -> f32 {
    (room.0 / image.0).min(room.1 / image.1).clamp(0.1, 1.0)
}

/// The window is never shorter than the shortest one the platform opens. A shorter image keeps its
/// own size inside it, centred.
fn window_height(image_height: f32) -> f32 {
    image_height.max(crate::popup::min_height())
}

/// How many pins are open. Forgets the ones closed since.
fn open_pins(cx: &mut App) -> usize {
    let windows = cx.windows();
    let pins = &mut cx.default_global::<Pins>().0;
    pins.retain(|h| windows.iter().any(|w| w.window_id() == h.window_id()));
    pins.len()
}

pub(crate) fn close_all(cx: &mut App) {
    let handles = std::mem::take(&mut cx.default_global::<Pins>().0);
    for h in handles {
        let _ = h.update(cx, |_, window, _| window.remove_window());
    }
}

struct PinView {
    image: Arc<RenderImage>,
    pixels: (f32, f32),
    /// The scale of the display the window was last sized for.
    scale: f32,
    zoom: f32,
    focus: FocusHandle,
    /// The gestures line, shown while the pin is new.
    hint: bool,
    /// The pin still takes its zoom from the monitor it opened on: only on Wayland, where its window
    /// learns that after it opened, and until the user moves or zooms it.
    seeks: bool,
    /// The display the window is on and the room there, once known.
    found: Option<(gpui::DisplayId, (f32, f32))>,
}

impl PinView {
    /// The image's size in logical pixels: one image pixel on one screen pixel, times the zoom.
    fn shown(&self) -> (f32, f32) {
        (self.pixels.0 / self.scale * self.zoom, self.pixels.1 / self.scale * self.zoom)
    }

    /// Takes the window's own scale, and the zoom that fits its monitor while it `seeks` one. True when the
    /// pin's size changed.
    fn settle(&mut self, window: &Window, cx: &App) -> bool {
        let display = window.display(cx);
        // A Wayland window is on no monitor when it first draws, and its scale is then not the monitor's.
        if display.is_none() && is_wayland() {
            return false;
        }
        let before = (self.scale, self.zoom);
        self.scale = window.scale_factor();
        if self.seeks
            && let Some(display) = display
        {
            // A new scale on the same display is a new room too.
            if self.scale != before.0 || self.found.is_none_or(|(id, _)| id != display.id()) {
                self.found = crate::placement::monitor_of(display.as_ref(), cx).map(|m| (display.id(), room_on(&m)));
            }
            if let Some((_, room)) = self.found {
                self.zoom = fit_zoom((self.pixels.0 / self.scale, self.pixels.1 / self.scale), room);
            }
        }
        before != (self.scale, self.zoom)
    }

    fn fit(&self, window: &mut Window) {
        let (w, h) = self.shown();
        window.resize(size(px(w), px(window_height(h))));
    }
}

impl Render for PinView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.focus(&self.focus, cx);
        if self.settle(window, cx) {
            cx.defer_in(window, |this, window, _| this.fit(window));
        }
        let (w, h) = self.shown();
        div()
            .id("pin")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(crate::theme::extra(cx).info)
            .child(img(self.image.clone()).w(px(w)).h(px(h)))
            .when(self.hint && w >= 240., |d| {
                d.child(crate::overlay_tools::hint(w, "Drag to move · Scroll to zoom · Double-click to close"))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, _| {
                    if ev.click_count >= 2 {
                        window.remove_window();
                    } else {
                        this.seeks = false;
                        window.start_window_move();
                    }
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, window, _| window.remove_window())
            .on_key_down(|ev: &KeyDownEvent, window, _| {
                if ev.keystroke.key == "escape" {
                    window.remove_window();
                }
            })
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, window, cx| {
                let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
                let next = (this.zoom * if dy > 0.0 { 1.1 } else { 1.0 / 1.1 }).clamp(0.1, 8.0);
                this.hint = false;
                this.seeks = false;
                if (next - this.zoom).abs() > f32::EPSILON {
                    this.zoom = next;
                    this.fit(window);
                    cx.notify();
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_larger_than_the_screen_starts_zoomed_out_to_fit() {
        assert_eq!(fit_zoom((400., 300.), (1584., 984.)), 1.0);
        assert_eq!(fit_zoom((3168., 984.), (1584., 984.)), 0.5);
        assert_eq!(fit_zoom((1584., 1968.), (1584., 984.)), 0.5);
    }
}
