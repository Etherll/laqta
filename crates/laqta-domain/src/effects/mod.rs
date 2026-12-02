//! Image effects as data. Kernels live in `laqta-imaging::effects`.
//! Each category is its own file and enum.

pub mod adjust;
pub mod draw;
pub mod filter;
pub mod manip;

pub use adjust::Adjust;
pub use draw::Draw;
pub use filter::Filter;
pub use manip::Manip;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "category", content = "effect")]
pub enum Effect {
    Adjust(Adjust),
    Draw(Draw),
    Filter(Filter),
    Manip(Manip),
}

impl Effect {
    pub fn name(&self) -> &'static str {
        match self {
            Effect::Adjust(e) => e.name(),
            Effect::Draw(e) => e.name(),
            Effect::Filter(e) => e.name(),
            Effect::Manip(e) => e.name(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EffectItem {
    pub effect: Effect,
    pub enabled: bool,
}

/// A named list of effects. Mirrors the `ImageEffectPreset` JSON that `.sxie` files hold.
#[derive(Clone, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    pub effects: Vec<EffectItem>,
}

/// Presets are found by name (`ImageSettings::effect_preset`), so these rules keep each name to one preset.
impl Preset {
    /// The first "Preset N", counting on from the number of `presets`, that no preset has.
    pub fn free_name(presets: &[Preset]) -> String {
        (presets.len() + 1..).map(|n| format!("Preset {n}")).find(|name| presets.iter().all(|p| p.name != *name)).unwrap_or_default()
    }

    /// The first name two of `presets` share: a lookup by it would run the first of them for both.
    pub fn shared_name(presets: &[Preset]) -> Option<&str> {
        presets.iter().enumerate().find(|(i, p)| presets[..*i].iter().any(|q| q.name == p.name)).map(|(_, p)| p.name.as_str())
    }

    /// Removes the preset at `at`. When it was the one `after_capture` names, that goes back to empty (the first
    /// preset): a name no preset has would fail every capture.
    pub fn remove(presets: &mut Vec<Preset>, at: usize, after_capture: &mut String) -> Option<Preset> {
        let removed = (at < presets.len()).then(|| presets.remove(at))?;
        if *after_capture == removed.name {
            after_capture.clear();
        }
        Some(removed)
    }
}

#[cfg(test)]
mod preset_tests {
    use super::Preset;

    fn named(names: &[&str]) -> Vec<Preset> {
        names.iter().map(|name| Preset { name: (*name).into(), effects: Vec::new() }).collect()
    }

    #[test]
    fn a_new_preset_takes_a_name_no_preset_has() {
        let presets = named(&["Preset 1", "Preset 2", "Preset 3"]);
        assert_eq!(Preset::free_name(&presets), "Preset 4");
        assert_eq!(Preset::free_name(&named(&["Preset 3"])), "Preset 2");
        assert_eq!(Preset::free_name(&named(&["Preset 2", "Preset 3"])), "Preset 4");
    }

    #[test]
    fn a_name_two_presets_share_is_found() {
        assert_eq!(Preset::shared_name(&named(&["a", "b", "a"])), Some("a"));
        assert_eq!(Preset::shared_name(&named(&["a", "b"])), None);
    }

    #[test]
    fn removing_the_after_capture_preset_goes_back_to_the_first() {
        let mut presets = named(&["a", "b"]);
        let mut after = "b".to_owned();
        assert_eq!(Preset::remove(&mut presets, 1, &mut after).map(|p| p.name), Some("b".into()));
        assert_eq!((presets.len(), after.as_str()), (1, ""));
        let mut after = "a".to_owned();
        assert!(Preset::remove(&mut presets, 5, &mut after).is_none());
        assert_eq!(after, "a");
    }
}

/// Text to draw, for the drawing effects; rendered by a callback that has fonts (ADR 024).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TextSpec {
    pub text: String,
    pub font_family: String,
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub color: crate::color::Rgba,
}

impl Default for TextSpec {
    fn default() -> Self {
        TextSpec {
            text: String::new(),
            font_family: "sans-serif".into(),
            size: 18.0,
            bold: false,
            italic: false,
            color: crate::color::Rgba::WHITE,
        }
    }
}
