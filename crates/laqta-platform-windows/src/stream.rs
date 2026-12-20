//! The Windows `ScreenStream` (ADR 016). A region is described as a DXGI output and an
//! offset on it, so `laqta-media` can run `ddagrab` on the adapter that owns the output. System sound
//! is a WASAPI loopback `Pcm` input (`loopback.rs`). Microphones are passed through by their friendly
//! name for `dshow`. The output lookup is pure and is tested on every target.

use laqta_domain::geometry::PhysRect;
use laqta_ports::PortError;
use laqta_ports::recording::{OsScreen, Turn, Unrotated};

#[cfg(windows)]
use laqta_domain::record::AudioDevice;
#[cfg(windows)]
use laqta_ports::recording::{AudioInput, OsScreenRef, RecordingInput, VideoSource};
#[cfg(windows)]
use laqta_ports::{BoxFuture, ScreenStream};
#[cfg(windows)]
use windows::Win32::Graphics::Dxgi::Common::{DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270};
#[cfg(windows)]
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

#[cfg(windows)]
use crate::loopback::{WasapiLoopback, list_devices};

/// An attached display: its adapter's index, its own index on that adapter, its desktop rect, and the turn DXGI
/// gives it, if any.
type Output = (u32, u32, PhysRect, Option<Turn>);

/// The screen the area is on, as an OS reference. The display is the one that holds the area's top-left
/// corner. An area that runs past that display is `Unsupported`: one stream records one display, and the
/// Recording session clips the area to a display itself. Each side is rounded down to an even count.
pub(crate) fn screen_for_area(outputs: &[Output], area: PhysRect) -> Result<OsScreen, PortError> {
    let spans = || PortError::Unsupported("the area spans more than one display".into());
    let Some(&(adapter_index, output_index, output, turn)) = outputs.iter().find(|(_, _, rect, _)| holds_point(*rect, area.x, area.y))
    else {
        // A corner in a gap between displays: the area is on displays still, so the session can clip it.
        if outputs.iter().any(|(_, _, rect, _)| overlaps(*rect, area)) {
            return Err(spans());
        }
        return Err(PortError::Failed(format!("no display holds the point ({}, {})", area.x, area.y)));
    };
    let mut area = area;
    if area.right() > output.right() || area.bottom() > output.bottom() {
        // Past this display's edge onto another one: the session clips it. Past it onto nothing (off the
        // desktop), there is only this display's part to record.
        if outputs.iter().any(|(_, _, rect, _)| *rect != output && overlaps(*rect, area)) {
            return Err(spans());
        }
        area.width = u32::try_from(i64::from(area.right().min(output.right())) - i64::from(area.x)).unwrap_or(0);
        area.height = u32::try_from(i64::from(area.bottom().min(output.bottom())) - i64::from(area.y)).unwrap_or(0);
    }
    let width = even_extent(area.x, area.right());
    let height = even_extent(area.y, area.bottom());
    if width == 0 || height == 0 {
        return Err(PortError::Failed("the area is smaller than two pixels on its display".into()));
    }
    let offset_x = offset(area.x, output.x)?;
    let offset_y = offset(area.y, output.y)?;
    let unrotated =
        turn.map(|turn| unrotated_area((output.width, output.height), PhysRect { x: offset_x, y: offset_y, width, height }, turn));
    Ok(OsScreen::Windows {
        adapter_index,
        output_index,
        offset_x,
        offset_y,
        width,
        height,
        desktop_x: area.x,
        desktop_y: area.y,
        unrotated,
    })
}

/// True when `a` and `b` share at least one pixel.
fn overlaps(a: PhysRect, b: PhysRect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// True when the point is inside `rect`. The right and bottom edges are outside it.
fn holds_point(rect: PhysRect, x: i32, y: i32) -> bool {
    (rect.x..rect.right()).contains(&x) && (rect.y..rect.bottom()).contains(&y)
}

/// The distance from `from` to `to`, rounded down to an even count, or 0 when `to` is not past `from`.
fn even_extent(from: i32, to: i32) -> u32 {
    u32::try_from(i64::from(to) - i64::from(from)).unwrap_or(0) & !1
}

/// The area `ddagrab` reads for a display that DXGI turns: the offset and size of `area` in the picture before the
/// turn. `output` is the display's size as it is shown, and `area` lies inside it, measured from its top-left corner
/// as shown. The turn that shows the picture as the display does is applied after the download.
fn unrotated_area(output: (u32, u32), area: PhysRect, turn: Turn) -> Unrotated {
    let (shown_width, shown_height) = (i64::from(output.0), i64::from(output.1));
    let (x, y) = (i64::from(area.x), i64::from(area.y));
    let (w, h) = (i64::from(area.width), i64::from(area.height));
    // A turn is clockwise, so for a quarter turn the picture is as wide as the display is high. The offsets lie inside
    // the display, so they always fit an i32.
    let (left, top) = match turn {
        Turn::Quarter => (y, shown_width - x - w),
        Turn::Half => (shown_width - x - w, shown_height - y - h),
        Turn::ThreeQuarters => (shown_height - y - h, x),
    };
    let (width, height) = match turn {
        Turn::Half => (area.width, area.height),
        Turn::Quarter | Turn::ThreeQuarters => (area.height, area.width),
    };
    Unrotated { x: i32::try_from(left).unwrap_or(0), y: i32::try_from(top).unwrap_or(0), width, height, turn }
}

/// `from - origin`, the offset of a point inside a display.
fn offset(from: i32, origin: i32) -> Result<i32, PortError> {
    i32::try_from(i64::from(from) - i64::from(origin)).map_err(|_| PortError::Failed("area offset is out of range".into()))
}

/// Every attached display. The indexes follow DXGI enumeration (`EnumAdapters1`, then `EnumOutputs` on each
/// adapter), which is what `ddagrab` takes. An adapter with no outputs still uses up its index.
#[cfg(windows)]
fn enumerate_outputs() -> Result<Vec<Output>, PortError> {
    // SAFETY: plain DXGI calls on objects this function owns.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| PortError::Failed(format!("DXGI factory: {e}")))?;
        let mut outputs = Vec::new();
        let mut adapter_index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            let mut output_index = 0;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                if let Ok(desc) = output.GetDesc()
                    && desc.AttachedToDesktop.as_bool()
                {
                    let edges = desc.DesktopCoordinates;
                    let rect = PhysRect {
                        x: edges.left,
                        y: edges.top,
                        width: edges.right.abs_diff(edges.left),
                        height: edges.bottom.abs_diff(edges.top),
                    };
                    let turn = match desc.Rotation {
                        DXGI_MODE_ROTATION_ROTATE90 => Some(Turn::Quarter),
                        DXGI_MODE_ROTATION_ROTATE180 => Some(Turn::Half),
                        DXGI_MODE_ROTATION_ROTATE270 => Some(Turn::ThreeQuarters),
                        _ => None,
                    };
                    outputs.push((adapter_index, output_index, rect, turn));
                }
                output_index += 1;
            }
            adapter_index += 1;
        }
        Ok(outputs)
    }
}

/// Builds the recording input for `area`. Loopback devices become WASAPI `Pcm` inputs. Every other
/// device is passed through to `dshow` as listed.
#[cfg(windows)]
fn open_input(area: PhysRect, audio: &[AudioDevice]) -> Result<RecordingInput, PortError> {
    let screen = screen_for_area(&enumerate_outputs()?, area)?;
    let mut inputs = Vec::with_capacity(audio.len());
    for device in audio {
        inputs.push(if device.loopback { AudioInput::Pcm(Box::new(WasapiLoopback::start()?)) } else { AudioInput::Device(device.clone()) });
    }
    Ok(RecordingInput { video: VideoSource::Target(OsScreenRef::new(screen)), audio: inputs })
}

/// The Windows screen stream. It keeps no state: each `open` looks the displays up again.
#[cfg(windows)]
#[derive(Debug)]
pub(crate) struct WindowsStream;

#[cfg(windows)]
impl ScreenStream for WindowsStream {
    // `show_cursor` and `fps` are not part of the output reference. `laqta-media` reads them from
    // the record spec.
    fn open(
        &self,
        area: PhysRect,
        _show_cursor: bool,
        _fps: u32,
        audio: &[AudioDevice],
    ) -> BoxFuture<'_, Result<RecordingInput, PortError>> {
        let audio = audio.to_vec();
        Box::pin(blocking::unblock(move || open_input(area, &audio)))
    }

    fn audio_devices(&self) -> BoxFuture<'_, Result<Vec<AudioDevice>, PortError>> {
        Box::pin(blocking::unblock(list_devices))
    }

    fn camera_devices(&self) -> BoxFuture<'_, Result<Vec<String>, PortError>> {
        Box::pin(blocking::unblock(crate::cameras::list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PhysRect {
        PhysRect { x, y, width, height }
    }

    /// Adapter 0 has a 1920x1080 display at the origin and a 1280x1024 display to its right, one
    /// 200 px higher. Adapter 1 has a 2560x1440 display to the left of the origin.
    fn desktop() -> Vec<Output> {
        vec![(0, 0, rect(0, 0, 1920, 1080), None), (0, 1, rect(1920, -200, 1280, 1024), None), (1, 0, rect(-2560, 0, 2560, 1440), None)]
    }

    #[test]
    fn quarter_turn_reads_the_area_from_the_unrotated_picture() {
        // A 1080x1920 display shown in portrait, with the area 100 px in and 300 px down, 400 wide and 200 high.
        assert_eq!(
            unrotated_area((1080, 1920), rect(100, 300, 400, 200), Turn::Quarter),
            Unrotated { x: 300, y: 580, width: 200, height: 400, turn: Turn::Quarter }
        );
    }

    #[test]
    fn half_turn_reads_the_area_from_the_unrotated_picture() {
        assert_eq!(
            unrotated_area((1080, 1920), rect(100, 300, 400, 200), Turn::Half),
            Unrotated { x: 580, y: 1420, width: 400, height: 200, turn: Turn::Half }
        );
    }

    #[test]
    fn three_quarter_turn_reads_the_area_from_the_unrotated_picture() {
        assert_eq!(
            unrotated_area((1080, 1920), rect(100, 300, 400, 200), Turn::ThreeQuarters),
            Unrotated { x: 1420, y: 100, width: 200, height: 400, turn: Turn::ThreeQuarters }
        );
    }

    #[test]
    fn rotated_display_gives_the_area_in_its_unrotated_picture() {
        let outputs = vec![(0, 0, rect(0, 0, 1080, 1920), Some(Turn::ThreeQuarters))];
        assert_eq!(
            screen_for_area(&outputs, rect(100, 300, 400, 200)).ok(),
            Some(OsScreen::Windows {
                adapter_index: 0,
                output_index: 0,
                offset_x: 100,
                offset_y: 300,
                width: 400,
                height: 200,
                desktop_x: 100,
                desktop_y: 300,
                unrotated: Some(Unrotated { x: 1420, y: 100, width: 200, height: 400, turn: Turn::ThreeQuarters }),
            })
        );
    }

    #[test]
    fn area_on_the_first_display() {
        assert_eq!(
            screen_for_area(&desktop(), rect(100, 200, 800, 600)).ok(),
            Some(OsScreen::Windows {
                adapter_index: 0,
                output_index: 0,
                offset_x: 100,
                offset_y: 200,
                width: 800,
                height: 600,
                desktop_x: 100,
                desktop_y: 200,
                unrotated: None
            })
        );
    }

    #[test]
    fn second_output_of_the_same_adapter_gets_its_own_offsets() {
        assert_eq!(
            screen_for_area(&desktop(), rect(2000, -100, 640, 480)).ok(),
            Some(OsScreen::Windows {
                adapter_index: 0,
                output_index: 1,
                offset_x: 80,
                offset_y: 100,
                width: 640,
                height: 480,
                desktop_x: 2000,
                desktop_y: -100,
                unrotated: None
            })
        );
    }

    #[test]
    fn display_on_another_adapter_with_negative_coordinates() {
        assert_eq!(
            screen_for_area(&desktop(), rect(-2000, 10, 1000, 500)).ok(),
            Some(OsScreen::Windows {
                adapter_index: 1,
                output_index: 0,
                offset_x: 560,
                offset_y: 10,
                width: 1000,
                height: 500,
                desktop_x: -2000,
                desktop_y: 10,
                unrotated: None
            })
        );
    }

    #[test]
    fn area_crossing_an_edge_onto_another_display_is_unsupported() {
        assert!(matches!(screen_for_area(&desktop(), rect(1800, 100, 400, 300)), Err(PortError::Unsupported(_))));
    }

    #[test]
    fn area_running_off_the_desktop_keeps_the_part_on_its_display() {
        // Past the bottom edge of the first display, where no display is: 80 rows of it are on screen.
        let screen = screen_for_area(&desktop(), rect(0, 1000, 100, 200));
        assert!(matches!(screen, Ok(OsScreen::Windows { output_index: 0, width: 100, height: 80, .. })), "{screen:?}");
    }

    #[test]
    fn area_whose_corner_is_in_a_gap_is_unsupported_so_the_session_clips_it() {
        // Above the first display (y < 0) and left of the second: no display holds the corner, but the
        // area reaches the first display.
        assert!(matches!(screen_for_area(&desktop(), rect(100, -150, 400, 300)), Err(PortError::Unsupported(_))));
    }

    #[test]
    fn sides_round_down_to_even() {
        assert_eq!(
            screen_for_area(&desktop(), rect(0, 0, 801, 601)).ok(),
            Some(OsScreen::Windows {
                adapter_index: 0,
                output_index: 0,
                offset_x: 0,
                offset_y: 0,
                width: 800,
                height: 600,
                desktop_x: 0,
                desktop_y: 0,
                unrotated: None
            })
        );
    }

    #[test]
    fn right_edge_belongs_to_the_next_display() {
        // x = 1920 is outside the first display (its right edge is exclusive) and inside the second.
        assert_eq!(
            screen_for_area(&desktop(), rect(1920, 0, 100, 100)).ok(),
            Some(OsScreen::Windows {
                adapter_index: 0,
                output_index: 1,
                offset_x: 0,
                offset_y: 200,
                width: 100,
                height: 100,
                desktop_x: 1920,
                desktop_y: 0,
                unrotated: None
            })
        );
    }

    #[test]
    fn point_outside_every_display_is_refused() {
        assert!(screen_for_area(&desktop(), rect(5000, 5000, 100, 100)).is_err());
    }

    #[test]
    fn area_smaller_than_two_pixels_is_refused() {
        assert!(screen_for_area(&desktop(), rect(10, 10, 1, 100)).is_err());
        assert!(screen_for_area(&desktop(), rect(10, 10, 0, 0)).is_err());
    }
}
