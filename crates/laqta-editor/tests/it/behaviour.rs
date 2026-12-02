#![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::unwrap_used)]

//! Undo, export, canvas operations, ordering, the effect cache and the snapshot cap.

use crate::support;

use laqta_domain::color::Rgba;
use laqta_domain::geometry::PhysRect;
use laqta_editor::{Command, Editor, EditorInput, EditorKey, EditorRequest, Fonts, Mods, PointerButton, Style, Tool};
use support::*;

fn pixels(b: &laqta_domain::Bitmap) -> Vec<u8> {
    b.pixels().to_vec()
}

#[test]
fn undo_redo_round_trips() {
    in_pool(|| {
        let mut e = editor();
        let empty = pixels(&e.export());
        drag(&mut e, (5.0, 5.0), (30.0, 30.0), Mods::default());
        let one = pixels(&e.export());
        assert_ne!(empty, one);
        e.execute(Command::Undo);
        assert_eq!(pixels(&e.export()), empty);
        assert!(e.can_redo());
        e.execute(Command::Redo);
        assert_eq!(pixels(&e.export()), one);
        assert!(e.is_modified());
    });
}

/// Undoing back to the saved image leaves nothing to save; a new edit after that does.
#[test]
fn undo_back_to_the_saved_image_is_unmodified() {
    in_pool(|| {
        let mut e = editor();
        drag(&mut e, (5.0, 5.0), (30.0, 30.0), Mods::default());
        e.execute(Command::Undo);
        assert!(!e.is_modified());
        e.execute(Command::Redo);
        assert!(e.is_modified());
        e.mark_saved();
        e.execute(Command::Undo);
        assert!(e.is_modified(), "the saved image has the mark");
        e.execute(Command::Redo);
        assert!(!e.is_modified());
        e.execute(Command::Undo);
        drag(&mut e, (8.0, 8.0), (20.0, 20.0), Mods::default());
        assert!(e.is_modified(), "as many edits as the saved image, but not the same");
        e.execute(Command::Undo);
        assert!(e.is_modified());
    });
}

/// A bent arrow is picked on its curve, not on the straight line between its ends.
#[test]
fn a_bent_arrow_is_picked_on_its_curve() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Arrow));
        drag(&mut e, (4.0, 10.0), (60.0, 10.0), Mods::default());
        drag(&mut e, (32.0, 10.0), (32.0, 46.0), Mods::default());
        assert!(e.annotation_at(32.0, 28.0), "halfway to the control point");
        assert!(!e.annotation_at(32.0, 10.0));
    });
}

/// The clone of an area at the right edge is put on its left, not off the canvas.
#[test]
fn a_clone_at_the_edge_stays_on_the_canvas() {
    in_pool(|| {
        let mut e = editor();
        let (w, _) = e.canvas_size();
        let w = w as f32;
        e.execute(Command::SetTool(Tool::Clone));
        drag(&mut e, (w - 12.0, 5.0), (w - 2.0, 15.0), Mods::default());
        match &e.annotations()[0].kind {
            laqta_editor::AnnotationKind::CloneStamp { dst, .. } => assert_eq!((dst.x, dst.y), (w - 32.0, 5.0)),
            other => panic!("{other:?}"),
        }
    });
}

/// A text mark is typed in again, and one undo brings the first text back.
#[test]
fn a_picked_text_is_typed_in_again() {
    let text = |e: &Editor| match &e.annotations()[0].kind {
        laqta_editor::AnnotationKind::Text { text, .. } => text.clone(),
        other => panic!("{other:?}"),
    };
    let escape = || EditorInput::Key { key: EditorKey::Escape, mods: Mods::default() };
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Text));
        drag(&mut e, (4.0, 4.0), (50.0, 30.0), Mods::default());
        e.handle(EditorInput::Text("helo".into()));
        e.handle(escape());
        e.execute(Command::SetTool(Tool::Select));
        e.execute(Command::Deselect);
        e.execute(Command::EditText);
        assert!(!e.chrome().editing_text, "nothing is picked");
        drag(&mut e, (20.0, 20.0), (20.0, 20.0), Mods::default());
        e.execute(Command::EditText);
        assert!(e.chrome().editing_text);
        e.handle(EditorInput::Key { key: EditorKey::Backspace, mods: Mods::default() });
        e.handle(EditorInput::Text("lo".into()));
        e.handle(escape());
        assert_eq!(text(&e), "hello");
        e.execute(Command::Undo);
        assert_eq!(text(&e), "helo");
    });
}

#[test]
fn export_matches_view() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Blur));
        drag(&mut e, (4.0, 4.0), (30.0, 30.0), Mods::default());
        e.execute(Command::SetTool(Tool::Arrow));
        drag(&mut e, (2.0, 40.0), (60.0, 2.0), Mods::default());
        let (w, h) = e.canvas_size();
        let view = e.render(PhysRect { x: 0, y: 0, width: w, height: h });
        assert_eq!(pixels(&view), pixels(&e.export()));
        // A sub-view equals the same region of the export.
        let sub = e.render(PhysRect { x: 10, y: 6, width: 20, height: 12 });
        let full = e.export();
        for y in 0..12u32 {
            for x in 0..20u32 {
                let a = ((y * 20 + x) * 4) as usize;
                let b = (((y + 6) * w + x + 10) * 4) as usize;
                assert_eq!(sub.pixels()[a..a + 4], full.pixels()[b..b + 4]);
            }
        }
    });
}

#[test]
fn crop_and_undo_restore_the_document() {
    in_pool(|| {
        let mut e = editor();
        drag(&mut e, (5.0, 5.0), (20.0, 20.0), Mods::default());
        let before = pixels(&e.export());
        e.execute(Command::Crop(PhysRect { x: 10, y: 10, width: 20, height: 15 }));
        assert_eq!(e.canvas_size(), (20, 15));
        assert_eq!(e.annotations().len(), 0, "crop flattens");
        e.execute(Command::Undo);
        assert_eq!(e.canvas_size(), (64, 48));
        assert_eq!(e.annotations().len(), 1);
        assert_eq!(pixels(&e.export()), before);
    });
}

#[test]
fn canvas_operations() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::ResizeCanvas { left: 2, top: 3, right: 4, bottom: 5, color: Rgba::WHITE });
        assert_eq!(e.canvas_size(), (70, 56));
        e.execute(Command::Rotate90 { clockwise: true });
        assert_eq!(e.canvas_size(), (56, 70));
        e.execute(Command::Flip { horizontal: true });
        e.execute(Command::ResizeImage { width: 28, height: 35 });
        assert_eq!(e.canvas_size(), (28, 35));
        for _ in 0..4 {
            e.execute(Command::Undo);
        }
        assert_eq!(e.canvas_size(), (64, 48));
    });
}

#[test]
fn auto_crop_trims_the_added_margin() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::ResizeCanvas { left: 5, top: 5, right: 5, bottom: 5, color: Rgba::rgb(1, 2, 3) });
        e.execute(Command::AutoCrop);
        assert_eq!(e.canvas_size(), (64, 48));
    });
}

#[test]
fn nudge_order_delete_duplicate() {
    in_pool(|| {
        let mut e = editor();
        drag(&mut e, (5.0, 5.0), (20.0, 20.0), Mods::default());
        drag(&mut e, (30.0, 5.0), (50.0, 20.0), Mods::default());
        let first = e.annotations()[0].id;
        // The second is selected; Tab cycles to the first.
        e.handle(EditorInput::Key { key: EditorKey::Tab, mods: Mods::default() });
        assert_eq!(e.chrome().selection.map(|r| r.x), Some(5.0));
        e.handle(EditorInput::Key { key: EditorKey::Right, mods: Mods { shift: true, ..Mods::default() } });
        assert_eq!(e.annotations()[0].kind.rect().unwrap().x, 15.0);
        e.handle(EditorInput::Key { key: EditorKey::Home, mods: Mods::default() });
        assert_eq!(e.annotations().last().unwrap().id, first);
        e.execute(Command::Duplicate);
        assert_eq!(e.annotations().len(), 3);
        e.handle(EditorInput::Key { key: EditorKey::Delete, mods: Mods::default() });
        assert_eq!(e.annotations().len(), 2);
        e.handle(EditorInput::Key { key: EditorKey::Char('z'), mods: Mods { ctrl: true, ..Mods::default() } });
        assert_eq!(e.annotations().len(), 3);
    });
}

#[test]
fn effect_cache_hits_and_invalidates_on_move() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Pixelate));
        drag(&mut e, (4.0, 4.0), (30.0, 30.0), Mods::default());
        e.export();
        let after_first = e.effect_cache_misses();
        e.export();
        assert_eq!(e.effect_cache_misses(), after_first, "second render hits the cache");
        e.execute(Command::Nudge { dx: 3.0, dy: 0.0 });
        e.export();
        assert_eq!(e.effect_cache_misses(), after_first + 1, "moving invalidates");
    });
}

#[test]
fn snapshot_cap_drops_oldest() {
    in_pool(|| {
        let mut e = editor();
        let one = 64 * 48 * 4;
        e.set_snapshot_cap(one * 4 + 10);
        for _ in 0..4 {
            e.execute(Command::Flip { horizontal: true });
        }
        assert!(e.snapshot_bytes() <= one * 4 + 10);
        let mut undos = 0;
        while e.can_undo() {
            e.execute(Command::Undo);
            undos += 1;
        }
        assert_eq!(undos, 2, "only the two newest destructive entries fit");
    });
}

#[test]
fn keyboard_map() {
    in_pool(|| {
        let mut e = editor();
        for (c, tool) in
            [('v', Tool::Select), ('r', Tool::Rectangle), ('a', Tool::Arrow), ('b', Tool::Blur), ('c', Tool::Crop), ('9', Tool::Step)]
        {
            e.handle(EditorInput::Key { key: EditorKey::Char(c), mods: Mods::default() });
            assert_eq!(e.chrome().tool, tool);
        }
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        assert_eq!(e.handle(EditorInput::Key { key: EditorKey::Char('s'), mods: ctrl }).request, Some(EditorRequest::Save));
        let shift_ctrl = Mods { shift: true, ..ctrl };
        assert_eq!(e.handle(EditorInput::Key { key: EditorKey::Char('s'), mods: shift_ctrl }).request, Some(EditorRequest::SaveAs));
        assert_eq!(e.handle(EditorInput::Key { key: EditorKey::Enter, mods: Mods::default() }).request, Some(EditorRequest::Continue));
    });
}

#[test]
fn resize_handle_and_dirty_rects() {
    in_pool(|| {
        let mut e = editor();
        drag(&mut e, (10.0, 10.0), (20.0, 20.0), Mods::default());
        // Drag the SE handle of the selected rectangle.
        e.handle(EditorInput::PointerDown { x: 20.0, y: 20.0, button: PointerButton::Left, mods: Mods::default() });
        let out = e.handle(EditorInput::PointerMove { x: 30.0, y: 34.0, mods: Mods::default() });
        assert!(!out.dirty.is_empty(), "a live resize repaints");
        e.handle(EditorInput::PointerUp { x: 30.0, y: 34.0, button: PointerButton::Left, mods: Mods::default() });
        let r = e.annotations()[0].kind.rect().unwrap();
        assert_eq!((r.w, r.h), (20.0, 24.0));
        // Chrome-only changes don't repaint.
        let out = e.execute(Command::Deselect);
        assert!(out.dirty.is_empty());
    });
}

/// Shift keeps the proportions a mark had when the drag of its corner began.
#[test]
fn shift_keeps_the_proportions_of_a_resized_mark() {
    in_pool(|| {
        let mut e = editor();
        let shift = Mods { shift: true, ..Mods::default() };
        drag(&mut e, (10.0, 10.0), (30.0, 20.0), Mods::default());
        drag(&mut e, (30.0, 20.0), (50.0, 22.0), shift);
        let r = e.annotations()[0].kind.rect().unwrap();
        assert_eq!((r.x, r.y, r.w, r.h), (10.0, 10.0, 40.0, 20.0));
        // From the other side: the opposite corner stays.
        drag(&mut e, (10.0, 10.0), (30.0, 12.0), shift);
        let r = e.annotations()[0].kind.rect().unwrap();
        assert_eq!((r.right(), r.bottom(), r.w, r.h), (50.0, 30.0, 36.0, 18.0));
    });
}

#[test]
fn style_applies_to_the_selection() {
    in_pool(|| {
        let mut e = editor();
        drag(&mut e, (10.0, 10.0), (20.0, 20.0), Mods::default());
        let s = Style { border_color: Rgba::rgb(0, 0, 255), ..Style::default() };
        e.execute(Command::SetStyle(s));
        assert_eq!(e.annotations()[0].style.border_color, Rgba::rgb(0, 0, 255));
    });
}

/// Picking a mark shows its own style, and changing one thing changes nothing else about it.
#[test]
fn a_picked_mark_keeps_the_rest_of_its_style() {
    in_pool(|| {
        let mut e = editor();
        let red = Rgba::rgb(255, 0, 0);
        let blue = Rgba::rgb(0, 0, 255);
        e.execute(Command::SetStyle(Style { border_color: red, ..Style::default() }));
        drag(&mut e, (10.0, 10.0), (30.0, 30.0), Mods::default());
        e.execute(Command::Deselect);
        e.execute(Command::SetStyle(Style { border_color: blue, ..Style::default() }));
        e.execute(Command::SetTool(Tool::Select));
        drag(&mut e, (10.0, 20.0), (10.0, 20.0), Mods::default());
        let mut style = e.chrome().style;
        assert_eq!((style.border_color, e.chrome().style_tool), (red, Tool::Rectangle));
        style.border_size = 9.0;
        e.execute(Command::SetStyle(style));
        let mark = &e.annotations()[0].style;
        assert_eq!((mark.border_color, mark.border_size), (red, 9.0));
        e.execute(Command::Deselect);
        let next = e.chrome().style;
        assert_eq!((next.border_color, next.border_size), (blue, 4.0), "the next mark's style stays");
    });
}

/// Text starts in the colour in hand with no box, balloons in letters that show on white, and each keeps
/// its own style between uses.
#[test]
fn text_and_balloons_keep_styles_of_their_own() {
    in_pool(|| {
        let mut e = editor();
        let blue = Rgba::rgb(0, 0, 255);
        let green = Rgba::rgb(0, 255, 0);
        e.execute(Command::SetStyle(Style { border_color: blue, border_size: 6.0, ..Style::default() }));
        e.execute(Command::SetTool(Tool::Text));
        let mut text = e.chrome().style;
        assert_eq!((text.font.color, text.border_size), (blue, 0.0));
        text.font.color = green;
        e.execute(Command::SetStyle(text));
        e.execute(Command::SetTool(Tool::SpeechBalloon));
        assert_ne!(e.chrome().style.font.color, Rgba::WHITE, "a balloon is white inside");
        assert_eq!(e.chrome().style.border_size, 6.0, "and has the border of the shapes");
        e.execute(Command::SetTool(Tool::Rectangle));
        assert_eq!((e.chrome().style.border_color, e.chrome().style.border_size), (blue, 6.0));
        e.execute(Command::SetTool(Tool::Text));
        assert_eq!(e.chrome().style.font.color, green);
    });
}

#[test]
fn copy_paste_and_paste_image() {
    in_pool(|| {
        let mut e = editor();
        drag(&mut e, (10.0, 10.0), (20.0, 20.0), Mods::default());
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        e.handle(EditorInput::Key { key: EditorKey::Char('c'), mods: ctrl });
        e.handle(EditorInput::Key { key: EditorKey::Char('v'), mods: ctrl });
        assert_eq!(e.annotations().len(), 2);
        e.execute(Command::Paste(small_image([255, 0, 0, 255])));
        assert_eq!(e.annotations().len(), 3);
    });
}

#[test]
fn text_with_a_real_font_when_available() {
    let candidates = [
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
    ];
    let Some(path) = candidates.into_iter().find(|p| std::path::Path::new(p).exists()) else {
        eprintln!("skipped: no test font installed");
        return;
    };
    let data = std::fs::read(path).unwrap();
    let fonts = Fonts::new(std::sync::Arc::new(move || {
        let mut db = cosmic_text::fontdb::Database::new();
        db.load_font_data(data.clone());
        (db, "en-US".to_string())
    }));
    in_pool(|| {
        let mut e = Editor::new(base(), fonts);
        e.execute(Command::SetTool(Tool::Text));
        drag(&mut e, (2.0, 2.0), (62.0, 40.0), Mods::default());
        let empty = pixels(&e.export());
        e.handle(EditorInput::Text("Laqta".into()));
        assert_ne!(pixels(&e.export()), empty, "text drew pixels");
    });
}
