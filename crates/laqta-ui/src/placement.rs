//! GPUI's display list as [monitor_placement] [Screen]s, so window code asks the presenter which
//! monitor a window goes on and never falls back to the primary display by itself.

use std::rc::Rc;

use gpui::{App, DisplayId, PlatformDisplay};
use laqta_domain::geometry::{MonitorId, PhysRect};
use laqta_ports::MonitorLayout;

use crate::presenters::monitor_placement::{DisplayKey, Rect, Screen};
use crate::runtime::UiState;

/// Whether this is a Wayland session.
pub(crate) fn is_wayland() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// Whether this is an X11 session, where GPUI has one display, at one scale, for all its monitors.
fn is_x11() -> bool {
    cfg!(target_os = "linux") && !is_wayland()
}

/// A monitor as `screens` reads it: its pixel rect, its scale and the key of its display.
pub(crate) type Keyed = (PhysRect, f32, Option<DisplayKey>);

/// The key GPUI gives the display of this monitor.
pub(crate) fn key_of(id: &MonitorId, cx: &App) -> Option<DisplayKey> {
    (cx.global::<UiState>().services.display_key)(id)
}

/// The display of this monitor: X11's only one, elsewhere found by its key. `None` when GPUI does not know it
/// (just plugged in).
pub(crate) fn display_of(id: &MonitorId, cx: &App) -> Option<Rc<dyn PlatformDisplay>> {
    if is_x11() {
        return main_display(cx);
    }
    let key = key_of(id, cx)?;
    cx.displays().into_iter().find(|d| names(key, d.as_ref()))
}

/// The monitor GPUI shows as this display, found by its key. On X11 the primary monitor, else the first by
/// position.
pub(crate) fn monitor_of(display: &dyn PlatformDisplay, cx: &App) -> Option<MonitorLayout> {
    if is_x11() {
        return layouts(cx).into_iter().min_by_key(|l| (!l.monitor.primary, l.monitor.rect.x, l.monitor.rect.y));
    }
    layouts(cx).into_iter().find(|l| key_of(&l.monitor.id, cx).is_some_and(|key| names(key, display)))
}

/// Whether `key` is this display's.
pub(crate) fn names(key: DisplayKey, display: &dyn PlatformDisplay) -> bool {
    key.names(u64::from(display.id()), uuid(display))
}

/// The monitors as the desktop lays them out, read fresh. Empty when they cannot be read.
pub(crate) fn layouts(cx: &App) -> Vec<MonitorLayout> {
    cx.global::<UiState>().services.monitors.list().unwrap_or_else(|error| {
        tracing::warn!(%error, "the monitors cannot be listed");
        Vec::new()
    })
}

fn uuid(display: &dyn PlatformDisplay) -> Option<u128> {
    display.uuid().ok().map(|uuid| uuid.as_u128())
}

/// Every display GPUI knows. GPUI reports no scale, so a display takes the scale of the monitor in
/// `monitors` whose key names it; else the one whose origin divided by its scale is the display's
/// origin, as Windows and X11 lay them out; else the one whose size divided by its scale is the
/// display's size; 1 where none is. X11's only display has the one scale of all its monitors.
pub(crate) fn screens(cx: &App, monitors: &[Keyed]) -> Vec<Screen> {
    cx.displays()
        .into_iter()
        .map(|d| {
            let bounds = rect(d.bounds());
            let (id, uuid) = (u64::from(d.id()), uuid(d.as_ref()));
            let scale = monitors
                .iter()
                .find(|(_, _, key)| key.is_some_and(|key| key.names(id, uuid)))
                .or_else(|| {
                    monitors.iter().find(|(r, s, _)| {
                        let s = s.max(0.1);
                        (r.x as f32 / s - bounds.x).abs() < 1.0 && (r.y as f32 / s - bounds.y).abs() < 1.0
                    })
                })
                .or_else(|| {
                    monitors.iter().find(|(r, s, _)| {
                        let s = s.max(0.1);
                        (r.width as f32 / s - bounds.w).abs() < 1.0 && (r.height as f32 / s - bounds.h).abs() < 1.0
                    })
                })
                .or_else(|| monitors.first().filter(|_| is_x11()))
                .map_or(1.0, |(_, s, _)| *s);
            Screen { id, uuid, bounds, work: rect(d.visible_bounds()), scale }
        })
        .collect()
}

/// The display holding the centre of these (logical) bounds.
pub(crate) fn display_at(cx: &App, b: gpui::Bounds<gpui::Pixels>) -> Option<Rc<dyn PlatformDisplay>> {
    let c = b.center();
    cx.displays().into_iter().find(|d| d.bounds().contains(&c))
}

/// The screen for a window that belongs to no area.
pub(crate) struct Home {
    pub display: Rc<dyn PlatformDisplay>,
    /// The part of it such a window may use.
    pub work: gpui::Bounds<gpui::Pixels>,
    /// Whether `work` leaves out the taskbar and panels. Where it does not, one may lie along an edge.
    pub has_work_area: bool,
}

/// The primary display and its work area. On X11 the primary monitor, as GPUI's display there covers all of them
/// and the gaps between.
pub(crate) fn home(cx: &App) -> Option<Home> {
    let display = main_display(cx)?;
    if is_x11()
        && let Some(monitor) = monitor_of(display.as_ref(), cx)
    {
        let l = monitor.logical;
        let work = bounds(Rect { x: l.x, y: l.y, w: l.width, h: l.height });
        return Some(Home { display, work, has_work_area: false });
    }
    let work = display.visible_bounds();
    Some(Home { has_work_area: work != display.bounds(), display, work })
}

/// The primary display, or the first one where the platform names none (Wayland).
fn main_display(cx: &App) -> Option<Rc<dyn PlatformDisplay>> {
    cx.primary_display().or_else(|| cx.displays().into_iter().next())
}

/// The display with this id, as GPUI's id type.
pub(crate) fn display_id(id: u64) -> DisplayId {
    DisplayId::from(id)
}

pub(crate) fn rect(b: gpui::Bounds<gpui::Pixels>) -> Rect {
    Rect { x: f32::from(b.origin.x), y: f32::from(b.origin.y), w: f32::from(b.size.width), h: f32::from(b.size.height) }
}

/// A presenter rect as GPUI bounds.
pub(crate) fn bounds(r: Rect) -> gpui::Bounds<gpui::Pixels> {
    gpui::Bounds { origin: gpui::point(gpui::px(r.x), gpui::px(r.y)), size: gpui::size(gpui::px(r.w), gpui::px(r.h)) }
}
