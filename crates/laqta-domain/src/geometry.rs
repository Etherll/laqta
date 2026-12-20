//! Physical-pixel geometry.

use crate::capture::FullScreenLayout;

/// A rectangle in physical pixels, in the virtual-desktop coordinate space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PhysRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl PhysRect {
    pub fn right(self) -> i32 {
        self.x.saturating_add_unsigned(self.width)
    }

    pub fn bottom(self) -> i32 {
        self.y.saturating_add_unsigned(self.height)
    }

    /// The smallest rect containing both.
    pub fn union(self, other: PhysRect) -> PhysRect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        PhysRect { x, y, width: right.abs_diff(x), height: bottom.abs_diff(y) }
    }

    /// The part both rectangles cover, or `None` when they share no pixel.
    pub fn intersection(self, other: PhysRect) -> Option<PhysRect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (right > x && bottom > y).then(|| PhysRect { x, y, width: right.abs_diff(x), height: bottom.abs_diff(y) })
    }
}

/// `area` clipped to the monitor it overlaps most (the first on a tie), or `None` when it overlaps none.
/// An area that spans monitors cannot be recorded as one stream, so the recording keeps the biggest part.
pub fn largest_overlap(area: PhysRect, monitors: &[PhysRect]) -> Option<PhysRect> {
    let mut best: Option<(u64, PhysRect)> = None;
    for monitor in monitors {
        if let Some(part) = area.intersection(*monitor) {
            let size = u64::from(part.width) * u64::from(part.height);
            if best.is_none_or(|(most, _)| size > most) {
                best = Some((size, part));
            }
        }
    }
    best.map(|(_, part)| part)
}

/// Where each monitor goes in a full-screen capture. `own` holds each monitor's pixel rect and `room`
/// its rect at the largest scale, in the same order. The picture is the union of the places.
pub fn full_screen_places(own: &[PhysRect], room: &[PhysRect], layout: FullScreenLayout) -> Vec<PhysRect> {
    match layout {
        FullScreenLayout::MatchSizes => room.to_vec(),
        FullScreenLayout::KeepPositions => own.to_vec(),
        FullScreenLayout::SideBySide => side_by_side(own),
    }
}

/// `own` with every column and row that no monitor covers removed. The first column and row keep
/// their place; a monitor after a gap moves left or up by the size of the gaps before it.
fn side_by_side(own: &[PhysRect]) -> Vec<PhysRect> {
    let columns: Vec<(i64, i64)> = own.iter().map(|r| (i64::from(r.x), i64::from(r.x) + i64::from(r.width))).collect();
    let rows: Vec<(i64, i64)> = own.iter().map(|r| (i64::from(r.y), i64::from(r.y) + i64::from(r.height))).collect();
    let xs = packed_starts(&columns);
    let ys = packed_starts(&rows);
    own.iter()
        .zip(xs.into_iter().zip(ys))
        .map(|(r, (x, y))| PhysRect {
            x: i32::try_from(x).unwrap_or(r.x),
            y: i32::try_from(y).unwrap_or(r.y),
            width: r.width,
            height: r.height,
        })
        .collect()
}

/// Each span's start once the gaps between the spans are removed, in the order given. The first
/// span keeps its start, because nothing lies before it.
fn packed_starts(spans: &[(i64, i64)]) -> Vec<i64> {
    // Merged runs of covered space as (start, end, gap removed before the run).
    let mut sorted = spans.to_vec();
    sorted.sort_unstable();
    let mut runs: Vec<(i64, i64, i64)> = Vec::new();
    for (start, end) in sorted {
        match runs.last_mut() {
            Some(run) if start <= run.1 => run.1 = run.1.max(end),
            Some(run) => {
                let removed = run.2 + (start - run.1);
                runs.push((start, end, removed));
            }
            None => runs.push((start, end, 0)),
        }
    }
    spans
        .iter()
        .map(|&(start, _)| {
            let removed = runs.iter().rev().find(|run| run.0 <= start).map_or(0, |run| run.2);
            start - removed
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct MonitorId(pub String);

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub id: MonitorId,
    pub name: String,
    pub rect: PhysRect,
    pub scale: f32,
    pub primary: bool,
}

/// Why a saved area cannot be used on the monitors that are connected now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AreaError {
    /// The monitor the area names is not connected.
    MonitorMissing,
    /// No part of the area is left on its monitor.
    Outside,
}

/// A saved area in desktop pixels. With no `monitor` it already is. With one, the rectangle is measured from that
/// monitor's top-left corner and cut to the monitor.
pub fn resolve_area(area: PhysRect, monitor: Option<&str>, monitors: &[Monitor]) -> Result<PhysRect, AreaError> {
    let Some(id) = monitor else {
        return Ok(area);
    };
    let on = monitors.iter().find(|m| m.id.0 == id).ok_or(AreaError::MonitorMissing)?;
    let moved = PhysRect { x: area.x.saturating_add(on.rect.x), y: area.y.saturating_add(on.rect.y), ..area };
    moved.intersection(on.rect).ok_or(AreaError::Outside)
}

/// The rectangles that share a pixel with a monitor, unchanged and in their order.
pub fn on_monitors(rects: &[PhysRect], monitors: &[Monitor]) -> Vec<PhysRect> {
    rects.iter().copied().filter(|r| monitors.iter().any(|m| r.intersection(m.rect).is_some())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named_monitor(id: &str, rect: PhysRect) -> Monitor {
        Monitor { id: MonitorId(id.to_owned()), name: id.to_owned(), rect, scale: 1.0, primary: false }
    }

    #[test]
    fn an_area_with_no_monitor_is_in_desktop_pixels() {
        let area = rect(-40, 10, 300, 200);
        assert_eq!(resolve_area(area, None, &[]), Ok(area));
    }

    #[test]
    fn an_area_on_a_monitor_that_is_not_connected_is_missing() {
        let monitors = [named_monitor("DP-1", rect(0, 0, 1920, 1080))];
        assert_eq!(resolve_area(rect(0, 0, 10, 10), Some("DP-2"), &monitors), Err(AreaError::MonitorMissing));
    }

    #[test]
    fn an_area_moves_with_the_origin_of_its_monitor() {
        let monitors = [named_monitor("DP-1", rect(0, 0, 1920, 1080)), named_monitor("DP-2", rect(1920, -200, 2560, 1440))];
        assert_eq!(resolve_area(rect(200, 200, 800, 600), Some("DP-2"), &monitors), Ok(rect(2120, 0, 800, 600)));
    }

    #[test]
    fn an_area_that_no_longer_fits_its_monitor_is_cut_to_it() {
        let monitors = [named_monitor("DP-1", rect(0, 0, 1920, 1080))];
        assert_eq!(resolve_area(rect(1800, 1000, 400, 300), Some("DP-1"), &monitors), Ok(rect(1800, 1000, 120, 80)));
    }

    #[test]
    fn an_area_on_no_part_of_its_monitor_is_outside() {
        let monitors = [named_monitor("DP-1", rect(0, 0, 1920, 1080))];
        assert_eq!(resolve_area(rect(1920, 0, 10, 10), Some("DP-1"), &monitors), Err(AreaError::Outside));
        assert_eq!(resolve_area(rect(2000, 2000, 10, 10), Some("DP-1"), &monitors), Err(AreaError::Outside));
    }

    #[test]
    fn on_monitors_keeps_the_rects_that_share_a_pixel_with_a_monitor_in_order() {
        let monitors = [named_monitor("DP-1", rect(0, 0, 100, 100))];
        let inside = rect(10, 10, 20, 20);
        let touching = rect(100, 0, 10, 10);
        let across = rect(95, 95, 10, 10);
        let outside = rect(200, 200, 10, 10);
        assert_eq!(on_monitors(&[outside, inside, touching, across], &monitors), vec![inside, across]);
        assert!(on_monitors(&[inside], &[]).is_empty());
    }

    #[test]
    fn union_spans_both() {
        let a = PhysRect { x: 0, y: 0, width: 1920, height: 1080 };
        let b = PhysRect { x: 1920, y: -200, width: 2560, height: 1440 };
        assert_eq!(a.union(b), PhysRect { x: 0, y: -200, width: 4480, height: 1440 });
        assert_eq!(b.union(a), a.union(b));
        assert_eq!(a.union(a), a);
    }

    #[test]
    fn largest_overlap_clips_to_the_biggest_monitor() {
        let left = PhysRect { x: 0, y: 0, width: 1920, height: 1080 };
        let right = PhysRect { x: 1920, y: 0, width: 1920, height: 1080 };
        let area = PhysRect { x: 1500, y: 100, width: 1000, height: 400 };
        // 420 px on the left monitor, 580 px on the right one.
        assert_eq!(largest_overlap(area, &[left, right]), Some(PhysRect { x: 1920, y: 100, width: 580, height: 400 }));
        assert_eq!(largest_overlap(area, &[right, left]), Some(PhysRect { x: 1920, y: 100, width: 580, height: 400 }));
        let inside = PhysRect { x: 10, y: 10, width: 100, height: 100 };
        assert_eq!(largest_overlap(inside, &[left, right]), Some(inside));
    }

    #[test]
    fn largest_overlap_is_none_off_every_monitor() {
        let screen = PhysRect { x: 0, y: 0, width: 100, height: 100 };
        assert_eq!(largest_overlap(PhysRect { x: 100, y: 0, width: 10, height: 10 }, &[screen]), None);
        assert_eq!(largest_overlap(PhysRect { x: 0, y: 0, width: 10, height: 10 }, &[]), None);
    }

    #[test]
    fn right_bottom() {
        let r = PhysRect { x: -10, y: 5, width: 20, height: 30 };
        assert_eq!(r.right(), 10);
        assert_eq!(r.bottom(), 35);
    }

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PhysRect {
        PhysRect { x, y, width, height }
    }

    fn union_of(places: &[PhysRect]) -> PhysRect {
        places.iter().copied().reduce(PhysRect::union).unwrap_or_default()
    }

    fn area(places: &[PhysRect]) -> u64 {
        places.iter().map(|p| u64::from(p.width) * u64::from(p.height)).sum()
    }

    #[test]
    fn decision_4_images_for_a_1080p_scale_1_and_a_4k_scale_2_pair() {
        // The 1920x1080 monitor at scale 1 sits left of the 3840x2160 one at scale 2. Its room is the
        // size it would have at scale 2.
        let own = [rect(0, 0, 1920, 1080), rect(3840, 0, 3840, 2160)];
        let room = [rect(0, 0, 3840, 2160), rect(3840, 0, 3840, 2160)];

        let match_sizes = full_screen_places(&own, &room, FullScreenLayout::MatchSizes);
        assert_eq!((union_of(&match_sizes), area(&match_sizes)), (rect(0, 0, 7680, 2160), 7680 * 2160));

        let keep = full_screen_places(&own, &room, FullScreenLayout::KeepPositions);
        assert_eq!((union_of(&keep), area(&keep)), (rect(0, 0, 7680, 2160), 1920 * 1080 + 3840 * 2160));

        let side = full_screen_places(&own, &room, FullScreenLayout::SideBySide);
        assert_eq!(side, vec![rect(0, 0, 1920, 1080), rect(1920, 0, 3840, 2160)]);
        assert_eq!((union_of(&side), area(&side)), (rect(0, 0, 5760, 2160), 1920 * 1080 + 3840 * 2160));
    }

    #[test]
    fn side_by_side_removes_the_gap_column_and_moves_the_monitors_after_it() {
        // Three monitors: a 1080p at the left, and a 1080p stacked over another one at the right.
        let own = [rect(0, 0, 1920, 1080), rect(3840, 0, 1920, 1080), rect(3840, 1080, 1920, 1080)];
        let room = own;

        assert_eq!(
            full_screen_places(&own, &room, FullScreenLayout::SideBySide),
            vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080), rect(1920, 1080, 1920, 1080),]
        );
        assert_eq!(full_screen_places(&own, &room, FullScreenLayout::KeepPositions), own.to_vec());
    }

    #[test]
    fn side_by_side_removes_a_gap_row_above_a_monitor() {
        let own = [rect(0, 0, 100, 100), rect(100, 300, 100, 100)];
        assert_eq!(full_screen_places(&own, &own, FullScreenLayout::SideBySide), vec![rect(0, 0, 100, 100), rect(100, 100, 100, 100)]);
    }

    #[test]
    fn equal_scales_give_the_same_image_in_every_layout() {
        let side_by_side = [rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
        let stacked = [rect(0, 0, 1920, 1080), rect(0, 1080, 1920, 1080)];
        let negative = [rect(-1920, 0, 1920, 1080), rect(0, 0, 1920, 1080)];
        for own in [side_by_side, stacked, negative] {
            for layout in [FullScreenLayout::MatchSizes, FullScreenLayout::KeepPositions, FullScreenLayout::SideBySide] {
                assert_eq!(full_screen_places(&own, &own, layout), own.to_vec(), "{layout:?}");
            }
        }
    }
}
