//! The image effects window: presets on the left, the selected preset's effect stack and the
//! selected effect's settings in the middle, and a live preview on a sample image on the right.
//! Saving writes `Settings.effect_presets` through `save_settings`. Each parameter gets a control
//! from `presenters::effect_params`; JSON stays available for the ones the form can't show.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render, RenderImage,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, WindowOptions, div, img, prelude::FluentBuilder as _,
    px, relative, size,
};
use gpui_component::input::{Input, InputEvent, InputState, NumberInput, Textarea, TextareaState};
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Icon, Root, Sizable as _};
use laqta_domain::Bitmap;
use laqta_domain::effects::{Adjust, Draw, Effect, EffectItem, Filter, Manip, Preset};

use crate::assets::IconName;
use crate::presenters::effect_params::{self as params, Field, FieldKind, FieldValue};
use crate::presenters::output;
use crate::presenters::render_gate::RenderGate;
use crate::runtime::UiState;
use crate::theme::{self, radius, space, text};
use crate::widgets::{self, Choice, Pill, Segment};

const SIDEBAR_W: f32 = 236.0;
const PANE_W: f32 = 404.0;
/// The preview's narrowest width: its header holds the two segments and the sample button.
const PREVIEW_MIN_W: f32 = 300.0;
/// The settings column inside a row: wide enough for a number stepper or a dropdown.
const CONTROL_W: f32 = 176.0;
const IMAGE_FILES: [&str; 8] = ["png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp"];
/// The header band every column shares, so their titles line up.
const HEADER_H: f32 = 56.0;

pub(crate) fn open(path: Option<PathBuf>, cx: &mut App) {
    let Some(p) = path else { return open_on(None, None, cx) };
    // Read, decode and convert the file off the GPUI thread; a file that doesn't decode opens nothing.
    let app = cx.global::<UiState>().services.app.clone();
    let file = p.clone();
    let task = cx.background_spawn(async move {
        let decoded = app.decode_file(file).await;
        decoded.map(|image| {
            let original = crate::toast::render_image(&image);
            (image, original)
        })
    });
    cx.spawn(async move |cx| {
        let decoded = task.await;
        cx.update(|cx| match decoded {
            Ok(opened) => open_on(Some(p), Some(opened), cx),
            Err(e) => {
                tracing::warn!(path = %p.display(), "effects: cannot open the image: {e}");
                crate::toast::cannot_open(&p, &e, cx);
            }
        });
    })
    .detach();
}

/// Opens the window on `opened` (the decoded image at `path` and its GPUI copy), or on the sample image.
fn open_on(path: Option<PathBuf>, opened: Option<(Bitmap, Option<Arc<RenderImage>>)>, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(crate::chrome::centered(1180., 780., cx)),
        titlebar: Some(crate::chrome::titlebar("Image effects")),
        window_decorations: crate::chrome::decorations(),
        app_owns_titlebar_drag: true,
        // The sidebar, the pane, and a preview wide enough for its header (segments + button).
        window_min_size: Some(size(px(SIDEBAR_W + PANE_W + PREVIEW_MIN_W), px(560.))),
        app_id: Some(crate::APP_ID.into()),
        ..Default::default()
    };
    if let Err(e) = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| EffectsWindow::new(path, opened, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    }) {
        tracing::error!("effects window failed: {e:#}");
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Category {
    Adjust,
    Draw,
    Filter,
    Manip,
}

impl Category {
    const ALL: [Category; 4] = [Category::Adjust, Category::Draw, Category::Filter, Category::Manip];

    fn label(self) -> &'static str {
        match self {
            Category::Adjust => "Adjust",
            Category::Draw => "Draw & frame",
            Category::Filter => "Filter",
            Category::Manip => "Transform",
        }
    }
}

/// One settings row of the selected effect: the field and, for typed values, its input.
struct FieldUi {
    field: Field,
    input: Option<Entity<InputState>>,
}

struct EffectsWindow {
    focus: gpui::FocusHandle,
    /// `TaskSettings.effect_preset`: which preset the after-capture step applies (`*` = random).
    after_capture: String,
    presets: Vec<Preset>,
    /// What was last saved, to tell the user about unsaved changes.
    saved: (Vec<Preset>, String),
    selected: usize,
    selected_effect: Option<usize>,
    category: Category,
    /// The effect library replaces the settings while the user picks an effect to add.
    adding: bool,
    /// The selected effect's settings as JSON instead of the form.
    json: bool,
    params: Entity<TextareaState>,
    fields: Vec<FieldUi>,
    _field_subs: Vec<Subscription>,
    /// Filters the effect library by name.
    search: Entity<InputState>,
    name: Entity<InputState>,
    sample: Bitmap,
    sample_name: String,
    /// The user's image that is previewed; None on the built-in sample.
    file: Option<PathBuf>,
    original: Option<Arc<RenderImage>>,
    preview: Option<Arc<RenderImage>>,
    gate: RenderGate,
    show_original: bool,
    /// A message and whether it is good news.
    flash: crate::flash::Flash,
}

/// The first "Preset N", counting on from the number of presets, that no preset has: presets are looked up
/// by name.
fn free_name(presets: &[Preset]) -> String {
    (presets.len() + 1..).map(|n| format!("Preset {n}")).find(|name| presets.iter().all(|p| p.name != *name)).unwrap_or_default()
}

/// A checkerboard-and-gradient sample, used until the user opens an image.
fn sample_image() -> Bitmap {
    let (w, h) = (480u32, 300u32);
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let check = ((x / 30 + y / 30) % 2) as u8;
            px[i] = (x * 255 / w) as u8;
            px[i + 1] = (y * 255 / h) as u8;
            px[i + 2] = 160 + check * 60;
            px[i + 3] = 255;
        }
    }
    Bitmap::new(w, h, laqta_domain::PixelFormat::Rgba8, px.into()).unwrap_or_else(|_| unreachable!("sample size"))
}

pub(crate) fn fmt_number(v: f64, integer: bool) -> String {
    if integer {
        format!("{v:.0}")
    } else {
        let s = format!("{:.3}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn category_of(e: &Effect) -> &'static str {
    match e {
        Effect::Adjust(_) => "Adjust",
        Effect::Draw(_) => "Draw",
        Effect::Filter(_) => "Filter",
        Effect::Manip(_) => "Transform",
    }
}

impl crate::flash::HasFlash for EffectsWindow {
    fn flash(&mut self) -> &mut crate::flash::Flash {
        &mut self.flash
    }
}

impl EffectsWindow {
    /// The footer line: a passing note when `ok`, else a failure that stays until dismissed.
    fn say(&mut self, (msg, ok): (String, bool), cx: &mut Context<Self>) {
        if ok { crate::flash::Flash::show(self, msg, cx) } else { crate::flash::Flash::fail(self, msg, cx) }
    }

    fn new(path: Option<PathBuf>, opened: Option<(Bitmap, Option<Arc<RenderImage>>)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let services = cx.global::<UiState>().services.clone();
        let settings = services.app.settings();
        let mut presets = settings.effect_presets.clone();
        if presets.is_empty() {
            presets.push(Preset { name: "Preset 1".into(), effects: Vec::new() });
        }
        let sample_name = match (&opened, &path) {
            (Some(_), Some(p)) => p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            _ => "Sample image".into(),
        };
        let (sample, original) = match opened {
            Some((image, original)) => (image, original),
            None => {
                let sample = sample_image();
                let original = crate::toast::render_image(&sample);
                (sample, original)
            }
        };
        let params = cx.new(|cx| TextareaState::new(window, cx));
        cx.subscribe(&params, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) && this.json {
                this.apply_json(cx);
            }
        })
        .detach();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search effects"));
        cx.subscribe(&search, |_: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let first = presets[0].name.clone();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(first).placeholder("Preset name"));
        cx.subscribe(&name, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let n = input.read(cx).value().trim().to_string();
                if !n.is_empty() {
                    let old = this.preset().name.clone();
                    if this.after_capture == old {
                        this.after_capture = n.clone();
                    }
                    this.preset().name = n;
                }
                cx.notify();
            }
        })
        .detach();
        crate::close_guard::install(Self::close_guard, window, cx);
        let saved = (presets.clone(), settings.defaults.effect_preset.clone());
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut this = EffectsWindow {
            focus,
            after_capture: settings.defaults.effect_preset.clone(),
            presets,
            saved,
            selected: 0,
            selected_effect: None,
            category: Category::Adjust,
            adding: false,
            json: false,
            params,
            fields: Vec::new(),
            _field_subs: Vec::new(),
            search,
            name,
            sample,
            sample_name,
            file: path,
            original,
            preview: None,
            gate: RenderGate::default(),
            show_original: false,
            flash: Default::default(),
        };
        if !this.presets[0].effects.is_empty() {
            this.select_effect(0, window, cx);
        }
        this.render_preview(cx);
        this
    }

    fn preset(&mut self) -> &mut Preset {
        let i = self.selected.min(self.presets.len().saturating_sub(1));
        &mut self.presets[i]
    }

    fn current_effect(&self) -> Option<&Effect> {
        let i = self.selected_effect?;
        self.presets.get(self.selected)?.effects.get(i).map(|it| &it.effect)
    }

    fn dirty(&self) -> bool {
        self.presets != self.saved.0 || self.after_capture != self.saved.1
    }

    fn select_preset(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = i.min(self.presets.len().saturating_sub(1));
        let n = self.presets[self.selected].name.clone();
        self.name.update(cx, |input, cx| input.set_value(n, window, cx));
        if self.presets[self.selected].effects.is_empty() {
            self.clear_selection();
        } else {
            self.select_effect(0, window, cx);
        }
        self.render_preview(cx);
        cx.notify();
    }

    fn clear_selection(&mut self) {
        self.selected_effect = None;
        self.fields.clear();
        self._field_subs.clear();
    }

    /// Selects an effect and builds a control for each of its parameters.
    fn select_effect(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_effect = Some(i);
        self.adding = false;
        self.fields.clear();
        self._field_subs.clear();
        let Some(effect) = self.current_effect().cloned() else {
            self.selected_effect = None;
            return;
        };
        for (idx, field) in params::form(&effect).fields.into_iter().enumerate() {
            let input = match &field.kind {
                FieldKind::Number { value, integer, step } => {
                    let (value, integer, step) = (*value, *integer, *step);
                    Some(cx.new(|cx| InputState::new(window, cx).default_value(fmt_number(value, integer)).step(step)))
                }
                FieldKind::Color(c) => Some(cx.new(|cx| InputState::new(window, cx).default_value(params::hex(*c)))),
                FieldKind::Text(s) => Some(cx.new(|cx| InputState::new(window, cx).default_value(s.clone()))),
                FieldKind::Toggle(_) | FieldKind::Choice { .. } => None,
            };
            if let Some(input) = &input {
                self._field_subs.push(cx.subscribe(input, move |this: &mut Self, input, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let text = input.read(cx).value().to_string();
                        this.typed(idx, &text, cx);
                    }
                }));
            }
            self.fields.push(FieldUi { field, input });
        }
        let json = params::to_text(&effect);
        self.params.update(cx, |input, cx| input.set_value(json, window, cx));
        cx.notify();
    }

    /// Text typed into a field. Half-typed values ("-", "#3") are ignored until they parse.
    fn typed(&mut self, idx: usize, text: &str, cx: &mut Context<Self>) {
        let Some(ui) = self.fields.get(idx) else { return };
        let value = match ui.field.kind {
            FieldKind::Number { .. } => text.trim().parse::<f64>().ok().map(FieldValue::Number),
            FieldKind::Color(_) => params::parse_hex(text).map(FieldValue::Color),
            FieldKind::Text(_) => Some(FieldValue::Text(text.to_string())),
            _ => None,
        };
        if let Some(v) = value {
            self.set_field(idx, v, cx);
        }
    }

    fn set_field(&mut self, idx: usize, value: FieldValue, cx: &mut Context<Self>) {
        let (Some(i), Some(ui)) = (self.selected_effect, self.fields.get(idx)) else { return };
        let Some(effect) = self.current_effect().cloned() else { return };
        match params::set(&effect, &ui.field.path, value) {
            Some(changed) => {
                let form = params::form(&changed);
                for (ui, f) in self.fields.iter_mut().zip(form.fields) {
                    ui.field = f;
                }
                if let Some(item) = self.preset().effects.get_mut(i) {
                    item.effect = changed;
                }
                crate::flash::Flash::dismiss(self, cx);
                self.render_preview(cx);
            }
            None => self.say((format!("{} can't take that value.", ui.field.label), false), cx),
        }
        cx.notify();
    }

    /// Asks for the image an effect draws.
    fn browse_image(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.fields.get(idx).and_then(|ui| ui.input.clone()) else { return };
        let task = cx.background_spawn(async move {
            let file = rfd::AsyncFileDialog::new().add_filter("Images", &IMAGE_FILES).pick_file().await;
            file.map(|f| f.path().to_string_lossy().into_owned())
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = task.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                // Another effect may be on screen by now.
                if this.fields.get(idx).is_some_and(|ui| ui.input.as_ref() == Some(&input)) {
                    input.update(cx, |input, cx| input.set_value(path.clone(), window, cx));
                    this.set_field(idx, FieldValue::Text(path), cx);
                }
            });
        })
        .detach();
    }

    fn apply_json(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.selected_effect else { return };
        let text = self.params.read(cx).value().to_string();
        match params::from_text(&text) {
            Ok(e) => {
                if let Some(item) = self.preset().effects.get_mut(i) {
                    item.effect = e;
                }
                crate::flash::Flash::dismiss(self, cx);
                self.render_preview(cx);
            }
            Err(e) => self.say((crate::presenters::notice::failure_line("The JSON isn't valid", &e.to_string()), false), cx),
        }
        cx.notify();
    }

    fn add_effect(&mut self, e: Effect, window: &mut Window, cx: &mut Context<Self>) {
        self.preset().effects.push(EffectItem { effect: e, enabled: true });
        let n = self.preset().effects.len() - 1;
        self.select_effect(n, window, cx);
        self.render_preview(cx);
    }

    fn move_effect(&mut self, i: usize, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.preset().effects.len();
        let j = if up { i.checked_sub(1) } else { (i + 1 < len).then_some(i + 1) };
        if let Some(j) = j {
            self.preset().effects.swap(i, j);
            if self.selected_effect == Some(i) {
                self.select_effect(j, window, cx);
            } else if self.selected_effect == Some(j) {
                self.select_effect(i, window, cx);
            }
            self.render_preview(cx);
        }
        cx.notify();
    }

    fn remove_effect(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if i >= self.preset().effects.len() {
            return;
        }
        self.preset().effects.remove(i);
        let len = self.preset().effects.len();
        match self.selected_effect {
            Some(s) if s == i && len > 0 => self.select_effect(i.min(len - 1), window, cx),
            Some(s) if s == i => self.clear_selection(),
            Some(s) if s > i => self.select_effect(s - 1, window, cx),
            _ => {}
        }
        self.render_preview(cx);
        cx.notify();
    }

    /// Draws the preview. A change made while one is drawn is drawn after it, so the newest always ends on screen.
    fn render_preview(&mut self, cx: &mut Context<Self>) {
        if self.gate.request() {
            self.start_preview(cx);
        }
    }

    fn start_preview(&mut self, cx: &mut Context<Self>) {
        let preset = self.preset().clone();
        let sample = self.sample.clone();
        // Through the app, so the preview gets the text and image files a capture would.
        let app = cx.global::<UiState>().services.app.clone();
        cx.spawn(async move |this, cx| {
            let result = app.apply_preset(sample, preset).await;
            let _ = this.update(cx, |this, cx| {
                if this.gate.finished() {
                    return this.start_preview(cx);
                }
                match result {
                    Ok(img) => this.preview = crate::toast::render_image(&img),
                    Err(laqta_ports::AppError::Cancelled) => {}
                    Err(e) => this.say((crate::presenters::notice::failure_line("Couldn't draw the preview", &e.to_string()), false), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Lets the user preview on one of their own images.
    fn open_sample(&mut self, cx: &mut Context<Self>) {
        let app = cx.global::<UiState>().services.app.clone();
        let task = cx.background_spawn(async move {
            let f = rfd::AsyncFileDialog::new().add_filter("Images", &IMAGE_FILES).pick_file().await?;
            let path = f.path().to_path_buf();
            Some(app.decode_file(path.clone()).await.map(|image| (image, path)))
        });
        cx.spawn(async move |this, cx| {
            let Some(opened) = task.await else { return };
            let _ = this.update(cx, |this, cx| match opened {
                Ok((bmp, path)) => {
                    this.original = crate::toast::render_image(&bmp);
                    this.sample = bmp;
                    this.sample_name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    this.file = Some(path);
                    this.render_preview(cx);
                    cx.notify();
                }
                Err(e) => {
                    let failure = crate::presenters::notice::Notice::failure("Couldn't open the image", &e);
                    crate::flash::Flash::notice(this, failure, cx);
                }
            });
        })
        .detach();
    }

    /// The user's image with the selected preset's effects as they are now, unsaved edits included: what a capture
    /// would get once they are saved and the preset is the after-capture one.
    fn result(&mut self, cx: &mut Context<Self>) -> laqta_ports::BoxFuture<'static, Result<Bitmap, String>> {
        let (sample, preset) = (self.sample.clone(), self.preset().clone());
        let app = cx.global::<UiState>().services.app.clone();
        Box::pin(async move { app.apply_preset(sample, preset).await.map_err(|e| e.to_string()) })
    }

    fn copy_result(&mut self, cx: &mut Context<Self>) {
        let result = self.result(cx);
        let app = cx.global::<UiState>().services.app.clone();
        cx.spawn(async move |this, cx| {
            let copied = match result.await {
                Ok(image) => app.copy_image(image).await.map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            let said = match copied {
                Ok(()) => ("Copied to the clipboard.".to_owned(), true),
                Err(e) => (crate::presenters::notice::failure_line("Couldn't copy the image", &e), false),
            };
            let _ = this.update(cx, |this, cx| this.say(said, cx));
        })
        .detach();
    }

    fn save_result(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.file.clone() else { return };
        let result = self.result(cx);
        let services = cx.global::<UiState>().services.clone();
        let image_settings = services.app.settings().defaults.image.clone();
        let pool = crate::editor_window::compute_fn(services.spawner.clone());
        let task = cx.background_spawn(async move {
            let dialog = rfd::AsyncFileDialog::new().set_file_name(params::result_name(&file, image_settings.format));
            let dialog = file.parent().map(|dir| dialog.clone().set_directory(dir)).unwrap_or(dialog);
            let Some(to) = dialog.save_file().await.map(|f| f.path().to_path_buf()) else { return Ok(None) };
            let image = result.await?;
            let opts = output::options_for(&to, &image_settings);
            let bytes = output::encode(pool, services.codecs.clone(), Box::pin(async move { Some(image) }), opts).await?;
            output::write_file(&to, &bytes).map(|()| Some(to))
        });
        cx.spawn(async move |this, cx| {
            let saved: Result<Option<PathBuf>, String> = task.await;
            let said = match saved {
                Ok(Some(to)) => (format!("Saved to {}.", to.display()), true),
                Ok(None) => return,
                Err(e) => (crate::presenters::notice::failure_line("Couldn't save the image", &e), false),
            };
            let _ = this.update(cx, |this, cx| this.say(said, cx));
        })
        .detach();
    }

    fn close_guard() -> crate::close_guard::Guard<Self> {
        crate::close_guard::Guard {
            dirty: |this, _| this.dirty(),
            message: |_| "Save changes to the presets?",
            detail: |_| "Your changes are lost if you don't save them.",
            keep: |_| "Save",
            on_keep: |this, window, cx| {
                this.save(cx);
                if !this.dirty() {
                    crate::close_guard::close(window.window_handle(), cx);
                }
            },
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        // Presets are found by name, so two with one name would run the first for both.
        if let Some(twice) = self.presets.iter().enumerate().find(|(i, p)| self.presets[..*i].iter().any(|q| q.name == p.name)) {
            let said = format!("Two presets are named “{}”. Give one another name, then save.", twice.1.name);
            self.say((said, false), cx);
            cx.notify();
            return;
        }
        let services = cx.global::<UiState>().services.clone();
        let mut settings = services.app.settings();
        settings.effect_presets = self.presets.clone();
        settings.defaults.effect_preset = self.after_capture.clone();
        let said = match (services.save_settings)(settings) {
            Ok(()) => {
                self.saved = (self.presets.clone(), self.after_capture.clone());
                ("Presets saved.".into(), true)
            }
            Err(e) => (crate::presenters::notice::failure_line("Couldn't save the effects", &e.to_string()), false),
        };
        self.say(said, cx);
        cx.notify();
    }

    fn import_sxie(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = cx.global::<UiState>().services.sxie_read.clone();
        let task = cx.background_spawn(async move {
            let Some(file) = rfd::AsyncFileDialog::new().add_filter("ShareX effect", &["sxie"]).pick_file().await else { return Ok(None) };
            read(file.path()).map(Some)
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match r {
                    Ok(Some(preset)) => {
                        this.say((format!("Imported \"{}\". Save to keep it.", preset.name), true), cx);
                        this.presets.retain(|p| p.name != preset.name);
                        this.presets.push(preset);
                        this.select_preset(this.presets.len() - 1, window, cx);
                    }
                    Ok(None) => {}
                    Err(e) => this.say((crate::presenters::notice::failure_line("Couldn't import the effect", &e.to_string()), false), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export_sxie(&mut self, cx: &mut Context<Self>) {
        let Some(preset) = self.presets.get(self.selected).cloned() else { return };
        let write = cx.global::<UiState>().services.sxie_write.clone();
        let task = cx.background_spawn(async move {
            let bytes = write(&preset)?;
            let Some(file) = rfd::AsyncFileDialog::new().set_file_name(format!("{}.sxie", preset.name)).save_file().await else {
                return Ok(None);
            };
            output::write_file(file.path(), &bytes)?;
            Ok::<_, String>(Some(file.path().display().to_string()))
        });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(Some(path)) => this.say((format!("Exported to {path}."), true), cx),
                    Ok(None) => {}
                    Err(e) => this.say((crate::presenters::notice::failure_line("Couldn't export the effect", &e.to_string()), false), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The effects the library offers: the open category's, or every one a search finds.
    fn offered(&self, query: &str) -> Vec<Effect> {
        if query.is_empty() {
            return Self::defaults(self.category);
        }
        let found = |e: &Effect| params::display_name(e).to_lowercase().contains(query) || e.name().to_lowercase().contains(query);
        Category::ALL.into_iter().flat_map(Self::defaults).filter(found).collect()
    }

    fn defaults(category: Category) -> Vec<Effect> {
        match category {
            Category::Adjust => Adjust::defaults().into_iter().map(Effect::Adjust).collect(),
            Category::Draw => Draw::defaults().into_iter().map(Effect::Draw).collect(),
            Category::Filter => Filter::defaults().into_iter().map(Effect::Filter).collect(),
            Category::Manip => Manip::defaults().into_iter().map(Effect::Manip).collect(),
        }
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme().clone();
        let x = theme::extra(cx);
        let mut list = div().flex().flex_col().gap(px(2.));
        for (i, p) in self.presets.iter().enumerate() {
            let active = i == self.selected;
            let n = p.effects.len();
            let mut row = div()
                .id(("preset", i))
                .h(px(36.))
                .px(space::S3)
                .flex()
                .items_center()
                .gap(space::S3)
                .rounded(radius::MD)
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(text::ROW)
                .text_color(if active { t.foreground } else { t.foreground.opacity(0.86) })
                .hover(move |s| s.bg(x.wash))
                .child(widgets::icon(IconName::Layers, if active { t.foreground } else { t.muted_foreground }))
                .child(div().flex_1().min_w_0().truncate().child(p.name.clone()))
                .child(div().text_size(text::CAPTION).text_color(t.muted_foreground).child(n.to_string()));
            if active {
                row = row.bg(t.accent).font_weight(FontWeight::MEDIUM);
            }
            list = list.child(widgets::clickable(row, cx.listener(move |this, _, w, cx| this.select_preset(i, w, cx)), cx));
        }

        let random = self.after_capture == "*";
        let mut options: Vec<Choice> = self
            .presets
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let name = p.name.clone();
                let chosen = !random && (self.after_capture == name || (self.after_capture.is_empty() && i == 0));
                Choice::new(
                    name.clone(),
                    chosen,
                    cx.listener(move |this, _, _, cx| {
                        this.after_capture = name.clone();
                        cx.notify();
                    }),
                )
            })
            .collect();
        options.push(Choice::new(
            "A random preset",
            random,
            cx.listener(|this, _, _, cx| {
                this.after_capture = "*".into();
                cx.notify();
            }),
        ));

        let ghost_row = |id: &'static str, glyph: IconName, label: &'static str, on: widgets::OnClick| {
            let row = div()
                .id(id)
                .h(px(32.))
                .px(space::S3)
                .flex()
                .items_center()
                .gap(space::S3)
                .rounded(radius::MD)
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(text::LABEL)
                .text_color(t.foreground.opacity(0.86))
                .hover(move |s| s.bg(x.wash))
                .child(widgets::icon(glyph, t.muted_foreground))
                .child(label);
            widgets::clickable(row, on, cx)
        };

        div()
            .w(px(SIDEBAR_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .px(space::S3)
            .pb(space::S4)
            .child(
                div()
                    .h(px(HEADER_H))
                    .flex_none()
                    .pl(space::S3)
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_size(text::CAPTION)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.muted_foreground)
                            .child("Presets"),
                    )
                    .child(widgets::icon_button(
                        "preset-add",
                        IconName::Plus,
                        "New preset",
                        false,
                        cx.listener(|this, _, w, cx| {
                            this.presets.push(Preset { name: free_name(&this.presets), effects: Vec::new() });
                            let last = this.presets.len() - 1;
                            this.select_preset(last, w, cx);
                        }),
                        cx,
                    )),
            )
            .child(div().id("preset-list").flex_shrink_1().min_h_0().overflow_y_scroll().child(list))
            .child(
                div()
                    .mt(space::S4)
                    .p(space::S3)
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .rounded(radius::LG)
                    .bg(t.foreground.opacity(0.04))
                    .child(div().text_size(text::LABEL).font_weight(FontWeight::MEDIUM).child("Use after each capture"))
                    .child(
                        div()
                            .text_size(text::CAPTION)
                            .text_color(t.muted_foreground)
                            .child("Applied when \u{201C}Apply image effects\u{201D} is on in After capture settings."),
                    )
                    .child(widgets::dropdown("after-capture", options, cx)),
            )
            .child(div().flex_1())
            .child(div().h(px(1.)).mx(space::S2).mb(space::S2).bg(t.foreground.opacity(0.08)))
            .child(ghost_row(
                "sxie-import",
                IconName::FolderOpen,
                "Import .sxie…",
                Box::new(cx.listener(|this, _, window, cx| this.import_sxie(window, cx))),
            ))
            .child(ghost_row(
                "sxie-export",
                IconName::Upload,
                "Export .sxie…",
                Box::new(cx.listener(|this, _, _, cx| this.export_sxie(cx))),
            ))
    }

    fn effect_row(&self, i: usize, item: &EffectItem, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme().clone();
        let x = theme::extra(cx);
        let selected = self.selected_effect == Some(i);
        let len = self.presets.get(self.selected).map(|p| p.effects.len()).unwrap_or(0);
        let group: SharedString = format!("fx-row-{i}").into();
        let (fg, muted, wash) = (t.foreground, t.muted_foreground, x.wash);
        let small = |id: String, glyph: IconName, tip: &'static str, on: widgets::OnClick| {
            let el = div()
                .id(SharedString::from(id))
                .size(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius::SM)
                .border_1()
                .border_color(gpui::transparent_black())
                .text_color(muted)
                .hover(move |s| s.bg(wash).text_color(fg))
                .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip).build(w, cx))
                .child(Icon::new(glyph).size(px(14.)));
            // The row under the button selects on click; this click is the button's alone.
            widgets::clickable(
                el,
                move |e, w, cx| {
                    cx.stop_propagation();
                    on(e, w, cx)
                },
                cx,
            )
        };
        let mut actions = div()
            .flex()
            .items_center()
            .opacity(if selected { 1. } else { crate::theme::QUIET_OPACITY })
            .group_hover(group.clone(), |s| s.opacity(1.));
        if i > 0 {
            actions = actions.child(small(
                format!("fx-up-{i}"),
                IconName::ArrowUp,
                "Move up",
                Box::new(cx.listener(move |this, _, w, cx| this.move_effect(i, true, w, cx))),
            ));
        }
        if i + 1 < len {
            actions = actions.child(small(
                format!("fx-down-{i}"),
                IconName::ArrowDown,
                "Move down",
                Box::new(cx.listener(move |this, _, w, cx| this.move_effect(i, false, w, cx))),
            ));
        }
        let actions = actions.child(small(
            format!("fx-rm-{i}"),
            IconName::Trash,
            "Remove",
            Box::new(cx.listener(move |this, _, w, cx| this.remove_effect(i, w, cx))),
        ));
        let enabled = item.enabled;
        let name_color = if enabled { t.foreground } else { t.muted_foreground };
        let mut row = div()
            .id(("fx", i))
            .group(group)
            .h(px(48.))
            .pl(space::S3)
            .pr(space::S1)
            .flex()
            .items_center()
            .gap(space::S3)
            .rounded(radius::MD)
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(move |s| s.bg(x.wash))
            .child(div().w(px(18.)).text_size(text::CAPTION).text_color(t.muted_foreground).child(format!("{}", i + 1)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(text::ROW)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(name_color)
                            .child(params::display_name(&item.effect)),
                    )
                    .child(div().text_size(text::CAPTION).text_color(t.muted_foreground).child(if enabled {
                        category_of(&item.effect)
                    } else {
                        "Off"
                    })),
            )
            .child(actions)
            .child(div().pl(space::S1).child(Switch::new(("fx-on", i)).checked(enabled).small().on_click(cx.listener(
                move |this, v: &bool, _, cx| {
                    if let Some(it) = this.preset().effects.get_mut(i) {
                        it.enabled = *v;
                    }
                    this.render_preview(cx);
                    cx.notify();
                },
            ))));
        if selected {
            row = row.bg(t.accent);
        }
        widgets::clickable(row, cx.listener(move |this, _, w, cx| this.select_effect(i, w, cx)), cx)
    }

    fn library(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme().clone();
        let x = theme::extra(cx);
        let segs = Category::ALL
            .into_iter()
            .map(|c| Segment {
                id: format!("cat-{}", c.label()).into(),
                label: c.label().into(),
                selected: self.category == c,
                on_click: Box::new(cx.listener(move |this, _, _, cx| {
                    this.category = c;
                    cx.notify();
                })),
            })
            .collect();
        let query = self.search.read(cx).value().trim().to_lowercase();
        let mut grid = div().flex().flex_wrap().gap(px(6.));
        let mut shown = 0;
        for (i, e) in self.offered(&query).into_iter().enumerate() {
            let name = params::display_name(&e);
            shown += 1;
            let tile = div()
                .id(("add", i))
                .w(px((PANE_W - 2. * 20. - 6.) / 2. - 2.))
                .h(px(36.))
                .px(space::S3)
                .flex()
                .items_center()
                .gap(space::S2)
                .rounded(radius::MD)
                .border_1()
                .border_color(gpui::transparent_black())
                .bg(t.foreground.opacity(0.045))
                .text_size(text::LABEL)
                .hover(move |s| s.bg(x.wash.opacity(2.4)))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(Icon::new(IconName::Plus).size(px(13.)).text_color(t.muted_foreground));
            grid = grid.child(widgets::clickable(tile, cx.listener(move |this, _, w, cx| this.add_effect(e.clone(), w, cx)), cx));
        }
        let mut body = div()
            .flex()
            .flex_col()
            .gap(space::S3)
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .font_family(text::HEADING_FONT)
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(text::SECTION)
                            .child("Add an effect"),
                    )
                    .child(widgets::icon_button(
                        "library-close",
                        IconName::X,
                        "Close",
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.adding = false;
                            cx.notify();
                        }),
                        cx,
                    )),
            )
            .child(widgets::segmented(segs, cx))
            .child(
                Input::new(&self.search).prefix(Icon::new(IconName::Search).size(px(14.)).text_color(t.muted_foreground)).cleanable(true),
            );
        body = if shown == 0 { body.child(widgets::muted("No effects match your search.", cx).py(space::S4)) } else { body.child(grid) };
        body
    }

    fn inspector(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme().clone();
        let Some(effect) = self.current_effect().cloned() else {
            return div()
                .child(widgets::muted("Pick an effect in the list to change its settings.", cx).text_size(text::LABEL))
                .into_any_element();
        };
        let form = params::form(&effect);
        let header = div()
            .flex()
            .items_center()
            .gap(space::S2)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .font_family(text::HEADING_FONT)
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(text::SECTION)
                            .child(params::display_name(&effect)),
                    )
                    .child(div().text_size(text::CAPTION).text_color(t.muted_foreground).child(params::summary(&effect))),
            )
            .child(widgets::pill(
                "json",
                if self.json { "Form" } else { "JSON" },
                Pill::Ghost,
                true,
                cx.listener(|this, _, w, cx| {
                    this.json = !this.json;
                    if this.json
                        && let Some(effect) = this.current_effect()
                    {
                        // The form may have changed it since it was selected.
                        let json = params::to_text(effect);
                        this.params.update(cx, |input, cx| input.set_value(json, w, cx));
                    }
                    if !this.json
                        && let Some(i) = this.selected_effect
                    {
                        this.select_effect(i, w, cx);
                    }
                    cx.notify();
                }),
                cx,
            ));
        let mut body = div().flex().flex_col().gap(space::S1).child(header.pb(space::S2));
        if self.json {
            return body
                .child(Textarea::new(&self.params).h(px(240.)).font_family(cx.theme().mono_font_family.clone()).text_size(text::SMALL))
                .into_any_element();
        }
        if self.fields.is_empty() {
            body = body.child(
                widgets::muted(
                    if form.json_only { "This effect's settings can only be edited as JSON." } else { "This effect has no settings." },
                    cx,
                )
                .text_size(text::LABEL),
            );
            return body.into_any_element();
        }
        for (idx, ui) in self.fields.iter().enumerate() {
            let control = self.control(idx, ui, cx);
            body = body.child(
                div()
                    .min_h(px(44.))
                    .flex()
                    .items_center()
                    .gap(space::S3)
                    .child(
                        div().flex_1().min_w_0().text_size(text::LABEL).text_color(t.foreground.opacity(0.9)).child(ui.field.label.clone()),
                    )
                    .child(div().w(px(CONTROL_W)).flex_none().flex().justify_end().child(control)),
            );
        }
        if form.json_only {
            body = body.child(widgets::muted("More settings are available as JSON.", cx).pt(space::S2));
        }
        body.into_any_element()
    }

    fn control(&self, idx: usize, ui: &FieldUi, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = cx.theme().clone();
        match (&ui.field.kind, &ui.input) {
            (FieldKind::Number { .. }, Some(input)) => {
                let mut n = NumberInput::new(input).small().w_full();
                if let Some(u) = params::unit(&ui.field) {
                    n = n.suffix(div().text_size(text::CAPTION).text_color(t.muted_foreground).child(u));
                }
                n.into_any_element()
            }
            (FieldKind::Color(c), Some(input)) => {
                let mut swatch_color: gpui::Hsla = gpui::rgb(((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32).into();
                swatch_color.a = c.a as f32 / 255.;
                Input::new(input)
                    .small()
                    .w_full()
                    .prefix(div().size(px(16.)).rounded(radius::PILL).bg(swatch_color).border_1().border_color(t.foreground.opacity(0.25)))
                    .into_any_element()
            }
            (FieldKind::Text(_), Some(input)) if params::is_image_path(&ui.field) => div()
                .w_full()
                .flex()
                .items_center()
                .gap(space::S1)
                .child(div().flex_1().min_w_0().child(Input::new(input).small().w_full()))
                .child(widgets::icon_button(
                    SharedString::from(format!("field-browse-{idx}")),
                    IconName::FolderOpen,
                    "Choose an image…",
                    false,
                    cx.listener(move |this, _, window, cx| this.browse_image(idx, window, cx)),
                    cx,
                ))
                .into_any_element(),
            (FieldKind::Text(_), Some(input)) => Input::new(input).small().w_full().into_any_element(),
            (FieldKind::Toggle(on), _) => Switch::new(("field-switch", idx))
                .checked(*on)
                .on_click(cx.listener(move |this, v: &bool, _, cx| this.set_field(idx, FieldValue::Bool(*v), cx)))
                .into_any_element(),
            (FieldKind::Choice { options, selected }, _) => {
                let choices = options
                    .iter()
                    .enumerate()
                    .map(|(i, o)| {
                        let value = o.to_string();
                        Choice::new(
                            params::choice_label(o),
                            i == *selected,
                            cx.listener(move |this, _, window, cx| {
                                this.set_field(idx, FieldValue::Text(value.clone()), cx);
                                // A choice can bring fields of its own.
                                if let Some(i) = this.selected_effect {
                                    this.select_effect(i, window, cx);
                                }
                            }),
                        )
                    })
                    .collect();
                div().w_full().child(widgets::dropdown(SharedString::from(format!("field-choice-{idx}")), choices, cx)).into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    fn pane(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme().clone();
        let effects = self.presets.get(self.selected).map(|p| p.effects.clone()).unwrap_or_default();
        let count = effects.len();
        let mut stack = div().flex().flex_col().gap(px(2.));
        for (i, item) in effects.iter().enumerate() {
            stack = stack.child(self.effect_row(i, item, cx));
        }
        if effects.is_empty() {
            stack = stack.child(
                div()
                    .py(space::S6)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(space::S1)
                    .rounded(radius::LG)
                    .border_1()
                    .border_dashed()
                    .border_color(t.foreground.opacity(0.14))
                    .child(widgets::icon(IconName::Sparkles, t.muted_foreground))
                    .child(div().pt(space::S1).text_size(text::ROW).font_weight(FontWeight::MEDIUM).child("No effects yet"))
                    .child(div().text_size(text::LABEL).text_color(t.muted_foreground).child("Add one to start building this preset.")),
            );
        }
        let can_delete = self.presets.len() > 1;
        let title_row = div()
            .h(px(HEADER_H - 4.))
            .flex_none()
            .flex()
            .items_center()
            .gap(space::S2)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.name)
                        .appearance(false)
                        .h(px(36.))
                        .line_height(px(30.))
                        .text_size(px(22.))
                        .font_family(text::HEADING_FONT)
                        .font_weight(FontWeight::MEDIUM),
                ),
            )
            .when(can_delete, |d| {
                d.child(widgets::icon_button(
                    "preset-delete",
                    IconName::Trash,
                    "Delete this preset",
                    false,
                    cx.listener(|this, _, w, cx| {
                        if this.presets.len() > 1 {
                            let removed = this.presets.remove(this.selected);
                            // Empty means the first preset; a name no preset has would fail every capture.
                            if this.after_capture == removed.name {
                                this.after_capture.clear();
                            }
                            let i = this.selected.saturating_sub(1);
                            this.select_preset(i, w, cx);
                        }
                    }),
                    cx,
                ))
            });
        let summary = match count {
            0 => "Empty preset".to_string(),
            1 => "1 effect".to_string(),
            n => format!("{n} effects, applied top to bottom"),
        };
        let section_head = div()
            .h(px(44.))
            .mt(space::S3)
            .flex()
            .items_center()
            .child(div().flex_1().text_size(text::CAPTION).font_weight(FontWeight::MEDIUM).text_color(t.muted_foreground).child("Effects"))
            .when(!self.adding, |d| {
                d.child(widgets::pill(
                    "add-effect",
                    "Add effect",
                    Pill::Default,
                    true,
                    cx.listener(|this, _, _, cx| {
                        this.adding = true;
                        cx.notify();
                    }),
                    cx,
                ))
            });
        let lower = if self.adding { self.library(cx).into_any_element() } else { self.inspector(cx).into_any_element() };
        div()
            .id("fx-pane")
            .w(px(PANE_W))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(t.border)
            .px(px(20.))
            .pt(px(4.))
            .pb(space::S6)
            .flex()
            .flex_col()
            .child(title_row)
            .child(div().pl(px(10.)).mt(px(-8.)).text_size(text::LABEL).text_color(t.muted_foreground).child(summary))
            .child(section_head)
            .child(stack)
            .child(div().my(space::S5).h(px(1.)).bg(t.border))
            .child(lower)
    }

    fn preview_pane(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme().clone();
        let x = theme::extra(cx);
        let segs = vec![
            Segment {
                id: "pv-after".into(),
                label: "With effects".into(),
                selected: !self.show_original,
                on_click: Box::new(cx.listener(|this, _, _, cx| {
                    this.show_original = false;
                    cx.notify();
                })),
            },
            Segment {
                id: "pv-before".into(),
                label: "Original".into(),
                selected: self.show_original,
                on_click: Box::new(cx.listener(|this, _, _, cx| {
                    this.show_original = true;
                    cx.notify();
                })),
            },
        ];
        let picture = if self.show_original { self.original.clone() } else { self.preview.clone().or_else(|| self.original.clone()) };
        let caption = format!("{} · {} × {}", self.sample_name, self.sample.width(), self.sample.height());
        let mut stage =
            div().flex_1().min_h_0().flex().flex_col().items_center().justify_center().gap(space::S3).px(space::S8).pb(space::S8);
        if let Some(p) = picture {
            stage = stage.child(img(p).max_w_full().max_h(relative(0.86)).rounded(radius::MD).shadow(vec![gpui::BoxShadow {
                color: gpui::black().opacity(if t.is_dark() { 0.5 } else { 0.18 }),
                offset: gpui::point(px(0.), px(12.)),
                blur_radius: px(36.),
                spread_radius: px(0.),
                inset: false,
            }]));
        }
        let stage = stage.child(div().text_size(text::CAPTION).text_color(t.muted_foreground).child(caption));
        div()
            .flex_1()
            .min_w(px(PREVIEW_MIN_W))
            .h_full()
            .flex()
            .flex_col()
            .bg(x.stage)
            .child(
                // The two controls wrap onto two lines when the pane is narrow.
                div()
                    .min_h(px(HEADER_H))
                    .flex_none()
                    .px(space::S5)
                    .py(space::S2)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(space::S3)
                    .child(widgets::segmented(segs, cx))
                    .child(div().flex_1())
                    .when(self.file.is_some(), |d| {
                        d.child(widgets::pill(
                            "copy-result",
                            "Copy",
                            Pill::Default,
                            true,
                            cx.listener(|this, _, _, cx| this.copy_result(cx)),
                            cx,
                        ))
                        .child(widgets::pill(
                            "save-result",
                            "Save as…",
                            Pill::Default,
                            true,
                            cx.listener(|this, _, _, cx| this.save_result(cx)),
                            cx,
                        ))
                    })
                    .child(widgets::pill(
                        "open-sample",
                        "Preview on an image…",
                        Pill::Default,
                        true,
                        cx.listener(|this, _, _, cx| this.open_sample(cx)),
                        cx,
                    )),
            )
            .child(stage)
    }
}

impl Render for EffectsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let sidebar = self.sidebar(cx);
        let pane = self.pane(cx);
        let preview = self.preview_pane(cx);

        let line = self.flash.render(cx.listener(|this, _, _, cx| crate::flash::Flash::dismiss(this, cx)), cx);
        let status = match (line, self.dirty()) {
            (Some(line), _) => div().flex_1().min_w_0().child(line),
            (None, true) => div()
                .flex_1()
                .flex()
                .items_center()
                .gap(space::S2)
                .text_size(text::LABEL)
                .text_color(t.muted_foreground)
                .child(div().size(px(7.)).rounded(radius::PILL).bg(t.warning))
                .child("Unsaved changes"),
            (None, false) => div().flex_1(),
        };
        let footer = div()
            .h(px(60.))
            .flex_none()
            .flex()
            .items_center()
            .gap(space::S2)
            .px(space::S5)
            .border_t_1()
            .border_color(t.border)
            .child(status)
            .child(widgets::pill("close", "Close", Pill::Ghost, false, |_, w, cx| crate::close_guard::request_close(w, cx), cx))
            .child(widgets::pill("save", "Save presets", Pill::Primary, false, cx.listener(|this, _, _, cx| this.save(cx)), cx));

        widgets::tab_keys(crate::chrome::rounded(widgets::page(cx), window).bg(t.sidebar), &self.focus)
            .child(crate::chrome::TitleBar::new().title("Image effects"))
            .child(
                div().flex_1().min_h_0().flex().child(sidebar).child(
                    crate::chrome::sheet(window, cx)
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(div().flex_1().min_h_0().flex().child(pane).child(preview))
                        .child(footer),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use gpui::{TestAppContext, VisualTestContext};

    use super::*;
    use crate::headless_tests::{QueuedSpawner, install, services};

    fn open(cx: &mut TestAppContext) -> (QueuedSpawner, Entity<EffectsWindow>, VisualTestContext, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let spawner = QueuedSpawner::default();
        install(cx, services(spawner.clone(), dir.path()));
        let mut view = None;
        let window = cx.update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let effects = cx.new(|cx| EffectsWindow::new(None, None, window, cx));
                view = Some(effects.clone());
                cx.new(|cx| Root::new(effects, window, cx))
            })
            .unwrap()
        });
        let vcx = VisualTestContext::from_window(window.into(), cx);
        (spawner, view.unwrap(), vcx, dir)
    }

    #[gpui::test]
    fn a_search_looks_in_every_category(cx: &mut TestAppContext) {
        let (_spawner, view, vcx, _dir) = open(cx);
        view.read_with(&vcx, |this, _| {
            let offered = |query: &str| this.offered(query).iter().map(|e| e.name().to_owned()).collect::<Vec<_>>();
            for category in Category::ALL {
                let name = EffectsWindow::defaults(category)[0].name().to_owned();
                assert!(offered(&name.to_lowercase()).contains(&name), "{name}");
            }
            assert_eq!(offered("").len(), EffectsWindow::defaults(this.category).len());
        });
    }

    #[gpui::test]
    fn two_presets_with_one_name_are_not_saved(cx: &mut TestAppContext) {
        let (_spawner, view, mut vcx, _dir) = open(cx);
        view.update(&mut vcx, |this, cx| {
            let mut twin = this.presets[0].clone();
            twin.effects.clear();
            this.presets.push(twin);
            this.save(cx);
            assert!(this.dirty(), "nothing was saved");
            this.presets.last_mut().unwrap().name = "Other".into();
            this.save(cx);
            assert!(!this.dirty(), "saved once the names differ");
        });
    }

    #[gpui::test]
    fn closing_asks_about_unsaved_presets(cx: &mut TestAppContext) {
        let (_spawner, view, mut vcx, _dir) = open(cx);
        assert!(vcx.simulate_close(), "nothing to lose");
        view.update(&mut vcx, |this, _| this.preset().name = "Mine".into());
        assert!(!vcx.simulate_close());
        vcx.run_until_parked();
        assert!(vcx.has_pending_prompt());
        vcx.simulate_prompt_answer("Save");
        vcx.run_until_parked();
        assert!(view.read_with(&vcx, |this, _| !this.dirty()));
        assert!(vcx.windows().is_empty(), "saved, so it closes");
    }

    #[gpui::test]
    fn the_newest_preview_is_drawn_last_and_never_beside_another(cx: &mut TestAppContext) {
        let (spawner, view, mut vcx, _dir) = open(cx);
        vcx.run_until_parked();
        let first = spawner.calls();
        for _ in 0..20 {
            view.update(&mut vcx, |this, cx| this.render_preview(cx));
            vcx.run_until_parked();
        }
        assert_eq!(spawner.calls(), first, "one is drawn; the rest wait for it");
        spawner.run_all();
        vcx.run_until_parked();
        assert_eq!(spawner.calls(), first + 1, "then one more, with the newest settings");
    }

    #[test]
    fn a_new_preset_takes_a_name_no_preset_has() {
        let presets: Vec<Preset> = ["Preset 2", "Preset 3"].map(|name| Preset { name: name.into(), effects: Vec::new() }).into();
        assert_eq!(free_name(&presets), "Preset 4");
        assert_eq!(free_name(&presets[..1]), "Preset 3");
    }
}
