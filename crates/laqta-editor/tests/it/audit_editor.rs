#![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::unwrap_used)]

//! Editor tests checked against ShareX.ImageEditor. `audit_bug_*` tests assert ShareX's behaviour where
//! Laqta diverges; `audit_ok_*` tests are independent pixel checks (not self-snapshots).

use crate::support;

use laqta_domain::Bitmap;
use laqta_domain::geometry::PhysRect;
use laqta_editor::{AnnotationKind, Command, EditorInput, EditorKey, Mods, Tool};
use support::*;

fn px(b: &Bitmap, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * b.width() + x) * 4) as usize;
    b.pixels()[i..i + 4].try_into().unwrap()
}

fn steps(e: &laqta_editor::Editor) -> Vec<i32> {
    e.annotations()
        .iter()
        .filter_map(|a| match a.kind {
            AnnotationKind::Step { number, .. } => Some(number),
            _ => None,
        })
        .collect()
}

/// ShareX SmartEraserAnnotation: "the color sampled when drawing started". Laqta samples the
/// top-left of the normalised rect, which is the start point only for a down-right drag.
#[test]
fn audit_bug_smart_eraser_samples_drag_start() {
    in_pool(|| {
        let base = base();
        let mut e = editor();
        e.execute(Command::SetTool(Tool::SmartEraser));
        drag(&mut e, (40.0, 30.0), (10.0, 8.0), Mods::default());
        let AnnotationKind::SmartEraser { color, .. } = e.annotations()[0].kind else { panic!() };
        let start = px(&base, 40, 30);
        assert_eq!([color.r, color.g, color.b, color.a], start, "eraser colour should come from the drag start (40,30)");
    });
}

/// ShareX EditorCore.RemoveAnnotation → HandleStepRenumbering: higher steps shift down by one.
#[test]
fn audit_bug_step_renumbers_after_delete() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Step));
        click(&mut e, (10.0, 10.0));
        click(&mut e, (30.0, 24.0));
        click(&mut e, (54.0, 38.0));
        assert_eq!(steps(&e), vec![1, 2, 3]);
        e.execute(Command::SetTool(Tool::Select));
        click(&mut e, (30.0, 24.0));
        e.execute(Command::Delete);
        assert_eq!(steps(&e), vec![1, 2], "ShareX renumbers 3 → 2 after deleting step 2");
    });
}

/// ShareX MainViewModel.RecalculateNumberCounter runs on every history change: the next step is
/// max(existing)+1. After undoing the only step, the next one is 1 again.
#[test]
fn audit_bug_step_counter_after_undo() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Step));
        click(&mut e, (10.0, 10.0));
        e.execute(Command::Undo);
        click(&mut e, (30.0, 24.0));
        assert_eq!(steps(&e), vec![1], "ShareX recalculates the counter from the remaining steps");
    });
}

/// ShareX keeps annotations editable through rotate/flip/resize/canvas/auto-crop/effects
/// (ApplyImageOperation with transformAnnotations). Laqta flattens them into the base.
#[test]
fn audit_bug_rotate_keeps_annotations_editable() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Rectangle));
        drag(&mut e, (5.0, 5.0), (25.0, 20.0), Mods::default());
        e.execute(Command::Rotate90 { clockwise: true });
        assert_eq!(e.annotations().len(), 1, "the rectangle should survive the rotate as an annotation");
    });
}

/// ShareX discards a text box that is left empty (EditorInputController OnCreationLostFocus).
#[test]
fn audit_bug_empty_text_box_is_kept() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Text));
        drag(&mut e, (4.0, 4.0), (60.0, 30.0), Mods::default());
        e.handle(EditorInput::Key { key: EditorKey::Escape, mods: Mods::default() });
        assert_eq!(e.annotations().len(), 0, "an empty text box should not stay as an invisible annotation");
    });
}

/// Drawn and then mirrored, a mark covers what its pixels mirrored would.
#[test]
fn flip_keeps_annotations_editable() {
    in_pool(|| {
        for horizontal in [true, false] {
            let mut e = editor();
            e.execute(Command::SetTool(Tool::Rectangle));
            drag(&mut e, (6.0, 8.0), (26.0, 20.0), Mods::default());
            let before = e.export();
            e.execute(Command::Flip { horizontal });
            assert_eq!(e.annotations().len(), 1, "the rectangle survives the flip");
            let (after, w, h) = (e.export(), before.width(), before.height());
            for (x, y) in [(6, 12), (16, 8), (26, 12), (16, 14), (40, 30)] {
                let (mx, my) = if horizontal { (w - 1 - x, y) } else { (x, h - 1 - y) };
                assert_eq!(px(&after, mx, my), px(&before, x, y), "{x},{y}");
            }
            e.execute(Command::Flip { horizontal });
            assert_eq!(e.export().pixels(), before.pixels(), "twice is as it was");
        }
    });
}

#[test]
fn a_style_chosen_before_typing_does_not_keep_the_empty_box() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Text));
        drag(&mut e, (4.0, 4.0), (60.0, 30.0), Mods::default());
        let mut style = e.chrome().style;
        style.border_size += 3.0;
        e.execute(Command::SetStyle(style));
        e.handle(EditorInput::Key { key: EditorKey::Escape, mods: Mods::default() });
        assert_eq!(e.annotations().len(), 0);
        assert!(!e.can_undo() && !e.is_modified(), "it leaves no trace");
    });
}

#[test]
fn a_style_chosen_while_typing_undoes_on_its_own() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Text));
        drag(&mut e, (4.0, 4.0), (60.0, 30.0), Mods::default());
        e.handle(EditorInput::Text("hi".into()));
        let old = e.chrome().style;
        let mut style = old.clone();
        style.border_size += 3.0;
        e.execute(Command::SetStyle(style.clone()));
        e.handle(EditorInput::Text("!".into()));
        e.handle(EditorInput::Key { key: EditorKey::Escape, mods: Mods::default() });
        let state = |e: &laqta_editor::Editor| {
            let a = &e.annotations()[0];
            let AnnotationKind::Text { text, .. } = &a.kind else { panic!("a text box") };
            (text.clone(), a.style.border_size)
        };
        assert_eq!(state(&e), ("hi!".into(), style.border_size));
        for step in [("hi", style.border_size), ("hi", old.border_size), ("", old.border_size)] {
            e.execute(Command::Undo);
            assert_eq!(state(&e), (step.0.to_owned(), step.1));
        }
    });
}

#[test]
fn text_deleted_later_can_be_brought_back() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Text));
        drag(&mut e, (4.0, 4.0), (60.0, 30.0), Mods::default());
        e.handle(EditorInput::Text("a".into()));
        e.handle(EditorInput::Key { key: EditorKey::Escape, mods: Mods::default() });
        e.execute(Command::EditText);
        e.handle(EditorInput::Key { key: EditorKey::Backspace, mods: Mods::default() });
        e.handle(EditorInput::Key { key: EditorKey::Escape, mods: Mods::default() });
        e.execute(Command::Undo);
        match &e.annotations()[0].kind {
            AnnotationKind::Text { text, .. } => assert_eq!(text, "a", "the deleted letter is back"),
            other => panic!("{other:?}"),
        }
    });
}

// ---------------------------------------------------------------- independent pixel checks

#[test]
fn audit_ok_rectangle_border_at_known_pixels() {
    in_pool(|| {
        let base = base();
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Rectangle));
        drag(&mut e, (10.0, 10.0), (40.0, 30.0), Mods::default());
        let out = e.export();
        // Default border: #ef4444, 4 px, centred on the edge (8..12 on the left edge).
        assert_eq!(px(&out, 10, 20), [0xef, 0x44, 0x44, 255]);
        assert_eq!(px(&out, 25, 20), px(&base, 25, 20), "interior untouched (no fill)");
        assert_eq!(px(&out, 2, 2), px(&base, 2, 2), "outside untouched");
    });
}

#[test]
fn audit_ok_blur_and_pixelate_stay_inside_their_rect() {
    in_pool(|| {
        let base = base();
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Blur));
        drag(&mut e, (4.0, 4.0), (30.0, 30.0), Mods::default());
        let out = e.export();
        assert_ne!(px(&out, 16, 12), px(&base, 16, 12), "a block corner inside the blur changes");
        assert_eq!(px(&out, 50, 40), px(&base, 50, 40), "outside the blur is unchanged");

        let mut e = editor();
        e.execute(Command::SetTool(Tool::Pixelate));
        drag(&mut e, (0.0, 0.0), (20.0, 20.0), Mods::default());
        let out = e.export();
        assert_ne!(px(&base, 0, 0), px(&base, 9, 9));
        assert_eq!(px(&out, 0, 0), px(&out, 9, 9), "one 10 px cell is uniform");
    });
}

#[test]
fn audit_ok_crop_and_rotate_map_pixels() {
    in_pool(|| {
        let base = base();
        let mut e = editor();
        e.execute(Command::Crop(PhysRect { x: 8, y: 6, width: 32, height: 24 }));
        assert_eq!(px(&e.export(), 0, 0), px(&base, 8, 6));
        assert_eq!(px(&e.export(), 31, 23), px(&base, 39, 29));

        let mut e = editor();
        e.execute(Command::Rotate90 { clockwise: true });
        let out = e.export();
        assert_eq!((out.width(), out.height()), (48, 64));
        // Clockwise: (x, y) → (h - 1 - y, x).
        assert_eq!(px(&out, 47, 0), px(&base, 0, 0));
        assert_eq!(px(&out, 47 - 5, 7), px(&base, 7, 5));
    });
}

/// A save while a text box is open saves what is typed so far. Typing after it is unsaved, and undoing it
/// comes back to the saved image.
#[test]
fn text_typed_after_a_save_is_unsaved() {
    in_pool(|| {
        let mut e = editor();
        e.execute(Command::SetTool(Tool::Text));
        drag(&mut e, (4.0, 4.0), (60.0, 30.0), Mods::default());
        e.handle(EditorInput::Text("hi".into()));
        e.mark_saved();
        assert!(!e.is_modified());
        e.handle(EditorInput::Text("!".into()));
        assert!(e.is_modified(), "the typing after the save is not in the saved image");
        e.handle(EditorInput::Key { key: EditorKey::Escape, mods: Mods::default() });
        assert!(e.is_modified());
        e.execute(Command::Undo);
        assert!(!e.is_modified(), "back at the saved text");
    });
}

/// Moving the frame changes the picture, so a saved image that is reframed has something to save.
#[test]
fn a_reframed_image_is_unsaved() {
    in_pool(|| {
        let mut e = editor();
        drag(&mut e, (5.0, 5.0), (30.0, 30.0), Mods::default());
        e.mark_saved();
        let image = e.export();
        e.execute(Command::Reframe { image, dx: 4.0, dy: 4.0 });
        assert!(e.is_modified());
        e.execute(Command::Undo);
        e.execute(Command::Redo);
        assert!(e.is_modified(), "no entry brings back the frame the image was saved with");
    });
}
