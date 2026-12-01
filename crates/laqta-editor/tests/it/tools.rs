#![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::unwrap_used)]

//! One input script per tool → export → snapshot.

use crate::support;

use laqta_domain::color::Rgba;
use laqta_domain::{Bitmap, PixelFormat};
use laqta_editor::{AnnotationKind, Command, Editor, EditorInput, EditorKey, Mods, PointerButton, RectF, Style, Tool};
use support::*;

fn run(tool: Tool, script: impl FnOnce(&mut Editor) + Send) -> Editor {
    in_pool(|| {
        let mut e = editor();
        let style = Style { border_size: 3.0, shadow: true, ..Style::default() };
        e.execute(Command::SetTool(tool));
        e.execute(Command::SetStyle(style));
        script(&mut e);
        e
    })
}

fn check(tool: Tool, name: &str, script: impl FnOnce(&mut Editor) + Send) {
    let e = run(tool, script);
    let out = in_pool(|| e.export());
    snapshot(&format!("tool_{name}"), &out);
}

#[test]
fn every_tool_is_listed() {
    assert_eq!(Tool::ALL.len(), 22);
}

#[test]
fn select_moves_an_annotation() {
    check(Tool::Rectangle, "select", |e| {
        drag(e, (5.0, 5.0), (25.0, 20.0), Mods::default());
        e.execute(Command::SetTool(Tool::Select));
        // From the interior (handles sit on the edges and would resize instead).
        drag(e, (15.0, 13.0), (35.0, 31.0), Mods::default());
        assert_eq!(e.annotations().len(), 1);
        let r = e.annotations()[0].kind.rect().unwrap();
        assert_eq!((r.x, r.y, r.w, r.h), (25.0, 23.0, 20.0, 15.0));
    });
}

#[test]
fn rectangle() {
    check(Tool::Rectangle, "rectangle", |e| drag(e, (6.0, 6.0), (40.0, 30.0), Mods::default()));
}

#[test]
fn rectangle_shift_is_square() {
    let e = run(Tool::Rectangle, |e| drag(e, (6.0, 6.0), (40.0, 20.0), Mods { shift: true, ..Mods::default() }));
    let r = e.annotations()[0].kind.rect().unwrap();
    assert_eq!(r.w, r.h);
}

#[test]
fn ellipse() {
    check(Tool::Ellipse, "ellipse", |e| drag(e, (6.0, 6.0), (50.0, 40.0), Mods::default()));
}

#[test]
fn line() {
    check(Tool::Line, "line", |e| drag(e, (4.0, 40.0), (60.0, 8.0), Mods::default()));
}

#[test]
fn arrow() {
    check(Tool::Arrow, "arrow", |e| drag(e, (4.0, 40.0), (58.0, 10.0), Mods::default()));
}

#[test]
fn highlight_is_a_marker_stroke() {
    check(Tool::Highlight, "highlight", |e| {
        e.handle(EditorInput::PointerDown { x: 6.0, y: 20.0, button: PointerButton::Left, mods: Mods::default() });
        for i in 1..18 {
            e.handle(EditorInput::PointerMove { x: 6.0 + i as f32 * 3.0, y: 20.0 + (i as f32 * 0.4).sin() * 6.0, mods: Mods::default() });
        }
        e.handle(EditorInput::PointerUp { x: 58.0, y: 22.0, button: PointerButton::Left, mods: Mods::default() });
        assert_eq!(e.annotations().len(), 1);
        assert!(matches!(e.annotations()[0].kind, AnnotationKind::Highlight { .. }));
    });
}

#[test]
fn shift_makes_a_straight_stroke() {
    let shift = Mods { shift: true, ..Mods::default() };
    let e = run(Tool::Highlight, |e| {
        e.handle(EditorInput::PointerDown { x: 6.0, y: 20.0, button: PointerButton::Left, mods: shift });
        for i in 1..10 {
            e.handle(EditorInput::PointerMove { x: 6.0 + i as f32 * 5.0, y: 20.0 + (i % 3) as f32, mods: shift });
        }
        e.handle(EditorInput::PointerUp { x: 56.0, y: 22.0, button: PointerButton::Left, mods: shift });
    });
    let AnnotationKind::Highlight { points } = &e.annotations()[0].kind else { panic!("a marker stroke") };
    assert_eq!(points.len(), 2, "one straight segment");
    assert_eq!(points[0].y, points[1].y, "snapped level");
}

#[test]
fn shift_mid_stroke_keeps_the_curve_drawn_before_it() {
    let shift = Mods { shift: true, ..Mods::default() };
    let e = run(Tool::Highlight, |e| {
        e.handle(EditorInput::PointerDown { x: 6.0, y: 20.0, button: PointerButton::Left, mods: Mods::default() });
        for i in 1..6 {
            e.handle(EditorInput::PointerMove { x: 6.0 + i as f32 * 4.0, y: 20.0 + (i % 2) as f32 * 5.0, mods: Mods::default() });
        }
        e.handle(EditorInput::PointerMove { x: 50.0, y: 31.0, mods: shift });
        e.handle(EditorInput::PointerUp { x: 56.0, y: 31.0, button: PointerButton::Left, mods: shift });
    });
    let AnnotationKind::Highlight { points } = &e.annotations()[0].kind else { panic!("a marker stroke") };
    assert_eq!(points.len(), 7, "the six points drawn, then one straight segment");
    assert_eq!(points[5].y, points[6].y, "the segment from where Shift went down is snapped level");
}

#[test]
fn freehand() {
    check(Tool::Freehand, "freehand", |e| {
        e.handle(EditorInput::PointerDown { x: 5.0, y: 5.0, button: PointerButton::Left, mods: Mods::default() });
        for i in 1..20 {
            let x = 5.0 + i as f32 * 3.0;
            e.handle(EditorInput::PointerMove { x, y: 20.0 + (i as f32 * 0.7).sin() * 15.0, mods: Mods::default() });
        }
        e.handle(EditorInput::PointerUp { x: 60.0, y: 20.0, button: PointerButton::Left, mods: Mods::default() });
        assert_eq!(e.annotations().len(), 1);
    });
}

#[test]
fn text_box_takes_typing() {
    check(Tool::Text, "text", |e| {
        drag(e, (4.0, 4.0), (60.0, 30.0), Mods::default());
        assert!(e.chrome().editing_text);
        assert!(e.chrome().caret.is_some());
        e.handle(EditorInput::Text("Hi".into()));
        e.handle(EditorInput::Key { key: EditorKey::Backspace, mods: Mods::default() });
        e.handle(EditorInput::Key { key: EditorKey::Escape, mods: Mods::default() });
        assert!(!e.chrome().editing_text);
        match &e.annotations()[0].kind {
            AnnotationKind::Text { text, .. } => assert_eq!(text, "H"),
            other => panic!("{other:?}"),
        }
    });
}

#[test]
fn pasted_text_keeps_its_lines() {
    let mut e = editor();
    e.execute(Command::SetTool(Tool::Text));
    drag(&mut e, (4.0, 4.0), (60.0, 30.0), Mods::default());
    e.handle(EditorInput::Text("a\tb\r\n\nc\n".into()));
    match &e.annotations()[0].kind {
        AnnotationKind::Text { text, .. } => assert_eq!(text, "ab\n\nc"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn speech_balloon() {
    check(Tool::SpeechBalloon, "speech_balloon", |e| {
        drag(e, (4.0, 4.0), (50.0, 24.0), Mods::default());
        e.handle(EditorInput::Text("Yo".into()));
        e.handle(EditorInput::Key { key: EditorKey::Escape, mods: Mods::default() });
    });
}

#[test]
fn step_numbers_increment() {
    let e = run(Tool::Step, |e| {
        click(e, (12.0, 12.0));
        click(e, (40.0, 30.0));
    });
    let numbers: Vec<i32> = e
        .annotations()
        .iter()
        .map(|a| match a.kind {
            AnnotationKind::Step { number, .. } => number,
            _ => 0,
        })
        .collect();
    assert_eq!(numbers, vec![1, 2]);
    snapshot("tool_step", &in_pool(|| e.export()));
}

#[test]
fn crop_and_cut_out_show_their_box_while_it_is_dragged() {
    let mut e = editor();
    let (w, h) = e.canvas_size();
    for (tool, to, expected) in [
        (Tool::Crop, (20.0, 12.0), RectF::new(10.0, 8.0, 10.0, 4.0)),
        (Tool::CutOut, (20.0, 12.0), RectF::new(10.0, 0.0, 10.0, h as f32)),
        (Tool::CutOut, (12.0, 20.0), RectF::new(0.0, 8.0, w as f32, 12.0)),
    ] {
        e.execute(Command::SetTool(tool));
        e.handle(EditorInput::PointerDown { x: 10.0, y: 8.0, button: PointerButton::Left, mods: Mods::default() });
        let out = e.handle(EditorInput::PointerMove { x: to.0, y: to.1, mods: Mods::default() });
        assert_eq!(out.chrome.pending, Some(expected), "{tool:?} while dragging");
        let out = e.handle(EditorInput::PointerUp { x: to.0, y: to.1, button: PointerButton::Left, mods: Mods::default() });
        assert_eq!(out.chrome.pending, Some(expected), "{tool:?} waiting for Enter");
    }
}

#[test]
fn image_emoji_cursor_place_the_tool_image() {
    for (tool, name) in [(Tool::Image, "image"), (Tool::Emoji, "emoji"), (Tool::Cursor, "cursor")] {
        check(tool, name, |e| {
            e.execute(Command::SetToolImage(small_image([20, 200, 60, 255])));
            click(e, (20.0, 20.0));
            assert_eq!(e.annotations().len(), 1);
        });
    }
}

#[test]
fn clone_stamp() {
    check(Tool::Clone, "clone", |e| drag(e, (2.0, 2.0), (18.0, 14.0), Mods::default()));
}

#[test]
fn effect_tools() {
    for (tool, name) in [
        (Tool::SmartEraser, "smart_eraser"),
        (Tool::Blur, "blur"),
        (Tool::Pixelate, "pixelate"),
        (Tool::Magnify, "magnify"),
        (Tool::Spotlight, "spotlight"),
    ] {
        check(tool, name, |e| drag(e, (10.0, 8.0), (44.0, 36.0), Mods::default()));
    }
}

#[test]
fn crop_applies_on_enter() {
    let e = run(Tool::Crop, |e| {
        drag(e, (8.0, 6.0), (40.0, 30.0), Mods::default());
        assert!(e.chrome().pending.is_some());
        e.handle(EditorInput::Key { key: EditorKey::Enter, mods: Mods::default() });
    });
    assert_eq!(e.canvas_size(), (32, 24));
    snapshot("tool_crop", &in_pool(|| e.export()));
}

#[test]
fn cut_out_removes_a_strip() {
    let e = run(Tool::CutOut, |e| {
        drag(e, (16.0, 4.0), (32.0, 8.0), Mods::default());
        e.handle(EditorInput::Key { key: EditorKey::Enter, mods: Mods::default() });
    });
    assert_eq!(e.canvas_size(), (48, 48));
    snapshot("tool_cut_out", &in_pool(|| e.export()));
}

fn px(b: &Bitmap, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * b.width() + x) * 4) as usize;
    b.pixels()[i..i + 4].try_into().unwrap()
}

/// Whether `p` is `want` to within `tol` in every channel.
fn near(p: [u8; 4], want: [u8; 4], tol: u8) -> bool {
    p.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= tol)
}

fn solid(w: u32, h: u32, color: [u8; 4]) -> Bitmap {
    let px: Vec<u8> = std::iter::repeat_n(color, (w * h) as usize).flatten().collect();
    Bitmap::new(w, h, PixelFormat::Rgba8, px.into()).unwrap()
}

#[test]
fn blur_over_an_image_reads_the_image() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::InsertImage { bitmap: solid(40, 40, [20, 200, 60, 255]), x: 10.0, y: 4.0 });
        e.execute(Command::Deselect);
        e.execute(Command::SetTool(Tool::Blur));
        e.execute(Command::SetStyle(Style { blur_radius: 2, ..Style::default() }));
        drag(&mut e, (16.0, 10.0), (40.0, 30.0), Mods::default());
        let out = e.export();
        assert!(near(px(&out, 28, 20), [20, 200, 60, 255], 2), "{:?}", px(&out, 28, 20));
    });
}

#[test]
fn pixelate_over_a_rectangle_reads_its_fill() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Rectangle));
        e.execute(Command::SetStyle(Style { fill_color: Rgba::rgb(200, 30, 30), border_size: 0.0, shadow: false, ..Style::default() }));
        drag(&mut e, (6.0, 6.0), (50.0, 40.0), Mods::default());
        e.execute(Command::Deselect);
        e.execute(Command::SetTool(Tool::Pixelate));
        drag(&mut e, (14.0, 12.0), (40.0, 34.0), Mods::default());
        let out = e.export();
        assert!(near(px(&out, 27, 23), [200, 30, 30, 255], 2), "{:?}", px(&out, 27, 23));
    });
}

/// A red rectangle R, a strong blur B1 over its right edge, and a light blur B2 that meets B1
/// but not R, so B2 reads R only through B1.
fn stacked(fill: Rgba) -> Editor {
    let mut e = editor();
    e.execute(Command::SetTool(Tool::Rectangle));
    e.execute(Command::SetStyle(Style { fill_color: fill, border_size: 0.0, shadow: false, ..Style::default() }));
    drag(&mut e, (4.0, 4.0), (24.0, 44.0), Mods::default());
    e.execute(Command::Deselect);
    e.execute(Command::SetTool(Tool::Blur));
    e.execute(Command::SetStyle(Style { blur_radius: 8, ..Style::default() }));
    drag(&mut e, (20.0, 10.0), (40.0, 38.0), Mods::default());
    e.execute(Command::Deselect);
    e.execute(Command::SetStyle(Style { blur_radius: 1, ..Style::default() }));
    drag(&mut e, (28.0, 14.0), (56.0, 34.0), Mods::default());
    e
}

#[test]
fn recolouring_a_mark_recomputes_the_effects_that_read_it() {
    in_pool(|| {
        let (red, blue) = (Rgba::rgb(200, 30, 30), Rgba::rgb(30, 30, 200));
        let mut e = stacked(red);
        let before = e.export();
        e.execute(Command::Deselect);
        e.execute(Command::SetTool(Tool::Select));
        click(&mut e, (14.0, 24.0));
        e.execute(Command::SetStyle(Style { fill_color: blue, border_size: 0.0, shadow: false, ..Style::default() }));
        let after = e.export();
        assert!(after.pixels() != before.pixels(), "recolouring the rectangle changes the render");
        assert!(px(&after, 29, 24) != px(&before, 29, 24), "the blur over the blur moves with the rectangle under the first one");
        let fresh = stacked(blue).export();
        assert!(after.pixels() == fresh.pixels(), "the cached effects match a fresh render");
    });
}

#[test]
fn an_effect_with_nothing_under_it_keeps_its_cache() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Rectangle));
        drag(&mut e, (2.0, 2.0), (12.0, 12.0), Mods::default());
        e.execute(Command::Deselect);
        e.execute(Command::SetTool(Tool::Pixelate));
        drag(&mut e, (30.0, 20.0), (50.0, 40.0), Mods::default());
        e.export();
        let misses = e.effect_cache_misses();
        assert_eq!(misses, 1);
        e.export();
        assert_eq!(e.effect_cache_misses(), misses);
    });
}
