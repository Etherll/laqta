//! Output layout and the mixed-scale mapping. Pure: no I/O.
//!
//! Compositors report outputs in logical pixels. Laqta's virtual desktop is physical, so every
//! logical rect is scaled by the largest output scale (`s_max`); a lower-scale output is upscaled
//! to match when its frame is captured.

use laqta_domain::{Monitor, MonitorId, PhysRect};

/// One output: its logical rect in the compositor's space and the scale it renders at.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputLayout {
    pub name: String,
    pub description: String,
    pub logical: PhysRect,
    pub scale: f32,
}

/// The largest usable output scale, or 1.0 when no output reports one.
pub fn max_scale(outputs: &[OutputLayout]) -> f32 {
    outputs.iter().map(|o| o.scale).filter(|s| s.is_finite() && *s > 0.0).reduce(f32::max).unwrap_or(1.0)
}

/// Maps a logical rect to physical pixels at `scale`. Each of x, y, width and height is rounded on
/// its own.
pub fn to_physical(r: PhysRect, scale: f32) -> PhysRect {
    let s = f64::from(scale);
    PhysRect {
        x: (f64::from(r.x) * s).round() as i32,
        y: (f64::from(r.y) * s).round() as i32,
        width: (f64::from(r.width) * s).round() as u32,
        height: (f64::from(r.height) * s).round() as u32,
    }
}

/// The scale an output renders at: its mode's long side over its logical long side. The mode is listed
/// unrotated, so the long sides are compared and a rotated output keeps its real factor. 1.0 when either
/// size is empty.
pub fn output_scale(mode: (u32, u32), logical: PhysRect) -> f32 {
    let (mode_long, logical_long) = (mode.0.max(mode.1), logical.width.max(logical.height));
    if mode_long == 0 || logical_long == 0 {
        return 1.0;
    }
    mode_long as f32 / logical_long as f32
}

/// The monitor an output is at `s_max`: its logical rect in pixels at that scale, its name (the
/// description when it has one), and primary when it sits at the logical origin.
pub fn monitor_of(output: &OutputLayout, s_max: f32) -> Monitor {
    Monitor {
        id: MonitorId(output.name.clone()),
        name: if output.description.is_empty() { output.name.clone() } else { output.description.clone() },
        rect: to_physical(output.logical, s_max),
        scale: s_max,
        primary: output.logical.x == 0 && output.logical.y == 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(scale: f32) -> OutputLayout {
        OutputLayout { name: String::new(), description: String::new(), logical: PhysRect::default(), scale }
    }

    #[test]
    fn to_physical_rounds_each_field() {
        let r = PhysRect { x: -3, y: 10, width: 7, height: 3 };
        // 1.25: -3.75 → -4, 12.5 → 13 (half away from zero), 8.75 → 9, 3.75 → 4.
        assert_eq!(to_physical(r, 1.25), PhysRect { x: -4, y: 13, width: 9, height: 4 });
        assert_eq!(to_physical(r, 1.0), r);
    }

    #[test]
    fn output_scale_is_the_mode_over_the_logical_size() {
        let logical = PhysRect { x: 1920, y: 0, width: 1920, height: 1080 };
        assert_eq!(output_scale((3840, 2160), logical), 2.0);
        assert_eq!(output_scale((1920, 1080), logical), 1.0);
        assert_eq!(output_scale((0, 0), logical), 1.0, "no mode");
    }

    #[test]
    fn a_rotated_output_keeps_its_scale() {
        // Portrait 1152x2048 logical; the mode is listed unrotated at 2560x1440, scale 1.25.
        let portrait = PhysRect { x: 0, y: 0, width: 1152, height: 2048 };
        assert_eq!(output_scale((2560, 1440), portrait), 1.25);
        assert_eq!(output_scale((1440, 2560), portrait), 1.25, "listed rotated");
    }

    #[test]
    fn monitor_of_takes_its_pixels_at_the_largest_scale() {
        let out = OutputLayout {
            name: "DP-1".into(),
            description: "Dell".into(),
            logical: PhysRect { x: 1920, y: 0, width: 1920, height: 1080 },
            scale: 1.0,
        };
        let m = monitor_of(&out, 2.0);
        assert_eq!(m.id, MonitorId("DP-1".into()));
        assert_eq!(m.name, "Dell");
        assert_eq!(m.rect, PhysRect { x: 3840, y: 0, width: 3840, height: 2160 });
        assert_eq!((m.scale, m.primary), (2.0, false));
    }

    #[test]
    fn max_scale_ignores_invalid_values() {
        assert_eq!(max_scale(&[output(1.0), output(2.0), output(1.5)]), 2.0);
        assert_eq!(max_scale(&[output(f32::NAN), output(0.0), output(-1.0)]), 1.0);
        assert_eq!(max_scale(&[output(1.25), output(f32::NAN)]), 1.25);
        assert_eq!(max_scale(&[]), 1.0);
    }
}
