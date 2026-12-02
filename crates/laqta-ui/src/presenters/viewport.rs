//! The zoom and pan of a picture shown in a room smaller or larger than it: the annotation editor's and the photo
//! editor's. A picture that fits is centred; a larger one is moved by the pan, as far as it goes.

/// The room the picture is shown in, in window pixels, and the picture's size in its own pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    pub picture: (u32, u32),
}

impl Frame {
    fn picture(&self) -> (f32, f32) {
        (self.picture.0.max(1) as f32, self.picture.1.max(1) as f32)
    }
}

/// How far the view zooms: `smallest` and `most` bound every zoom, and `least` is how far out the user may zoom a
/// picture that already fits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub smallest: f32,
    pub least: f32,
    pub most: f32,
}

/// The user's zoom (times the zoom that fits) and how far the view is moved over a picture larger than its room.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub zoom: f32,
    pub pan: (f32, f32),
}

impl Default for Viewport {
    fn default() -> Self {
        Viewport { zoom: 1.0, pan: (0.0, 0.0) }
    }
}

impl Viewport {
    /// The zoom that shows the whole picture, at most its own size and at least the smallest zoom.
    pub fn fit(frame: Frame, limits: Limits) -> f32 {
        let (w, h) = frame.picture();
        (frame.width.max(1.0) / w).min(frame.height.max(1.0) / h).clamp(limits.smallest, 1.0)
    }

    /// The smallest zoom: the view's limit, or what shows the whole of a larger picture.
    pub fn least(frame: Frame, limits: Limits) -> f32 {
        Self::fit(frame, limits).clamp(limits.smallest, limits.least)
    }

    /// Where the picture starts in the window, and the zoom.
    pub fn layout(&self, frame: Frame, limits: Limits) -> (f32, f32, f32) {
        let (w, h) = frame.picture();
        let z = (Self::fit(frame, limits) * self.zoom).clamp(limits.smallest, limits.most);
        // Centred while there is room, else moved by the pan.
        let origin = |room: f32, size: f32, pan: f32| {
            let free = room - size;
            if free > 0.0 { free / 2.0 } else { -pan.clamp(0.0, -free) }
        };
        (frame.left + origin(frame.width.max(1.0), w * z, self.pan.0), frame.top + origin(frame.height.max(1.0), h * z, self.pan.1), z)
    }

    /// A window position in the picture's pixels.
    pub fn to_image(&self, at: (f32, f32), frame: Frame, limits: Limits) -> (f32, f32) {
        let (ox, oy, z) = self.layout(frame, limits);
        ((at.0 - ox) / z, (at.1 - oy) / z)
    }

    /// Zooms to `z`, keeping what is at `at` (the room's middle when `None`) in its place.
    pub fn zoom_to(&mut self, z: f32, at: Option<(f32, f32)>, frame: Frame, limits: Limits) {
        let (x, y) = at.unwrap_or((frame.left + frame.width / 2.0, frame.top + frame.height / 2.0));
        let (ox, oy, old) = self.layout(frame, limits);
        self.zoom = z.clamp(Self::least(frame, limits), limits.most) / Self::fit(frame, limits);
        let z = self.layout(frame, limits).2;
        self.pan = (frame.left + (x - ox) / old * z - x, frame.top + (y - oy) / old * z - y);
        self.keep_pan(frame, limits);
    }

    /// Moves the view by `by`, as far as the picture goes.
    pub fn scroll(&mut self, by: (f32, f32), frame: Frame, limits: Limits) {
        // The window or the picture may have changed size since.
        self.keep_pan(frame, limits);
        self.pan = (self.pan.0 - by.0, self.pan.1 - by.1);
        self.keep_pan(frame, limits);
    }

    /// Keeps the pan where `layout` shows it, so going back starts at once.
    fn keep_pan(&mut self, frame: Frame, limits: Limits) {
        let (ox, oy, _) = self.layout(frame, limits);
        self.pan = ((frame.left - ox).max(0.0), (frame.top - oy).max(0.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits { smallest: 0.05, least: 0.25, most: 8.0 };

    fn frame(picture: (u32, u32)) -> Frame {
        Frame { left: 10.0, top: 20.0, width: 400.0, height: 300.0, picture }
    }

    #[test]
    fn a_small_picture_is_centred_at_its_own_size_and_a_large_one_fits() {
        let view = Viewport::default();
        assert_eq!(view.layout(frame((200, 100)), LIMITS), (110.0, 120.0, 1.0));
        assert_eq!(view.layout(frame((800, 300)), LIMITS), (10.0, 95.0, 0.5));
    }

    #[test]
    fn a_zoom_keeps_the_point_under_the_pointer_in_place() {
        let mut view = Viewport::default();
        let f = frame((400, 300));
        let at = (110.0, 120.0);
        let before = view.to_image(at, f, LIMITS);
        view.zoom_to(4.0, Some(at), f, LIMITS);
        assert_eq!(view.layout(f, LIMITS).2, 4.0);
        let after = view.to_image(at, f, LIMITS);
        assert!((before.0 - after.0).abs() < 1e-3 && (before.1 - after.1).abs() < 1e-3, "{before:?} {after:?}");
    }

    #[test]
    fn the_pan_stops_at_the_edge_of_the_picture() {
        let mut view = Viewport::default();
        let f = frame((400, 300));
        view.zoom_to(2.0, None, f, LIMITS);
        view.scroll((-10_000.0, -10_000.0), f, LIMITS);
        assert_eq!(view.pan, (400.0, 300.0), "as far as the picture's far edge");
        view.scroll((10_000.0, 10_000.0), f, LIMITS);
        assert_eq!(view.pan, (0.0, 0.0));
    }

    #[test]
    fn the_zoom_stays_in_its_limits() {
        let mut view = Viewport::default();
        let f = frame((400, 300));
        view.zoom_to(100.0, None, f, LIMITS);
        assert_eq!(view.layout(f, LIMITS).2, LIMITS.most);
        view.zoom_to(0.0, None, f, LIMITS);
        assert_eq!(view.layout(f, LIMITS).2, LIMITS.least);
    }

    /// A picture too large to fit even at the smallest zoom: zoomed all the way out, it is at the fit.
    #[test]
    fn a_huge_picture_zoomed_out_is_at_the_fit() {
        let mut view = Viewport::default();
        let f = frame((100_000, 100_000));
        view.zoom_to(0.0, None, f, LIMITS);
        assert_eq!(view.zoom, 1.0);
    }
}
