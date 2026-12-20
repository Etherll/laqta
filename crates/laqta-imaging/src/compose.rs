use laqta_domain::{Bitmap, Frame, PhysRect, PixelFormat};
use rayon::prelude::*;

/// Places each frame at its monitor's rect origin minus the union's origin, at its own image size,
/// on a transparent canvas the size of the union. Converts BGRA to RGBA. Rects are always physical
/// pixels, so frames are only placed, never scaled or re-laid out.
pub fn compose_monitors(frames: &[Frame]) -> Bitmap {
    let places: Vec<PhysRect> = destinations(frames).iter().map(|(r, _)| *r).collect();
    compose_placed(frames, &places)
}

/// Draws each frame at its place, one place per frame in the same order, on a transparent canvas the
/// size of the union of the places. A frame whose image is not the size of its place is stretched to
/// fit by nearest-neighbour sampling; a frame at its own size is copied as it is. Converts BGRA to RGBA.
pub fn compose_placed(frames: &[Frame], places: &[PhysRect]) -> Bitmap {
    debug_assert!(rayon::current_thread_index().is_some(), "compose_placed must run inside the compute pool");
    let placements: Vec<(PhysRect, &Bitmap)> = places.iter().copied().zip(frames.iter().map(|f| &f.image)).collect();
    let Some(union) = places.iter().copied().reduce(PhysRect::union) else {
        return empty();
    };
    let (w, h) = (union.width as usize, union.height as usize);
    let mut canvas = vec![0u8; w * h * 4];
    canvas.par_chunks_mut(w * 4).enumerate().for_each(|(row, line)| {
        let y = union.y + row as i32;
        for (rect, image) in &placements {
            if y < rect.y || y >= rect.bottom() || image.width() == 0 || image.height() == 0 {
                continue;
            }
            let iw = image.width() as usize;
            let sy = source_index((y - rect.y) as u32, rect.height, image.height());
            let src_row = &image.pixels()[sy * iw * 4..(sy + 1) * iw * 4];
            let dx = (rect.x - union.x) as usize;
            let dst = &mut line[dx * 4..(dx + rect.width as usize) * 4];
            if image.width() == rect.width {
                copy_pixels(dst, src_row, image.format());
            } else {
                for (c, px) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let sx = source_index(c as u32, rect.width, image.width());
                    copy_pixels(px, &src_row[sx * 4..sx * 4 + 4], image.format());
                }
            }
        }
    });
    Bitmap::new(union.width, union.height, PixelFormat::Rgba8, canvas.into()).unwrap_or_else(|_| empty())
}

/// Copies whole pixels from `src` to `dst`, which hold the same number of pixels, converting BGRA to RGBA.
fn copy_pixels(dst: &mut [u8], src: &[u8], format: PixelFormat) {
    match format {
        PixelFormat::Rgba8 => dst.copy_from_slice(src),
        PixelFormat::Bgra8 => {
            for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
        }
    }
}

/// The source sample for destination sample `d` of `dst_len`, when `src_len` samples fill the same span:
/// nearest neighbour, with the centres of the samples lined up.
fn source_index(d: u32, dst_len: u32, src_len: u32) -> usize {
    let s = (2 * u64::from(d) + 1) * u64::from(src_len) / (2 * u64::from(dst_len).max(1));
    usize::try_from(s.min(u64::from(src_len).saturating_sub(1))).unwrap_or(0)
}

fn empty() -> Bitmap {
    Bitmap::new(0, 0, PixelFormat::Rgba8, Vec::new().into()).unwrap_or_else(|_| unreachable!())
}

/// Each frame's destination rect (its monitor origin, sized to its image) and its image.
fn destinations(frames: &[Frame]) -> Vec<(PhysRect, &Bitmap)> {
    frames
        .iter()
        .map(|f| {
            let r = f.monitor.rect;
            (PhysRect { x: r.x, y: r.y, width: f.image.width(), height: f.image.height() }, &f.image)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use laqta_domain::{Monitor, MonitorId};

    fn pool() -> rayon::ThreadPool {
        #[allow(clippy::disallowed_types)]
        rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap()
    }

    fn frame(x: i32, y: i32, w: u32, h: u32, scale: f32, px: [u8; 4], format: PixelFormat) -> Frame {
        let pixels: Vec<u8> = std::iter::repeat_n(px, (w * h) as usize).flatten().collect();
        Frame {
            monitor: Monitor {
                id: MonitorId(format!("{x}")),
                name: String::new(),
                rect: PhysRect { x, y, width: w, height: h },
                scale,
                primary: x == 0,
            },
            image: Bitmap::new(w, h, format, pixels.into()).unwrap(),
        }
    }

    fn at(b: &Bitmap, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * b.width() + x) * 4) as usize;
        b.pixels()[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn two_monitors_side_by_side() {
        let frames = [
            frame(0, 0, 1920, 1080, 1.0, [1, 2, 3, 255], PixelFormat::Rgba8),
            frame(1920, 0, 1920, 1080, 1.0, [9, 8, 7, 255], PixelFormat::Rgba8),
        ];
        let out = pool().install(|| compose_monitors(&frames));
        assert_eq!((out.width(), out.height()), (3840, 1080));
        assert_eq!(out.format(), PixelFormat::Rgba8);
        assert_eq!(at(&out, 0, 0), [1, 2, 3, 255]);
        assert_eq!(at(&out, 1919, 1079), [1, 2, 3, 255]);
        assert_eq!(at(&out, 1920, 0), [9, 8, 7, 255]);
    }

    #[test]
    fn bgra_to_rgba_and_transparent_gaps() {
        let frames =
            [frame(0, 0, 4, 4, 1.0, [10, 20, 30, 255], PixelFormat::Bgra8), frame(4, 2, 4, 4, 1.0, [10, 20, 30, 255], PixelFormat::Rgba8)];
        let out = pool().install(|| compose_monitors(&frames));
        assert_eq!((out.width(), out.height()), (8, 6));
        assert_eq!(at(&out, 0, 0), [30, 20, 10, 255]);
        assert_eq!(at(&out, 5, 0), [0, 0, 0, 0]);
        assert_eq!(at(&out, 5, 5), [10, 20, 30, 255]);
    }

    #[test]
    fn negative_origin_monitor_left_of_primary() {
        // A monitor left of the primary sits at negative x, so the union starts at its left edge.
        let frames =
            [frame(-4, -2, 4, 4, 1.0, [5, 5, 5, 255], PixelFormat::Rgba8), frame(0, 0, 4, 4, 1.0, [7, 7, 7, 255], PixelFormat::Rgba8)];
        let out = pool().install(|| compose_monitors(&frames));
        assert_eq!((out.width(), out.height()), (8, 6));
        assert_eq!(at(&out, 0, 0), [5, 5, 5, 255]);
        assert_eq!(at(&out, 3, 1), [5, 5, 5, 255]);
        assert_eq!(at(&out, 4, 2), [7, 7, 7, 255]);
        assert_eq!(at(&out, 0, 5), [0, 0, 0, 0]);
    }

    #[test]
    fn compose_placed_enlarges_a_frame_and_leaves_gaps_transparent() {
        // The 2x2 frame fills a 4x4 place, so each of its pixels covers a 2x2 block. The second frame
        // sits two pixels past the first, and the gap between them stays clear.
        let pixels: Vec<u8> = [[1, 1, 1, 255], [2, 2, 2, 255], [3, 3, 3, 255], [4, 4, 4, 255]].concat();
        let base = frame(0, 0, 2, 2, 1.0, [0; 4], PixelFormat::Rgba8);
        let quad = Frame { image: Bitmap::new(2, 2, PixelFormat::Rgba8, pixels.into()).unwrap(), ..base };
        let right = frame(6, 0, 2, 2, 1.0, [9, 9, 9, 255], PixelFormat::Rgba8);
        let places = [PhysRect { x: 0, y: 0, width: 4, height: 4 }, PhysRect { x: 6, y: 0, width: 2, height: 2 }];

        let out = pool().install(|| compose_placed(&[quad, right], &places));
        assert_eq!((out.width(), out.height()), (8, 4));
        assert_eq!(at(&out, 0, 0), [1, 1, 1, 255]);
        assert_eq!(at(&out, 1, 1), [1, 1, 1, 255]);
        assert_eq!(at(&out, 2, 0), [2, 2, 2, 255]);
        assert_eq!(at(&out, 0, 2), [3, 3, 3, 255]);
        assert_eq!(at(&out, 3, 3), [4, 4, 4, 255]);
        assert_eq!(at(&out, 4, 0), [0, 0, 0, 0]);
        assert_eq!(at(&out, 5, 3), [0, 0, 0, 0]);
        assert_eq!(at(&out, 6, 0), [9, 9, 9, 255]);
    }

    #[test]
    fn compose_placed_matches_compose_monitors_for_frames_at_their_own_size() {
        let frames =
            [frame(0, 0, 2, 2, 1.0, [1, 2, 3, 255], PixelFormat::Bgra8), frame(2, 0, 2, 2, 1.0, [4, 5, 6, 255], PixelFormat::Rgba8)];
        let places: Vec<PhysRect> = frames.iter().map(|f| f.monitor.rect).collect();
        let (own, placed) = pool().install(|| (compose_monitors(&frames), compose_placed(&frames, &places)));
        assert_eq!(own.pixels(), placed.pixels());
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "compute pool")]
    fn panics_outside_pool() {
        let frames = [frame(0, 0, 1, 1, 1.0, [0; 4], PixelFormat::Rgba8)];
        let _ = compose_monitors(&frames);
    }
}
