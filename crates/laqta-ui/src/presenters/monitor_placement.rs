//! Which monitor a window goes on, and where on it: the capture overlay's windows and chrome, and the
//! recording frame. The GPUI code converts its display list to [Screen]s or [Rect]s and asks here.
//! Toasts and popups still place themselves (`placement::main_display`).
//!
//! Two coordinate spaces meet here. Frames, selections, cursor positions and recording areas are
//! physical pixels in the virtual desktop ([PhysRect]). Screens are laid out by GPUI in logical
//! pixels: Windows and X11 put a display at its physical origin divided by its own scale, so a
//! screen covers [Screen::physical] in the physical space.

use laqta_domain::geometry::{MonitorId, PhysRect};
use laqta_ports::{LogicalRect, MonitorLayout};

pub use super::capture_toolbar::Rect;

/// The key GPUI gives a display, to find the display a frame goes on without comparing geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayKey {
    /// The UUID GPUI gives the display (Wayland and Windows).
    Uuid(u128),
    /// The numeric ID GPUI gives the display (macOS).
    Id(u64),
}

impl DisplayKey {
    /// Whether this key names the display with this ID and UUID.
    pub fn names(self, id: u64, uuid: Option<u128>) -> bool {
        match self {
            DisplayKey::Uuid(key) => uuid == Some(key),
            DisplayKey::Id(key) => id == key,
        }
    }
}

/// A display as GPUI reports it, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub id: u64,
    /// The UUID GPUI gives the display, where the platform has one (Wayland and Windows).
    pub uuid: Option<u128>,
    pub bounds: Rect,
    /// The part of the display not covered by a taskbar or panel; equals [Screen::bounds] where
    /// the platform reports none.
    pub work: Rect,
    pub scale: f32,
}

impl Screen {
    fn scale(&self) -> f32 {
        if self.scale.is_finite() { self.scale.max(0.1) } else { 1.0 }
    }

    /// The display's bounds in physical pixels: its logical bounds times its own scale.
    fn physical(&self) -> Rect {
        let s = self.scale();
        Rect { x: self.bounds.x * s, y: self.bounds.y * s, w: self.bounds.w * s, h: self.bounds.h * s }
    }

    /// [Screen::physical], rounded to whole pixels as (left, top, right, bottom).
    fn extent(&self) -> Extent {
        let p = self.physical();
        let (x, y) = (p.x.round() as i64, p.y.round() as i64);
        Extent { x0: x, y0: y, x1: x + p.w.round() as i64, y1: y + p.h.round() as i64 }
    }
}

/// A rectangle as edges, in whole pixels; wide enough that no sum overflows.
#[derive(Clone, Copy, Debug)]
struct Extent {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl Extent {
    fn of(r: PhysRect) -> Extent {
        let (x, y) = (i64::from(r.x), i64::from(r.y));
        Extent { x0: x, y0: y, x1: x + i64::from(r.width), y1: y + i64::from(r.height) }
    }

    fn contains(self, x: i64, y: i64) -> bool {
        (self.x0..self.x1).contains(&x) && (self.y0..self.y1).contains(&y)
    }

    fn overlap(self, other: Extent) -> i64 {
        let w = self.x1.min(other.x1) - self.x0.max(other.x0);
        let h = self.y1.min(other.y1) - self.y0.max(other.y0);
        if w > 0 && h > 0 { w * h } else { 0 }
    }
}

/// One frame (one monitor's capture) and the display its window goes on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    /// The frame's index in the list given to [pair].
    pub frame: usize,
    /// The display the frame's window opens on; [None] when no display matches the frame.
    pub screen: Option<u64>,
    /// Where the frame's window goes, in the logical pixels of the display. The display's own
    /// bounds, or the frame's rect over the display's scale when several frames share one
    /// display. Without a display, the frame's physical rect as is.
    pub logical: Rect,
    /// The display's scale; 1.0 without a display.
    pub scale: f32,
    /// The frame, in physical pixels of the virtual desktop. The selection rules of
    /// [chrome_owner] read it.
    pub phys: PhysRect,
}

/// The size of an overlay window, in logical pixels: the frame at the window's scale, but never more than
/// the monitor itself. Until a Wayland window knows its real scale the frame can come out larger than the
/// monitor, and its window would cover part of the next.
pub fn overlay_size(frame: PhysRect, scale: f32, monitor: Option<LogicalRect>) -> (f32, f32) {
    let (w, h) = (frame.width as f32 / scale, frame.height as f32 / scale);
    monitor.map_or((w, h), |m| (w.min(m.width), h.min(m.height)))
}

/// Pairs each frame with a display, one slot per frame in the frames' order. A frame with no
/// display keeps its slot with [Slot::screen] [None], so a frame is never dropped and slot
/// indices stay frame indices.
///
/// When some frame's [DisplayKey] names a display, the keys decide: each display goes to the first
/// frame that names it, and a frame whose key names none gets no display. Otherwise the geometry
/// below decides.
///
/// Windows and X11 put a display at its physical origin divided by its scale, so a frame's origin
/// names its display exactly, whatever the mix of scales. Where that doesn't hold for every frame
/// (Wayland lays displays out itself), frames and displays are both sorted by position (left to
/// right, then top to bottom) and paired in turn, when there are as many of each. Failing that
/// (an X11 screen that spans several monitors), each frame takes the display it overlaps most,
/// and several frames may share one.
pub fn pair(frames: &[(PhysRect, Option<DisplayKey>)], screens: &[Screen]) -> Vec<Slot> {
    let assigned = assign(frames, screens);
    let mut uses = vec![0usize; screens.len()];
    for &i in assigned.iter().flatten() {
        uses[i] += 1;
    }
    frames
        .iter()
        .zip(&assigned)
        .enumerate()
        .map(|(frame, (&(phys, _), &screen))| match screen {
            Some(i) => {
                let s = &screens[i];
                let logical = if uses[i] == 1 { s.bounds } else { logical_of(phys, s.scale()) };
                Slot { frame, screen: Some(s.id), logical, scale: s.scale(), phys }
            }
            None => Slot { frame, screen: None, logical: logical_of(phys, 1.0), scale: 1.0, phys },
        })
        .collect()
}

/// The index into `screens` each frame goes on: by key when some key names a display, else by geometry.
fn assign(frames: &[(PhysRect, Option<DisplayKey>)], screens: &[Screen]) -> Vec<Option<usize>> {
    let keyed = by_key(frames, screens);
    if keyed.iter().any(Option::is_some) {
        return keyed;
    }
    let phys: Vec<PhysRect> = frames.iter().map(|&(phys, _)| phys).collect();
    by_geometry(&phys, screens)
}

/// Each frame's display by key, given to the first frame that names it.
fn by_key(frames: &[(PhysRect, Option<DisplayKey>)], screens: &[Screen]) -> Vec<Option<usize>> {
    let mut taken = vec![false; screens.len()];
    frames
        .iter()
        .map(|&(_, key)| {
            let i = screens.iter().enumerate().position(|(i, s)| !taken[i] && key.is_some_and(|k| k.names(s.id, s.uuid)))?;
            taken[i] = true;
            Some(i)
        })
        .collect()
}

/// The index into `screens` each frame goes on, by geometry.
fn by_geometry(frames: &[PhysRect], screens: &[Screen]) -> Vec<Option<usize>> {
    let exact: Vec<Option<usize>> = frames
        .iter()
        .map(|f| {
            screens.iter().position(|s| {
                let scale = s.scale();
                (f.x as f32 / scale - s.bounds.x).abs() < 1.0 && (f.y as f32 / scale - s.bounds.y).abs() < 1.0
            })
        })
        .collect();
    let distinct = exact.iter().enumerate().all(|(i, a)| a.is_none() || exact[..i].iter().all(|b| b != a));
    if exact.iter().all(Option::is_some) && distinct {
        return exact;
    }
    if !frames.is_empty() && frames.len() == screens.len() {
        let mut by_frame: Vec<usize> = (0..frames.len()).collect();
        by_frame.sort_by_key(|&i| (frames[i].x, frames[i].y));
        // Both sides in physical pixels: with mixed scales the logical order can differ from it.
        let mut by_screen: Vec<usize> = (0..screens.len()).collect();
        let phys = |s: &Screen| (s.bounds.x * s.scale(), s.bounds.y * s.scale());
        by_screen.sort_by(|&a, &b| {
            let (pa, pb) = (phys(&screens[a]), phys(&screens[b]));
            pa.0.total_cmp(&pb.0).then(pa.1.total_cmp(&pb.1))
        });
        let mut out = vec![None; frames.len()];
        for (frame, screen) in by_frame.into_iter().zip(by_screen) {
            out[frame] = Some(screen);
        }
        return out;
    }
    frames.iter().map(|&f| most_overlap(screens.iter().map(Screen::extent), f)).collect()
}

/// The index of the extent `rect` overlaps most, the first of equals; none when it overlaps none.
fn most_overlap(extents: impl Iterator<Item = Extent>, rect: PhysRect) -> Option<usize> {
    let r = Extent::of(rect);
    let mut best: Option<(usize, i64)> = None;
    for (i, e) in extents.enumerate() {
        let area = r.overlap(e);
        if area > 0 && best.is_none_or(|(_, a)| area > a) {
            best = Some((i, area));
        }
    }
    best.map(|(i, _)| i)
}

fn logical_of(phys: PhysRect, scale: f32) -> Rect {
    Rect { x: phys.x as f32 / scale, y: phys.y as f32 / scale, w: phys.width as f32 / scale, h: phys.height as f32 / scale }
}

/// The slot (an index into `slots`) that carries the capture chrome: the hint, the toolbar and
/// the mode bar. In order: the monitor holding the selection's centre, the monitor with most of
/// the selection, the monitor under the cursor, then the first. A slot without a display has no
/// window to carry chrome, so it is passed over while any slot has one.
pub fn chrome_owner(slots: &[Slot], cursor: (i32, i32), selection: Option<PhysRect>) -> usize {
    let with_screen: Vec<usize> = (0..slots.len()).filter(|&i| slots[i].screen.is_some()).collect();
    let usable = if with_screen.is_empty() { (0..slots.len()).collect() } else { with_screen };
    let holding = |x: i64, y: i64| usable.iter().copied().find(|&i| Extent::of(slots[i].phys).contains(x, y));
    if let Some(sel) = selection {
        let centre = (i64::from(sel.x) + i64::from(sel.width) / 2, i64::from(sel.y) + i64::from(sel.height) / 2);
        if let Some(i) = holding(centre.0, centre.1) {
            return i;
        }
        let area = Extent::of(sel);
        let mut best: Option<(usize, i64)> = None;
        for &i in &usable {
            let a = area.overlap(Extent::of(slots[i].phys));
            if a > 0 && best.is_none_or(|(_, b)| a > b) {
                best = Some((i, a));
            }
        }
        if let Some((i, _)) = best {
            return i;
        }
    }
    holding(i64::from(cursor.0), i64::from(cursor.1)).or(usable.first().copied()).unwrap_or(0)
}

/// The monitor a pixel rectangle goes on, and the rectangle in that monitor's logical space: the one
/// holding its centre, else the one it covers most (the first of equals). The rectangle is cut to that
/// monitor first, so a part on another monitor is left out. None when it overlaps no monitor.
///
/// A pixel maps to logical space at the monitor's own scale, its pixel size over its logical size,
/// from the monitor's logical origin.
pub fn window_rect(rect: PhysRect, layouts: &[MonitorLayout]) -> Option<(MonitorId, Rect)> {
    let centre = (i64::from(rect.x) + i64::from(rect.width) / 2, i64::from(rect.y) + i64::from(rect.height) / 2);
    let extents = || layouts.iter().map(|l| Extent::of(l.monitor.rect));
    let index = extents().position(|e| e.contains(centre.0, centre.1)).or_else(|| most_overlap(extents(), rect))?;
    let layout = &layouts[index];
    let monitor = Extent::of(layout.monitor.rect);
    let r = Extent::of(rect);
    let (x0, y0) = (r.x0.max(monitor.x0), r.y0.max(monitor.y0));
    let (x1, y1) = (r.x1.min(monitor.x1), r.y1.min(monitor.y1));
    let sx = ratio(layout.monitor.rect.width, layout.logical.width);
    let sy = ratio(layout.monitor.rect.height, layout.logical.height);
    let logical = Rect {
        x: layout.logical.x + (x0 - monitor.x0) as f32 / sx,
        y: layout.logical.y + (y0 - monitor.y0) as f32 / sy,
        w: (x1 - x0) as f32 / sx,
        h: (y1 - y0) as f32 / sy,
    };
    Some((layout.monitor.id.clone(), logical))
}

/// A monitor's pixels on the desktop and its place in the logical space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub pixels: PhysRect,
    pub logical: LogicalRect,
    /// Pixels per logical unit.
    pub scale: f32,
}

impl Placed {
    /// At the scale its two sizes give.
    pub fn new(pixels: PhysRect, logical: LogicalRect) -> Placed {
        Placed { pixels, logical, scale: ratio(pixels.width, logical.width) }
    }

    /// How far a logical point is from the monitor, squared; 0 inside it.
    fn distance(&self, x: f32, y: f32) -> f32 {
        let l = self.logical;
        let (dx, dy) = ((l.x - x).max(x - l.x - l.width).max(0.0), (l.y - y).max(y - l.y - l.height).max(0.0));
        dx * dx + dy * dy
    }

    fn holds(&self, x: f32, y: f32) -> bool {
        let l = self.logical;
        x >= l.x && x < l.x + l.width && y >= l.y && y < l.y + l.height
    }
}

/// The desktop pixel under a logical point, where all monitors share one logical space (Wayland and macOS):
/// that of the monitor holding the point, else the nearest pixel of the nearest monitor. Desktop pixels can
/// have gaps between monitors of different scales there, so one monitor's scale says nothing about
/// the next. Not for Windows, where the logical places of two monitors can overlap ([pixel_in_window]).
pub fn pixel_under(x: f32, y: f32, monitors: &[Placed]) -> Option<(i32, i32)> {
    let nearest = || monitors.iter().min_by(|a, b| a.distance(x, y).total_cmp(&b.distance(x, y)));
    let m = monitors.iter().find(|m| m.holds(x, y)).or_else(nearest)?;
    let along = |at: f32, from: i32, side: u32| {
        let offset = (at * m.scale).round().clamp(0.0, side.saturating_sub(1) as f32);
        from.saturating_add(offset as i32)
    };
    Some((along(x - m.logical.x, m.pixels.x, m.pixels.width), along(y - m.logical.y, m.pixels.y, m.pixels.height)))
}

/// The desktop pixel at a position in the window over `monitor`, where desktop pixels run on from one
/// monitor to the next (Windows and X11). Right for a drag that leaves the window too.
pub fn pixel_in_window(monitor: PhysRect, scale: f32, x: f32, y: f32) -> (i32, i32) {
    (monitor.x + (x * scale).round() as i32, monitor.y + (y * scale).round() as i32)
}

/// Pixels per logical unit of a monitor along one axis; 1 where the desktop reports no size.
fn ratio(pixels: u32, logical: f32) -> f32 {
    let r = pixels as f32 / logical;
    if r.is_finite() && r > 0.0 { r } else { 1.0 }
}

/// The index of the screen holding the area's centre, else of the one it covers most.
pub fn home_screen(area: Rect, screens: &[Rect]) -> Option<usize> {
    let (cx, cy) = (area.x + area.w / 2.0, area.y + area.h / 2.0);
    let covered = |s: &Rect| {
        let w = s.right().min(area.right()) - s.x.max(area.x);
        let h = s.bottom().min(area.bottom()) - s.y.max(area.y);
        if w > 0.0 && h > 0.0 { w * h } else { 0.0 }
    };
    screens.iter().position(|s| cx >= s.x && cx < s.right() && cy >= s.y && cy < s.bottom()).or_else(|| {
        let most = screens.iter().enumerate().max_by(|(_, a), (_, b)| covered(a).total_cmp(&covered(b)))?;
        (covered(most.1) > 0.0).then_some(most.0)
    })
}

/// Where the recording bar goes so that it is not in the recorded picture, for a system that cannot
/// leave a window out of a capture: below the area, above it, right or left of it on `home`, else
/// bottom middle of another screen the area does not touch. With it comes that screen's index in
/// `others` (none: on `home`). Nothing when the area leaves no room. On `home` the bar keeps `gap`
/// from the screen's edges as from the area. One logical space throughout.
pub fn bar_outside(area: Rect, bar: (f32, f32), gap: f32, margin: f32, home: Rect, others: &[Rect]) -> Option<(Option<usize>, Rect)> {
    let (w, h) = bar;
    let home = Rect { x: home.x + gap, y: home.y + gap, w: home.w - 2.0 * gap, h: home.h - 2.0 * gap };
    let overlaps = |a: Rect, b: Rect| a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom();
    let fits = |r: &Rect| r.x >= home.x && r.y >= home.y && r.right() <= home.right() && r.bottom() <= home.bottom() && !overlaps(*r, area);
    let x = area.x.min(home.right() - w).max(home.x);
    let y = (area.bottom() - h).min(home.bottom() - h).max(home.y);
    let beside = [
        Rect { x, y: area.bottom() + gap, w, h },
        Rect { x, y: area.y - gap - h, w, h },
        Rect { x: area.right() + gap, y, w, h },
        Rect { x: area.x - gap - w, y, w, h },
    ];
    if let Some(r) = beside.into_iter().find(fits) {
        return Some((None, r));
    }
    others
        .iter()
        .enumerate()
        .filter(|(_, s)| s.w >= w && s.h >= h + margin && !overlaps(**s, area))
        .map(|(i, s)| (Some(i), Rect { x: s.x + (s.w - w) / 2.0, y: s.bottom() - h - margin, w, h }))
        .next()
}

/// Which side of a recording area a frame strip runs along.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

/// The corner of a recording area a mark sits at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// One window of the recording frame: one arm of a corner mark.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strip {
    pub side: Side,
    pub corner: Corner,
    pub rect: Rect,
    /// How far below the window's top its painted line starts (non-zero only for a `tall` top arm).
    pub line: f32,
}

/// The windows of the L-shaped marks at the corners of a recording `area`: arms `thickness` wide
/// and up to `arm` long, `gap` clear of the area. Every edge is a whole logical pixel, rounded away
/// from the area, so a fractional output scale never draws a mark onto the recorded picture.
/// Everything is in one logical space: `area` and `screens` alike.
///
/// `tall` makes the top and bottom arms that much taller, the extra away from the area (Windows makes
/// no window shorter than a title bar); near the top of its screen a top arm starts at the screen's
/// edge and hangs over the area instead. `slack` moves the left arms that far further out (Windows
/// rounds a narrow window up).
///
/// An arm that does not lie wholly on a screen is left out, as the system would cut it or shift it
/// onto the area. One on a neighbouring screen stays: an area that starts where two monitors meet
/// keeps its left marks on the other monitor.
pub fn recording_corners(area: Rect, thickness: f32, gap: f32, arm: f32, tall: f32, slack: f32, screens: &[Rect]) -> Vec<Strip> {
    let t = thickness;
    let left = (area.x - gap).floor() - t;
    let top = (area.y - gap).floor() - t;
    let right = (area.right() + gap).ceil();
    let bottom = (area.bottom() + gap).ceil();
    // On a small area an arm takes at most a third of its side, so two marks never join into a line.
    let across = arm.min(((right + t - left) / 3.0).floor());
    let down = arm.min(((bottom + t - top) / 3.0).floor()).max(t);
    let holding = |x: f32, y: f32| screens.iter().find(|s| x >= s.x && x < s.right() && y >= s.y && y < s.bottom());
    // An arm too short for a whole pixel (a side of an area about a pixel tall) is no window at all.
    let fits = |r: Rect| r.w >= 1.0 && r.h >= 1.0 && holding(r.x, r.y).is_some() && holding(r.right() - 0.5, r.bottom() - 0.5).is_some();
    let mut strips = Vec::with_capacity(8);
    for (corner, h_x, h_y, v_x, v_y) in [
        (Corner::TopLeft, left, top, left - slack, top + t),
        (Corner::TopRight, right + t - across, top, right, top + t),
        (Corner::BottomLeft, left, bottom, left - slack, bottom + t - down),
        (Corner::BottomRight, right + t - across, bottom, right, bottom + t - down),
    ] {
        let upper = matches!(corner, Corner::TopLeft | Corner::TopRight);
        let line = Rect { x: h_x, y: h_y, w: across, h: t };
        if fits(line)
            && let Some(screen) = holding(line.x, line.y)
        {
            let y = if upper { (line.y - tall).max(screen.y).min(line.y) } else { line.y };
            let side = if upper { Side::Top } else { Side::Bottom };
            strips.push(Strip { side, corner, rect: Rect { y, h: t + tall, ..line }, line: line.y - y });
        }
        let line = Rect { x: v_x, y: v_y, w: t, h: down - t };
        if fits(line) {
            let side = if matches!(corner, Corner::TopLeft | Corner::BottomLeft) { Side::Left } else { Side::Right };
            strips.push(Strip { side, corner, rect: line, line: 0.0 });
        }
    }
    strips
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use laqta_domain::geometry::Monitor;
    use laqta_ports::monitors::LogicalRect;

    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn phys(x: i32, y: i32, width: u32, height: u32) -> PhysRect {
        PhysRect { x, y, width, height }
    }

    fn screen(id: u64, bounds: Rect, scale: f32) -> Screen {
        Screen { id, uuid: None, bounds, work: bounds, scale }
    }

    /// 150% primary (2880x1620 physical) with a 100% monitor to its right. GPUI puts a display at
    /// its physical origin over its own scale, so the second one starts at 2880 logical.
    fn mixed() -> (Vec<PhysRect>, Vec<Screen>) {
        (
            vec![phys(0, 0, 2880, 1620), phys(2880, 0, 1920, 1080)],
            vec![screen(10, rect(0.0, 0.0, 1920.0, 1080.0), 1.5), screen(20, rect(2880.0, 0.0, 1920.0, 1080.0), 1.0)],
        )
    }

    /// A 100% monitor left of the primary: the desktop starts at x = -1920.
    fn left_of_primary() -> (Vec<PhysRect>, Vec<Screen>) {
        (
            vec![phys(0, 0, 1920, 1080), phys(-1920, 0, 1920, 1080)],
            vec![screen(1, rect(0.0, 0.0, 1920.0, 1080.0), 1.0), screen(2, rect(-1920.0, 0.0, 1920.0, 1080.0), 1.0)],
        )
    }

    #[test]
    fn pair_names_each_display_exactly_across_mixed_scales() {
        let (frames, screens) = mixed();
        let slots = pair(&keyless(&frames), &screens);
        assert_eq!(slots.len(), 2);
        assert_eq!((slots[0].frame, slots[0].screen, slots[0].scale), (0, Some(10), 1.5));
        assert_eq!(slots[0].logical, rect(0.0, 0.0, 1920.0, 1080.0));
        assert_eq!((slots[1].frame, slots[1].screen, slots[1].scale), (1, Some(20), 1.0));
        assert_eq!(slots[1].logical, rect(2880.0, 0.0, 1920.0, 1080.0));
        assert_eq!(slots[1].phys, frames[1]);
    }

    #[test]
    fn pair_is_independent_of_the_order_of_either_list() {
        let (frames, mut screens) = mixed();
        screens.reverse();
        let reversed = [frames[1], frames[0]];
        let slots = pair(&keyless(&reversed), &screens);
        assert_eq!(slots[0].screen, Some(20));
        assert_eq!(slots[1].screen, Some(10));
    }

    #[test]
    fn pair_handles_a_monitor_left_of_the_primary() {
        let (frames, screens) = left_of_primary();
        let slots = pair(&keyless(&frames), &screens);
        assert_eq!(slots[0].screen, Some(1));
        assert_eq!(slots[1].screen, Some(2));
        assert_eq!(slots[1].logical.x, -1920.0);
        // The same at 150%: -2880 physical is -1920 logical.
        let frames = [phys(0, 0, 1920, 1080), phys(-2880, 0, 2880, 1620)];
        let screens = [screen(1, rect(0.0, 0.0, 1920.0, 1080.0), 1.0), screen(2, rect(-1920.0, 0.0, 1920.0, 1080.0), 1.5)];
        let slots = pair(&keyless(&frames), &screens);
        assert_eq!((slots[1].screen, slots[1].scale), (Some(2), 1.5));
    }

    #[test]
    fn pair_falls_back_to_position_order_where_origins_do_not_line_up() {
        // Wayland: fractional scale, so no origin matches, but there is a display per frame.
        let frames = [phys(2400, 0, 2400, 1350), phys(0, 0, 2400, 1350)];
        let screens = [screen(7, rect(2000.0, 0.0, 2000.0, 1125.0), 1.0), screen(8, rect(0.0, 0.0, 2000.0, 1125.0), 1.0)];
        let slots = pair(&keyless(&frames), &screens);
        assert_eq!(slots[0].screen, Some(7));
        assert_eq!(slots[1].screen, Some(8));
        assert_eq!(slots[0].logical, screens[0].bounds);
    }

    #[test]
    fn pair_shares_a_single_x11_screen_between_two_monitors() {
        let frames = [phys(0, 0, 1920, 1080), phys(1920, 0, 1920, 1080)];
        let screens = [screen(1, rect(0.0, 0.0, 3840.0, 1080.0), 1.0)];
        let slots = pair(&keyless(&frames), &screens);
        assert_eq!(slots.len(), 2);
        assert_eq!((slots[0].screen, slots[1].screen), (Some(1), Some(1)));
        assert_eq!(slots[0].logical, rect(0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(slots[1].logical, rect(1920.0, 0.0, 1920.0, 1080.0));
    }

    #[test]
    fn pair_keeps_an_empty_slot_for_a_frame_with_no_screen() {
        let (frames, screens) = mixed();
        // Only the first display is known: the second frame keeps its slot.
        let slots = pair(&keyless(&frames), &screens[..1]);
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].screen, Some(10));
        assert_eq!(slots[1].screen, None);
        assert_eq!(slots[1].frame, 1);
        assert_eq!(slots[1].scale, 1.0);
        assert_eq!(slots[1].logical, rect(2880.0, 0.0, 1920.0, 1080.0));
        // No displays at all: a slot per frame still.
        let none = pair(&keyless(&frames), &[]);
        assert_eq!(none.len(), 2);
        assert!(none.iter().all(|s| s.screen.is_none()));
        assert!(pair(&keyless(&[]), &screens).is_empty());
    }

    /// The frames with no display key, as the overlay passes them when none is known.
    fn keyless(frames: &[PhysRect]) -> Vec<(PhysRect, Option<DisplayKey>)> {
        frames.iter().map(|&f| (f, None)).collect()
    }

    fn keyed(frame: PhysRect, key: DisplayKey) -> (PhysRect, Option<DisplayKey>) {
        (frame, Some(key))
    }

    fn uuid_screen(id: u64, uuid: u128, bounds: Rect, scale: f32) -> Screen {
        Screen { uuid: Some(uuid), ..screen(id, bounds, scale) }
    }

    fn lrect(x: f32, y: f32, width: f32, height: f32) -> LogicalRect {
        LogicalRect { x, y, width, height }
    }

    /// A monitor with its pixel rect and its logical rect; its scale is the pixel width over the logical one.
    fn layout(id: &str, pixels: PhysRect, logical: LogicalRect) -> MonitorLayout {
        let scale = pixels.width as f32 / logical.width;
        let monitor = Monitor { id: MonitorId(id.into()), name: id.into(), rect: pixels, scale, primary: false };
        MonitorLayout { monitor, logical, room: pixels }
    }

    #[test]
    fn a_key_tells_apart_two_displays_at_the_same_origin() {
        let screens = [uuid_screen(1, 0xA, rect(0.0, 0.0, 1920.0, 1080.0), 1.0), uuid_screen(2, 0xB, rect(0.0, 0.0, 1920.0, 1080.0), 1.0)];
        let frames = [keyed(phys(0, 0, 1920, 1080), DisplayKey::Uuid(0xB)), keyed(phys(0, 0, 1920, 1080), DisplayKey::Uuid(0xA))];
        let slots = pair(&frames, &screens);
        assert_eq!((slots[0].screen, slots[1].screen), (Some(2), Some(1)));
        let frames = [keyed(phys(0, 0, 1920, 1080), DisplayKey::Id(2)), keyed(phys(0, 0, 1920, 1080), DisplayKey::Id(1))];
        let slots = pair(&frames, &screens);
        assert_eq!((slots[0].screen, slots[1].screen), (Some(2), Some(1)));
        assert!(slots.iter().all(|s| s.logical == rect(0.0, 0.0, 1920.0, 1080.0)));
    }

    #[test]
    fn three_displays_with_coinciding_logical_positions_are_told_apart_by_key() {
        // Windows at 200%, 100% and 150%, placed so that all three have the logical rect 1920,0 1920x1080 (B21).
        let bounds = rect(1920.0, 0.0, 1920.0, 1080.0);
        let screens = [screen(3, bounds, 2.0), screen(1, bounds, 1.0), screen(2, bounds, 1.5)];
        let frames = [
            keyed(phys(3840, 0, 3840, 2160), DisplayKey::Id(3)),
            keyed(phys(1920, 0, 1920, 1080), DisplayKey::Id(1)),
            keyed(phys(2880, 0, 2880, 1620), DisplayKey::Id(2)),
        ];
        let slots = pair(&frames, &screens);
        assert_eq!(slots.iter().map(|s| s.screen).collect::<Vec<_>>(), [Some(3), Some(1), Some(2)]);
        assert_eq!(slots.iter().map(|s| s.scale).collect::<Vec<_>>(), [2.0, 1.0, 1.5]);
        assert!(slots.iter().all(|s| s.logical == bounds));
    }

    #[test]
    fn a_monitor_left_of_and_above_the_primary_is_paired_by_key() {
        // The primary at 0,0, one monitor left of it and one above it (B26), listed out of order.
        let left = rect(-1920.0, 0.0, 1920.0, 1080.0);
        let above = rect(0.0, -1080.0, 1920.0, 1080.0);
        let screens = [screen(3, above, 1.0), screen(1, rect(0.0, 0.0, 1920.0, 1080.0), 1.0), screen(2, left, 1.0)];
        let frames = [
            keyed(phys(-1920, 0, 1920, 1080), DisplayKey::Id(2)),
            keyed(phys(0, -1080, 1920, 1080), DisplayKey::Id(3)),
            keyed(phys(0, 0, 1920, 1080), DisplayKey::Id(1)),
        ];
        let slots = pair(&frames, &screens);
        assert_eq!(slots.iter().map(|s| s.screen).collect::<Vec<_>>(), [Some(2), Some(3), Some(1)]);
        assert_eq!(slots[0].logical, left);
        assert_eq!(slots[1].logical, above);
    }

    #[test]
    fn a_display_goes_to_the_first_frame_that_names_it() {
        let screens = [screen(1, rect(0.0, 0.0, 1920.0, 1080.0), 1.0), screen(2, rect(1920.0, 0.0, 1920.0, 1080.0), 1.0)];
        let frames = [keyed(phys(0, 0, 1920, 1080), DisplayKey::Id(1)), keyed(phys(1920, 0, 1920, 1080), DisplayKey::Id(1))];
        let slots = pair(&frames, &screens);
        assert_eq!((slots[0].screen, slots[1].screen), (Some(1), None));
        assert_eq!((slots[1].scale, slots[1].logical), (1.0, rect(1920.0, 0.0, 1920.0, 1080.0)));
    }

    #[test]
    fn one_key_match_leaves_the_other_frame_without_a_display() {
        let (pixels, screens) = mixed();
        let slots = pair(&[keyed(pixels[0], DisplayKey::Id(10)), (pixels[1], None)], &screens);
        assert_eq!((slots[0].screen, slots[1].screen), (Some(10), None));
        assert_eq!((slots[1].scale, slots[1].logical), (1.0, rect(2880.0, 0.0, 1920.0, 1080.0)));
        // A key that names no display leaves its frame without one; the other frame keeps its match.
        let slots = pair(&[keyed(pixels[0], DisplayKey::Id(99)), keyed(pixels[1], DisplayKey::Id(20))], &screens);
        assert_eq!((slots[0].screen, slots[1].screen), (None, Some(20)));
    }

    #[test]
    fn keys_that_name_no_display_leave_the_geometry_in_charge() {
        let (pixels, screens) = mixed();
        let unknown = [keyed(pixels[0], DisplayKey::Uuid(7)), keyed(pixels[1], DisplayKey::Id(99))];
        assert_eq!(pair(&unknown, &screens), pair(&keyless(&pixels), &screens));
        assert_eq!(pair(&keyless(&pixels), &screens)[1].screen, Some(20));
    }

    #[test]
    fn window_rect_maps_a_window_at_the_scale_of_its_monitor() {
        // Windows: 150% on the left (3840x2160 pixels), 100% to its right.
        let layouts = [
            layout("A", phys(0, 0, 3840, 2160), lrect(0.0, 0.0, 2560.0, 1440.0)),
            layout("B", phys(3840, 0, 1920, 1080), lrect(2560.0, 0.0, 1920.0, 1080.0)),
        ];
        assert_eq!(window_rect(phys(3900, 100, 400, 300), &layouts), Some((MonitorId("B".into()), rect(2620.0, 100.0, 400.0, 300.0))));
        assert_eq!(window_rect(phys(600, 300, 1200, 600), &layouts), Some((MonitorId("A".into()), rect(400.0, 200.0, 800.0, 400.0))));
    }

    #[test]
    fn window_rect_maps_a_second_macos_display_from_its_own_origin() {
        // A 2x main display, and a 1x display to its right that sits higher up.
        let layouts = [
            layout("main", phys(0, 0, 3024, 1964), lrect(0.0, 0.0, 1512.0, 982.0)),
            layout("side", phys(3024, -400, 1920, 1080), lrect(1512.0, -400.0, 1920.0, 1080.0)),
        ];
        assert_eq!(window_rect(phys(3100, -300, 200, 100), &layouts), Some((MonitorId("side".into()), rect(1588.0, -300.0, 200.0, 100.0))));
        // An area across both, with its centre on the side one: only that part is recorded (ADR 030).
        assert_eq!(window_rect(phys(2424, 0, 2000, 400), &layouts), Some((MonitorId("side".into()), rect(1512.0, 0.0, 1400.0, 400.0))));
    }

    /// A scale 1 monitor left of a scale 2 one, as Wayland and macOS lay out their pixels.
    fn gap() -> [Placed; 2] {
        [
            Placed::new(phys(0, 0, 1920, 1080), lrect(0.0, 0.0, 1920.0, 1080.0)),
            Placed::new(phys(3840, 0, 3840, 2160), lrect(1920.0, 0.0, 1920.0, 1080.0)),
        ]
    }

    #[test]
    fn a_pointer_is_read_at_the_scale_of_the_monitor_under_it() {
        assert_eq!(pixel_under(1000.0, 500.0, &gap()), Some((1000, 500)));
        // A drag that goes on into the other monitor, seen from either window.
        assert_eq!(pixel_under(2020.0, 500.0, &gap()), Some((4040, 1000)));
        assert_eq!(pixel_under(1920.0, 0.0, &gap()), Some((3840, 0)));
        // Never a pixel in the gap: the last one of the left monitor is 1919.
        assert_eq!(pixel_under(1919.8, 0.0, &gap()), Some((1919, 0)));
    }

    #[test]
    fn a_pointer_past_every_monitor_takes_the_nearest_pixel() {
        assert_eq!(pixel_under(-30.0, 500.0, &gap()), Some((0, 500)));
        assert_eq!(pixel_under(5000.0, 2000.0, &gap()), Some((7679, 2159)));
        assert_eq!(pixel_under(100.0, 1080.0, &gap()), Some((100, 1079)));
        assert_eq!(pixel_under(0.0, 0.0, &[]), None);
    }

    #[test]
    fn a_drag_on_windows_goes_on_in_desktop_pixels() {
        // 150% on the left; the 100% monitor beside it has a logical place that overlaps it.
        let left = phys(0, 0, 2880, 1620);
        assert_eq!(pixel_in_window(left, 1.5, 1000.0, 100.0), (1500, 150));
        assert_eq!(pixel_in_window(left, 1.5, 2000.0, 100.0), (3000, 150));
        assert_eq!(pixel_in_window(phys(2880, 0, 1920, 1080), 1.0, 120.0, 150.0), (3000, 150));
    }

    #[test]
    fn window_rect_maps_an_area_on_either_side_of_the_gap_between_mixed_scales() {
        let layouts = [
            layout("A", phys(0, 0, 1920, 1080), lrect(0.0, 0.0, 1920.0, 1080.0)),
            layout("B", phys(3840, 0, 3840, 2160), lrect(1920.0, 0.0, 1920.0, 1080.0)),
        ];
        assert_eq!(window_rect(phys(100, 200, 400, 300), &layouts), Some((MonitorId("A".into()), rect(100.0, 200.0, 400.0, 300.0))));
        assert_eq!(window_rect(phys(4040, 200, 400, 300), &layouts), Some((MonitorId("B".into()), rect(2020.0, 100.0, 200.0, 150.0))));
    }

    #[test]
    fn window_rect_maps_wayland_outputs_of_one_scale() {
        // Two outputs at scale 1.5, laid out at 1920 logical each.
        let layouts = [
            layout("A", phys(0, 0, 2880, 1620), lrect(0.0, 0.0, 1920.0, 1080.0)),
            layout("B", phys(2880, 0, 2880, 1620), lrect(1920.0, 0.0, 1920.0, 1080.0)),
        ];
        assert_eq!(window_rect(phys(1440, 810, 720, 405), &layouts), Some((MonitorId("A".into()), rect(960.0, 540.0, 480.0, 270.0))));
        assert_eq!(window_rect(phys(3600, 810, 720, 405), &layouts), Some((MonitorId("B".into()), rect(2400.0, 540.0, 480.0, 270.0))));
        // An area across both is cut to the monitor holding its centre.
        assert_eq!(window_rect(phys(2580, 150, 900, 300), &layouts), Some((MonitorId("B".into()), rect(1920.0, 100.0, 400.0, 200.0))));
    }

    #[test]
    fn window_rect_takes_the_monitor_covering_most_when_the_centre_is_in_a_gap() {
        let layouts = [
            layout("A", phys(0, 0, 1920, 1080), lrect(0.0, 0.0, 1920.0, 1080.0)),
            layout("B", phys(2100, 0, 1920, 1080), lrect(2100.0, 0.0, 1920.0, 1080.0)),
        ];
        // The centre is at x 1950, in the gap: 220 px on A, 100 px on B.
        assert_eq!(window_rect(phys(1700, 100, 500, 200), &layouts), Some((MonitorId("A".into()), rect(1700.0, 100.0, 220.0, 200.0))));
        assert_eq!(window_rect(phys(5000, 5000, 100, 100), &layouts), None);
    }

    fn two_slots() -> Vec<Slot> {
        // Two monitors with a gap between them: A is 0..1000, B is 1100..2100.
        let frames = [phys(0, 0, 1000, 800), phys(1100, 0, 1000, 800)];
        let screens = [screen(1, rect(0.0, 0.0, 1000.0, 800.0), 1.0), screen(2, rect(1100.0, 0.0, 1000.0, 800.0), 1.0)];
        pair(&keyless(&frames), &screens)
    }

    #[test]
    fn chrome_owner_prefers_the_monitor_holding_the_selection_centre() {
        let slots = two_slots();
        // Most of it is on A, but the centre (1150) is on B.
        let sel = phys(400, 100, 1500, 200);
        assert_eq!(chrome_owner(&slots, (10, 10), Some(sel)), 1);
        // The cursor is elsewhere and doesn't matter.
        assert_eq!(chrome_owner(&slots, (2000, 10), Some(phys(100, 100, 200, 200))), 0);
    }

    #[test]
    fn chrome_owner_takes_most_overlap_when_the_centre_is_between_monitors() {
        let slots = two_slots();
        // 700..1300: the centre (1000) is in the gap; 300 px on A, 200 on B.
        let sel = phys(700, 100, 600, 200);
        assert_eq!(chrome_owner(&slots, (1500, 10), Some(sel)), 0);
        // 800..1700: the centre (1250) is on B.
        let sel = phys(800, 100, 900, 200);
        assert_eq!(chrome_owner(&slots, (10, 10), Some(sel)), 1);
        // 900..1400: the centre (1150) is on B; 100 px on A, 300 on B.
        let sel = phys(900, 100, 500, 200);
        assert_eq!(chrome_owner(&slots, (10, 10), Some(sel)), 1);
    }

    #[test]
    fn chrome_owner_falls_back_to_the_cursor_then_the_first() {
        let slots = two_slots();
        assert_eq!(chrome_owner(&slots, (1500, 300), None), 1);
        assert_eq!(chrome_owner(&slots, (500, 300), None), 0);
        // A selection off every monitor says nothing: the cursor decides.
        assert_eq!(chrome_owner(&slots, (1500, 300), Some(phys(5000, 5000, 100, 100))), 1);
        // The cursor is off every monitor too.
        assert_eq!(chrome_owner(&slots, (-500, 9000), None), 0);
        assert_eq!(chrome_owner(&[], (0, 0), None), 0);
    }

    #[test]
    fn chrome_owner_passes_over_a_slot_without_a_screen() {
        let frames = [phys(0, 0, 1000, 800), phys(1100, 0, 1000, 800)];
        let screens = [screen(2, rect(1100.0, 0.0, 1000.0, 800.0), 1.0)];
        let slots = pair(&keyless(&frames), &screens);
        assert_eq!(slots[0].screen, None);
        assert_eq!(chrome_owner(&slots, (10, 10), Some(phys(100, 100, 200, 200))), 1);
        assert_eq!(chrome_owner(&slots, (10, 10), None), 1);
    }

    /// Two monitors side by side, logical pixels.
    fn side_by_side() -> Vec<Rect> {
        vec![rect(0.0, 0.0, 1920.0, 1080.0), rect(1920.0, 0.0, 1920.0, 1080.0)]
    }

    #[test]
    fn an_overlay_window_is_never_larger_than_its_monitor() {
        let frame = phys(0, 0, 3840, 2160);
        // A scale 1 monitor beside a scale 2 one.
        assert_eq!(overlay_size(frame, 1.0, Some(lrect(0.0, 0.0, 1920.0, 1080.0))), (1920.0, 1080.0));
        assert_eq!(overlay_size(frame, 2.0, Some(lrect(1920.0, 0.0, 1920.0, 1080.0))), (1920.0, 1080.0));
        // No list of monitors: the frame decides.
        assert_eq!(overlay_size(frame, 1.5, None), (2560.0, 1440.0));
    }

    #[test]
    fn the_home_screen_holds_the_centre_or_most_of_the_area() {
        let screens = [rect(0.0, 0.0, 1920.0, 1080.0), rect(1920.0, 0.0, 1280.0, 720.0)];
        assert_eq!(home_screen(rect(2000.0, 10.0, 100.0, 100.0), &screens), Some(1));
        // The centre is below the smaller screen.
        assert_eq!(home_screen(rect(1800.0, 600.0, 900.0, 480.0), &screens), Some(1));
        assert_eq!(home_screen(rect(5000.0, 0.0, 100.0, 100.0), &screens), None);
    }

    const BAR: (f32, f32) = (360.0, 44.0);

    fn outside(area: Rect, others: &[Rect]) -> Option<(Option<usize>, Rect)> {
        bar_outside(area, BAR, 8.0, 48.0, rect(0.0, 0.0, 1920.0, 1080.0), others)
    }

    #[test]
    fn the_bar_goes_below_above_or_beside_the_area() {
        assert_eq!(outside(rect(100.0, 200.0, 800.0, 600.0), &[]), Some((None, rect(100.0, 808.0, 360.0, 44.0))));
        // No room below.
        assert_eq!(outside(rect(100.0, 200.0, 800.0, 880.0), &[]), Some((None, rect(100.0, 148.0, 360.0, 44.0))));
        // Full height: right of it, then left of it.
        assert_eq!(outside(rect(0.0, 0.0, 800.0, 1080.0), &[]), Some((None, rect(808.0, 1028.0, 360.0, 44.0))));
        assert_eq!(outside(rect(1120.0, 0.0, 800.0, 1080.0), &[]), Some((None, rect(752.0, 1028.0, 360.0, 44.0))));
        // Kept on screen at the right edge, the gap away from it.
        assert_eq!(outside(rect(1800.0, 200.0, 120.0, 100.0), &[]), Some((None, rect(1552.0, 308.0, 360.0, 44.0))));
        // And at the left one.
        assert_eq!(outside(rect(0.0, 200.0, 120.0, 100.0), &[]), Some((None, rect(8.0, 308.0, 360.0, 44.0))));
    }

    #[test]
    fn the_bar_of_a_full_screen_goes_to_a_screen_the_area_does_not_touch() {
        let full = rect(0.0, 0.0, 1920.0, 1080.0);
        assert_eq!(outside(full, &[]), None);
        assert_eq!(outside(full, &[rect(1920.0, 0.0, 1280.0, 720.0)]), Some((Some(0), rect(2380.0, 628.0, 360.0, 44.0))));
        // Too small to hold it, then one left of the recorded one.
        let others = [rect(1920.0, 0.0, 300.0, 300.0), rect(-1920.0, 0.0, 1920.0, 1080.0)];
        assert_eq!(outside(full, &others), Some((Some(1), rect(-1140.0, 988.0, 360.0, 44.0))));
        // The area covers both screens.
        assert_eq!(outside(rect(0.0, 0.0, 3840.0, 1080.0), &[rect(1920.0, 0.0, 1920.0, 1080.0)]), None);
    }

    fn sides(strips: &[Strip]) -> Vec<(Corner, Side)> {
        strips.iter().map(|s| (s.corner, s.side)).collect()
    }

    const ALL: [(Corner, Side); 8] = [
        (Corner::TopLeft, Side::Top),
        (Corner::TopLeft, Side::Left),
        (Corner::TopRight, Side::Top),
        (Corner::TopRight, Side::Right),
        (Corner::BottomLeft, Side::Bottom),
        (Corner::BottomLeft, Side::Left),
        (Corner::BottomRight, Side::Bottom),
        (Corner::BottomRight, Side::Right),
    ];

    #[test]
    fn a_frame_is_four_corner_marks_a_gap_outside_the_area() {
        let strips = recording_corners(rect(100.0, 200.0, 400.0, 300.0), 3.0, 2.0, 20.0, 0.0, 0.0, &side_by_side());
        assert_eq!(sides(&strips), ALL);
        let rects: Vec<Rect> = strips.iter().map(|s| s.rect).collect();
        assert_eq!(
            rects,
            vec![
                rect(95.0, 195.0, 20.0, 3.0),
                rect(95.0, 198.0, 3.0, 17.0),
                rect(485.0, 195.0, 20.0, 3.0),
                rect(502.0, 198.0, 3.0, 17.0),
                rect(95.0, 502.0, 20.0, 3.0),
                rect(95.0, 485.0, 3.0, 17.0),
                rect(485.0, 502.0, 20.0, 3.0),
                rect(502.0, 485.0, 3.0, 17.0),
            ]
        );
    }

    /// Sway at 125%: an area in physical pixels lands on fractions of a logical one. Every mark
    /// stays fully off it, on whole pixels.
    #[test]
    fn marks_never_touch_an_area_at_a_fractional_scale() {
        let area = rect(41.6, 83.2, 1177.6, 524.8);
        for s in recording_corners(area, 3.0, 2.0, 20.0, 0.0, 0.0, &side_by_side()) {
            let r = s.rect;
            assert_eq!((r.x.fract(), r.y.fract(), r.w.fract(), r.h.fract()), (0.0, 0.0, 0.0, 0.0), "{s:?}");
            let apart = r.right() <= area.x || r.x >= area.right() || r.bottom() <= area.y || r.y >= area.bottom();
            assert!(apart, "{s:?} overlaps the area");
        }
    }

    #[test]
    fn arms_take_at_most_a_third_of_a_small_area() {
        let strips = recording_corners(rect(100.0, 200.0, 10.0, 6.0), 3.0, 2.0, 20.0, 0.0, 0.0, &side_by_side());
        assert_eq!(strips[0].rect.w, 6.0);
        assert_eq!(strips[1].rect.h, 2.0);
        assert_eq!(strips[2].rect.x, 109.0);
    }

    #[test]
    fn an_area_a_pixel_tall_has_no_empty_arms() {
        let strips = recording_corners(rect(100.0, 200.0, 40.0, 1.0), 3.0, 2.0, 20.0, 0.0, 0.0, &side_by_side());
        assert!(strips.iter().all(|s| s.rect.w >= 1.0 && s.rect.h >= 1.0), "{strips:?}");
        assert_eq!(strips.len(), 4, "the across arms stay: {strips:?}");
    }

    /// The review's case: an area whose left edge is where two monitors meet keeps its left marks,
    /// which lie on the left monitor.
    #[test]
    fn an_area_at_the_seam_of_two_monitors_keeps_its_left_marks() {
        let strips = recording_corners(rect(1920.0, 200.0, 400.0, 300.0), 3.0, 2.0, 20.0, 0.0, 1.0, &side_by_side());
        assert_eq!(sides(&strips), ALL);
        assert_eq!(strips[1].rect, rect(1914.0, 198.0, 3.0, 17.0));
    }

    #[test]
    fn a_mark_off_every_screen_is_left_out() {
        // Against the desktop's left and top edges only the far corners keep marks.
        let strips = recording_corners(rect(0.0, 0.0, 400.0, 300.0), 3.0, 2.0, 20.0, 0.0, 0.0, &side_by_side());
        assert_eq!(sides(&strips), vec![(Corner::BottomRight, Side::Bottom), (Corner::BottomRight, Side::Right)]);
        // A monitor left of the primary: negative coordinates are a screen like any other.
        let screens = [rect(-1920.0, 0.0, 1920.0, 1080.0), rect(0.0, 0.0, 1920.0, 1080.0)];
        let strips = recording_corners(rect(0.0, 100.0, 400.0, 300.0), 3.0, 2.0, 20.0, 0.0, 0.0, &screens);
        assert_eq!(sides(&strips), ALL);
        assert_eq!(strips[1].rect.x, -5.0);
        // A full-screen area has no room for any.
        assert!(recording_corners(rect(0.0, 0.0, 1920.0, 1080.0), 3.0, 2.0, 20.0, 0.0, 0.0, &side_by_side()[..1]).is_empty());
    }

    #[test]
    fn a_tall_top_arm_stops_at_the_top_of_its_screen() {
        // Room above: the arm ends at the gap with its extra above, its line at the bottom.
        let strips = recording_corners(rect(100.0, 200.0, 400.0, 300.0), 3.0, 2.0, 20.0, 37.0, 0.0, &side_by_side());
        assert_eq!((strips[0].rect, strips[0].line), (rect(95.0, 158.0, 20.0, 40.0), 37.0));
        assert_eq!((strips[4].rect, strips[4].line), (rect(95.0, 502.0, 20.0, 40.0), 0.0));
        // Ten pixels from the top: the arm starts at the screen's edge and hangs over the area.
        let strips = recording_corners(rect(100.0, 10.0, 400.0, 300.0), 3.0, 2.0, 20.0, 37.0, 0.0, &side_by_side());
        assert_eq!((strips[0].rect, strips[0].line), (rect(95.0, 0.0, 20.0, 40.0), 5.0));
    }
}
