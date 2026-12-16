//! The Lens window's state (ADR 017): what each section shows as the `LensUpdate`s arrive, the actions an entity
//! offers, and the text "Copy all" puts on the clipboard. The window draws it; the rules live here.

use laqta_app::lens::{LensSection, LensUpdate};
use laqta_domain::color::Rgba;
use laqta_domain::geometry::PhysRect;
use laqta_domain::lens::{Entity, EntityKind, LensObject, Swatch};
use laqta_ports::{OcrResult, SimilarEntry};

/// One section's state.
#[derive(Clone, Debug, PartialEq)]
pub enum Slot<T> {
    /// Still working.
    Pending,
    Ready(T),
    /// Could not be made, and why.
    Failed(String),
    /// Not asked for (objects with identification off): the section is not drawn.
    Hidden,
}

impl<T> Slot<T> {
    pub fn is_pending(&self) -> bool {
        matches!(self, Slot::Pending)
    }
}

/// Everything the Lens window knows about its image so far.
#[derive(Clone, Debug, PartialEq)]
pub struct LensState {
    pub text: Slot<OcrResult>,
    pub entities: Vec<Entity>,
    pub codes: Slot<Vec<String>>,
    pub palette: Slot<Vec<Swatch>>,
    pub similar: Slot<Vec<SimilarEntry>>,
    pub objects: Slot<Vec<LensObject>>,
    pub finished: bool,
    /// The object whose box is selected on the image.
    pub selected: Option<usize>,
}

impl LensState {
    /// A fresh state. `objects_asked` is the "Identify objects" setting: with it off the section never shows.
    pub fn new(objects_asked: bool) -> Self {
        LensState {
            text: Slot::Pending,
            entities: Vec::new(),
            codes: Slot::Pending,
            palette: Slot::Pending,
            similar: Slot::Pending,
            objects: if objects_asked { Slot::Pending } else { Slot::Hidden },
            finished: false,
            selected: None,
        }
    }

    /// Takes in one update.
    pub fn apply(&mut self, update: LensUpdate) {
        match update {
            LensUpdate::Text(result) => self.text = Slot::Ready(result),
            LensUpdate::Entities(entities) => self.entities = entities,
            LensUpdate::Codes(codes) => self.codes = Slot::Ready(codes),
            LensUpdate::Palette(swatches) => self.palette = Slot::Ready(swatches),
            LensUpdate::Similar(entries) => self.similar = Slot::Ready(entries),
            LensUpdate::Objects(objects) => {
                self.selected = None;
                self.objects = Slot::Ready(objects);
            }
            LensUpdate::Failed(section, reason) => {
                let message = failure_text(section, &reason);
                match section {
                    LensSection::Text => self.text = Slot::Failed(message),
                    LensSection::Codes => self.codes = Slot::Failed(message),
                    LensSection::Palette => self.palette = Slot::Failed(message),
                    LensSection::Similar => self.similar = Slot::Failed(message),
                    LensSection::Objects => self.objects = Slot::Failed(message),
                }
            }
            LensUpdate::Finished => {
                self.finished = true;
                // The analyzer is asked only when it is set up: no answer by the end means it was not.
                if self.objects.is_pending() {
                    self.objects = Slot::Failed("Set up image analysis in Settings → AI features to identify objects.".into());
                }
                if self.text.is_pending() {
                    self.text = Slot::Failed("No answer.".into());
                }
                if self.codes.is_pending() {
                    self.codes = Slot::Failed("No answer.".into());
                }
                if self.palette.is_pending() {
                    self.palette = Slot::Failed("No answer.".into());
                }
                if self.similar.is_pending() {
                    self.similar = Slot::Failed("No answer.".into());
                }
            }
        }
    }

    /// Selects an object's box, or clears the selection when it is already selected.
    pub fn toggle_object(&mut self, index: usize) {
        let known = matches!(&self.objects, Slot::Ready(objects) if index < objects.len());
        self.selected = if !known || self.selected == Some(index) { None } else { Some(index) };
    }

    /// The selected object, when it has a box.
    pub fn selected_object(&self) -> Option<&LensObject> {
        match (&self.objects, self.selected) {
            (Slot::Ready(objects), Some(i)) => objects.get(i).filter(|o| o.bbox.is_some()),
            _ => None,
        }
    }

    /// The recognised text, empty while there is none.
    pub fn text(&self) -> String {
        match &self.text {
            Slot::Ready(result) => result.text(),
            _ => String::new(),
        }
    }

    /// How many of the sections asked for have answered, and how many were asked for: the
    /// progress line under the titlebar.
    pub fn progress(&self) -> (usize, usize) {
        let objects = !matches!(self.objects, Slot::Hidden);
        let waiting = [self.text.is_pending(), self.codes.is_pending(), self.palette.is_pending(), self.similar.is_pending()]
            .into_iter()
            .chain(objects.then(|| self.objects.is_pending()))
            .filter(|pending| *pending)
            .count();
        let asked = 4 + usize::from(objects);
        (asked - waiting, asked)
    }

    /// The footer's note.
    pub fn status(&self) -> &'static str {
        if self.finished { "Done" } else { "Looking at the image…" }
    }

    /// What "Copy all" copies: the text, then each finding under a heading. Empty when nothing was found.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        let text = self.text();
        if !text.trim().is_empty() {
            parts.push(text);
        }
        if !self.entities.is_empty() {
            let lines: Vec<String> = self.entities.iter().map(|e| format!("{}: {}", entity_label(e.kind), e.normalized)).collect();
            parts.push(lines.join("\n"));
        }
        if let Slot::Ready(codes) = &self.codes
            && !codes.is_empty()
        {
            parts.push(format!("Codes:\n{}", codes.join("\n")));
        }
        if let Slot::Ready(objects) = &self.objects
            && !objects.is_empty()
        {
            parts.push(format!("Objects: {}", objects.iter().map(|o| o.label.as_str()).collect::<Vec<_>>().join(", ")));
        }
        if let Slot::Ready(swatches) = &self.palette
            && !swatches.is_empty()
        {
            parts.push(format!("Colours: {}", swatches.iter().map(|s| hex(s.color)).collect::<Vec<_>>().join(" ")));
        }
        parts.join("\n\n")
    }
}

/// What a failed section says. History being off is a setting, not a fault.
fn failure_text(section: LensSection, reason: &str) -> String {
    if section == LensSection::Similar && reason.contains("history is turned off") {
        return "History is off, so there is nothing to compare with.".into();
    }
    let what = match section {
        LensSection::Text => "Couldn't read the text",
        LensSection::Codes => "Couldn't look for codes",
        LensSection::Palette => "Couldn't read the colours",
        LensSection::Similar => "Couldn't search the history",
        LensSection::Objects => "Couldn't identify objects",
    };
    crate::presenters::notice::failure_line(what, reason)
}

/// The name of an entity kind, as a chip shows it.
pub fn entity_label(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::Url => "Link",
        EntityKind::Email => "Email",
        EntityKind::Isbn => "ISBN",
        EntityKind::Date => "Date",
        EntityKind::Ipv4 => "IP address",
        EntityKind::Uuid => "UUID",
        EntityKind::HexColor => "Colour",
        EntityKind::FilePath => "Path",
        EntityKind::Phone => "Phone",
    }
}

/// What a click on an entity can do besides copying it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntityAction {
    /// Open this URL (a link, `mailto:` or `tel:`); the label says what it does.
    Open { label: &'static str, url: String },
    /// Search the web for it.
    Search,
}

/// The action an entity offers next to Copy.
pub fn entity_action(entity: &Entity) -> Option<EntityAction> {
    match entity.kind {
        EntityKind::Url => Some(EntityAction::Open { label: "Open", url: entity.normalized.clone() }),
        EntityKind::Email => Some(EntityAction::Open { label: "Write", url: format!("mailto:{}", entity.normalized) }),
        EntityKind::Phone => Some(EntityAction::Open { label: "Call", url: format!("tel:{}", entity.normalized) }),
        EntityKind::Isbn | EntityKind::Ipv4 => Some(EntityAction::Search),
        EntityKind::Date | EntityKind::Uuid | EntityKind::HexColor | EntityKind::FilePath => None,
    }
}

/// `#rrggbb`, lowercase.
/// The footer button that opens the deletion page of each copy left on the image host.
pub fn delete_copies_label(n: usize) -> String {
    if n == 1 { "Delete the uploaded copy".to_owned() } else { format!("Delete the {n} uploaded copies") }
}

/// The footer button that copies the link of each copy left on a host that gives no deletion link.
pub fn copy_links_label(n: usize) -> String {
    if n == 1 { "Copy the uploaded copy's link".to_owned() } else { format!("Copy the links of the {n} uploaded copies") }
}

/// Whether a decoded code is a web link the browser can open. A URL's scheme is case-insensitive.
pub fn is_web_link(code: &str) -> bool {
    ["http://", "https://"].iter().any(|scheme| code.get(..scheme.len()).is_some_and(|head| head.eq_ignore_ascii_case(scheme)))
}

pub fn hex(color: Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

/// "42%".
pub fn share(swatch: &Swatch) -> String {
    format!("{:.0}%", (swatch.share * 100.0).clamp(0.0, 100.0))
}

/// How alike a similar capture is, from its fingerprint distance.
pub fn likeness(distance: u32) -> &'static str {
    match distance {
        0..=2 => "Same picture",
        3..=6 => "Very close",
        _ => "Similar",
    }
}

/// An object's box in the pixels of a `width` × `height` image, at least one pixel each way. `None` without a box.
pub fn object_rect(object: &LensObject, width: u32, height: u32) -> Option<PhysRect> {
    let [x, y, w, h] = object.bbox?;
    if width == 0 || height == 0 {
        return None;
    }
    let (fw, fh) = (width as f32, height as f32);
    let px = (x * fw).floor().clamp(0.0, fw - 1.0);
    let py = (y * fh).floor().clamp(0.0, fh - 1.0);
    let pw = (w * fw).round().clamp(1.0, fw - px);
    let ph = (h * fh).round().clamp(1.0, fh - py);
    Some(PhysRect { x: px as i32, y: py as i32, width: pw as u32, height: ph as u32 })
}

/// A short label for an object: its name and, when the analyzer gave one, how sure it is.
pub fn object_label(object: &LensObject) -> String {
    match object.confidence {
        Some(c) => format!("{} · {:.0}%", object.label, c * 100.0),
        None => object.label.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use laqta_ports::OcrLine;

    fn ocr(text: &str) -> OcrResult {
        OcrResult { lines: vec![OcrLine { text: text.into(), ..OcrLine::default() }] }
    }

    #[test]
    fn the_hosted_copy_buttons_count_the_copies() {
        assert_eq!(delete_copies_label(1), "Delete the uploaded copy");
        assert_eq!(delete_copies_label(2), "Delete the 2 uploaded copies");
        assert_eq!(copy_links_label(1), "Copy the uploaded copy's link");
        assert_eq!(copy_links_label(3), "Copy the links of the 3 uploaded copies");
    }

    #[test]
    fn a_code_is_a_link_whatever_the_case_of_its_scheme() {
        assert!(is_web_link("HTTPS://example.com"));
        assert!(is_web_link("Http://example.com/a"));
        assert!(!is_web_link("ftp://example.com"));
        assert!(!is_web_link("WIFI:S:home;;"));
    }

    fn object(label: &str, bbox: Option<[f32; 4]>) -> LensObject {
        LensObject { label: label.into(), confidence: Some(0.5), bbox }
    }

    #[test]
    fn sections_fill_in_as_updates_arrive_in_any_order() {
        let mut s = LensState::new(false);
        assert_eq!(s.status(), "Looking at the image…");
        s.apply(LensUpdate::Palette(vec![Swatch { color: Rgba::rgb(255, 0, 0), share: 1.0 }]));
        s.apply(LensUpdate::Codes(vec!["https://a.test".into()]));
        assert!(s.text.is_pending());
        s.apply(LensUpdate::Text(ocr("hello")));
        s.apply(LensUpdate::Similar(Vec::new()));
        s.apply(LensUpdate::Finished);
        assert!(s.finished);
        assert_eq!(s.status(), "Done");
        assert_eq!(s.text(), "hello");
        assert_eq!(s.objects, Slot::Hidden);
        assert_eq!(s.summary(), "hello\n\nCodes:\nhttps://a.test\n\nColours: #ff0000");
    }

    #[test]
    fn failures_name_the_section_and_history_off_is_said_plainly() {
        let mut s = LensState::new(true);
        s.apply(LensUpdate::Failed(LensSection::Similar, "history is turned off".into()));
        s.apply(LensUpdate::Failed(LensSection::Text, "the model is missing".into()));
        assert_eq!(s.similar, Slot::Failed("History is off, so there is nothing to compare with.".into()));
        assert!(
            matches!(&s.text, Slot::Failed(m) if m.contains("Couldn't read the text") && m.to_lowercase().contains("the model is missing"))
        );
    }

    #[test]
    fn objects_asked_but_never_answered_say_how_to_set_them_up() {
        let mut s = LensState::new(true);
        s.apply(LensUpdate::Finished);
        assert!(matches!(&s.objects, Slot::Failed(m) if m.contains("Settings")));
        // Nothing is left spinning once the work is over.
        assert!(!s.text.is_pending() && !s.codes.is_pending() && !s.palette.is_pending() && !s.similar.is_pending());
    }

    #[test]
    fn progress_counts_only_the_sections_asked_for() {
        let mut s = LensState::new(false);
        assert_eq!(s.progress(), (0, 4));
        s.apply(LensUpdate::Codes(Vec::new()));
        s.apply(LensUpdate::Failed(LensSection::Palette, "no".into()));
        assert_eq!(s.progress(), (2, 4));
        let mut s = LensState::new(true);
        assert_eq!(s.progress(), (0, 5));
        s.apply(LensUpdate::Finished);
        assert_eq!(s.progress(), (5, 5));
    }

    #[test]
    fn an_object_box_toggles_and_only_a_boxed_object_can_be_lensed() {
        let mut s = LensState::new(true);
        s.toggle_object(0);
        assert_eq!(s.selected, None, "nothing to select yet");
        s.apply(LensUpdate::Objects(vec![object("cat", Some([0.1, 0.1, 0.5, 0.5])), object("sky", None)]));
        s.toggle_object(0);
        assert_eq!(s.selected_object().map(|o| o.label.as_str()), Some("cat"));
        s.toggle_object(0);
        assert_eq!(s.selected, None);
        s.toggle_object(1);
        assert_eq!(s.selected, Some(1));
        assert!(s.selected_object().is_none(), "no box, so nothing to crop");
        s.toggle_object(9);
        assert_eq!(s.selected, None);
    }

    #[test]
    fn object_rects_stay_inside_the_image() {
        let rect = object_rect(&object("a", Some([0.5, 0.5, 0.5, 0.5])), 100, 50).expect("a box");
        assert_eq!(rect, PhysRect { x: 50, y: 25, width: 50, height: 25 });
        let tiny = object_rect(&object("b", Some([0.999, 0.999, 0.0001, 0.0001])), 100, 100).expect("a box");
        assert_eq!((tiny.x, tiny.y, tiny.width, tiny.height), (99, 99, 1, 1));
        assert!(object_rect(&object("c", None), 100, 100).is_none());
        assert!(object_rect(&object("d", Some([0.0, 0.0, 1.0, 1.0])), 0, 0).is_none());
    }

    #[test]
    fn entities_offer_the_action_that_fits() {
        let e = |kind, normalized: &str| Entity { kind, text: normalized.into(), normalized: normalized.into(), start: 0, end: 0 };
        assert_eq!(
            entity_action(&e(EntityKind::Email, "a@b.test")),
            Some(EntityAction::Open { label: "Write", url: "mailto:a@b.test".into() })
        );
        assert_eq!(
            entity_action(&e(EntityKind::Phone, "+15551234567")),
            Some(EntityAction::Open { label: "Call", url: "tel:+15551234567".into() })
        );
        assert_eq!(entity_action(&e(EntityKind::Isbn, "9783161484100")), Some(EntityAction::Search));
        assert_eq!(entity_action(&e(EntityKind::Uuid, "x")), None);
    }

    #[test]
    fn small_labels() {
        assert_eq!(hex(Rgba::rgb(1, 171, 255)), "#01abff");
        assert_eq!(share(&Swatch { color: Rgba::rgb(0, 0, 0), share: 0.756 }), "76%");
        assert_eq!((likeness(0), likeness(5), likeness(9)), ("Same picture", "Very close", "Similar"));
        assert_eq!(object_label(&LensObject { label: "cat".into(), confidence: None, bbox: None }), "cat");
        assert_eq!(object_label(&object("cat", Some([0.0; 4]))), "cat · 50%");
    }
}
