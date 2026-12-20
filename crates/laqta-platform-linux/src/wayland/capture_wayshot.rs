use std::fs::File;
use std::os::fd::{FromRawFd as _, OwnedFd};
use std::os::unix::fs::FileExt as _;
use std::sync::Arc;

use image::metadata::Orientation;
use image::{DynamicImage, RgbaImage};
use laqta_domain::{Bitmap, Frame, Monitor, MonitorId, PhysRect, PixelFormat};
use laqta_ports::PortError;
use libwayshot::output::OutputInfo;
use libwayshot::reexport::Transform;
use libwayshot::{WayshotConnection, WayshotTarget};
use wayland_client::protocol::wl_shm::Format;

use super::layout::{OutputLayout, max_scale, to_physical};
use super::{hdr, hdr_probe};

fn fail(e: impl std::fmt::Display) -> PortError {
    PortError::Failed(format!("wayshot: {e}"))
}

/// The outputs' logical layout. wayshot reports no scale, so `scale` is 1.0 here; `capture_all`
/// fills it in from the captured pixels.
pub fn layout() -> Result<Vec<OutputLayout>, PortError> {
    let conn = WayshotConnection::new().map_err(fail)?;
    Ok(conn.get_all_outputs().iter().map(to_layout).collect())
}

/// Each output's name, logical rect and mode in pixels; empty when they cannot be read.
pub fn outputs() -> Vec<(String, PhysRect, (u32, u32))> {
    let Ok(conn) = WayshotConnection::new() else { return Vec::new() };
    conn.get_all_outputs().iter().map(|o| (o.name.clone(), to_layout(o).logical, (o.physical_size.width, o.physical_size.height))).collect()
}

/// Starts reading the outputs' layout on the blocking pool. A capture starts it first and awaits it
/// once it has its picture, so the Wayland round trip runs while the compositor takes the picture
/// instead of after it. It is read fresh every time: a layout kept from an earlier capture could not
/// tell two identical monitors that swapped places. A failed read is an empty layout (one frame).
pub fn layout_soon() -> blocking::Task<Vec<OutputLayout>> {
    blocking::unblock(|| layout().unwrap_or_default())
}

/// Whether a `w` x `h` picture is the layout's union at one uniform factor, which is what
/// `capture_portal::split` assumes. Rounded logical sizes leave a little slack.
pub(crate) fn fits(w: u32, h: u32, layout: &[OutputLayout]) -> bool {
    let Some(union) = layout.iter().map(|o| o.logical).reduce(PhysRect::union) else { return false };
    if w == 0 || h == 0 || union.width == 0 || union.height == 0 {
        return false;
    }
    let (fx, fy) = (f64::from(w) / f64::from(union.width), f64::from(h) / f64::from(union.height));
    (fx - fy).abs() <= 0.02 * fx.max(fy)
}

fn to_layout(o: &OutputInfo) -> OutputLayout {
    let r = o.logical_region.inner;
    OutputLayout {
        name: o.name.clone(),
        description: o.description.clone(),
        logical: PhysRect { x: r.position.x, y: r.position.y, width: r.size.width, height: r.size.height },
        scale: 1.0,
    }
}

/// Captures every output into physical virtual-desktop space. An output's scale is its
/// captured width over its logical width. The space uses the largest scale, so a frame whose
/// capture is smaller is resampled to its physical size. With `hdr_tonemap`, an output
/// captured as raw HDR pixels is converted to sRGB.
pub fn capture_all(cursor: bool, hdr_tonemap: bool) -> Result<Vec<Frame>, PortError> {
    let started = std::time::Instant::now();
    let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1000.0;
    let conn = WayshotConnection::new().map_err(fail)?;
    tracing::debug!(target: "laqta::perf", ms = ms(started), "wayshot connected");
    let outputs = conn.get_all_outputs().to_vec();
    if outputs.is_empty() {
        return Err(PortError::Failed("wayshot: no outputs".into()));
    }
    let raw_hdr = if hdr_tonemap { hdr_probe::raw_outputs(&conn, true) } else { Default::default() };
    let mut layouts = Vec::with_capacity(outputs.len());
    let mut images = Vec::with_capacity(outputs.len());
    for o in &outputs {
        let mut layout = to_layout(o);
        let shot = std::time::Instant::now();
        let img = if let Some(white) = raw_hdr.get(&o.name) {
            raw_frame(&conn, o, cursor)?.into_srgb(*white)
        } else {
            conn.screenshot_single_output(o, cursor).map_err(fail)?.into_rgba8()
        };
        tracing::debug!(target: "laqta::perf", ms = ms(shot), output = %o.name, "wayshot screenshot");
        layout.scale = if layout.logical.width > 0 { img.width() as f32 / layout.logical.width as f32 } else { 1.0 };
        layouts.push(layout);
        images.push(img);
    }
    let s_max = max_scale(&layouts);
    let mut frames = Vec::with_capacity(layouts.len());
    for (i, (layout, img)) in layouts.iter().zip(images).enumerate() {
        let rect = to_physical(layout.logical, s_max);
        let (w, h) = (img.width(), img.height());
        let raw = img.into_raw();
        let rgba = if (w, h) == (rect.width, rect.height) { raw } else { scale_nearest(&raw, w, h, rect.width, rect.height) };
        let image = Bitmap::new(rect.width, rect.height, PixelFormat::Rgba8, Arc::from(rgba)).map_err(fail)?;
        frames.push(Frame {
            monitor: Monitor {
                id: MonitorId(layout.name.clone()),
                name: if layout.description.is_empty() { layout.name.clone() } else { layout.description.clone() },
                rect,
                scale: s_max,
                primary: i == 0,
            },
            image,
        });
    }
    tracing::debug!(target: "laqta::perf", ms = ms(started), "wayshot capture_all");
    Ok(frames)
}

/// An output's pixels as the compositor sent them, upright.
pub(super) struct RawFrame {
    /// Four bytes a pixel: RGBA, or a little-endian `Xbgr2101010` word when `ten_bit`.
    image: RgbaImage,
    ten_bit: bool,
}

impl RawFrame {
    /// A pixel's red, green and blue as encoded values in `0.0..=1.0`; black outside the frame.
    pub(super) fn pixel(&self, x: u32, y: u32) -> [f32; 3] {
        let px = self.image.get_pixel_checked(x, y).map_or([0; 4], |p| p.0);
        if self.ten_bit { hdr::unpack10(px).map(|c| f32::from(c) / 1023.0) } else { [px[0], px[1], px[2]].map(|c| f32::from(c) / 255.0) }
    }

    /// The frame as sRGB, from PQ with SDR white at `white` cd/m².
    fn into_srgb(mut self, white: f32) -> RgbaImage {
        let converter = hdr::Converter::new(if self.ten_bit { 10 } else { 8 }, white);
        let row = self.image.width() as usize * 4;
        hdr::each_row(&mut self.image, row, |_, line| {
            let mut convert = converter.run();
            for px in line.as_chunks_mut::<4>().0 {
                let [r, g, b] = convert(if self.ten_bit { hdr::unpack10(*px) } else { [px[0], px[1], px[2]].map(u16::from) });
                *px = [r, g, b, 255];
            }
        });
        self.image
    }
}

/// Captures an output without losing precision: wayshot would cut 10-bit pixels to 8 bits, which
/// leaves bands in the dark areas of a converted HDR picture.
pub(super) fn raw_frame(conn: &WayshotConnection, o: &OutputInfo, cursor: bool) -> Result<RawFrame, PortError> {
    let ten_bit = [Format::Xbgr2101010, Format::Abgr2101010, Format::Xrgb2101010, Format::Argb2101010];
    let formats = conn.get_available_frame_formats(&WayshotTarget::Screen(o.wl_output.clone())).map_err(fail)?;
    let Some(format) = formats.into_iter().find(|f| ten_bit.contains(&f.format)) else {
        let image = conn.screenshot_single_output(o, cursor).map_err(fail)?.into_rgba8();
        return Ok(RawFrame { image, ten_bit: false });
    };
    let shm = shared_memory(format.byte_size()).map_err(fail)?;
    let copied = conn.capture_output_frame_shm_fd_with_format(&o.wl_output, i32::from(cursor), &shm, format.format, None).map_err(fail)?;
    let (width, height, stride) = (format.size.width, format.size.height, format.stride as usize);
    let row = width as usize * 4;
    let mut pixels = vec![0; row * height as usize];
    for (y, line) in pixels.chunks_exact_mut(row).enumerate() {
        shm.read_exact_at(line, (y * stride) as u64).map_err(fail)?;
    }
    if matches!(format.format, Format::Xrgb2101010 | Format::Argb2101010) {
        for px in pixels.as_chunks_mut::<4>().0 {
            let bits = u32::from_le_bytes(*px);
            *px = (((bits >> 20) & 0x3FF) | (bits & (0x3FF << 10)) | ((bits & 0x3FF) << 20)).to_le_bytes();
        }
    }
    let image = RgbaImage::from_raw(width, height, pixels).ok_or_else(|| PortError::Failed("wayshot: short frame".into()))?;
    let mut image = DynamicImage::from(image);
    image.apply_orientation(orientation(copied.transform.unwrap_or(o.transform)));
    Ok(RawFrame { image: image.into_rgba8(), ten_bit: true })
}

/// The luminance of SDR white, in cd/m², when the output that holds the middle of `area` (physical
/// desktop pixels) is captured as raw HDR pixels. `retry` is as for `hdr_probe::raw_outputs`.
pub fn raw_hdr_white_at(area: PhysRect, retry: bool) -> Option<f32> {
    let conn = WayshotConnection::new().ok()?;
    let raw = hdr_probe::raw_outputs(&conn, retry);
    if raw.is_empty() {
        return None;
    }
    let outputs = conn.get_all_outputs();
    let layouts: Vec<_> = outputs
        .iter()
        .map(|o| {
            let mut layout = to_layout(o);
            // The longer sides, since the mode of an output turned 90 degrees is not turned.
            let (mode, logical) = (o.physical_size, layout.logical);
            layout.scale = mode.width.max(mode.height) as f32 / logical.width.max(logical.height).max(1) as f32;
            layout
        })
        .collect();
    let white = raw.get(&output_at(area, &layouts)?.name)?;
    Some(*white)
}

/// The output that holds the middle of `area` (physical desktop pixels).
fn output_at(area: PhysRect, layouts: &[OutputLayout]) -> Option<&OutputLayout> {
    let scale = max_scale(layouts);
    let (x, y) = (i64::from(area.x) + i64::from(area.width / 2), i64::from(area.y) + i64::from(area.height / 2));
    layouts.iter().find(|layout| {
        let r = to_physical(layout.logical, scale);
        let (left, top) = (i64::from(r.x), i64::from(r.y));
        (left..left + i64::from(r.width)).contains(&x) && (top..top + i64::from(r.height)).contains(&y)
    })
}

/// An anonymous file of `size` bytes for the compositor to write a frame into.
pub(super) fn shared_memory(size: u64) -> std::io::Result<File> {
    // SAFETY: the name is a valid C string, and the call touches no other memory.
    let fd = unsafe { libc::memfd_create(c"laqta-capture".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened and nothing else owns it.
    let file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    file.set_len(size)?;
    Ok(file)
}

/// How to turn a frame from an output with this transform upright, as wayshot does it.
fn orientation(transform: Transform) -> Orientation {
    match transform {
        Transform::_90 => Orientation::Rotate90,
        Transform::_180 => Orientation::Rotate180,
        Transform::_270 => Orientation::Rotate270,
        Transform::Flipped => Orientation::FlipHorizontal,
        Transform::Flipped90 => Orientation::Rotate90FlipH,
        Transform::Flipped180 => Orientation::FlipVertical,
        Transform::Flipped270 => Orientation::Rotate270FlipH,
        _ => Orientation::NoTransforms,
    }
}

/// Nearest-neighbour resize of tightly packed RGBA8 pixels from `w` x `h` to `new_w` x `new_h`.
pub(crate) fn scale_nearest(rgba: &[u8], w: u32, h: u32, new_w: u32, new_h: u32) -> Vec<u8> {
    let (w, h, new_w, new_h) = (w as usize, h as usize, new_w as usize, new_h as usize);
    if w == 0 || h == 0 {
        return vec![0; new_w * new_h * 4];
    }
    let mut out = Vec::with_capacity(new_w * new_h * 4);
    for y in 0..new_h {
        let row = (y * h / new_h) * w;
        for x in 0..new_w {
            let i = (row + x * w / new_w) * 4;
            out.extend_from_slice(&rgba[i..i + 4]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(x: i32, width: u32, height: u32) -> OutputLayout {
        OutputLayout { name: String::new(), description: String::new(), logical: PhysRect { x, y: 0, width, height }, scale: 1.0 }
    }

    #[test]
    fn a_layout_fits_a_picture_of_its_union_at_one_factor() {
        let two = [output(0, 1920, 1080), output(1920, 1280, 1080)];
        assert!(fits(3200, 1080, &two), "factor 1");
        assert!(fits(6400, 2160, &two), "factor 2");
        assert!(fits(4800, 1620, &two), "factor 1.5");
        assert!(fits(3200, 1079, &two), "a rounded edge");
    }

    #[test]
    fn a_layout_that_does_not_match_the_picture_does_not_fit() {
        let one = [output(0, 1920, 1080)];
        assert!(!fits(3840, 1080, &one), "an output was added");
        assert!(!fits(1920, 1080, &[]), "no layout");
        assert!(!fits(0, 0, &one), "no picture");
        assert!(!fits(1920, 1080, &[output(0, 0, 0)]), "an empty output");
    }

    #[test]
    fn an_area_is_on_the_output_that_holds_its_middle() {
        let mut two = [output(0, 2048, 1152), output(2048, 2048, 1152)];
        for (name, o) in ["left", "right"].into_iter().zip(&mut two) {
            (o.name, o.scale) = (name.into(), 1.25);
        }
        let at = |x, width| output_at(PhysRect { x, y: 100, width, height: 200 }, &two).map(|o| o.name.as_str());
        assert_eq!(at(0, 2560), Some("left"));
        assert_eq!(at(2000, 800), Some("left"), "the right output starts at pixel 2560");
        assert_eq!(at(2300, 800), Some("right"));
        assert_eq!(at(6000, 100), None);
    }

    #[test]
    fn scale_nearest_upscales_by_integer_factor() {
        let px = [1, 2, 3, 255, 4, 5, 6, 255];
        // 2x1 → 4x1: each pixel doubled.
        assert_eq!(scale_nearest(&px, 2, 1, 4, 1), [1, 2, 3, 255, 1, 2, 3, 255, 4, 5, 6, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn scale_nearest_handles_non_integer_ratio() {
        let px = [1, 1, 1, 255, 2, 2, 2, 255];
        // 2x1 → 3x1: source columns 0, 0, 1.
        assert_eq!(scale_nearest(&px, 2, 1, 3, 1), [1, 1, 1, 255, 1, 1, 1, 255, 2, 2, 2, 255]);
        // 1x2 → 1x3: source rows 0, 0, 1.
        assert_eq!(scale_nearest(&px, 1, 2, 1, 3), [1, 1, 1, 255, 1, 1, 1, 255, 2, 2, 2, 255]);
    }

    #[test]
    fn scale_nearest_identity() {
        let px = [9, 8, 7, 255, 6, 5, 4, 255, 3, 2, 1, 255, 0, 0, 0, 0];
        assert_eq!(scale_nearest(&px, 2, 2, 2, 2), px);
    }
}
