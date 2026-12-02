//! The annotation editor's toolbar as data: which tools sit in which group, their names and
//! hints, and which style controls apply to the active tool.

use laqta_domain::color::Rgba;
use laqta_editor::{Command, Style, Tool};

/// A group of tools on the tool rail, separated from the next by a divider.
#[derive(Debug)]
pub struct ToolGroup {
    pub name: &'static str,
    pub tools: Vec<Tool>,
}

const GROUPS: [(&str, &[Tool]); 6] = [
    ("Select", &[Tool::Select]),
    ("Draw", &[Tool::Rectangle, Tool::Ellipse, Tool::Line, Tool::Arrow, Tool::Freehand]),
    ("Text", &[Tool::Text, Tool::SpeechBalloon, Tool::Step]),
    (
        "Hide and focus",
        &[Tool::Blur, Tool::Pixelate, Tool::Highlight, Tool::Magnify, Tool::Spotlight, Tool::SmartEraser, Tool::ObjectEraser],
    ),
    ("Insert", &[Tool::Image, Tool::Emoji, Tool::Cursor, Tool::Clone]),
    ("Canvas", &[Tool::Crop, Tool::CutOut]),
];

/// The rail's groups without the tools the user hid. Groups left empty are dropped. Select is
/// never hidden, so there is always a way back to it.
pub fn groups(hidden: &[String]) -> Vec<ToolGroup> {
    GROUPS
        .iter()
        .map(|(name, tools)| ToolGroup {
            name,
            tools: tools.iter().copied().filter(|t| *t == Tool::Select || !hidden.iter().any(|h| h == t.name())).collect(),
        })
        .filter(|g| !g.tools.is_empty())
        .collect()
}

/// Every tool the user can show or hide, in rail order.
pub fn hideable() -> impl Iterator<Item = Tool> {
    GROUPS.iter().flat_map(|(_, tools)| tools.iter().copied()).filter(|t| *t != Tool::Select)
}

/// The name a tool shows in tooltips and menus.
pub fn label(tool: Tool) -> &'static str {
    match tool {
        Tool::Freehand => "Pen",
        Tool::SmartEraser => "Eraser",
        Tool::Magnify => "Magnifier",
        t => t.name(),
    }
}

/// One line on how to use the tool, shown in the properties bar when it has no style controls.
pub fn hint(tool: Tool) -> &'static str {
    match tool {
        Tool::Select => "Click an annotation to select it. Drag to move, use the handles to resize.",
        Tool::Rectangle => "Drag to draw a rectangle. Hold Shift for a square.",
        Tool::Ellipse => "Drag to draw an ellipse. Hold Shift for a circle.",
        Tool::Line => "Drag to draw a line.",
        Tool::Arrow => "Drag from the tail to the point.",
        Tool::Freehand => "Drag to draw freehand.",
        Tool::Text => "Click to place text, then type.",
        Tool::SpeechBalloon => "Drag to draw a balloon, then type.",
        Tool::Step => "Click to place numbered steps: 1, 2, 3…",
        Tool::Image => "Click to place the picked image.",
        Tool::Clone => "Drag over an area to copy it, then place the copy.",
        Tool::Emoji => "Pick an emoji, then click to place it.",
        Tool::Cursor => "Click to place a mouse cursor.",
        Tool::Highlight => "Draw over text to highlight it, like a marker.",
        Tool::SmartEraser => "Drag to paint over with the color around the area.",
        Tool::ObjectEraser => "Drag a box around an object to remove it and fill in the background.",
        Tool::Blur => "Drag over an area to blur it.",
        Tool::Pixelate => "Drag over an area to pixelate it.",
        Tool::Magnify => "Drag over an area to magnify it.",
        Tool::Spotlight => "Drag over the area to keep lit; the rest is dimmed.",
        Tool::Crop => "Drag the area to keep, then press Enter.",
        Tool::CutOut => "Drag a band to cut out of the image, then press Enter.",
    }
}

/// The single-key shortcut that picks a tool, if it has one. The engine owns the key map
/// (`Tool::shortcut`), so the tooltip and the engine cannot disagree. The view handles these
/// keys only when no text is being edited.
pub fn shortcut(tool: Tool) -> Option<char> {
    tool.shortcut()
}

/// The tool a plain key press picks, if any.
pub fn tool_for_key(key: char) -> Option<Tool> {
    Tool::ALL.into_iter().find(|t| shortcut(*t) == Some(key))
}

/// Which style controls the properties bar shows for a tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StyleControls {
    pub color: bool,
    pub stroke: bool,
    pub fill: bool,
    pub shadow: bool,
    pub font: bool,
}

pub fn style_controls(tool: Tool) -> StyleControls {
    let all = StyleControls { color: true, stroke: true, fill: true, shadow: true, font: true };
    match tool {
        Tool::Select => all,
        Tool::Rectangle | Tool::Ellipse => StyleControls { font: false, ..all },
        Tool::Line | Tool::Arrow | Tool::Freehand => StyleControls { fill: false, font: false, ..all },
        Tool::Text => StyleControls { stroke: false, fill: false, ..all },
        Tool::SpeechBalloon | Tool::Step => StyleControls { stroke: false, ..all },
        // The marker's colour and width.
        Tool::Highlight => StyleControls { color: true, stroke: true, ..StyleControls::default() },
        _ => StyleControls::default(),
    }
}

/// The amount a tool's marks are drawn with, its neighbours one step down and up, and what it is called.
#[derive(Debug)]
pub struct Amount {
    pub label: &'static str,
    pub tooltip: &'static str,
    pub value: String,
    pub less: Style,
    pub more: Style,
}

/// The amount the properties bar steps for `tool`, when its style has one. Only tools with room for it in the bar.
pub fn amount(tool: Tool, style: &Style) -> Option<Amount> {
    let stepped = |label, tooltip, value: String, set: &dyn Fn(&mut Style, f32)| {
        let with = |by: f32| {
            let mut s = style.clone();
            set(&mut s, by);
            s
        };
        Some(Amount { label, tooltip, value, less: with(-1.0), more: with(1.0) })
    };
    let count = |now: u32, by: f32, step: i32, (least, most): (i32, i32)| (now as i32 + by as i32 * step).clamp(least, most) as u32;
    match tool {
        Tool::Blur => stepped("Strength", "Blur strength", style.blur_radius.to_string(), &|s, by| {
            s.blur_radius = count(s.blur_radius, by, 3, (3, 60));
        }),
        Tool::Pixelate => stepped("Blocks", "Block size", format!("{} px", style.pixel_size), &|s, by| {
            s.pixel_size = count(s.pixel_size, by, 2, (4, 60));
        }),
        Tool::Magnify => stepped("Zoom", "How many times larger", format!("{}×", style.magnify_zoom), &|s, by| {
            s.magnify_zoom = (s.magnify_zoom + by * 0.5).clamp(1.5, 8.0);
        }),
        Tool::Spotlight => {
            let percent = |dim: u8| (f32::from(dim) / 12.75).round() * 5.0;
            stepped("Dim", "How dark the rest is", format!("{}%", percent(style.spotlight_dim)), &|s, by| {
                s.spotlight_dim = ((percent(s.spotlight_dim) + by * 5.0).clamp(10.0, 100.0) * 2.55).round() as u8;
            })
        }
        _ => None,
    }
}

/// The size typed for a picture of `now`: `800 × 600`, `800` (the height follows), `× 600` or `50%`.
pub fn typed_size(text: &str, now: (u32, u32)) -> Option<(u32, u32)> {
    const MOST: f64 = 16_384.0;
    let (w, h) = (f64::from(now.0), f64::from(now.1));
    let number = |text: &str| text.trim().parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0);
    let text = text.trim().to_lowercase().replace(['×', '*', ','], "x");
    let size = if let Some(percent) = text.strip_suffix('%') {
        let share = number(percent)? / 100.0;
        (w * share, h * share)
    } else {
        match text.split_once('x') {
            None => {
                let width = number(&text)?;
                (width, h * width / w)
            }
            Some((width, height)) if width.trim().is_empty() => {
                let height = number(height)?;
                (w * height / h, height)
            }
            Some((width, height)) => (number(width)?, number(height)?),
        }
    };
    let (w, h) = (size.0.round().max(1.0), size.1.round().max(1.0));
    (w <= MOST && h <= MOST).then_some((w as u32, h as u32))
}

/// Gives the canvas the size `to` with the picture in its middle and nothing around it.
pub fn canvas_resize(now: (u32, u32), to: (u32, u32)) -> Command {
    let (dx, dy) = (to.0 as i32 - now.0 as i32, to.1 as i32 - now.1 as i32);
    let (left, top) = (dx.div_euclid(2), dy.div_euclid(2));
    Command::ResizeCanvas { left, top, right: dx - left, bottom: dy - top, color: Rgba::TRANSPARENT }
}

/// Whether Undo can run; the reason it can't, for its disabled button.
pub fn undo_reason(can: bool) -> Result<(), &'static str> {
    if can { Ok(()) } else { Err("Nothing to undo") }
}

/// The view's zoom limits (10% to 800%), shared by the image and photo editors.
pub const MIN_ZOOM: f32 = 0.1;
pub const MAX_ZOOM: f32 = 8.0;
/// A zoom stored as a factor of the fit comes back a rounding error off its limit.
const ZOOM_SLACK: f32 = 1e-3;

/// Whether the view can zoom in from `z`; the reason it can't, for its disabled button.
pub fn zoom_in_reason(z: f32) -> Result<(), &'static str> {
    if z < MAX_ZOOM - ZOOM_SLACK { Ok(()) } else { Err("Already at the largest zoom") }
}

/// Whether the view can zoom out from `z` to `least`; the reason it can't, for its disabled button.
pub fn zoom_out_reason(z: f32, least: f32) -> Result<(), &'static str> {
    if z > least + ZOOM_SLACK { Ok(()) } else { Err("Already at the smallest zoom") }
}

/// Whether Redo can run; the reason it can't, for its disabled button.
pub fn redo_reason(can: bool) -> Result<(), &'static str> {
    if can { Ok(()) } else { Err("Nothing to redo") }
}

#[cfg(test)]
mod tests {
    use laqta_domain::{Bitmap, PixelFormat};
    use laqta_editor::{Command, Editor, EditorInput, EditorKey, Fonts, Mods};

    use super::*;

    /// A zoom that reached a limit through `fit * (limit / fit)` greys its button out.
    #[test]
    fn a_zoom_at_its_limit_cannot_go_further() {
        for i in 1..=400 {
            let fit = i as f32 / 397.0;
            assert!(zoom_in_reason(fit * (MAX_ZOOM / fit)).is_err(), "fit {fit}");
            let least = fit.clamp(0.05, MIN_ZOOM);
            assert!(zoom_out_reason(fit * (least / fit), least).is_err(), "fit {fit}");
        }
        assert!(zoom_in_reason(7.9).is_ok() && zoom_out_reason(0.2, 0.1).is_ok());
    }

    #[test]
    fn every_tool_is_on_the_rail_once() {
        let on_rail: Vec<Tool> = groups(&[]).into_iter().flat_map(|g| g.tools).collect();
        assert_eq!(on_rail.len(), Tool::ALL.len());
        for t in Tool::ALL {
            assert_eq!(on_rail.iter().filter(|x| **x == t).count(), 1, "{t:?}");
        }
    }

    #[test]
    fn an_amount_steps_within_its_range() {
        for tool in Tool::ALL {
            let mut style = Style::default();
            let Some(start) = amount(tool, &style) else { continue };
            assert_ne!(start.more, style, "{tool:?}");
            for _ in 0..100 {
                style = amount(tool, &style).expect("an amount").more;
            }
            assert_eq!(amount(tool, &style).expect("an amount").more, style, "{tool:?} stops at the most");
            for _ in 0..100 {
                style = amount(tool, &style).expect("an amount").less;
            }
            assert_eq!(amount(tool, &style).expect("an amount").less, style, "{tool:?} stops at the least");
        }
        let spot = amount(Tool::Spotlight, &Style::default()).expect("an amount");
        assert_eq!((spot.value.as_str(), amount(Tool::Spotlight, &spot.more).expect("an amount").value.as_str()), ("55%", "60%"));
    }

    #[test]
    fn a_size_is_read_as_it_is_typed() {
        let now = (400, 300);
        for (text, size) in [
            ("800 × 600", (800, 600)),
            ("800x100", (800, 100)),
            ("200", (200, 150)),
            ("x 600", (800, 600)),
            (" 50% ", (200, 150)),
            ("0.01%", (1, 1)),
        ] {
            assert_eq!(typed_size(text, now), Some(size), "{text}");
        }
        for text in ["", "x", "0", "-5", "big", "800 x", "99999", "1e9%"] {
            assert_eq!(typed_size(text, now), None, "{text}");
        }
    }

    #[test]
    fn hiding_drops_tools_and_empty_groups_but_never_select() {
        let hidden = vec!["Crop".to_string(), "Cut out".to_string(), "Select".to_string()];
        let g = groups(&hidden);
        assert!(g.iter().all(|g| g.name != "Canvas"));
        assert_eq!(g[0].tools, vec![Tool::Select]);
        assert!(hideable().all(|t| t != Tool::Select));
    }

    #[test]
    fn shortcuts_are_unique_and_round_trip() {
        for t in Tool::ALL {
            if let Some(k) = shortcut(t) {
                assert_eq!(tool_for_key(k), Some(t));
            }
        }
        assert_eq!(tool_for_key('z'), None);
    }

    #[test]
    fn shortcuts_agree_with_the_engine_key_map() {
        let engine_pick = |c: char| {
            let bitmap = Bitmap::new(8, 8, PixelFormat::Rgba8, vec![0u8; 8 * 8 * 4].into()).unwrap_or_else(|e| panic!("bitmap: {e}"));
            let mut editor = Editor::new(bitmap, Fonts::empty());
            // No key maps to the Object eraser, so a tool change is the engine's answer.
            editor.execute(Command::SetTool(Tool::ObjectEraser));
            let out = editor.handle(EditorInput::Key { key: EditorKey::Char(c), mods: Mods::default() });
            (out.chrome.tool != Tool::ObjectEraser).then_some(out.chrome.tool)
        };
        for c in ('a'..='z').chain('0'..='9') {
            let engine = engine_pick(c);
            if c.is_ascii_digit() {
                // Digits are engine-only aliases; the rail shows letters.
                assert_eq!(engine, Tool::from_key(c), "key {c}");
            } else {
                assert_eq!(tool_for_key(c), engine, "key {c}");
            }
        }
        for t in Tool::ALL {
            assert_eq!(shortcut(t).and_then(engine_pick), shortcut(t).map(|_| t), "{t:?}");
        }
    }

    #[test]
    fn the_clashing_letters_pick_what_the_engine_picks() {
        assert_eq!(tool_for_key('b'), Some(Tool::Blur));
        assert_eq!(tool_for_key('p'), Some(Tool::Pixelate));
        assert_eq!(tool_for_key('s'), Some(Tool::SpeechBalloon));
        assert_eq!(shortcut(Tool::ObjectEraser), None);
    }

    #[test]
    fn undo_and_redo_say_why_they_are_off() {
        assert_eq!(undo_reason(true), Ok(()));
        assert_eq!(undo_reason(false), Err("Nothing to undo"));
        assert_eq!(redo_reason(true), Ok(()));
        assert_eq!(redo_reason(false), Err("Nothing to redo"));
    }

    #[test]
    fn blur_has_no_style_controls() {
        assert_eq!(style_controls(Tool::Blur), StyleControls::default());
        assert!(style_controls(Tool::Arrow).stroke && !style_controls(Tool::Arrow).fill);
    }
}
