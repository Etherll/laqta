//! Frames from a ScreenCast node through PipeWire (ADR 016). A thread of its own runs the
//! PipeWire loop and copies each frame, cropped to the recording area and converted to BGRA, into a
//! queue of two. `next_frame` takes the newest frame from that queue and drops the older ones. It does
//! not pace: frames come as the compositor sends them (at most the requested rate) and the consumer
//! keeps time.
//!
//! PipeWire calls back through C trampolines, where a panic aborts the process. The callbacks
//! therefore avoid indexing, `expect` and `unwrap`, and drop anything that does not fit.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ashpd::desktop::Session;
use ashpd::desktop::screencast::Screencast;
use laqta_domain::{Bitmap, PhysRect, PixelFormat};
use laqta_ports::{FrameSource, PortError};
use pipewire::context::ContextRc;
use pipewire::main_loop::{MainLoopRc, MainLoopWeak};
use pipewire::properties::properties;
use pipewire::spa::buffer::ChunkFlags;
use pipewire::spa::buffer::meta::Metadata;
use pipewire::spa::param::ParamType;
use pipewire::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pipewire::spa::param::format_utils;
use pipewire::spa::param::video::{VideoFormat, VideoInfoRaw};
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Object, Pod, Property, Value};
use pipewire::spa::utils::{Direction, Id, SpaTypes};
use pipewire::stream::{StreamFlags, StreamRc, StreamState};
use wayland_client::protocol::wl_output::Transform;

use super::hdr_white::HdrWhite;
use super::screencast::Cast;
use crate::wayland::hdr::{self, Converter};

/// Frames waiting between the PipeWire thread and `next_frame`. When full, the oldest goes.
const QUEUE_CAPACITY: usize = 2;
/// How long `next_frame` waits for a frame before the recording fails.
const FRAME_TIMEOUT: Duration = Duration::from_secs(2);
/// How long `start` waits for the PipeWire thread to connect to the node.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The screen frames of one ScreenCast stream, cropped to the recording area. Dropping it, or
/// calling `stop`, ends the PipeWire loop and closes the portal session.
pub struct PipeWireFrames {
    shared: Arc<Shared>,
    width: u32,
    height: u32,
    fps: u32,
    quit: Option<pipewire::channel::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    /// The last frame, repeated while the compositor sends nothing new.
    last: Option<Arc<[u8]>>,
    session: Option<Session<Screencast>>,
}

/// Why `PipeWireFrames::start` failed.
#[derive(Debug)]
pub enum StartError {
    /// The recording area is not on the screen the portal shared. The message tells the user.
    AreaOffStream(String),
    Other(PortError),
}

impl From<StartError> for PortError {
    fn from(e: StartError) -> Self {
        match e {
            StartError::AreaOffStream(message) => PortError::Failed(message),
            StartError::Other(e) => e,
        }
    }
}

impl PipeWireFrames {
    /// Connects to the node of `cast` and starts pumping frames. `area` has even dimensions and is
    /// in physical pixels, and `monitor` is the one that holds it, when the monitors could be listed.
    /// When the portal gave the stream's position, `start` waits for the stream's size and fails with
    /// `StartError::AreaOffStream` if the stream shows another monitor or does not hold the area.
    /// While `hdr_white` has a level, the stream holds raw HDR pixels, which are converted to sRGB.
    pub fn start(cast: Cast, area: PhysRect, monitor: Option<Shown>, fps: u32, hdr_white: HdrWhite) -> Result<Self, StartError> {
        let placement = Placement { area, monitor, position: cast.position, logical_width: cast.size.map(|(w, _)| w) };
        let Cast { session, node_id, fd, .. } = cast;
        let shared = Arc::new(Shared::default());
        let (quit_tx, quit_rx) = pipewire::channel::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let mut frames = PipeWireFrames {
            shared: Arc::clone(&shared),
            width: area.width,
            height: area.height,
            fps,
            quit: Some(quit_tx),
            thread: None,
            session: Some(session.into_inner()),
            last: None,
        };
        let job = Job { placement, fps, hdr_white };
        let thread = thread::Builder::new()
            .name("laqta-pipewire".into())
            .spawn({
                let shared = Arc::clone(&shared);
                move || run(fd, node_id, job, shared, quit_rx, ready_tx)
            })
            .map_err(|e| StartError::Other(PortError::Failed(format!("PipeWire thread: {e}"))))?;
        frames.thread = Some(thread);
        match ready_rx.recv_timeout(CONNECT_TIMEOUT) {
            Ok(Ok(())) => Ok(frames),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(StartError::Other(PortError::Failed("PipeWire did not connect to the screen stream in time".into()))),
        }
    }

    /// Ends the PipeWire loop, waits for its thread and closes the portal session. A second call does
    /// nothing.
    fn shutdown(&mut self) {
        if let Some(quit) = self.quit.take() {
            let _ = quit.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(session) = self.session.take() {
            let _ = async_io::block_on(session.close());
        }
        self.shared.finish(Ok(()));
    }
}

impl Drop for PipeWireFrames {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl FrameSource for PipeWireFrames {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn fps(&self) -> u32 {
        self.fps
    }

    /// The newest frame, with older queued ones dropped. Compositors send frames only on damage, so
    /// on a still screen nothing arrives: after one frame period without news the last frame repeats
    /// (the first frame gets `FRAME_TIMEOUT`, then the recording fails). A stream error is an `Err`.
    fn next_frame(&mut self) -> Result<Option<Bitmap>, PortError> {
        let wait = match &self.last {
            Some(_) => Duration::from_secs(1) / self.fps.max(1),
            None => FRAME_TIMEOUT,
        };
        let pixels = match self.shared.newest(wait)? {
            Pop::Frame(pixels) => pixels,
            Pop::Ended => return Ok(None),
            Pop::TimedOut => match &self.last {
                Some(last) => Arc::clone(last),
                None => return Err(PortError::Failed(format!("no frame from the screen stream within {} s", FRAME_TIMEOUT.as_secs()))),
            },
        };
        self.last = Some(Arc::clone(&pixels));
        Bitmap::new(self.width, self.height, PixelFormat::Bgra8, pixels)
            .map(Some)
            .map_err(|e| PortError::Failed(format!("screen frame: {e}")))
    }

    fn stop(&mut self) {
        self.shutdown();
    }
}

/// The frame queue shared with the PipeWire thread, and how the stream ended once it has.
#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
}

#[derive(Default)]
struct Queue {
    frames: VecDeque<Arc<[u8]>>,
    /// `Ok` once the stream ended cleanly, `Err` with the reason when it failed.
    end: Option<Result<(), String>>,
}

impl Shared {
    fn push(&self, frame: Arc<[u8]>) {
        let Ok(mut queue) = self.queue.lock() else { return };
        if queue.frames.len() >= QUEUE_CAPACITY {
            queue.frames.pop_front();
        }
        queue.frames.push_back(frame);
        drop(queue);
        self.ready.notify_one();
    }

    /// Records how the stream ended. The first call wins, and queued frames are still delivered.
    fn finish(&self, end: Result<(), String>) {
        if let Ok(mut queue) = self.queue.lock()
            && queue.end.is_none()
        {
            queue.end = Some(end);
        }
        self.ready.notify_all();
    }

    /// The newest frame, dropping the older ones. Waits up to `timeout` for one. Queued frames come
    /// before the end of the stream, whether it ended cleanly or with an error.
    fn newest(&self, timeout: Duration) -> Result<Pop, PortError> {
        let deadline = Instant::now() + timeout;
        let mut queue = self.queue.lock().map_err(|_| poisoned())?;
        loop {
            if let Some(frame) = queue.frames.pop_back() {
                queue.frames.clear();
                return Ok(Pop::Frame(frame));
            }
            match &queue.end {
                Some(Ok(())) => return Ok(Pop::Ended),
                Some(Err(message)) => return Err(PortError::Failed(message.clone())),
                None => {}
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(Pop::TimedOut);
            }
            queue = self.ready.wait_timeout(queue, left).map_err(|_| poisoned())?.0;
        }
    }
}

/// What `Shared::newest` found.
enum Pop {
    Frame(Arc<[u8]>),
    /// The stream ended cleanly and nothing is queued.
    Ended,
    /// Nothing arrived within the wait. This is not a stream error.
    TimedOut,
}

fn poisoned() -> PortError {
    PortError::Failed("screen frame queue is poisoned".into())
}

/// What the PipeWire thread needs besides the socket and the node.
struct Job {
    placement: Placement,
    fps: u32,
    hdr_white: HdrWhite,
}

/// The monitor a stream should show: its pixels on the desktop, its logical position, and how the
/// compositor turns the picture for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub rect: PhysRect,
    pub logical: (i32, i32),
    pub transform: Transform,
}

/// Where the recording area sits on the stream, to place the crop once the stream's pixel size is
/// known. The portal reports the stream's position and size in the compositor's logical space,
/// while the area and the buffers are in pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Placement {
    pub area: PhysRect,
    pub monitor: Option<Shown>,
    pub position: Option<(i32, i32)>,
    pub logical_width: Option<i32>,
}

impl Placement {
    /// The area on the picture of a stream that is `stream` pixels as shown (after any turn). With a
    /// known monitor the area is measured from that monitor's corner, in that monitor's pixels, whatever
    /// the stream's own size is. Without one the stream's position and width stand in for it.
    pub(crate) fn shot(&self, stream: (u32, u32)) -> Shot {
        let (origin, monitor) = match self.monitor {
            Some(m) => ((i64::from(m.rect.x), i64::from(m.rect.y)), (m.rect.width, m.rect.height)),
            None => {
                let (ox, oy) = self.position.unwrap_or((0, 0));
                let scale = match self.logical_width {
                    Some(w) if w > 0 && stream.0 > 0 => f64::from(stream.0) / f64::from(w),
                    _ => 1.0,
                };
                let origin = |v: i32| (f64::from(v) * scale).round() as i64;
                ((origin(ox), origin(oy)), stream)
            }
        };
        let crop = Crop {
            x: i64::from(self.area.x) - origin.0,
            y: i64::from(self.area.y) - origin.1,
            width: self.area.width,
            height: self.area.height,
        };
        Shot { crop, monitor }
    }

    /// Whether the stream, `stream` pixels as shown, holds the area: `Err` with the message for the user
    /// when it shows another monitor or the area reaches past it. A portal that gives no position leaves
    /// nothing to check.
    fn check(&self, stream: (u32, u32)) -> Result<(), String> {
        let Some(position) = self.position else { return Ok(()) };
        let elsewhere = |m: Shown| m.logical.0.abs_diff(position.0) > 1 || m.logical.1.abs_diff(position.1) > 1;
        if self.monitor.is_some_and(elsewhere) {
            return Err(off_stream(stream));
        }
        let shot = self.shot(stream);
        check_area(shot.crop, shot.monitor).map_err(|()| off_stream(stream))
    }

    /// How to turn the stream's buffers, `size` pixels each: what the buffer says about itself. One that
    /// says nothing is turned as the monitor is when one of the two is upright and the other lies flat. The
    /// sizes themselves say nothing: a stream may be a scaled picture of its monitor.
    fn transform(&self, said: Option<Transform>, size: (u32, u32)) -> Transform {
        let swapped = |m: &Shown| quarter(m.transform) && (size.0 > size.1) != (m.rect.width > m.rect.height);
        said.or_else(|| self.monitor.filter(swapped).map(|m| m.transform)).unwrap_or(Transform::Normal)
    }
}

/// The part of a monitor that is recorded: the area in the monitor's own pixels, and the monitor's size.
/// A stream of another size shows the same picture, scaled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shot {
    pub crop: Crop,
    pub monitor: (u32, u32),
}

/// Whether a transform swaps width and height.
fn quarter(transform: Transform) -> bool {
    matches!(transform, Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270)
}

/// A buffer's size as it is shown after `transform`.
fn as_shown((width, height): (u32, u32), transform: Transform) -> (u32, u32) {
    if quarter(transform) { (height, width) } else { (width, height) }
}

/// The rectangle to keep, in source pixels. `x` and `y` may lie outside the frame, and the pixels
/// that fall outside it come out black.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Crop {
    pub x: i64,
    pub y: i64,
    pub width: u32,
    pub height: u32,
}

/// Where a negotiated format keeps blue, green and red in a pixel, and how many bytes a pixel takes.
/// An alpha or padding byte is ignored. A pixel of `ten_bit` is a little-endian word instead, and the
/// positions count 10-bit fields from its low end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Channels {
    bytes: usize,
    blue: usize,
    green: usize,
    red: usize,
    ten_bit: bool,
}

impl Channels {
    /// BGRx and BGRA, Laqta's own order.
    pub(crate) const BGRX: Self = Self { bytes: 4, blue: 0, green: 1, red: 2, ten_bit: false };
    /// RGBx and RGBA.
    pub(crate) const RGBX: Self = Self { bytes: 4, blue: 2, green: 1, red: 0, ten_bit: false };
    /// xBGR and ABGR.
    pub(crate) const XBGR: Self = Self { bytes: 4, blue: 1, green: 2, red: 3, ten_bit: false };
    /// xRGB and ARGB.
    pub(crate) const XRGB: Self = Self { bytes: 4, blue: 3, green: 2, red: 1, ten_bit: false };
    /// Packed 24-bit BGR.
    pub(crate) const BGR: Self = Self { bytes: 3, blue: 0, green: 1, red: 2, ten_bit: false };
    /// Packed 24-bit RGB, the only shared-memory format some wlroots compositors offer.
    pub(crate) const RGB: Self = Self { bytes: 3, blue: 2, green: 1, red: 0, ten_bit: false };

    /// xBGR and ABGR with 10 bits a channel, what wlroots compositors offer for an HDR screen.
    pub(crate) const XBGR10: Self = Self { bytes: 4, blue: 2, green: 1, red: 0, ten_bit: true };
    /// xRGB and ARGB with 10 bits a channel.
    pub(crate) const XRGB10: Self = Self { bytes: 4, blue: 0, green: 1, red: 2, ten_bit: true };

    fn of(format: VideoFormat) -> Option<Self> {
        Some(match format {
            VideoFormat::BGRx | VideoFormat::BGRA => Self::BGRX,
            VideoFormat::RGBx | VideoFormat::RGBA => Self::RGBX,
            VideoFormat::xBGR | VideoFormat::ABGR => Self::XBGR,
            VideoFormat::xRGB | VideoFormat::ARGB => Self::XRGB,
            VideoFormat::BGR => Self::BGR,
            VideoFormat::RGB => Self::RGB,
            VideoFormat::xBGR_210LE | VideoFormat::ABGR_210LE => Self::XBGR10,
            VideoFormat::xRGB_210LE | VideoFormat::ARGB_210LE => Self::XRGB10,
            _ => return None,
        })
    }

    /// A pixel's red, green and blue codes, in the format's own depth.
    #[inline]
    fn codes(self, px: &[u8]) -> [u16; 3] {
        let at = [self.red, self.green, self.blue];
        if self.ten_bit {
            let fields = px.first_chunk().map_or([0; 3], |word| hdr::unpack10(*word));
            return at.map(|i| fields.get(i).copied().unwrap_or(0));
        }
        at.map(|i| px.get(i).copied().unwrap_or(0).into())
    }
}

/// A frame's pixels: `width` by `height`, with `stride` bytes per row.
pub(crate) struct Source<'a> {
    pub bytes: &'a [u8],
    pub stride: usize,
    pub width: u32,
    pub height: u32,
    pub order: Channels,
    /// Set when the pixels are raw HDR ones, to convert to sRGB.
    pub hdr: Option<&'a Converter>,
}

/// Copies `crop` out of `src` as BGRA with alpha 255. Pixels outside the frame are black, and so is
/// a row that the buffer is too short to hold. Each row of a BGRx source is one slice copy.
pub(crate) fn crop_bgra(src: &Source<'_>, crop: Crop) -> Arc<[u8]> {
    let (width, height) = (crop.width as usize, crop.height as usize);
    // Collecting from an exact-size iterator allocates the `Arc` once, so the pixels are never copied again.
    let mut out: Arc<[u8]> = std::iter::repeat_n(0u8, width * height * 4).collect();
    let Some(pixels) = Arc::get_mut(&mut out) else { return out };
    let columns = visible(crop.x, width, src.width);
    let sx = usize::try_from(crop.x + columns.start as i64).unwrap_or(0);
    if !columns.is_empty() && width > 0 {
        let copy_row = |row: usize, line: &mut [u8]| {
            let Some(sy) = visible_index(crop.y + row as i64, src.height) else { return };
            let size = src.order.bytes;
            let from = src.bytes.get(sy * src.stride..).and_then(|from| from.get(sx * size..(sx + columns.len()) * size));
            let to = line.get_mut(columns.start * 4..columns.end * 4);
            let (Some(from), Some(to)) = (from, to) else { return };
            if let Some(converter) = src.hdr {
                let mut convert = converter.run();
                for (dst, px) in to.as_chunks_mut::<4>().0.iter_mut().zip(from.chunks_exact(size)) {
                    let [r, g, b] = convert(src.order.codes(px));
                    *dst = [b, g, r, 0];
                }
            } else if src.order.ten_bit {
                for (dst, px) in to.as_chunks_mut::<4>().0.iter_mut().zip(from.chunks_exact(size)) {
                    let [r, g, b] = src.order.codes(px).map(|c| (c >> 2) as u8);
                    *dst = [b, g, r, 0];
                }
            } else if src.order == Channels::BGRX {
                to.copy_from_slice(from);
            } else {
                let Channels { blue, green, red, .. } = src.order;
                for (dst, px) in to.as_chunks_mut::<4>().0.iter_mut().zip(from.chunks_exact(size)) {
                    if let (Some(&b), Some(&g), Some(&r)) = (px.get(blue), px.get(green), px.get(red)) {
                        *dst = [b, g, r, 0];
                    }
                }
            }
        };
        if src.hdr.is_some() {
            hdr::each_row(pixels, width * 4, copy_row);
        } else {
            pixels.chunks_exact_mut(width * 4).enumerate().for_each(|(row, line)| copy_row(row, line));
        }
    }
    for px in pixels.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    out
}

/// As `crop_bgra`, for a stream that is turned or has another size than its monitor: each pixel of the area is
/// the source pixel shown at that place, the nearest one where the sizes differ.
fn sample_bgra(src: &Source<'_>, shot: Shot, transform: Transform) -> Arc<[u8]> {
    let (width, height) = (shot.crop.width as usize, shot.crop.height as usize);
    let mut out: Arc<[u8]> = std::iter::repeat_n(0u8, width * height * 4).collect();
    let Some(pixels) = Arc::get_mut(&mut out) else { return out };
    let shown = as_shown((src.width, src.height), transform);
    // A shown column reads one source column, or one source row when the picture is turned by a quarter. So
    // a pixel's place in the buffer is the sum of one offset for its column and one for its row.
    let (w, h) = (src.width as usize, src.height as usize);
    let (step, stride) = (src.order.bytes, src.stride);
    let column = |x: usize| match transform {
        Transform::_90 => (h - 1 - x) * stride,
        Transform::_180 | Transform::Flipped => (w - 1 - x) * step,
        Transform::_270 | Transform::Flipped90 => x * stride,
        Transform::Flipped270 => (h - 1 - x) * stride,
        _ => x * step,
    };
    let row = |y: usize| match transform {
        Transform::_90 | Transform::Flipped90 => y * step,
        Transform::_180 | Transform::Flipped180 => (h - 1 - y) * stride,
        Transform::_270 | Transform::Flipped270 => (w - 1 - y) * step,
        _ => y * stride,
    };
    let columns: Vec<Option<usize>> =
        (0..width).map(|x| shown_index(shot.crop.x + x as i64, shot.monitor.0, shown.0).map(column)).collect();
    let copy_row = |y: usize, line: &mut [u8], convert: &mut dyn FnMut([u16; 3]) -> [u8; 3]| {
        let Some(row) = shown_index(shot.crop.y + y as i64, shot.monitor.1, shown.1).map(row) else { return };
        for (dst, column) in line.as_chunks_mut::<4>().0.iter_mut().zip(&columns) {
            let Some(px) = column.and_then(|column| src.bytes.get(row + column..row + column + step)) else { continue };
            let [r, g, b] = convert(src.order.codes(px));
            *dst = [b, g, r, 0];
        }
    };
    if width > 0 {
        if let Some(converter) = src.hdr {
            hdr::each_row(pixels, width * 4, |y, line| copy_row(y, line, &mut converter.run()));
        } else {
            let unused_bits = if src.order.ten_bit { 2 } else { 0 };
            let rows = pixels.chunks_exact_mut(width * 4).enumerate();
            rows.for_each(|(y, line)| copy_row(y, line, &mut |codes| codes.map(|c| (c >> unused_bits) as u8)));
        }
    }
    for px in pixels.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    out
}

/// The pixel of a side `shown` pixels long that shows pixel `at` of the monitor's side, `monitor` long.
fn shown_index(at: i64, monitor: u32, shown: u32) -> Option<usize> {
    if !(0..i64::from(monitor)).contains(&at) || shown == 0 {
        return None;
    }
    if monitor == shown {
        return usize::try_from(at).ok();
    }
    // The middle of the monitor's pixel, on the shown side.
    let index = (2 * at + 1) * i64::from(shown) / (2 * i64::from(monitor));
    usize::try_from(index.min(i64::from(shown) - 1)).ok()
}

/// The destination columns (`0..len`) whose source column `origin + column` lies in `0..limit`.
fn visible(origin: i64, len: usize, limit: u32) -> std::ops::Range<usize> {
    let len = i64::try_from(len).unwrap_or(i64::MAX);
    let start = (-origin).clamp(0, len);
    let end = (i64::from(limit) - origin).clamp(0, len);
    if start < end { start as usize..end as usize } else { 0..0 }
}

/// `y` as a row index when it lies in `0..limit`.
fn visible_index(y: i64, limit: u32) -> Option<usize> {
    if (0..i64::from(limit)).contains(&y) { usize::try_from(y).ok() } else { None }
}

/// The format a stream negotiated, as the crop needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Negotiated {
    order: Channels,
    width: u32,
    height: u32,
}

/// What a buffer's chunk says about its bytes.
#[derive(Clone, Copy, Debug)]
struct BufferInfo {
    offset: usize,
    size: usize,
    stride: i32,
    corrupted: bool,
    /// How the picture in the buffer is turned, when the buffer says so.
    transform: Option<Transform>,
}

/// The recorded part of one buffer, or `None` when the buffer should not become a frame: the producer flagged
/// it corrupted, it does not fit the negotiated format, or it holds fewer bytes than the frame needs.
fn crop_buffer(hdr: Option<&Converter>, format: Negotiated, placement: &Placement, mapped: &[u8], buffer: BufferInfo) -> Option<Arc<[u8]>> {
    if buffer.corrupted {
        return None;
    }
    let row_bytes = (format.width as usize).checked_mul(format.order.bytes)?;
    if row_bytes == 0 || format.height == 0 {
        return None;
    }
    let stride = match usize::try_from(buffer.stride) {
        Ok(stride) if stride > 0 => stride,
        _ => row_bytes,
    };
    if stride < row_bytes {
        return None;
    }
    // Every row but the last is a full stride; the last needs only its pixels.
    let needed = stride.checked_mul(format.height as usize - 1)?.checked_add(row_bytes)?;
    if buffer.size < needed {
        return None;
    }
    let bytes = mapped.get(buffer.offset..buffer.offset.checked_add(buffer.size)?)?;
    let src = Source { bytes, stride, width: format.width, height: format.height, order: format.order, hdr };
    let transform = placement.transform(buffer.transform, (format.width, format.height));
    let shown = as_shown((format.width, format.height), transform);
    let shot = placement.shot(shown);
    if transform == Transform::Normal && shot.monitor == shown {
        return Some(crop_bgra(&src, shot.crop));
    }
    Some(sample_bgra(&src, shot, transform))
}

/// Whether `crop` lies inside a monitor of `size` pixels.
fn check_area(crop: Crop, size: (u32, u32)) -> Result<(), ()> {
    let right = crop.x + i64::from(crop.width);
    let bottom = crop.y + i64::from(crop.height);
    if crop.x >= 0 && crop.y >= 0 && right <= i64::from(size.0) && bottom <= i64::from(size.1) { Ok(()) } else { Err(()) }
}

/// What the user is told when the stream, `stream` pixels large, does not show the area.
fn off_stream(stream: (u32, u32)) -> String {
    format!(
        "the area is not on the shared screen ({}x{}); record an area on that screen, or pick the screen the area is on when asked what to share",
        stream.0, stream.1
    )
}

/// The data the stream listener carries on the PipeWire thread.
struct Frames {
    shared: Arc<Shared>,
    mainloop: MainLoopWeak,
    placement: Placement,
    format: Option<Negotiated>,
    hdr: Hdr,
    /// Answers `start` once the stream has a usable format, or has failed before it got one.
    ready: Option<mpsc::Sender<Result<(), StartError>>>,
}

impl Frames {
    fn quit(&self) {
        if let Some(mainloop) = self.mainloop.upgrade() {
            mainloop.quit();
        }
    }

    /// Tells `start` how the stream came up. Only the first answer counts.
    fn settle(&mut self, outcome: Result<(), StartError>) {
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(outcome);
        }
    }

    fn end(&mut self, end: Result<(), String>) {
        let outcome = match &end {
            Ok(()) => Err(StartError::Other(PortError::Failed("the screen stream closed before it started".into()))),
            Err(message) => Err(StartError::Other(PortError::Failed(message.clone()))),
        };
        self.settle(outcome);
        // Seen only once the recording has started, so it says what stopped.
        self.shared.finish(end.map_err(|message| format!("the screen share stopped ({message})")));
        self.quit();
    }

    fn negotiate(&mut self, id: u32, param: Option<&Pod>) {
        let Some(param) = param else { return };
        if id != ParamType::Format.as_raw() {
            return;
        }
        let Ok((media_type, media_subtype)) = format_utils::parse_format(param) else { return };
        if media_type != MediaType::Video || media_subtype != MediaSubtype::Raw {
            return;
        }
        let mut info = VideoInfoRaw::default();
        if info.parse(param).is_err() {
            return;
        }
        let Some(order) = Channels::of(info.format()) else {
            self.end(Err("PipeWire negotiated a pixel format that Laqta cannot read".into()));
            return;
        };
        let size = info.size();
        self.format = Some(Negotiated { order, width: size.width, height: size.height });
        // The first format is the stream's size. Later ones (a mode change) only change the crop.
        if self.ready.is_some() {
            // No buffer has come yet to say how it is turned, so the monitor's own turn is assumed.
            let size = (size.width, size.height);
            match self.placement.check(as_shown(size, self.placement.transform(None, size))) {
                Ok(()) => self.settle(Ok(())),
                Err(message) => {
                    self.settle(Err(StartError::AreaOffStream(message.clone())));
                    self.shared.finish(Err(message));
                    self.quit();
                }
            }
        }
    }

    /// The crop of one buffer, or `None` when the buffer does not become a frame.
    fn frame(&mut self, mapped: &[u8], buffer: BufferInfo) -> Option<Arc<[u8]>> {
        let format = self.format?;
        crop_buffer(self.hdr.converter(format.order.ten_bit), format, &self.placement, mapped, buffer)
    }
}

/// The conversion of a stream's raw HDR pixels.
struct Hdr {
    white: HdrWhite,
    converter: Option<Converter>,
}

impl Hdr {
    /// The converter for the next frame, if it needs one. It is made again when the white level or
    /// the depth of the pixels has changed, as both do when HDR is switched while recording.
    fn converter(&mut self, ten_bit: bool) -> Option<&Converter> {
        let wanted = self.white.get().map(|white| (if ten_bit { 10 } else { 8 }, white));
        if self.converter.as_ref().map(Converter::made_for) != wanted {
            self.converter = wanted.map(|(bits, white)| Converter::new(bits, white));
        }
        self.converter.as_ref()
    }
}

/// The PipeWire thread: connects to the node, runs the loop until quit or until the stream ends.
/// `ready` reports whether the stream came up: a failure to connect right away, otherwise the stream's
/// first format (see `Frames::negotiate`). Everything PipeWire is created and dropped here, since
/// its objects are not `Send`.
fn run(
    fd: OwnedFd,
    node_id: u32,
    job: Job,
    shared: Arc<Shared>,
    quit: pipewire::channel::Receiver<()>,
    ready: mpsc::Sender<Result<(), StartError>>,
) {
    pipewire::init();
    let mainloop = match MainLoopRc::new(None) {
        Ok(mainloop) => mainloop,
        Err(e) => return fail(&ready, format!("PipeWire main loop: {e}")),
    };
    let context = match ContextRc::new(&mainloop, None) {
        Ok(context) => context,
        Err(e) => return fail(&ready, format!("PipeWire context: {e}")),
    };
    let core = match context.connect_fd_rc(fd, None) {
        Ok(core) => core,
        Err(e) => return fail(&ready, format!("PipeWire connection: {e}")),
    };
    let stream = match StreamRc::new(
        core,
        "laqta-screencast",
        properties! {
            *pipewire::keys::MEDIA_TYPE => "Video",
            *pipewire::keys::MEDIA_CATEGORY => "Capture",
            *pipewire::keys::MEDIA_ROLE => "Screen",
        },
    ) {
        Ok(stream) => stream,
        Err(e) => return fail(&ready, format!("PipeWire stream: {e}")),
    };
    let _quit_receiver = quit.attach(mainloop.loop_(), {
        let weak = mainloop.downgrade();
        move |()| {
            if let Some(mainloop) = weak.upgrade() {
                mainloop.quit();
            }
        }
    });
    let meta = match meta_pod() {
        Ok(bytes) => bytes,
        Err(e) => return fail(&ready, format!("PipeWire metadata: {e}")),
    };
    let _listener = match stream
        .add_local_listener_with_user_data(Frames {
            shared: Arc::clone(&shared),
            mainloop: mainloop.downgrade(),
            placement: job.placement,
            format: None,
            hdr: Hdr { white: job.hdr_white, converter: None },
            ready: Some(ready.clone()),
        })
        .state_changed(|_, frames, old, new| {
            tracing::debug!(?old, ?new, "screen stream state");
            match new {
                StreamState::Error(message) => frames.end(Err(message)),
                StreamState::Unconnected => frames.end(Ok(())),
                _ => {}
            }
        })
        .param_changed(move |stream, frames, id, param| {
            frames.negotiate(id, param);
            // Asked for with every format: the buffers made for it then say how their picture is turned.
            if id == ParamType::Format.as_raw()
                && param.is_some()
                && let Some(meta) = Pod::from_bytes(&meta)
                && let Err(e) = stream.update_params(&mut [meta])
            {
                tracing::debug!(error = %e, "the screen stream takes no buffer metadata");
            }
        })
        .process(|stream, frames| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let transform = buffer.find_meta::<VideoTransform>().and_then(|meta| Transform::try_from(meta.0).ok());
            let Some(data) = buffer.datas_mut().first_mut() else { return };
            // `chunk()` asserts that the pointer is set, and a panic here would abort the process.
            if data.as_raw().chunk.is_null() {
                return;
            }
            let buffer = {
                let chunk = data.chunk();
                BufferInfo {
                    offset: chunk.offset() as usize,
                    size: chunk.size() as usize,
                    stride: chunk.stride(),
                    corrupted: chunk.flags().contains(ChunkFlags::CORRUPTED),
                    transform,
                }
            };
            let Some(mapped) = data.data() else { return };
            if let Some(frame) = frames.frame(mapped, buffer) {
                frames.shared.push(frame);
            }
        })
        .register()
    {
        Ok(listener) => listener,
        Err(e) => return fail(&ready, format!("PipeWire listener: {e}")),
    };
    let format = match format_pod(job.fps) {
        Ok(bytes) => bytes,
        Err(e) => return fail(&ready, format!("PipeWire format: {e}")),
    };
    let Some(format) = Pod::from_bytes(&format) else {
        return fail(&ready, "PipeWire format pod is malformed".into());
    };
    let mut params = [format];
    // Without DONT_RECONNECT a stream whose portal went away waits in Paused, and the recording
    // goes on repeating its last frame; with it the stream fails and the recording stops.
    if let Err(e) = stream.connect(
        Direction::Input,
        Some(node_id),
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT,
        &mut params,
    ) {
        return fail(&ready, format!("PipeWire connect: {e}"));
    }
    mainloop.run();
    shared.finish(Ok(()));
}

fn fail(ready: &mpsc::Sender<Result<(), StartError>>, message: String) {
    let _ = ready.send(Err(StartError::Other(PortError::Failed(message))));
}

/// The turn of a buffer's picture (`SPA_META_VideoTransform`). Its values are those of `wl_output`'s transform.
#[repr(transparent)]
struct VideoTransform(u32);

impl Metadata for VideoTransform {
    // Written out: PipeWire older than 0.3.62 has no name for it, and never sends it.
    const META_TYPE: u32 = 8;
}

/// The `Meta` pod that asks for `VideoTransform` on each buffer.
fn meta_pod() -> Result<Vec<u8>, String> {
    let size = i32::try_from(std::mem::size_of::<VideoTransform>()).unwrap_or(4);
    let object = Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        // SPA_PARAM_META_type and SPA_PARAM_META_size.
        properties: vec![Property::new(1, Value::Id(Id(VideoTransform::META_TYPE))), Property::new(2, Value::Int(size))],
    };
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object))
        .map(|(cursor, _)| cursor.into_inner())
        .map_err(|e| format!("{e:?}"))
}

/// The `EnumFormat` pod the stream asks for: raw video in any RGB layout `Channels` reads, at
/// any size and up to the requested rate (as `framerate` and `maxFramerate`). It names no modifier, so
/// the producer hands over shared-memory buffers.
fn format_pod(fps: u32) -> Result<Vec<u8>, String> {
    let fps = fps.max(1);
    let object = pipewire::spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        pipewire::spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        pipewire::spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        pipewire::spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
            VideoFormat::xBGR,
            VideoFormat::ABGR,
            VideoFormat::xRGB,
            VideoFormat::ARGB,
            VideoFormat::RGB,
            VideoFormat::BGR,
            VideoFormat::xBGR_210LE,
            VideoFormat::ABGR_210LE,
            VideoFormat::xRGB_210LE,
            VideoFormat::ARGB_210LE
        ),
        pipewire::spa::pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            pipewire::spa::utils::Rectangle { width: 1920, height: 1080 },
            pipewire::spa::utils::Rectangle { width: 1, height: 1 },
            pipewire::spa::utils::Rectangle { width: 16384, height: 16384 }
        ),
        pipewire::spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            pipewire::spa::utils::Fraction { num: fps, denom: 1 },
            pipewire::spa::utils::Fraction { num: 0, denom: 1 },
            pipewire::spa::utils::Fraction { num: 1000, denom: 1 }
        ),
        // Asks the compositor not to send faster than the recording rate, which saves the crop work
        // on frames the consumer would drop. A range, as other screen consumers send it, so that a
        // producer offering a higher or lower ceiling still agrees on a format.
        pipewire::spa::pod::property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            pipewire::spa::utils::Fraction { num: fps, denom: 1 },
            pipewire::spa::utils::Fraction { num: 0, denom: 1 },
            pipewire::spa::utils::Fraction { num: fps, denom: 1 }
        ),
    );
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object))
        .map(|(cursor, _)| cursor.into_inner())
        .map_err(|e| format!("{e:?}"))
}

#[cfg(test)]
mod tests {
    use pipewire::spa::pod::deserialize::PodDeserializer;
    use pipewire::spa::pod::{ChoiceValue, Property};
    use pipewire::spa::utils::{Choice, ChoiceEnum, Fraction};

    use super::*;

    fn source(bytes: &[u8], stride: usize, width: u32, height: u32, order: Channels) -> Source<'_> {
        Source { bytes, stride, width, height, order, hdr: None }
    }

    #[test]
    fn the_crop_scales_the_logical_stream_origin_to_pixels() {
        // A 125% monitor right of a 2048-wide one: logical origin 2048, 2560 pixels into the desktop.
        let area = PhysRect { x: 2660, y: 50, width: 640, height: 400 };
        let placement = Placement { area, monitor: None, position: Some((2048, 0)), logical_width: Some(2048) };
        let crop = Crop { x: 100, y: 50, width: 640, height: 400 };
        assert_eq!(placement.shot((2560, 1440)), Shot { crop, monitor: (2560, 1440) });
        let unscaled = Placement { logical_width: None, ..placement };
        assert_eq!(unscaled.shot((2560, 1440)).crop.x, 612);
    }

    /// A monitor whose corner is at 3840,0 on the desktop and at 1920,0 in the logical layout.
    fn monitor(width: u32, height: u32, transform: Transform) -> Shown {
        Shown { rect: PhysRect { x: 3840, y: 0, width, height }, logical: (1920, 0), transform }
    }

    fn on(monitor: Shown, x: i32, y: i32, width: u32, height: u32) -> Placement {
        let area = PhysRect { x: monitor.rect.x + x, y: monitor.rect.y + y, width, height };
        Placement { area, monitor: Some(monitor), position: Some(monitor.logical), logical_width: Some(1920) }
    }

    #[test]
    fn the_area_is_measured_from_its_monitor_whatever_the_streams_size() {
        // The largest scale puts this monitor at 3840, twice its logical place, so the stream's own scale says nothing.
        let placement = on(monitor(1920, 1080, Transform::Normal), 100, 50, 640, 400);
        let shot = Shot { crop: Crop { x: 100, y: 50, width: 640, height: 400 }, monitor: (1920, 1080) };
        assert_eq!(placement.shot((1920, 1080)), shot);
        assert_eq!(placement.shot((960, 540)), shot);
        assert!(placement.check((1920, 1080)).is_ok() && placement.check((960, 540)).is_ok());
    }

    #[test]
    fn a_silent_stream_is_turned_only_when_it_lies_across_its_monitor() {
        let placement = on(monitor(1080, 1920, Transform::_90), 100, 50, 640, 400);
        assert_eq!(placement.transform(None, (1920, 1080)), Transform::_90);
        assert_eq!(placement.transform(None, (960, 540)), Transform::_90, "scaled, and still turned");
        assert_eq!(placement.transform(None, (1080, 1920)), Transform::Normal);
        assert_eq!(placement.transform(None, (540, 960)), Transform::Normal, "scaled, and already upright");
        assert_eq!(placement.transform(Some(Transform::Normal), (1920, 1080)), Transform::Normal, "the buffer knows best");
    }

    #[test]
    fn a_stream_of_another_monitor_is_refused() {
        let placement = on(monitor(1920, 1080, Transform::Normal), 100, 50, 640, 400);
        let other = Placement { position: Some((0, 0)), ..placement };
        assert!(other.check((1920, 1080)).expect_err("the left monitor").starts_with("the area is not on the shared screen"));
        assert!(Placement { position: None, ..placement }.check((1920, 1080)).is_ok(), "no position, nothing to check");
        assert!(on(monitor(1920, 1080, Transform::Normal), 1800, 0, 640, 400).check((1920, 1080)).is_err(), "past its edge");
    }

    /// A 4x2 BGRx picture whose pixel (x, y) holds [x, y, 0, 0].
    fn grid() -> Vec<u8> {
        (0..2u8).flat_map(|y| (0..4u8).flat_map(move |x| [x, y, 0, 0])).collect()
    }

    /// The source pixel (x, y) at each place of the area, row by row.
    fn sources(frame: &[u8]) -> Vec<(u8, u8)> {
        frame.as_chunks::<4>().0.iter().map(|px| (px[0], px[1])).collect()
    }

    #[test]
    fn a_stream_at_half_the_monitors_size_is_enlarged_to_the_area() {
        let placement = on(monitor(8, 4, Transform::Normal), 2, 0, 4, 2);
        let out = crop_buffer(None, negotiated(4, 2), &placement, &grid(), buffer(32)).expect("a frame");
        assert_eq!(sources(&out), [(1, 0), (1, 0), (2, 0), (2, 0), (1, 0), (1, 0), (2, 0), (2, 0)]);
    }

    #[test]
    fn a_larger_stream_is_reduced_to_the_area() {
        let placement = on(monitor(2, 1, Transform::Normal), 0, 0, 2, 1);
        let out = crop_buffer(None, negotiated(4, 2), &placement, &grid(), buffer(32)).expect("a frame");
        assert_eq!(sources(&out), [(1, 1), (3, 1)]);
    }

    #[test]
    fn a_turned_picture_is_shown_upright() {
        // The same corners as wl_output's transforms: where the buffer's first pixel is shown.
        let whole = |transform, (w, h)| {
            let placement = on(monitor(w, h, transform), 0, 0, w, h);
            let said = BufferInfo { transform: Some(transform), ..buffer(32) };
            let silent = crop_buffer(None, negotiated(4, 2), &placement, &grid(), buffer(32)).expect("a frame");
            let out = crop_buffer(None, negotiated(4, 2), &placement, &grid(), said).expect("a frame");
            if quarter(transform) {
                assert_eq!(out, silent, "the monitor's own turn stands in for a buffer that says nothing");
            }
            sources(&out)
        };
        assert_eq!(whole(Transform::_90, (2, 4)), [(0, 1), (0, 0), (1, 1), (1, 0), (2, 1), (2, 0), (3, 1), (3, 0)]);
        assert_eq!(whole(Transform::_270, (2, 4)), [(3, 0), (3, 1), (2, 0), (2, 1), (1, 0), (1, 1), (0, 0), (0, 1)]);
        assert_eq!(whole(Transform::_180, (4, 2)), [(3, 1), (2, 1), (1, 1), (0, 1), (3, 0), (2, 0), (1, 0), (0, 0)]);
        assert_eq!(whole(Transform::Flipped, (4, 2)), [(3, 0), (2, 0), (1, 0), (0, 0), (3, 1), (2, 1), (1, 1), (0, 1)]);
        assert_eq!(whole(Transform::Flipped90, (2, 4)), [(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1), (3, 0), (3, 1)]);
        assert_eq!(whole(Transform::Flipped180, (4, 2)), [(0, 1), (1, 1), (2, 1), (3, 1), (0, 0), (1, 0), (2, 0), (3, 0)]);
        assert_eq!(whole(Transform::Flipped270, (2, 4)), [(3, 1), (3, 0), (2, 1), (2, 0), (1, 1), (1, 0), (0, 1), (0, 0)]);
    }

    #[test]
    fn a_turned_hdr_picture_is_converted_as_an_upright_one() {
        let bytes: Vec<u8> = (1..=8u32).flat_map(|i| ((i * 100) | ((i * 70) << 10) | ((i * 30) << 20)).to_le_bytes()).collect();
        let format = Negotiated { order: Channels::XBGR10, ..negotiated(4, 2) };
        let converter = Converter::new(10, 203.0);
        for hdr in [None, Some(&converter)] {
            let frame = |monitor: Shown| {
                let placement = on(monitor, 0, 0, monitor.rect.width, monitor.rect.height);
                crop_buffer(hdr, format, &placement, &bytes, buffer(32)).expect("a frame")
            };
            let upright = frame(monitor(4, 2, Transform::Normal));
            let turned = frame(monitor(2, 4, Transform::_90));
            let (upright, turned) = (upright.as_chunks::<4>().0, turned.as_chunks::<4>().0);
            assert_eq!(turned, [4, 0, 5, 1, 6, 2, 7, 3].map(|i| upright[i]), "hdr: {}", hdr.is_some());
        }
    }

    #[test]
    fn a_stream_the_compositor_turned_already_is_left_alone() {
        // KWin sends a turned monitor's picture upright, at the monitor's size.
        let placement = on(monitor(4, 2, Transform::_90), 1, 0, 2, 1);
        let out = crop_buffer(None, negotiated(4, 2), &placement, &grid(), buffer(32)).expect("a frame");
        assert_eq!(sources(&out), [(1, 0), (2, 0)]);
    }

    #[test]
    fn meta_pod_serializes() {
        assert!(Pod::from_bytes(&meta_pod().expect("the meta pod serializes")).is_some());
    }

    #[test]
    fn copies_a_padded_frame_as_bgra() {
        // 2x2 BGRx with 4 bytes of padding per row. The padding and the x byte are not copied.
        let bytes = [1, 2, 3, 9, 4, 5, 6, 9, 0xEE, 0xEE, 0xEE, 0xEE, 7, 8, 9, 9, 10, 11, 12, 9, 0xEE, 0xEE, 0xEE, 0xEE];
        let crop = Crop { x: 0, y: 0, width: 2, height: 2 };
        let out = crop_bgra(&source(&bytes, 12, 2, 2, Channels::BGRX), crop);
        assert_eq!(&*out, [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]);
    }

    #[test]
    fn rgbx_swaps_red_and_blue() {
        let crop = Crop { x: 0, y: 0, width: 1, height: 1 };
        let out = crop_bgra(&source(&[1, 2, 3, 0], 4, 1, 1, Channels::RGBX), crop);
        assert_eq!(&*out, [3, 2, 1, 255]);
    }

    #[test]
    fn packed_rgb_and_bgr_read_three_bytes_a_pixel() {
        // 2x1 with 2 bytes of padding after the row.
        let bytes = [1, 2, 3, 4, 5, 6, 0xEE, 0xEE];
        let crop = Crop { x: 0, y: 0, width: 2, height: 1 };
        assert_eq!(&*crop_bgra(&source(&bytes, 8, 2, 1, Channels::RGB), crop), [3, 2, 1, 255, 6, 5, 4, 255]);
        assert_eq!(&*crop_bgra(&source(&bytes, 8, 2, 1, Channels::BGR), crop), [1, 2, 3, 255, 4, 5, 6, 255]);
        let second = Crop { x: 1, y: 0, width: 1, height: 1 };
        assert_eq!(&*crop_bgra(&source(&bytes, 8, 2, 1, Channels::RGB), second), [6, 5, 4, 255]);
    }

    #[test]
    fn ten_bit_pixels_are_cut_to_eight() {
        let crop = Crop { x: 0, y: 0, width: 1, height: 1 };
        // Fields from the low end: 40, 400, 1023.
        let word = (40u32 | 400 << 10 | 1023 << 20).to_le_bytes();
        assert_eq!(&*crop_bgra(&source(&word, 4, 1, 1, Channels::XBGR10), crop), [255, 100, 10, 255]);
        assert_eq!(&*crop_bgra(&source(&word, 4, 1, 1, Channels::XRGB10), crop), [10, 100, 255, 255]);
    }

    #[test]
    fn hdr_pixels_are_converted_in_either_order_and_depth() {
        let white = 203.0;
        // SDR white in PQ, beside black, with a column outside the frame.
        let bytes = [(594u32 | 594 << 10 | 594 << 20).to_le_bytes(), [0; 4]].concat();
        let crop = Crop { x: 0, y: 0, width: 3, height: 1 };
        let expected = [255, 255, 255, 255, 0, 0, 0, 255, 0, 0, 0, 255];
        let ten = Converter::new(10, white);
        for order in [Channels::XBGR10, Channels::XRGB10] {
            assert_eq!(&*crop_bgra(&Source { hdr: Some(&ten), ..source(&bytes, 8, 2, 1, order) }, crop), expected);
        }
        // Red in BT.2020 is a red in sRGB, whichever end of the pixel it sits at.
        let eight = Converter::new(8, white);
        for (order, red) in [(Channels::RGBX, [148, 0, 0, 0]), (Channels::BGRX, [0, 0, 148, 0])] {
            let one = Crop { width: 1, ..crop };
            assert_eq!(&*crop_bgra(&Source { hdr: Some(&eight), ..source(&red, 4, 1, 1, order) }, one), [0, 0, 255, 255]);
        }
    }

    /// How long the worst frame takes to convert: 4K where no two neighbours are alike. Run it with
    /// `taskset -c 0-3 cargo test --release -p laqta-platform-linux -- --ignored --nocapture a_4k_frame`
    /// to see a 4-CPU machine; a 60 fps recording has 16.7 ms a frame.
    #[test]
    #[ignore = "a measurement"]
    fn a_4k_frame_of_noise_is_converted_in_time() {
        let (width, height) = (3840u32, 2160u32);
        let mut seed = 1u32;
        let bytes: Vec<u8> = (0..width * height)
            .flat_map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 2).to_le_bytes()
            })
            .collect();
        let converter = Converter::new(10, 203.0);
        let frame = Source { hdr: Some(&converter), ..source(&bytes, width as usize * 4, width, height, Channels::XBGR10) };
        let crop = Crop { x: 0, y: 0, width, height };
        let best = (0..20).map(|_| (Instant::now(), crop_bgra(&frame, crop)).0.elapsed()).min().unwrap_or_default();
        println!("{} CPUs: {:.1} ms", thread::available_parallelism().map_or(1, usize::from), best.as_secs_f64() * 1000.0);
    }

    #[test]
    fn the_conversion_follows_hdr_being_switched_while_recording() {
        let white = HdrWhite::default();
        let mut hdr = Hdr { white: white.clone(), converter: None };
        let crop = Crop { x: 0, y: 0, width: 1, height: 1 };
        // SDR white where it sits at 203 cd/m², in 10 bits and in 8.
        let ten = (594u32 | 594 << 10 | 594 << 20).to_le_bytes();
        let mut frame = |bytes: &[u8], order: Channels| {
            let converter = hdr.converter(order.ten_bit);
            crop_bgra(&Source { hdr: converter, ..source(bytes, 4, 1, 1, order) }, crop)[0]
        };
        assert_eq!(frame(&ten, Channels::XBGR10), 148, "no HDR: the pixel is only cut to 8 bits");
        white.set(Some(203.0));
        assert_eq!(frame(&ten, Channels::XBGR10), 255);
        assert_eq!(frame(&[148; 4], Channels::BGRX), 255, "the stream changed to 8 bits");
        white.set(Some(406.0));
        assert!(frame(&[148; 4], Channels::BGRX) < 200, "white is twice as bright now");
        white.set(None);
        assert_eq!(frame(&[148; 4], Channels::BGRX), 148);
    }

    #[test]
    fn a_leading_alpha_or_padding_byte_is_skipped() {
        let crop = Crop { x: 0, y: 0, width: 1, height: 1 };
        assert_eq!(&*crop_bgra(&source(&[9, 1, 2, 3], 4, 1, 1, Channels::XRGB), crop), [3, 2, 1, 255]);
        assert_eq!(&*crop_bgra(&source(&[9, 1, 2, 3], 4, 1, 1, Channels::XBGR), crop), [1, 2, 3, 255]);
    }

    #[test]
    fn every_offered_format_is_one_the_crop_reads() {
        for format in [
            VideoFormat::RGB,
            VideoFormat::BGR,
            VideoFormat::BGRx,
            VideoFormat::ARGB,
            VideoFormat::xBGR,
            VideoFormat::RGBA,
            VideoFormat::xBGR_210LE,
            VideoFormat::ARGB_210LE,
        ] {
            assert!(Channels::of(format).is_some(), "{format:?}");
        }
        assert_eq!(Channels::of(VideoFormat::I420), None);
    }

    #[test]
    fn a_packed_rgb_buffer_needs_three_bytes_a_pixel() {
        let format = Negotiated { order: Channels::RGB, width: 2, height: 2 };
        // Two rows of 6 bytes: 12 is enough, where a 4-byte format would need 16.
        assert!(crop_buffer(None, format, WHOLE, &[7u8; 12], buffer(12)).is_some());
        assert!(crop_buffer(None, format, WHOLE, &[7u8; 12], buffer(11)).is_none());
    }

    #[test]
    fn crops_an_offset_window() {
        // 3x2 frame: pixel (c, r) holds [c, r, 0, 0].
        let bytes: Vec<u8> = (0..2u8).flat_map(|r| (0..3u8).flat_map(move |c| [c, r, 0, 0])).collect();
        let crop = Crop { x: 1, y: 1, width: 2, height: 1 };
        let out = crop_bgra(&source(&bytes, 12, 3, 2, Channels::BGRX), crop);
        assert_eq!(&*out, [1, 1, 0, 255, 2, 1, 0, 255]);
    }

    #[test]
    fn crops_an_offset_window_of_an_rgb_frame() {
        let bytes: Vec<u8> = (0..2u8).flat_map(|r| (0..3u8).flat_map(move |c| [c, r, 7, 0])).collect();
        let crop = Crop { x: 1, y: 1, width: 2, height: 1 };
        let out = crop_bgra(&source(&bytes, 12, 3, 2, Channels::RGBX), crop);
        assert_eq!(&*out, [7, 1, 1, 255, 7, 1, 2, 255]);
    }

    #[test]
    fn pixels_outside_the_frame_are_black() {
        // Crop starts one column left of a 1x1 frame and is two columns wide: column 0 is black.
        let crop = Crop { x: -1, y: 0, width: 2, height: 1 };
        let out = crop_bgra(&source(&[5, 6, 7, 0], 4, 1, 1, Channels::BGRX), crop);
        assert_eq!(&*out, [0, 0, 0, 255, 5, 6, 7, 255]);
        let below = Crop { x: 0, y: 3, width: 1, height: 1 };
        assert_eq!(&*crop_bgra(&source(&[5, 6, 7, 0], 4, 1, 1, Channels::BGRX), below), [0, 0, 0, 255]);
        // The crop reaches past the right edge: the last column is black.
        let right = Crop { x: 0, y: 0, width: 2, height: 1 };
        assert_eq!(&*crop_bgra(&source(&[5, 6, 7, 0], 4, 1, 1, Channels::BGRX), right), [5, 6, 7, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn a_short_buffer_leaves_its_rows_black_instead_of_panicking() {
        let crop = Crop { x: 0, y: 0, width: 2, height: 2 };
        let out = crop_bgra(&source(&[1, 2, 3, 0, 4, 5, 6, 0], 8, 2, 2, Channels::BGRX), crop);
        assert_eq!(&*out, [1, 2, 3, 255, 4, 5, 6, 255, 0, 0, 0, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn format_pod_serializes() {
        let bytes = format_pod(30).expect("the format pod serializes");
        assert!(Pod::from_bytes(&bytes).is_some());
    }

    #[test]
    fn format_pod_caps_the_frame_rate_at_the_recording_rate() {
        let bytes = format_pod(15).expect("the format pod serializes");
        let (_, value) = PodDeserializer::deserialize_any_from(&bytes).expect("the pod parses");
        let Value::Object(object) = value else { panic!("the format is an object") };
        let property: Option<&Property> = object.properties.iter().find(|p| p.key == FormatProperties::VideoMaxFramerate.as_raw());
        let Some(Value::Choice(ChoiceValue::Fraction(Choice(_, ChoiceEnum::Range { default, min, max })))) = property.map(|p| &p.value)
        else {
            panic!("maxFramerate is a range")
        };
        assert_eq!((*default, *min, *max), (Fraction { num: 15, denom: 1 }, Fraction { num: 0, denom: 1 }, Fraction { num: 15, denom: 1 }));
    }

    fn frames(fps: u32) -> PipeWireFrames {
        PipeWireFrames {
            shared: Arc::new(Shared::default()),
            width: 1,
            height: 1,
            fps,
            quit: None,
            thread: None,
            last: None,
            session: None,
        }
    }

    fn frame(value: u8) -> Arc<[u8]> {
        Arc::from([value, value, value, 255])
    }

    fn pixels(frame: Result<Option<Bitmap>, PortError>) -> Vec<u8> {
        frame.expect("a frame").expect("not ended").pixels().to_vec()
    }

    #[test]
    fn the_newest_queued_frame_wins() {
        let mut source = frames(100);
        source.shared.push(frame(1));
        source.shared.push(frame(2));
        assert_eq!(pixels(source.next_frame()), [2, 2, 2, 255]);
        // The older frame was dropped, not kept for the next call: with nothing new, the last repeats.
        assert!(source.shared.queue.lock().expect("lock").frames.is_empty());
    }

    #[test]
    fn the_last_frame_repeats_only_when_nothing_arrives() {
        let mut source = frames(100);
        source.shared.push(frame(1));
        assert_eq!(pixels(source.next_frame()), [1, 1, 1, 255]);
        let started = Instant::now();
        assert_eq!(pixels(source.next_frame()), [1, 1, 1, 255]);
        assert!(started.elapsed() >= Duration::from_millis(8), "the repeat waits one frame period");
        source.shared.push(frame(3));
        assert_eq!(pixels(source.next_frame()), [3, 3, 3, 255]);
    }

    #[test]
    fn a_timeout_is_not_an_error_for_the_queue() {
        let shared = Shared::default();
        assert!(matches!(shared.newest(Duration::from_millis(5)), Ok(Pop::TimedOut)));
    }

    #[test]
    fn a_stream_error_is_an_error_even_after_a_frame() {
        let mut source = frames(100);
        source.shared.push(frame(1));
        assert_eq!(pixels(source.next_frame()), [1, 1, 1, 255]);
        source.shared.finish(Err("stream broke".into()));
        match source.next_frame() {
            Err(PortError::Failed(message)) => assert_eq!(message, "stream broke"),
            other => panic!("expected the stream error, got {other:?}"),
        }
        // And it stays an error; the last frame is not repeated.
        assert!(source.next_frame().is_err());
    }

    #[test]
    fn queued_frames_come_before_the_end_of_the_stream() {
        let mut source = frames(100);
        source.shared.push(frame(4));
        source.shared.finish(Err("stream broke".into()));
        assert_eq!(pixels(source.next_frame()), [4, 4, 4, 255]);
        assert!(source.next_frame().is_err());
        let mut clean = frames(100);
        clean.shared.finish(Ok(()));
        assert!(matches!(clean.next_frame(), Ok(None)));
    }

    #[test]
    fn a_poisoned_queue_is_an_error_even_after_a_frame() {
        let mut source = frames(100);
        source.shared.push(frame(1));
        assert_eq!(pixels(source.next_frame()), [1, 1, 1, 255]);
        let shared = Arc::clone(&source.shared);
        let _ = thread::spawn(move || {
            let _guard = shared.queue.lock().expect("lock");
            panic!("poison the queue");
        })
        .join();
        assert!(matches!(source.next_frame(), Err(PortError::Failed(_))));
    }

    fn negotiated(width: u32, height: u32) -> Negotiated {
        Negotiated { order: Channels::BGRX, width, height }
    }

    fn buffer(size: usize) -> BufferInfo {
        BufferInfo { offset: 0, size, stride: 0, corrupted: false, transform: None }
    }

    /// An area at 0,0 of a stream whose monitor is not known.
    const fn at_origin(width: u32, height: u32) -> Placement {
        Placement { area: PhysRect { x: 0, y: 0, width, height }, monitor: None, position: None, logical_width: None }
    }

    const WHOLE: &Placement = &at_origin(2, 2);

    #[test]
    fn a_corrupted_buffer_is_skipped() {
        let bytes = [7u8; 16];
        assert!(crop_buffer(None, negotiated(2, 2), WHOLE, &bytes, buffer(16)).is_some());
        assert!(crop_buffer(None, negotiated(2, 2), WHOLE, &bytes, BufferInfo { corrupted: true, ..buffer(16) }).is_none());
    }

    #[test]
    fn a_buffer_shorter_than_the_frame_is_skipped() {
        let bytes = [7u8; 16];
        // The chunk says 12 bytes of the 16 that 2x2 needs, and an empty chunk has nothing at all.
        assert!(crop_buffer(None, negotiated(2, 2), WHOLE, &bytes, buffer(12)).is_none());
        assert!(crop_buffer(None, negotiated(2, 2), WHOLE, &bytes, buffer(0)).is_none());
        // The chunk is long enough but the mapping is not.
        assert!(crop_buffer(None, negotiated(2, 2), WHOLE, &bytes[..8], buffer(16)).is_none());
        // Padding after the last row is not needed: 2 rows of stride 12, the last one 8 bytes.
        let padded = BufferInfo { stride: 12, ..buffer(20) };
        assert!(crop_buffer(None, negotiated(2, 2), WHOLE, &[7u8; 24], padded).is_some());
    }

    #[test]
    fn the_crop_of_a_buffer_reads_at_its_offset() {
        let mut bytes = vec![0xEE; 4];
        bytes.extend([1, 2, 3, 0]);
        let out = crop_buffer(None, negotiated(1, 1), &at_origin(1, 1), &bytes, BufferInfo { offset: 4, ..buffer(4) });
        assert_eq!(out.as_deref(), Some(&[1, 2, 3, 255][..]));
    }

    #[test]
    fn an_area_inside_the_stream_passes() {
        assert!(check_area(Crop { x: 0, y: 0, width: 1920, height: 1080 }, (1920, 1080)).is_ok());
        assert!(check_area(Crop { x: 100, y: 50, width: 200, height: 100 }, (1920, 1080)).is_ok());
    }

    #[test]
    fn an_area_past_the_streams_edges_does_not_pass() {
        // A stream at (1920, 0), and an area on the monitor to its left: the crop is at x = -1920.
        assert!(check_area(Crop { x: -1920, y: 0, width: 800, height: 600 }, (1920, 1080)).is_err());
        // Past the right and bottom edges, and partly outside.
        assert!(check_area(Crop { x: 1920, y: 0, width: 800, height: 600 }, (1920, 1080)).is_err());
        assert!(check_area(Crop { x: 0, y: 1000, width: 800, height: 600 }, (1920, 1080)).is_err());
        assert!(check_area(Crop { x: -2, y: 0, width: 800, height: 600 }, (1920, 1080)).is_err());
    }

    #[test]
    fn an_off_stream_area_becomes_a_failed_port_error() {
        let error = PortError::from(StartError::AreaOffStream("the area is not on the shared screen".into()));
        assert!(matches!(error, PortError::Failed(message) if message.starts_with("the area is not on")));
    }
}
