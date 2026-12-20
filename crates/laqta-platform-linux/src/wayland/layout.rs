//! Output layout and the mixed-scale mapping. Pure: no I/O.
//!
//! Each output keeps its own pixel size, so an output at 1.25 stays at its 1.25 pixels and one at 2
//! at its 2. The largest scale sets where logical positions land: an output's logical origin is
//! multiplied by it and pushed past any output that ends before it, so no two placed rects overlap.
//! A gap that mixed scales leave between outputs stays a gap.

use laqta_domain::{Monitor, MonitorId, PhysRect};
use wayland_client::protocol::wl_output::Transform;

/// One output: its names, its logical rect in the compositor's space, its mode in pixels as shown (the
/// sides swapped when it is turned by 90 or 270 degrees), its scale and its transform.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputLayout {
    pub name: String,
    pub description: String,
    pub logical: PhysRect,
    pub pixels: (u32, u32),
    pub scale: f32,
    pub transform: Transform,
}

/// The monitors of all outputs, index for index with the outputs. Each monitor's rect is its pixel rect
/// and its scale is its own. The second element is the room: the logical area of the output at the
/// largest scale, from the same origin. Equal scales give room == rect.
pub fn placed(outputs: &[OutputLayout]) -> Vec<(Monitor, PhysRect)> {
    let s_max = largest_scale(outputs);
    let xs = place_axis(outputs, s_max, true);
    let ys = place_axis(outputs, s_max, false);
    outputs
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let rect = PhysRect { x: xs[i] as i32, y: ys[i] as i32, width: o.pixels.0, height: o.pixels.1 };
            let monitor = Monitor {
                id: MonitorId(o.name.clone()),
                name: if o.description.is_empty() { o.name.clone() } else { o.description.clone() },
                rect,
                scale: o.scale,
                primary: o.logical.x == 0 && o.logical.y == 0,
            };
            let room = PhysRect {
                x: rect.x,
                y: rect.y,
                width: room_side(o.logical.width, rect.width, s_max),
                height: room_side(o.logical.height, rect.height, s_max),
            };
            (monitor, room)
        })
        .collect()
}

/// A logical rect in physical pixels. The output under its centre (else the nearest) maps it: the
/// output's placed origin plus the rect's offset from the output, times the output's pixels per logical
/// unit on each axis, and its size likewise, all rounded. With no outputs the rect comes back as it is.
pub fn to_pixels(logical: PhysRect, outputs: &[OutputLayout]) -> PhysRect {
    let logical_rects: Vec<PhysRect> = outputs.iter().map(|o| o.logical).collect();
    let (cx, cy) = (f64::from(logical.x) + f64::from(logical.width) / 2.0, f64::from(logical.y) + f64::from(logical.height) / 2.0);
    let Some(i) = holder(&logical_rects, cx, cy) else { return logical };
    let origin = placed(outputs)[i].0.rect;
    let o = &outputs[i];
    let (kx, ky) = per_logical(o);
    PhysRect {
        x: origin.x + ((f64::from(logical.x) - f64::from(o.logical.x)) * kx).round() as i32,
        y: origin.y + ((f64::from(logical.y) - f64::from(o.logical.y)) * ky).round() as i32,
        width: (f64::from(logical.width) * kx).round() as u32,
        height: (f64::from(logical.height) * ky).round() as u32,
    }
}

/// A physical point as logical coordinates: the output whose pixels hold it (else the nearest) maps it
/// back the way to_pixels maps forward. None with no outputs.
pub fn to_logical(x: i32, y: i32, outputs: &[OutputLayout]) -> Option<(f64, f64)> {
    let pixel_rects: Vec<PhysRect> = placed(outputs).iter().map(|(m, _)| m.rect).collect();
    let i = holder(&pixel_rects, f64::from(x), f64::from(y))?;
    let (o, r) = (&outputs[i], pixel_rects[i]);
    let (kx, ky) = per_logical(o);
    Some((f64::from(o.logical.x) + (f64::from(x) - f64::from(r.x)) / kx, f64::from(o.logical.y) + (f64::from(y) - f64::from(r.y)) / ky))
}

/// The scale of an output that shows `pixels` on `logical`. Compositors round a logical side or cut it to a whole
/// number, so the ratio of the two is a little off: 2560 over 1706 for 1.5. They set scales in steps of 1/120
/// (wp_fractional_scale_v1), so the nearest step is the scale where both sides agree with it, and the ratio
/// elsewhere. 1.0 where a size is empty.
pub fn output_scale(pixels: (u32, u32), logical: PhysRect) -> f32 {
    if pixels.0 == 0 || pixels.1 == 0 || logical.width == 0 {
        return 1.0;
    }
    let ratio = f64::from(pixels.0) / f64::from(logical.width);
    let step = (ratio * 120.0).round() / 120.0;
    let agrees = |pixels: u32, logical: u32| (f64::from(pixels) / step - f64::from(logical)).abs() < 1.0;
    let stepped = step > 0.0 && agrees(pixels.0, logical.width) && agrees(pixels.1, logical.height);
    (if stepped { step } else { ratio }) as f32
}

/// The largest output scale that is finite and positive, or 1.0 when none is.
fn largest_scale(outputs: &[OutputLayout]) -> f64 {
    outputs.iter().map(|o| o.scale).filter(|s| s.is_finite() && *s > 0.0).reduce(f32::max).map_or(1.0, f64::from)
}

/// Pixels per logical unit on each axis; 1.0 for an empty side.
fn per_logical(o: &OutputLayout) -> (f64, f64) {
    (ratio(o.pixels.0, o.logical.width), ratio(o.pixels.1, o.logical.height))
}

fn ratio(pixels: u32, logical: u32) -> f64 {
    if pixels == 0 || logical == 0 { 1.0 } else { f64::from(pixels) / f64::from(logical) }
}

/// The index of the first rect holding the point (right and bottom edges excluded), else of the rect
/// nearest to it. None with no rects.
fn holder(rects: &[PhysRect], x: f64, y: f64) -> Option<usize> {
    let holds = |r: &PhysRect| {
        (f64::from(r.x)..f64::from(r.x) + f64::from(r.width)).contains(&x)
            && (f64::from(r.y)..f64::from(r.y) + f64::from(r.height)).contains(&y)
    };
    rects
        .iter()
        .position(holds)
        .or_else(|| rects.iter().enumerate().min_by(|(_, a), (_, b)| distance(a, x, y).total_cmp(&distance(b, x, y))).map(|(i, _)| i))
}

/// Distance from a point to a rect, zero inside it.
fn distance(r: &PhysRect, x: f64, y: f64) -> f64 {
    let dx = (f64::from(r.x) - x).max(x - f64::from(r.x) - f64::from(r.width)).max(0.0);
    let dy = (f64::from(r.y) - y).max(y - f64::from(r.y) - f64::from(r.height)).max(0.0);
    dx.hypot(dy)
}

/// One side of a room: the logical side at the largest scale, unless it is within one largest-scale unit
/// of the pixel side. Then the pixel side is used, so equal scales give room == rect.
fn room_side(logical: u32, pixels: u32, s_max: f64) -> u32 {
    let at_scale = f64::from(logical) * s_max;
    if (at_scale - f64::from(pixels)).abs() < s_max { pixels } else { at_scale.round() as u32 }
}

/// Each output's pixel origin along one axis (x when horizontal). An output starts at its logical origin
/// times s_max, and is pushed past the pixel far edge of every output placed before it that ends at or
/// before its origin. Where one of those ends exactly at the origin, the two meet across the axis and its pixels
/// fill its room, the start is that edge: logical sizes are rounded, so the origin at s_max can lie a little past
/// it, and more so further along a row. Any other gap is kept, and so is the gap mixed scales leave.
fn place_axis(outputs: &[OutputLayout], s_max: f64, horizontal: bool) -> Vec<i64> {
    // Along the axis: (origin, length) in logical units. Across it: the same.
    let along = |o: &OutputLayout| -> (i64, i64) {
        if horizontal {
            (i64::from(o.logical.x), i64::from(o.logical.width))
        } else {
            (i64::from(o.logical.y), i64::from(o.logical.height))
        }
    };
    let across = |o: &OutputLayout| -> (i64, i64) {
        if horizontal {
            (i64::from(o.logical.y), i64::from(o.logical.height))
        } else {
            (i64::from(o.logical.x), i64::from(o.logical.width))
        }
    };
    let pixels = |o: &OutputLayout| -> u32 { if horizontal { o.pixels.0 } else { o.pixels.1 } };
    let mut order: Vec<usize> = (0..outputs.len()).collect();
    order.sort_by_key(|&i| (along(&outputs[i]).0, across(&outputs[i]).0));
    let mut start = vec![0i64; outputs.len()];
    for (k, &i) in order.iter().enumerate() {
        let (origin, _) = along(&outputs[i]);
        let (cross, cross_len) = across(&outputs[i]);
        // The largest pixel far edge among earlier outputs ending at or before the origin, and the largest
        // among those that end exactly at it, meet this output across the axis and leave no gap of their own.
        let mut far: Option<i64> = None;
        let mut touch: Option<i64> = None;
        for &j in &order[..k] {
            let (j_origin, j_len) = along(&outputs[j]);
            if j_origin + j_len > origin {
                continue;
            }
            let j_pixels = pixels(&outputs[j]);
            let j_far = start[j] + i64::from(j_pixels);
            far = far.max(Some(j_far));
            let (j_cross, j_cross_len) = across(&outputs[j]);
            let meet = j_cross <= cross + cross_len && cross <= j_cross + j_cross_len;
            let fills = u32::try_from(j_len).is_ok_and(|len| room_side(len, j_pixels, s_max) == j_pixels);
            if j_origin + j_len == origin && meet && fills {
                touch = touch.max(Some(j_far));
            }
        }
        let at_scale = (origin as f64 * s_max).round() as i64;
        start[i] = match far {
            None => at_scale,
            Some(f) if touch == Some(f) => f,
            Some(f) => at_scale.max(f),
        };
    }
    start
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PhysRect {
        PhysRect { x, y, width, height }
    }

    /// An output whose scale is its pixel width over its logical width.
    fn output(name: &str, logical: PhysRect, pixels: (u32, u32)) -> OutputLayout {
        let scale = pixels.0 as f32 / logical.width as f32;
        OutputLayout { name: name.into(), description: String::new(), logical, pixels, scale, transform: Transform::Normal }
    }

    fn origins(outputs: &[OutputLayout]) -> Vec<(i32, i32)> {
        placed(outputs).iter().map(|(m, _)| (m.rect.x, m.rect.y)).collect()
    }

    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    fn overlaps(a: PhysRect, b: PhysRect) -> bool {
        i64::from(a.x) < i64::from(b.x) + i64::from(b.width)
            && i64::from(b.x) < i64::from(a.x) + i64::from(a.width)
            && i64::from(a.y) < i64::from(b.y) + i64::from(b.height)
            && i64::from(b.y) < i64::from(a.y) + i64::from(a.height)
    }

    #[test]
    fn outputs_are_placed_as_the_spec_table_says() {
        let row1 = [output("A", rect(0, 0, 2048, 1152), (2560, 1440)), output("B", rect(2048, 0, 2048, 1152), (2560, 1440))];
        assert_eq!(origins(&row1), [(0, 0), (2560, 0)]);
        let row2 = [output("A", rect(0, 0, 1707, 960), (2560, 1440)), output("B", rect(1707, 0, 1707, 960), (2560, 1440))];
        assert_eq!(origins(&row2), [(0, 0), (2560, 0)]);
        let row3 = [output("A", rect(0, 0, 1920, 1080), (1920, 1080)), output("B", rect(1920, 0, 1920, 1080), (3840, 2160))];
        assert_eq!(origins(&row3), [(0, 0), (3840, 0)]);
        let row4 = [
            output("A", rect(0, 0, 1920, 1080), (1920, 1080)),
            output("B", rect(1920, 0, 1920, 1080), (1920, 1080)),
            output("C", rect(3840, 0, 1920, 1080), (3840, 2160)),
        ];
        assert_eq!(origins(&row4), [(0, 0), (3840, 0), (7680, 0)]);
        let row5 = [output("A", rect(0, 0, 1920, 1080), (1920, 1080)), output("B", rect(0, 1080, 1920, 1080), (3840, 2160))];
        assert_eq!(origins(&row5), [(0, 0), (0, 2160)]);
        let row6 = [output("A", rect(0, 0, 1920, 1080), (3840, 2160)), output("B", rect(-1920, 0, 1920, 1080), (1920, 1080))];
        assert_eq!(origins(&row6), [(0, 0), (-3840, 0)]);
    }

    #[test]
    fn rooms_are_the_logical_area_at_the_largest_scale() {
        let row3 = [output("A", rect(0, 0, 1920, 1080), (1920, 1080)), output("B", rect(1920, 0, 1920, 1080), (3840, 2160))];
        let rooms: Vec<PhysRect> = placed(&row3).into_iter().map(|(_, room)| room).collect();
        assert_eq!(rooms, [rect(0, 0, 3840, 2160), rect(3840, 0, 3840, 2160)]);
        let equal = [output("A", rect(0, 0, 2048, 1152), (2560, 1440)), output("B", rect(2048, 0, 2048, 1152), (2560, 1440))];
        for (monitor, room) in placed(&equal) {
            assert_eq!(room, monitor.rect);
        }
    }

    #[test]
    fn a_mode_keeps_its_pixels_at_a_fractional_scale() {
        let flat = [output("A", rect(0, 0, 1707, 960), (2560, 1440))];
        assert_eq!(placed(&flat)[0].0.rect, rect(0, 0, 2560, 1440));
        let mut turned = output("B", rect(0, 0, 960, 1707), (1440, 2560));
        turned.transform = Transform::_90;
        assert_eq!(placed(&[turned])[0].0.rect, rect(0, 0, 1440, 2560));
    }

    /// Random layouts of outputs that do not overlap on the logical desktop, most of them touching an
    /// earlier output, at scales from 1 to 2: no two placed pixel rects overlap.
    #[test]
    fn logically_separate_outputs_never_get_overlapping_pixels() {
        const WIDTHS: [u32; 6] = [640, 960, 1280, 1707, 1920, 2048];
        const HEIGHTS: [u32; 5] = [480, 720, 900, 1080, 1152];
        const SCALES: [f64; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut pairs = 0;
        for _ in 0..400 {
            let count = 2 + next(&mut state) % 4;
            let mut outputs: Vec<OutputLayout> = Vec::new();
            for _ in 0..count * 40 {
                if outputs.len() as u64 == count {
                    break;
                }
                let width = WIDTHS[(next(&mut state) % WIDTHS.len() as u64) as usize];
                let height = HEIGHTS[(next(&mut state) % HEIGHTS.len() as u64) as usize];
                let scale = SCALES[(next(&mut state) % SCALES.len() as u64) as usize];
                let slide = (next(&mut state) % 9) as i32 * 120 - 480;
                let side = next(&mut state) % 4;
                let anchor = (!outputs.is_empty()).then(|| {
                    let pick = (next(&mut state) % outputs.len() as u64) as usize;
                    outputs[pick].logical
                });
                let logical = match anchor {
                    None => rect(0, 0, width, height),
                    Some(a) => {
                        let (x, y) = match side {
                            0 => (a.x + a.width as i32, a.y + slide),
                            1 => (a.x - width as i32, a.y + slide),
                            2 => (a.x + slide, a.y + a.height as i32),
                            _ => (a.x + slide, a.y - height as i32),
                        };
                        rect(x, y, width, height)
                    }
                };
                if outputs.iter().any(|o| overlaps(o.logical, logical)) {
                    continue;
                }
                let pixels = ((f64::from(width) * scale).round() as u32, (f64::from(height) * scale).round() as u32);
                outputs.push(output(&format!("out{}", outputs.len()), logical, pixels));
            }
            let placements = placed(&outputs);
            assert_eq!(placements.len(), outputs.len());
            for (i, (a, _)) in placements.iter().enumerate() {
                for (b, _) in &placements[i + 1..] {
                    pairs += 1;
                    assert!(!overlaps(a.rect, b.rect), "{:?} and {:?} overlap in {outputs:?}", a.rect, b.rect);
                }
            }
        }
        assert!(pairs > 500, "the generator made {pairs} pairs");
    }

    #[test]
    fn a_window_maps_to_pixels_and_back_within_a_unit_on_mixed_scales() {
        let outputs = [output("A", rect(0, 0, 1920, 1080), (1920, 1080)), output("B", rect(1920, 0, 1920, 1080), (3840, 2160))];
        // Inside A, inside B, and across both with its centre on B.
        for window in [rect(100, 50, 400, 300), rect(2400, 500, 300, 200), rect(1800, 100, 400, 300)] {
            let pixels = to_pixels(window, &outputs);
            let (px, py) = (pixels.x + pixels.width as i32 / 2, pixels.y + pixels.height as i32 / 2);
            let (lx, ly) = to_logical(px, py, &outputs).expect("two outputs");
            let (cx, cy) = (f64::from(window.x) + f64::from(window.width) / 2.0, f64::from(window.y) + f64::from(window.height) / 2.0);
            assert!((lx - cx).abs() <= 1.0 && (ly - cy).abs() <= 1.0, "{window:?} came back at {lx}, {ly}");
            let (ox, oy) = to_logical(pixels.x, pixels.y, &outputs).expect("two outputs");
            assert!(
                (ox - f64::from(window.x)).abs() <= 1.0 && (oy - f64::from(window.y)).abs() <= 1.0,
                "{window:?} origin came back at {ox}, {oy}"
            );
        }
    }

    #[test]
    fn outputs_of_one_fractional_scale_touch_and_fill_their_rooms() {
        // sway cuts a logical side to a whole number: 1440p at 1.5 is 1706 wide, and 2160p at 1.5 is 2560 wide.
        let sizes = [((3840, 2160), (2560, 1440)), ((2560, 1440), (1706, 960)), ((2560, 1440), (1706, 960))];
        for order in [[0, 1, 2], [1, 2, 0], [1, 0, 2]] {
            let mut x = 0;
            let mut outputs = Vec::new();
            for i in order {
                let (pixels, (width, height)) = sizes[i];
                let logical = rect(x, 0, width, height);
                outputs.push(OutputLayout { scale: output_scale(pixels, logical), ..output("", logical, pixels) });
                x += width as i32;
            }
            assert!(outputs.iter().all(|o| o.scale == 1.5), "{outputs:?}");
            let mut edge = 0;
            for (monitor, room) in placed(&outputs) {
                assert_eq!((monitor.rect.x, room), (edge, monitor.rect), "{order:?}");
                edge += monitor.rect.width as i32;
            }
        }
    }

    #[test]
    fn a_row_of_rounded_up_outputs_has_no_gap() {
        // 2560 / 1.5 rounded up is 1707, so each logical origin is half a pixel more past the pixels before it.
        let row: Vec<OutputLayout> =
            (0..6).map(|i| OutputLayout { scale: 1.5, ..output("", rect(i * 1707, 0, 1707, 960), (2560, 1440)) }).collect();
        assert_eq!(origins(&row), (0..6).map(|i| (i * 2560, 0)).collect::<Vec<_>>());
    }

    #[test]
    fn a_room_side_is_compared_before_it_is_rounded() {
        // 1440 / 1.9 is cut to 757, which is 1438.3 px at 1.9.
        assert_eq!(room_side(757, 1440, 1.9), 1440);
        assert_eq!(room_side(1080, 1080, 2.0), 2160);
    }

    #[test]
    fn a_scale_is_the_step_of_a_120th_its_sizes_allow() {
        assert_eq!(output_scale((2560, 1440), rect(0, 0, 1706, 960)), 1.5);
        assert_eq!(output_scale((1440, 2560), rect(0, 0, 960, 1707)), 1.5);
        assert_eq!(output_scale((3840, 2160), rect(0, 0, 3339, 1878)), 1.15);
        // GNOME picks scales that give whole logical sizes, such as 2400 / 1370: no 120th fits.
        assert_eq!(output_scale((2400, 1600), rect(0, 0, 1370, 913)), 2400.0 / 1370.0);
        assert_eq!(output_scale((0, 0), rect(0, 0, 100, 100)), 1.0);
        assert_eq!(output_scale((100, 100), rect(0, 0, 0, 0)), 1.0);
    }

    #[test]
    fn without_outputs_a_rect_is_its_own_pixels() {
        let r = rect(3, 4, 5, 6);
        assert_eq!(to_pixels(r, &[]), r);
        assert_eq!(to_logical(3, 4, &[]), None);
    }
}
