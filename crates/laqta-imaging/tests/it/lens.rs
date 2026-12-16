//! Lens fingerprints and palette on synthetic pictures: a copy keeps its hash, an unrelated image does not.
#![allow(clippy::unwrap_used)]

use laqta_domain::color::Rgba;
use laqta_domain::{Bitmap, PixelFormat};
use laqta_imaging::lens::{palette, phash};
use laqta_imaging::upscale_nearest;

const W: u32 = 96;
const H: u32 = 72;

/// An Rgba8 bitmap from a function of the pixel coordinates.
fn image(w: u32, h: u32, mut f: impl FnMut(u32, u32) -> [u8; 4]) -> Bitmap {
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            px.extend_from_slice(&f(x, y));
        }
    }
    Bitmap::new(w, h, PixelFormat::Rgba8, px.into()).unwrap()
}

/// A picture with structure at several scales: a gradient, a bright disc and a dark bar.
fn picture(x: u32, y: u32) -> [u8; 4] {
    let disc = (x as i32 - 30).pow(2) + (y as i32 - 25).pow(2) < 144;
    let bar = (50..60).contains(&y) && (50..90).contains(&x);
    let blue = if disc {
        250
    } else if bar {
        20
    } else {
        128
    };
    [(x * 255 / (W - 1)) as u8, (y * 255 / (H - 1)) as u8, blue, 255]
}

/// The number of bits in which two hashes differ.
fn hamming(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Pseudo-random pixels from an xorshift stream, unrelated to `picture`.
fn noise(seed: u64) -> Bitmap {
    let mut state = seed;
    image(W, H, |_, _| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let b = state.to_le_bytes();
        [b[0], b[1], b[2], 255]
    })
}

/// The same pixels in BGRA order.
fn to_bgra(img: &Bitmap) -> Bitmap {
    let px: Vec<u8> = img.pixels().as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
    Bitmap::new(img.width(), img.height(), PixelFormat::Bgra8, px.into()).unwrap()
}

#[test]
fn identical_images_hash_equal() {
    let a = image(W, H, picture);
    let b = a.clone();
    assert_eq!(phash(&a), phash(&b));
}

#[test]
fn resized_and_brightened_copies_stay_close_and_unrelated_does_not() {
    let original = image(W, H, picture);
    let doubled = upscale_nearest(&original, 2);
    let brighter = image(W, H, |x, y| picture(x, y).map(|c| c.saturating_add(12)));
    let unrelated = noise(0x9e37_79b9_7f4a_7c15);
    let base = phash(&original);
    assert!(hamming(base, phash(&doubled)) <= 6, "2x copy drifted");
    assert!(hamming(base, phash(&brighter)) <= 6, "brightened copy drifted");
    assert!(hamming(base, phash(&unrelated)) >= 20, "unrelated image too close");
}

#[test]
fn two_colour_image_gives_two_swatches_with_their_shares() {
    // 40 rows: 30 red (75%), 10 blue (25%).
    let img = image(40, 40, |_, y| if y < 30 { [255, 0, 0, 255] } else { [0, 0, 255, 255] });
    let swatches = palette(&img, 8);
    assert_eq!(swatches.len(), 2, "{swatches:?}");
    assert_eq!(swatches[0].color, Rgba::rgb(255, 0, 0));
    assert_eq!(swatches[1].color, Rgba::rgb(0, 0, 255));
    assert!((swatches[0].share - 0.75).abs() < 1e-6, "{swatches:?}");
    assert!((swatches[1].share - 0.25).abs() < 1e-6, "{swatches:?}");
}

#[test]
fn palette_is_bounded_sorted_and_deterministic() {
    let img = image(W, H, picture);
    let first = palette(&img, 4);
    assert!(!first.is_empty() && first.len() <= 4, "{first:?}");
    let total: f32 = first.iter().map(|s| s.share).sum();
    assert!((total - 1.0).abs() < 1e-4, "shares sum to {total}");
    assert!(first.windows(2).all(|w| w[0].share >= w[1].share), "{first:?}");
    assert_eq!(first, palette(&img, 4));
    assert!(first.iter().all(|s| s.color.a == 255));
}

#[test]
fn bgra_and_rgba_give_the_same_results() {
    let rgba = image(W, H, picture);
    let bgra = to_bgra(&rgba);
    assert_eq!(phash(&rgba), phash(&bgra));
    assert_eq!(palette(&rgba, 8), palette(&bgra, 8));
}

#[test]
fn degenerate_images_do_not_panic() {
    let dot = image(1, 1, |_, _| [200, 30, 30, 255]);
    let clear = image(W, H, |_, _| [0, 0, 0, 0]);
    let empty = Bitmap::new(0, 0, PixelFormat::Rgba8, Vec::new().into()).unwrap();
    for img in [&dot, &clear, &empty] {
        let _ = phash(img);
    }
    assert_eq!(palette(&dot, 8), vec![laqta_domain::lens::Swatch { color: Rgba::rgb(200, 30, 30), share: 1.0 }]);
    assert!(palette(&dot, 0).is_empty());
    assert!(palette(&clear, 8).is_empty());
    assert!(palette(&empty, 8).is_empty());
}

#[test]
fn transparent_pixels_are_left_out_of_the_palette() {
    // Left half opaque red, right half transparent green.
    let img = image(20, 10, |x, _| if x < 10 { [255, 0, 0, 255] } else { [0, 255, 0, 0] });
    let swatches = palette(&img, 8);
    assert_eq!(swatches.len(), 1, "{swatches:?}");
    assert_eq!(swatches[0].color, Rgba::rgb(255, 0, 0));
    assert!((swatches[0].share - 1.0).abs() < 1e-6);
}

/// One-pixel stripes on an image large enough to be sampled: both colours are read.
#[test]
fn a_sampled_palette_sees_thin_stripes() {
    let striped = image(400, 250, |x, _| if x % 2 == 0 { [255, 0, 0, 255] } else { [0, 0, 255, 255] });
    let colours: Vec<Rgba> = palette(&striped, 4).into_iter().map(|swatch| swatch.color).collect();
    assert!(colours.contains(&Rgba::rgb(255, 0, 0)), "got {colours:?}");
    assert!(colours.contains(&Rgba::rgb(0, 0, 255)), "got {colours:?}");
}
