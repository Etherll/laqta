//! Turns HDR pixels into ordinary sRGB. A wlroots compositor hands its clients an HDR output's own
//! buffer, PQ-encoded BT.2020, with nothing saying so; read as sRGB it is grey and dim. `hdr_probe`
//! finds out which outputs are captured that way.

use std::sync::Mutex;

/// Linear BT.2020 to linear BT.709, the primaries of sRGB.
const BT2020_TO_BT709: [[f32; 3]; 3] =
    [[1.660_491, -0.587_641, -0.072_850], [-0.124_550, 1.132_9, -0.008_349], [-0.018_151, -0.100_579, 1.118_73]];

/// The encoding table is indexed by the top bits of the linear value as a float: its exponent and
/// this many bits of its mantissa. So every doubling of light gets as many steps, and finding a
/// step takes no arithmetic, which matters at 8 million pixels a frame.
const ENCODE_BITS: u32 = 9;
/// The exponent of the darkest light the table tells from black, 2^-20: it encodes to less than
/// half a step of 8 bits.
const DARKEST: u32 = 127 - 20;

/// Pixels below which a picture is not worth splitting between threads.
const SMALL: usize = 256 * 256;

/// Converts PQ-encoded BT.2020 colours to sRGB.
pub struct Converter {
    /// PQ code to linear light, 1.0 at SDR white.
    decode: Vec<f32>,
    encode: Vec<u8>,
    bits: u32,
    white: f32,
}

impl Converter {
    /// For channels of `bits` bits, from an output that shows SDR white at `white` cd/m².
    pub fn new(bits: u32, white: f32) -> Self {
        let codes = 1usize << bits;
        let decode = (0..codes).map(|i| pq_to_nits(i as f32 / (codes - 1) as f32) / white).collect();
        // wlroots reads SDR windows as gamma 2.2, not the piecewise sRGB curve, so this gives an SDR
        // window its own pixel values back.
        let encode = (0..=encode_step(1.0) as u32).map(|i| {
            // The middle of the lights that share the step.
            let light = f32::from_bits((i + (DARKEST << ENCODE_BITS)) << (23 - ENCODE_BITS) | 1 << (22 - ENCODE_BITS));
            (light.min(1.0).powf(1.0 / 2.2) * 255.0).round() as u8
        });
        Converter { decode, encode: encode.collect(), bits, white }
    }

    /// The `bits` and `white` it was made with.
    pub fn made_for(&self) -> (u32, f32) {
        (self.bits, self.white)
    }

    /// Colours up to SDR white keep their exact value. A brighter one is scaled down to fit, all
    /// channels together, so it keeps its hue.
    #[inline]
    fn pixel(&self, codes: [u16; 3]) -> [u8; 3] {
        // Lookups that cannot panic: recordings come through here inside a PipeWire callback.
        let [r, g, b] = codes.map(|c| self.decode.get(usize::from(c)).copied().unwrap_or(0.0));
        let rgb = BT2020_TO_BT709.map(|row| (row[0] * r + row[1] * g + row[2] * b).max(0.0));
        // One division and no branch: which pixels are highlights cannot be predicted.
        let fit = 1.0 / rgb.iter().fold(1.0f32, |m, c| m.max(*c));
        rgb.map(|c| self.encode.get(encode_step(c * fit)).copied().unwrap_or(255))
    }

    /// The conversion for a run of pixels, which keeps the last answer: neighbours are mostly equal.
    #[inline]
    pub fn run(&self) -> impl FnMut([u16; 3]) -> [u8; 3] {
        let mut last = ([0; 3], self.pixel([0; 3]));
        move |codes| {
            if codes != last.0 {
                last = (codes, self.pixel(codes));
            }
            last.1
        }
    }
}

/// The step of the encoding table for linear light in `0.0..=1.0`.
#[inline]
fn encode_step(light: f32) -> usize {
    // Without the sign, which a zero may carry.
    let top = (light.to_bits() & 0x7FFF_FFFF) >> (23 - ENCODE_BITS);
    top.saturating_sub(DARKEST << ENCODE_BITS) as usize
}

/// The red, green and blue codes of a little-endian `Xbgr2101010` pixel.
#[inline]
pub fn unpack10(px: [u8; 4]) -> [u16; 3] {
    let bits = u32::from_le_bytes(px);
    [bits, bits >> 10, bits >> 20].map(|c| (c & 0x3FF) as u16)
}

/// Calls `f` with each row of `pixels` and its index, on several threads when there are many pixels.
pub fn each_row(pixels: &mut [u8], row_bytes: usize, f: impl Fn(usize, &mut [u8]) + Sync) {
    let threads = if pixels.len() / 4 < SMALL { 1 } else { std::thread::available_parallelism().map_or(1, usize::from).div_ceil(2).min(8) };
    share_rows(pixels, row_bytes, threads, threads - 1, f);
}

/// Splits `pixels` into `bands` runs of rows and calls `f` with each row and its index, on this
/// thread and up to `helpers` more. The threads take the bands from one pile, so the rows of a
/// thread that could not start are done by the others.
fn share_rows(pixels: &mut [u8], row_bytes: usize, bands: usize, helpers: usize, f: impl Fn(usize, &mut [u8]) + Sync) {
    if row_bytes == 0 {
        return;
    }
    let band = (pixels.len() / row_bytes).div_ceil(bands.max(1)).max(1);
    let pile = Mutex::new(pixels.chunks_mut(band * row_bytes).enumerate());
    let work = || {
        // The lock is let go before the rows are done.
        let next = || pile.lock().ok()?.next();
        while let Some((i, part)) = next() {
            for (row, line) in part.chunks_exact_mut(row_bytes).enumerate() {
                f(i * band + row, line);
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..helpers {
            // No panic when a thread cannot start: recordings come through here inside a PipeWire callback.
            let _ = std::thread::Builder::new().name("laqta-hdr".into()).spawn_scoped(scope, work);
        }
        work();
    });
}

/// The SMPTE ST 2084 (PQ) curve: an encoded value in `0.0..=1.0` to cd/m².
pub fn pq_to_nits(encoded: f32) -> f32 {
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = 2523.0 / 32.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = 2413.0 / 128.0;
    const C3: f32 = 2392.0 / 128.0;
    let p = encoded.powf(1.0 / M2);
    10_000.0 * ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What wlroots shows SDR white at on an HDR output.
    const SDR_WHITE_NITS: f32 = 203.0;

    const BT709_TO_BT2020: [[f32; 3]; 3] =
        [[0.627_404, 0.329_283, 0.043_313], [0.069_097, 0.919_540, 0.011_362], [0.016_391, 0.088_013, 0.895_595]];

    fn nits_to_pq(nits: f32) -> f32 {
        let y = (nits / 10_000.0).powf(2610.0 / 16384.0);
        ((3424.0 / 4096.0 + 2413.0 / 128.0 * y) / (1.0 + 2392.0 / 128.0 * y)).powf(2523.0 / 32.0)
    }

    /// What wlroots puts in a 10-bit HDR buffer for linear BT.709 light, 1.0 at SDR white.
    fn wlroots_pq10(linear: [f32; 3]) -> [u8; 4] {
        let [r, g, b] = BT709_TO_BT2020.map(|row| {
            let nits = (row[0] * linear[0] + row[1] * linear[1] + row[2] * linear[2]) * SDR_WHITE_NITS;
            (nits_to_pq(nits) * 1023.0).round() as u32
        });
        (r | g << 10 | b << 20).to_le_bytes()
    }

    fn from_pq10(linear: [f32; 3]) -> [u8; 3] {
        Converter::new(10, SDR_WHITE_NITS).pixel(unpack10(wlroots_pq10(linear)))
    }

    #[test]
    fn sdr_greys_come_back_as_they_were() {
        for v in 0..=255u8 {
            let [r, g, b] = from_pq10([(f32::from(v) / 255.0).powf(2.2); 3]);
            assert!([r, g, b].iter().all(|c| c.abs_diff(v) <= 1), "{v} came back as {r} {g} {b}");
        }
    }

    #[test]
    fn sdr_colours_come_back_as_they_were() {
        let light = |c: u8| (f32::from(c) / 255.0).powf(2.2);
        let steps = [0u8, 10, 19, 40, 77, 128, 200, 255];
        for r in steps {
            for g in steps {
                for b in steps {
                    let back = from_pq10([r, g, b].map(light));
                    // Compared as light: 10 bits cannot hold a dark channel exactly next to a bright one.
                    for (was, now) in [r, g, b].into_iter().zip(back) {
                        assert!((light(was) - light(now)).abs() < 0.012, "{:?} came back as {back:?}", [r, g, b]);
                    }
                }
            }
        }
    }

    #[test]
    fn sdr_white_is_full_white_in_both_depths() {
        assert_eq!(from_pq10([1.0; 3]), [255; 3]);
        // 148 is what an 8-bit capture of an HDR output holds for white.
        let px = Converter::new(8, SDR_WHITE_NITS).pixel([148; 3]);
        assert!(px.iter().all(|c| *c >= 254), "{px:?}");
    }

    #[test]
    fn a_highlight_keeps_its_hue() {
        let [r, g, b] = from_pq10([4.0, 1.0, 0.0]);
        assert_eq!(r, 255);
        // Linear 1/4 in gamma 2.2; clipping each channel alone would have made this yellow.
        assert!((134..=138).contains(&g), "{g}");
        assert!(b < 12, "{b}");
    }

    #[test]
    fn the_brightest_and_darkest_codes_stay_in_range() {
        let convert = Converter::new(10, SDR_WHITE_NITS);
        assert_eq!((convert.pixel([1023; 3]), convert.pixel([0; 3])), ([255; 3], [0; 3]));
        assert_eq!(convert.pixel([u16::MAX; 3]), [0; 3], "a code that cannot be is black, not a panic");
    }

    #[test]
    fn white_is_measured_against_the_outputs_own_level() {
        let code = (nits_to_pq(400.0) * 1023.0).round() as u16;
        assert_eq!(Converter::new(10, 400.0).pixel([code; 3]), [255; 3]);
    }

    #[test]
    fn a_run_gives_each_pixel_its_own_colour() {
        let convert = Converter::new(10, SDR_WHITE_NITS);
        let mut run = convert.run();
        for codes in [[0; 3], [300; 3], [300; 3], [500, 300, 200], [0; 3]] {
            assert_eq!(run(codes), convert.pixel(codes));
        }
    }

    #[test]
    fn every_row_is_visited_once_with_its_index() {
        for (width, height) in [(3, 5), (512, 301)] {
            let mut pixels = vec![0u8; width * 4 * height];
            each_row(&mut pixels, width * 4, |row, line| line.iter_mut().for_each(|b| *b += (row % 251) as u8 + 1));
            assert!(pixels.chunks_exact(width * 4).enumerate().all(|(row, line)| line.iter().all(|b| *b == (row % 251) as u8 + 1)));
        }
    }

    #[test]
    fn rows_are_not_left_out_when_fewer_threads_start_than_there_are_bands() {
        // 0 helpers is what a machine that cannot start another thread gives.
        for helpers in [0, 1, 3, 7] {
            let (width, height) = (16, 37);
            let mut pixels = vec![0u8; width * 4 * height];
            share_rows(&mut pixels, width * 4, 4, helpers, |row, line| line.iter_mut().for_each(|b| *b += row as u8 + 1));
            assert!(pixels.chunks_exact(width * 4).enumerate().all(|(row, line)| line.iter().all(|b| *b == row as u8 + 1)), "{helpers}");
        }
    }
}
