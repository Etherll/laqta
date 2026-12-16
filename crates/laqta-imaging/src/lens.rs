//! Image fingerprints and colour palettes for Lens (ARCHITECTURE §2.1). Pure serial pixel work, so it
//! needs no compute pool; callers that run it on a large image still wrap it in `Spawner::run_compute`.

use laqta_domain::color::Rgba;
use laqta_domain::lens::Swatch;
use laqta_domain::{Bitmap, PixelFormat};

/// The palette looks at no more pixels than this; a larger image is sampled with a fixed stride.
const PALETTE_SAMPLES: usize = 65_536;
/// Pixels with less alpha than this are left out of the palette.
const PALETTE_MIN_ALPHA: u8 = 128;

/// Perceptual hash: the 2-D DCT-II of a 32x32 grayscale thumbnail, low-frequency 8x8 block (DC
/// included). Each of the 64 coefficients gives a bit set when it is above the block's median (the
/// mean of the two middle values). Row-major, the first bit is the most significant.
pub fn phash(image: &Bitmap) -> u64 {
    const N: usize = 32;
    const K: usize = 8;
    let small = box_resample(&gray(image), image.width() as usize, image.height() as usize, N, N);
    // basis[k][i] = cos(pi / N * (i + 0.5) * k): the DCT-II kernel for frequency k at sample i.
    let mut basis = [[0f64; N]; K];
    for (k, row) in basis.iter_mut().enumerate() {
        for (i, cell) in row.iter_mut().enumerate() {
            *cell = (std::f64::consts::PI / N as f64 * (i as f64 + 0.5) * k as f64).cos();
        }
    }
    // Rows first: across[y][u] = sum over x of small[y][x] * basis[u][x].
    let mut across = [[0f64; K]; N];
    for (y, out) in across.iter_mut().enumerate() {
        for (u, cell) in out.iter_mut().enumerate() {
            *cell = small[y * N..(y + 1) * N].iter().zip(&basis[u]).map(|(v, b)| v * b).sum();
        }
    }
    // Then columns: coeff[v][u] = sum over y of basis[v][y] * across[y][u].
    let mut coeff = [0f64; K * K];
    for v in 0..K {
        for u in 0..K {
            coeff[v * K + u] = (0..N).map(|y| basis[v][y] * across[y][u]).sum();
        }
    }
    let mut sorted = coeff;
    sorted.sort_by(f64::total_cmp);
    let median = (sorted[K * K / 2 - 1] + sorted[K * K / 2]) / 2.0;
    coeff.iter().fold(0u64, |hash, &c| (hash << 1) | u64::from(c > median))
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Up to `max` colours that cover the image: median cut in RGB over the pixels with alpha of at least
/// 128, each final box replaced by its mean colour (opaque). Largest share first, ties by colour.
/// Empty for an image with no counted pixel or when `max` is 0.
pub fn palette(image: &Bitmap, max: usize) -> Vec<Swatch> {
    let total = image.width() as usize * image.height() as usize;
    if max == 0 || total == 0 {
        return Vec::new();
    }
    // A stride that divides the width would read the same columns on every row and miss a pattern of thin stripes; one
    // that shares no factor with it moves to other columns from row to row.
    let width = image.width() as usize;
    let mut stride = total.div_ceil(PALETTE_SAMPLES);
    while stride > 1 && gcd(stride, width) != 1 {
        stride += 1;
    }
    let format = image.format();
    let pixels: Vec<[u8; 3]> = image
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .step_by(stride)
        .filter(|p| p[3] >= PALETTE_MIN_ALPHA)
        .map(|p| match format {
            PixelFormat::Rgba8 => [p[0], p[1], p[2]],
            PixelFormat::Bgra8 => [p[2], p[1], p[0]],
        })
        .collect();
    if pixels.is_empty() {
        return Vec::new();
    }
    let counted = pixels.len();

    let mut cuts = vec![Cut::new(pixels)];
    while cuts.len() < max {
        // The box with the widest channel range; a tie goes to the earlier box.
        let mut pick: Option<usize> = None;
        for (i, cut) in cuts.iter().enumerate() {
            if cut.range > 0 && pick.is_none_or(|p| cut.range > cuts[p].range) {
                pick = Some(i);
            }
        }
        let Some(i) = pick else { break };
        let (left, right) = split(cuts.swap_remove(i));
        cuts.push(Cut::new(left));
        cuts.push(Cut::new(right));
    }

    let mut colours: Vec<(usize, Rgba)> = cuts.iter().map(|cut| (cut.pixels.len(), mean(&cut.pixels))).collect();
    colours.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| rgba_key(a.1).cmp(&rgba_key(b.1))));
    colours.into_iter().map(|(n, color)| Swatch { color, share: n as f32 / counted as f32 }).collect()
}

/// Rec.601 luma of every pixel, composited over white, as a row-major `width * height` buffer.
fn gray(image: &Bitmap) -> Vec<u8> {
    let format = image.format();
    image
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            let (r, g, b, a) = match format {
                PixelFormat::Rgba8 => (p[0], p[1], p[2], p[3]),
                PixelFormat::Bgra8 => (p[2], p[1], p[0], p[3]),
            };
            let over_white = |c: u8| (u32::from(c) * u32::from(a) + 255 * u32::from(255 - a) + 127) / 255;
            let y = 299 * over_white(r) + 587 * over_white(g) + 114 * over_white(b);
            ((y + 500) / 1000) as u8
        })
        .collect()
}

/// Box filter: each of the `tw * th` target cells is the mean of the source pixels it covers. A cell
/// always covers at least one source pixel, so upscaling repeats pixels. An empty source gives zeros.
fn box_resample(src: &[u8], sw: usize, sh: usize, tw: usize, th: usize) -> Vec<f64> {
    if sw == 0 || sh == 0 {
        return vec![0.0; tw * th];
    }
    let mut out = Vec::with_capacity(tw * th);
    for ty in 0..th {
        let (y0, y1) = span(ty, sh, th);
        for tx in 0..tw {
            let (x0, x1) = span(tx, sw, tw);
            let sum: u64 = (y0..y1).map(|y| src[y * sw + x0..y * sw + x1].iter().map(|&v| u64::from(v)).sum::<u64>()).sum();
            out.push(sum as f64 / ((x1 - x0) * (y1 - y0)) as f64);
        }
    }
    out
}

/// The source range `[start, end)` that target cell `t` of `n` covers when `src` pixels become `n`.
fn span(t: usize, src: usize, n: usize) -> (usize, usize) {
    let start = t * src / n;
    let end = ((t + 1) * src / n).max(start + 1);
    (start, end)
}

/// A median-cut box with its widest channel (0 = red, 1 = green, 2 = blue) and that channel's range.
struct Cut {
    pixels: Vec<[u8; 3]>,
    channel: usize,
    range: u8,
}

impl Cut {
    fn new(pixels: Vec<[u8; 3]>) -> Cut {
        let mut best = (0, 0u8);
        for channel in 0..3 {
            let (lo, hi) = pixels.iter().fold((u8::MAX, u8::MIN), |(lo, hi), p| (lo.min(p[channel]), hi.max(p[channel])));
            if hi - lo > best.1 {
                best = (channel, hi - lo);
            }
        }
        Cut { pixels, channel: best.0, range: best.1 }
    }
}

/// Splits a box at the median of its widest channel: pixels below the median value on one side, the
/// rest on the other. When the median is the box's lowest value, the split falls above it instead, so
/// both sides are non-empty whenever the range is above 0.
fn split(cut: Cut) -> (Vec<[u8; 3]>, Vec<[u8; 3]>) {
    let Cut { mut pixels, channel, .. } = cut;
    pixels.sort_unstable_by_key(|p| p[channel]);
    let median = pixels[pixels.len() / 2][channel];
    let mut at = pixels.partition_point(|p| p[channel] < median);
    if at == 0 {
        at = pixels.partition_point(|p| p[channel] <= median);
    }
    let right = pixels.split_off(at);
    (pixels, right)
}

/// The mean colour of a non-empty box, rounded half up, opaque.
fn mean(pixels: &[[u8; 3]]) -> Rgba {
    let n = pixels.len() as u64;
    let avg = |channel: usize| {
        let sum: u64 = pixels.iter().map(|p| u64::from(p[channel])).sum();
        ((sum + n / 2) / n) as u8
    };
    Rgba { r: avg(0), g: avg(1), b: avg(2), a: 255 }
}

fn rgba_key(c: Rgba) -> (u8, u8, u8, u8) {
    (c.r, c.g, c.b, c.a)
}
