//! The main window: a sidebar, the quick capture bar, running tasks and the library of recent
//! captures. Opened on demand and dropped on close (ARCHITECTURE §1.4).

use gpui::{
    AnyElement, App, AppContext as _, Context, Div, Entity, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, WindowOptions, div,
    img, prelude::FluentBuilder as _, px, size,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, Root};
use laqta_domain::hotkey::KeyChord;
use laqta_domain::{Action, Bitmap};

use crate::assets::IconName;
use crate::chrome;
use crate::flash::{Flash, HasFlash};
use crate::presenters::after_capture;
use crate::presenters::hotkeys::hotkey_label;
use crate::presenters::library::{self, CardGlyph, LibraryCard, LibraryTab};
use crate::presenters::task_list::{StatusTone, TaskList, status_label, status_tone};
use crate::runtime::{UiState, activate};
use crate::theme::{self, radius, space, text};
use crate::thumbnails;
use crate::widgets::{self, Pill, Tone};

/// How many items the library shows; "See all" opens History for the rest.
const LIBRARY_LIMIT: u32 = 12;

pub(crate) fn open(cx: &mut App) {
    if activate(cx.global::<UiState>().main, cx) {
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(crate::chrome::centered(1180., 760., cx)),
        titlebar: Some(crate::chrome::titlebar("Laqta")),
        window_decorations: crate::chrome::decorations(),
        app_owns_titlebar_drag: true,
        app_id: Some(crate::APP_ID.into()),
        window_min_size: Some(size(px(720.), px(480.))),
        ..Default::default()
    };
    match cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| MainWindow::new(window, cx));
        let focus = view.read(cx).focus.clone();
        let root = cx.new(|cx| Root::new(view, window, cx));
        // Focus the page after Root, which takes focus when it is built, so Tab reaches it.
        window.focus(&focus, cx);
        root
    }) {
        Ok(handle) => cx.global_mut::<UiState>().main = Some(handle.into()),
        Err(e) => tracing::error!("main window failed: {e:#}"),
    }
}

struct MainWindow {
    tasks: Entity<TaskList>,
    library: Vec<LibraryCard>,
    tab: LibraryTab,
    grid: bool,
    search: Entity<InputState>,
    /// A short confirmation, such as "Copied", shown in the library header for a moment, or a
    /// failure that stays until dismissed.
    flash: Flash,
    /// Whether the first library query has returned, so the list reads "Loading…" until then.
    loaded: bool,
    /// Why the last library query failed; the list shows it with Try again.
    load_error: Option<String>,
    focus: FocusHandle,
    /// `TaskList::library_generation` at the last reload.
    library_generation: u64,
    /// Counts queries, so only the newest one fills the library when an older one answers late.
    reloads: u64,
}

impl HasFlash for MainWindow {
    fn flash(&mut self) -> &mut Flash {
        &mut self.flash
    }
}

impl MainWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tasks = cx.global::<UiState>().tasks.clone();
        // Repaint on task events. Reload the library (a small indexed query) only after an event that
        // can change it, not on every progress or recording tick.
        cx.observe(&tasks, |this, tasks, cx| {
            let generation = tasks.read(cx).library_generation();
            if generation != this.library_generation {
                this.library_generation = generation;
                this.reload(cx);
            }
            cx.notify();
        })
        .detach();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        cx.subscribe(&search, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.reload(cx);
            }
        })
        .detach();
        crate::vanish::restore_on_activation(window, cx).detach();
        let focus = cx.focus_handle();
        let library_generation = tasks.read(cx).library_generation();
        let mut this = MainWindow {
            tasks,
            library: Vec::new(),
            tab: LibraryTab::Recent,
            grid: true,
            search,
            flash: Flash::default(),
            loaded: false,
            load_error: None,
            focus,
            library_generation,
            reloads: 0,
        };
        this.reload(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let services = &cx.global::<UiState>().services;
        let Some(history) = services.history.clone() else {
            self.loaded = true;
            return;
        };
        let now = services.clock.now();
        let tab = self.tab;
        self.reloads += 1;
        let reload = self.reloads;
        let q = library::query(tab, &self.search.read(cx).value(), LIBRARY_LIMIT);
        let task = cx.background_spawn(async move {
            history.query(&q).map(|items| {
                items
                    .iter()
                    .map(|i| {
                        let mut card = library::card(i, now);
                        card.missing = card.path.as_ref().is_some_and(|p| !p.exists());
                        card
                    })
                    .collect::<Vec<_>>()
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                // A tab or search the window has moved on from.
                if this.reloads != reload {
                    return;
                }
                this.loaded = true;
                match result {
                    Ok(cards) => {
                        this.library = cards;
                        this.load_error = None;
                    }
                    Err(e) => {
                        tracing::warn!("library: {e}");
                        this.library.clear();
                        this.load_error =
                            Some(crate::presenters::notice::failure_line("The history database didn't answer", &e.to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows `text` in the library header for a moment.
    fn flash(&mut self, text: &'static str, cx: &mut Context<Self>) {
        Flash::show(self, text, cx);
    }

    /// Reads and decodes an image file off the UI thread, then hands it to `then`.
    fn with_image(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Bitmap, &mut Context<Self>) + 'static,
    ) {
        let services = &cx.global::<UiState>().services;
        let (app, spawner) = (services.app.clone(), services.spawner.clone());
        let task = cx.background_spawn(async move {
            let decoded = app.decode_file(path.clone()).await;
            let there = crate::runtime::blocking(&spawner, move || Ok(path.try_exists().unwrap_or(true))).await.unwrap_or(true);
            (decoded, there)
        });
        cx.spawn(async move |this, cx| {
            let (image, there) = task.await;
            let _ = this.update(cx, |this, cx| match image {
                Ok(image) => then(this, image, cx),
                Err(error) => Flash::fail(this, crate::presenters::notice::open_image_failure(&error, there), cx),
            });
        })
        .detach();
    }

    /// Recognises the text in a library image and shows it beside the image (copied).
    fn text_item(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        self.flash("Reading the text…", cx);
        self.with_image(path, cx, |_, image, cx| {
            let app = cx.global::<UiState>().services.app.clone();
            let work = cx.background_spawn(app.recognize_text(image.clone()));
            cx.spawn(async move |this, cx| {
                let result = work.await;
                let _ = this.update(cx, |this, cx| match result {
                    Ok(r) => {
                        let text = r.text();
                        let copied = !text.trim().is_empty();
                        if copied {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
                        }
                        let title = "Text capture".into();
                        crate::text_window::open(crate::text_window::TextResult { title, image: Some(image), text, copied }, cx);
                    }
                    Err(e) => {
                        tracing::warn!("ocr: {e}");
                        Flash::fail(this, "Couldn't read text from the image", cx);
                    }
                });
            })
            .detach();
        });
    }

    /// Copies an image to the clipboard (read off the UI thread); other files copy their path.
    fn copy_item(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        if !crate::history_window::is_picture(&path) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.display().to_string()));
            self.flash("Copied the file path", cx);
            return;
        }
        let app = cx.global::<UiState>().services.app.clone();
        cx.spawn(async move |this, cx| {
            let result = app.copy_image_file(path).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => this.flash("Copied", cx),
                Err(e) => {
                    tracing::warn!("copy: {e}");
                    Flash::fail(this, "Couldn't copy the image. Check the file still exists.", cx);
                }
            });
        })
        .detach();
    }
}

/// Actions that select something on screen: the main window vanishes first so it stays out of
/// the capture.
fn hides_window(action: Action) -> bool {
    matches!(
        action,
        Action::PrintScreen
            | Action::RectangleRegion
            | Action::ActiveWindow
            | Action::ActiveMonitor
            | Action::LastRegion
            | Action::ScrollingCapture
            | Action::ScreenRecorder
            | Action::ScreenRecorderGif
            | Action::Ocr
            | Action::RemoveBackground
            | Action::AnalyzeImage
    )
}

fn on_dispatch(action: Action, cx: &App) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let dispatch = cx.global::<UiState>().services.dispatch.clone();
    move |_, window, cx| {
        if hides_window(action) {
            crate::vanish::then_dispatch(action, dispatch.clone(), window, cx);
        } else {
            dispatch(action);
        }
    }
}

fn open_path(path: std::path::PathBuf, reveal: bool, cx: &App) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let shell = cx.global::<UiState>().services.shell.clone();
    move |_, _, _| {
        let r = if reveal { shell.reveal(&path) } else { shell.open_path(&path) };
        if let Err(e) = r {
            tracing::warn!("open {}: {e}", path.display());
        }
    }
}

fn sidebar(cx: &App) -> gpui::Stateful<Div> {
    let t = cx.theme();
    let hover = t.secondary_hover;
    let new_capture = widgets::clickable(
        div()
            .id("new-capture")
            .h(theme::CONTROL_H)
            .px(space::S4)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(space::S2)
            .rounded(radius::PILL)
            .border_1()
            .border_color(gpui::transparent_black())
            .bg(t.secondary)
            .text_color(t.secondary_foreground)
            .font_weight(FontWeight::MEDIUM)
            .text_size(text::LABEL)
            .hover(move |s| s.bg(hover))
            .child(widgets::icon(IconName::Plus, t.secondary_foreground))
            .child("New capture"),
        on_dispatch(Action::RectangleRegion, cx),
        cx,
    );

    let nav = |id: &'static str, glyph, label: &'static str, action: Action| {
        widgets::nav_row(id, glyph, label, false, on_dispatch(action, cx), cx)
    };

    div()
        .id("sidebar")
        .w(theme::SIDEBAR_W)
        .h_full()
        .flex_none()
        // A short window scrolls the rows rather than cutting off Settings.
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(2.))
        .p(space::S3)
        .pt(space::S1)
        .child(new_capture)
        .child(div().h(space::S3))
        .child(widgets::nav_row("nav-home", IconName::House, "Home", true, |_, _, _| {}, cx))
        .child(nav("nav-history", IconName::LayoutGrid, "History", Action::OpenHistory))
        .child(nav("nav-folder", IconName::FolderOpen, "Screenshots", Action::OpenScreenshotsFolder))
        .child(widgets::nav_group("Edit", cx))
        .child(nav("nav-editor", IconName::Image, "Image editor", Action::ImageEditor))
        .child(nav("nav-effects", IconName::Sparkles, "Effects", Action::ImageEffects))
        .child(nav("nav-picker", IconName::Pipette, "Color picker", Action::ColorPicker))
        .child(widgets::nav_menu_row("nav-tools", IconName::Wrench, "More tools", more_tools(cx), cx))
        .child(widgets::nav_group("AI tools", cx))
        .child(nav("nav-ocr", IconName::ScanLine, "Read text (OCR)", Action::Ocr))
        .child(nav("nav-rembg", IconName::WandSparkles, "Remove background", Action::RemoveBackground))
        .child(nav("nav-analyze", IconName::Eye, "Analyze image", Action::AnalyzeImage))
        .child(div().flex_1())
        .child(nav("nav-settings", IconName::Settings, "Settings", Action::OpenSettings))
}

/// The tools with no row of their own, by kind. Each opens the window its shortcut opens.
const MORE_TOOLS: [&[Action]; 4] = [
    &[
        Action::PhotoEditor,
        Action::ImageBeautifier,
        Action::ImageViewer,
        Action::ImageComparer,
        Action::ImageCombiner,
        Action::ImageSplitter,
        Action::ImageResizer,
        Action::ImageConverter,
        Action::ImageWatermark,
        Action::ImageThumbnailer,
        Action::IconConverter,
    ],
    &[Action::VideoConverter, Action::VideoTrimmer, Action::VideoThumbnailer, Action::GifMaker, Action::GifTrimmer],
    &[Action::Ruler, Action::QrCode, Action::QrCodeScanRegion, Action::PinToScreenFromFile, Action::MonitorTest],
    &[Action::HashCheck, Action::Metadata, Action::StripMetadata, Action::IndexFolder, Action::ClipboardViewer, Action::NetworkMonitor],
];

fn more_tools(cx: &App) -> Vec<widgets::Choice> {
    let mut items = Vec::new();
    for group in MORE_TOOLS {
        if !items.is_empty() {
            items.push(widgets::Choice::new("", false, |_, _, _| {}));
        }
        items.extend(group.iter().map(|&a| widgets::Choice::new(crate::i18n::action_label(a), false, on_dispatch(a, cx))));
    }
    items
}

struct CaptureCard {
    id: &'static str,
    glyph: IconName,
    title: &'static str,
    hint: &'static str,
    action: Action,
}

const CAPTURES: [CaptureCard; 8] = [
    CaptureCard {
        id: "cap-region",
        glyph: IconName::Crop,
        title: "Region",
        hint: "Drag to select an area",
        action: Action::RectangleRegion,
    },
    CaptureCard {
        id: "cap-screen",
        glyph: IconName::Monitor,
        title: "Full screen",
        hint: "Every monitor at once",
        action: Action::PrintScreen,
    },
    CaptureCard { id: "cap-window", glyph: IconName::AppWindow, title: "Window", hint: "The active window", action: Action::ActiveWindow },
    CaptureCard {
        id: "cap-last",
        glyph: IconName::SquareDashed,
        title: "Last region",
        hint: "Repeat the previous area",
        action: Action::LastRegion,
    },
    CaptureCard {
        id: "cap-monitor",
        glyph: IconName::SquareDashedMousePointer,
        title: "Monitor",
        hint: "Active window's screen",
        action: Action::ActiveMonitor,
    },
    CaptureCard {
        id: "cap-scroll",
        glyph: IconName::ScanLine,
        title: "Scrolling",
        hint: "A long page, stitched",
        action: Action::ScrollingCapture,
    },
    CaptureCard {
        id: "rec-video",
        glyph: IconName::Video,
        title: "Record video",
        hint: "Pick an area, then record",
        action: Action::ScreenRecorder,
    },
    CaptureCard {
        id: "rec-gif",
        glyph: IconName::Film,
        title: "Record GIF",
        hint: "Pick an area, then record",
        action: Action::ScreenRecorderGif,
    },
];

fn capture_card(c: &CaptureCard, featured: bool, hotkeys: &[(KeyChord, Action)], cx: &App) -> AnyElement {
    let t = cx.theme();
    let wash = theme::extra(cx).wash;
    // A 32px tile: the shared 36px tile, shrunk for these compact cards.
    let tile = widgets::icon_tile(c.glyph, featured, cx).size(px(32.)).rounded(radius::SM + px(2.));
    let mut top = div().flex().items_start().justify_between().gap(space::S2).child(tile);
    let group = SharedString::from(format!("{}-group", c.id));
    if let Some(keys) = crate::presenters::hotkeys::hotkey_keys(hotkeys, c.action, crate::host_os()) {
        top = top.child(widgets::kbd(keys, cx));
    } else {
        // No shortcut yet: a quiet way to add one, shown when the card is hovered or reached by Tab.
        let open = |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            crate::settings_window::open_on(crate::settings_window::Link::Shortcuts, cx)
        };
        let link = div()
            .id(SharedString::from(format!("{}-set-key", c.id)))
            .h(px(20.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(radius::SM)
            .border_1()
            .border_color(gpui::transparent_black())
            .text_size(text::SMALL)
            .text_color(t.muted_foreground)
            .hover({
                let fg = t.foreground;
                move |s| s.text_color(fg)
            })
            .opacity(0.)
            .group_hover(group.clone(), |s| s.opacity(1.))
            .focus_visible(|s| s.opacity(1.))
            .child("Set shortcut");
        top = top.child(widgets::clickable(
            link,
            move |e, w, cx| {
                cx.stop_propagation();
                open(e, w, cx)
            },
            cx,
        ));
    }
    let el =
        widgets::card(cx).id(c.id).group(group).flex().flex_col().gap(space::S3).p(space::S4).hover(move |s| s.bg(wash)).child(top).child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(text::BODY).font_weight(FontWeight::MEDIUM).child(c.title))
                .child(div().truncate().text_size(text::LABEL).text_color(t.muted_foreground).child(c.hint)),
        );
    widgets::clickable(el, on_dispatch(c.action, cx), cx).into_any_element()
}

fn tone(status: laqta_ports::TaskStatus) -> Tone {
    match status_tone(status) {
        StatusTone::Neutral => Tone::Neutral,
        StatusTone::Busy => Tone::Busy,
        StatusTone::Success => Tone::Success,
        StatusTone::Danger => Tone::Danger,
    }
}

/// The card surface of the library: a step above the page.
fn library_surface(cx: &App) -> gpui::Hsla {
    theme::extra(cx).surface
}

/// The icon for an item with no thumbnail.
fn glyph_icon(g: CardGlyph) -> IconName {
    match g {
        CardGlyph::Image => IconName::Image,
        CardGlyph::Text => IconName::Type,
        CardGlyph::File => IconName::File,
        CardGlyph::Video => IconName::Video,
        CardGlyph::Link => IconName::Link,
    }
}

/// Whether a task has finished, so its row can be dismissed.
fn settled(status: laqta_ports::TaskStatus) -> bool {
    matches!(status, laqta_ports::TaskStatus::Completed | laqta_ports::TaskStatus::Failed | laqta_ports::TaskStatus::Stopped)
}

impl MainWindow {
    /// Tasks still running, or that failed; finished ones show up in the library instead.
    fn activity(&self, cx: &App) -> Option<Div> {
        let t = cx.theme();
        let rows: Vec<_> = self.tasks.read(cx).rows().iter().filter(|r| status_tone(r.status) != StatusTone::Success).cloned().collect();
        if rows.is_empty() {
            return None;
        }
        // Running tasks and those that ended without a result are listed under their own headings.
        let new_list = || widgets::card(cx).p(space::S1).flex().flex_col().gap(px(2.));
        let (mut running, mut ended) = (None::<Div>, None::<Div>);
        for (i, r) in rows.iter().enumerate() {
            let label = status_label(r.status);
            let detail = r.error.clone().unwrap_or_else(|| r.detail.clone());
            let mut text_col = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().truncate().text_size(text::ROW).font_weight(FontWeight::MEDIUM).child(r.title.clone()));
            // The badge already says the status; repeat the detail only when it adds something.
            if detail != label && !detail.is_empty() {
                let color = if r.error.is_some() { t.danger } else { t.muted_foreground };
                text_col = text_col.child(div().truncate().text_size(text::CAPTION).text_color(color).child(detail));
            }
            let list = if settled(r.status) { &mut ended } else { &mut running };
            *list = Some(
                list.take().unwrap_or_else(new_list).child(
                    div()
                        .id(SharedString::from(format!("task-{i}")))
                        .flex()
                        .items_center()
                        .gap(space::S3)
                        .px(space::S4)
                        .py(space::S3)
                        .child(text_col)
                        .child(widgets::badge(label, tone(r.status), cx))
                        .when(r.uploading, |d| {
                            let (app, id) = (cx.global::<UiState>().services.app.clone(), r.id);
                            d.child(widgets::icon_button(
                                SharedString::from(format!("task-stop-{i}")),
                                IconName::CircleStop,
                                "Stop upload",
                                false,
                                move |_, _, _| {
                                    app.stop(id);
                                },
                                cx,
                            ))
                        })
                        .when(settled(r.status), |d| {
                            // A failed or stopped task stays until it is dismissed, so its reason can be read.
                            let (tasks, id) = (self.tasks.clone(), r.id);
                            d.child(widgets::icon_button(
                                SharedString::from(format!("task-dismiss-{i}")),
                                IconName::CircleX,
                                "Dismiss",
                                false,
                                move |_, _, cx| {
                                    tasks.update(cx, |t, cx| {
                                        t.dismiss(id);
                                        cx.notify();
                                    })
                                },
                                cx,
                            ))
                        }),
                ),
            );
        }
        let group = |title: &'static str, list: Option<Div>| {
            list.map(|l| div().flex().flex_col().child(widgets::group_title(title, cx).pb(space::S3)).child(l))
        };
        Some(div().flex().flex_col().gap(space::S8).children(group("In progress", running)).children(group("Didn't finish", ended)))
    }

    fn library_header(&self, cx: &mut Context<Self>) -> Div {
        let t = cx.theme().clone();
        let wash = theme::extra(cx).wash;
        let view_button = |id: &'static str, glyph: IconName, grid: bool, tip: &'static str, this: &Self, cx: &mut Context<Self>| {
            let on = this.grid == grid;
            div()
                .id(id)
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius::PILL)
                .when(on, |d| d.bg(t.accent))
                .hover(move |s| s.bg(wash))
                .cursor_pointer()
                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.grid = grid;
                    cx.notify();
                }))
                .child(widgets::icon(glyph, if on { t.foreground } else { t.muted_foreground }))
        };
        // The same segmented control as History's filters.
        let segments = LibraryTab::ALL
            .into_iter()
            .map(|tab| widgets::Segment {
                id: SharedString::from(format!("lib-tab-{}", tab.label())),
                label: tab.label().into(),
                selected: self.tab == tab,
                on_click: Box::new(cx.listener(move |this, _, _, cx| {
                    this.tab = tab;
                    this.reload(cx);
                })),
            })
            .collect();
        let tabs = widgets::segmented(segments, cx);
        let see_all = widgets::pill("see-all", "See all", Pill::Ghost, false, on_dispatch(Action::OpenHistory, cx), cx);
        div()
            .flex()
            .flex_col()
            .gap(space::S4)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S2)
                    .child(div().font_family(text::HEADING_FONT).font_weight(FontWeight::MEDIUM).text_size(px(24.)).child("Library"))
                    .children(self.flash.render(cx.listener(|this, _, _, cx| Flash::dismiss(this, cx)), cx).map(|n| n.pl(space::S3)))
                    .child(div().flex_1())
                    .child(div().w(px(220.)).child(Input::new(&self.search).prefix(widgets::icon(IconName::Search, t.muted_foreground))))
                    .child(view_button("view-grid", IconName::LayoutGrid, true, "Grid", self, cx))
                    .child(view_button("view-list", IconName::List, false, "List", self, cx))
                    .child(see_all),
            )
            .child(tabs)
    }

    fn library(&self, cols: u16, capture_key: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let query = self.search.read(cx).value().to_string();
        let state = library::list_state(self.loaded, self.library.len(), &query, self.load_error.as_deref(), capture_key);
        if let library::ListState::Empty { hint } = &state {
            // Each tab says what it collects; Recent names the capture shortcut.
            let (title, body) = self.tab.empty_text();
            let body = if self.tab == LibraryTab::Recent { hint.clone() } else { body.to_string() };
            return widgets::card(cx).child(widgets::empty_state(IconName::Images, title, body, cx)).into_any_element();
        }
        let search = self.search.clone();
        if let Some(shown) = widgets::list_state(
            &state,
            "No captures yet",
            cx.listener(move |_, _, window, cx| search.update(cx, |s, cx| s.set_value("", window, cx))),
            cx.listener(|this, _, _, cx| this.reload(cx)),
            cx,
        ) {
            return widgets::card(cx).child(shown).into_any_element();
        }
        let surface = library_surface(cx);
        let wash = theme::extra(cx).wash;
        if !self.grid {
            let mut list = div().flex().flex_col().gap(px(2.)).p(space::S1).rounded(radius::CARD).bg(surface);
            for c in &self.library {
                list = list.child(self.list_row(c, cx));
            }
            return list.into_any_element();
        }
        let mut grid = div().grid().grid_cols(cols).gap(space::S4);
        for c in &self.library {
            let group = SharedString::from(format!("lib-{}", c.id));
            let image = c.thumbnail.as_deref().and_then(|p| thumbnails::get(p, cx));
            let thumb = div()
                .relative()
                .w_full()
                .h(px(150.))
                .rounded(radius::LG)
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .when(image.is_none() || c.missing, |d| d.bg(t.foreground.opacity(0.04)))
                .child(match image {
                    Some(image) if !c.missing => {
                        img(image).size_full().rounded(radius::LG).object_fit(gpui::ObjectFit::Cover).into_any_element()
                    }
                    _ if c.missing => div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(space::S2)
                        .child(widgets::icon(IconName::TriangleAlert, t.warning).size(px(24.)))
                        .child(div().text_size(text::SMALL).text_color(t.muted_foreground).child("File not found"))
                        .into_any_element(),
                    _ => widgets::icon(glyph_icon(c.glyph), t.muted_foreground).size(px(28.)).into_any_element(),
                })
                .child(self.overlay_actions(c, &group, false, cx));
            let mut card = div()
                .id(SharedString::from(format!("lib-card-{}", c.id)))
                .group(group.clone())
                .flex()
                .flex_col()
                .p(space::S2)
                .rounded(radius::CARD)
                .bg(surface)
                .border_1()
                .border_color(gpui::transparent_black())
                .hover(move |s| s.bg(surface.blend(wash)))
                .child(thumb)
                .child(
                    div()
                        .px(space::S2)
                        .pt(px(10.))
                        .pb(space::S1)
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().truncate().text_size(text::ROW).font_weight(FontWeight::MEDIUM).child(c.label.clone()))
                        .child(div().truncate().text_size(text::SMALL).text_color(t.muted_foreground).child(if c.path.is_some() {
                            c.meta.clone()
                        } else {
                            when_meta(c)
                        })),
                );
            let name = SharedString::from(c.name.clone());
            card = card.tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(name.clone()).build(window, cx));
            if let Some(open) = open_card(c, cx).filter(|_| !c.missing) {
                card = widgets::clickable(card, open, cx);
            }
            grid = grid.child(card);
        }
        grid.into_any_element()
    }

    /// Removes a history entry; nothing on disk changes.
    fn remove(&mut self, id: i64, cx: &mut Context<Self>) {
        let write = cx.global::<UiState>().services.app.history_delete(id);
        let task = cx.background_spawn(async move { write.await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => this.flash("Removed from history", cx),
                    Err(e) => {
                        tracing::warn!("remove from history: {e}");
                        let n = crate::presenters::notice::Notice::failure_text("Couldn't remove it from history", &e);
                        Flash::notice(this, n, cx)
                    }
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Hover actions in the corner of a thumbnail.
    fn overlay_actions(&self, c: &LibraryCard, group: &SharedString, in_row: bool, cx: &mut Context<Self>) -> Div {
        let mut bar = div().flex().flex_wrap().justify_end().gap(space::S1);
        // The destructive button sits alone in the other corner, away from Copy and Edit. On a card
        // that is the bottom one: six buttons don't fit across the narrowest card, so they wrap.
        let corner = |bar: Div, remove: Option<AnyElement>| {
            if in_row {
                return div()
                    .absolute()
                    .top(space::S2)
                    .left(space::S2)
                    .right(space::S2)
                    .flex()
                    .justify_between()
                    .child(div().children(remove))
                    .child(bar);
            }
            div()
                .absolute()
                .inset_0()
                .p(space::S2)
                .flex()
                .flex_col()
                .justify_between()
                .child(bar.w_full())
                .child(div().flex().children(remove))
        };
        // Removing only drops the history entry; the file stays on disk.
        let id = c.id;
        let remove = widgets::overlay_button(
            group,
            SharedString::from(format!("lib-remove-{}", c.id)),
            IconName::Trash,
            "Remove from history",
            cx.listener(move |this, _, _, cx| this.remove(id, cx)),
            cx,
        );
        if c.missing {
            return corner(bar, Some(remove));
        }
        if let Some(path) = c.path.clone() {
            let p = path.clone();
            bar = bar.child(widgets::overlay_button(
                group,
                SharedString::from(format!("lib-copy-{}", c.id)),
                IconName::Copy,
                if c.is_image { "Copy image" } else { "Copy path" },
                cx.listener(move |this, _, _, cx| this.copy_item(p.clone(), cx)),
                cx,
            ));
            if c.glyph == CardGlyph::Video {
                let gif = path.clone();
                bar = bar.child(widgets::overlay_button(
                    group,
                    SharedString::from(format!("lib-gif-{}", c.id)),
                    IconName::Film,
                    "Make a GIF",
                    move |_, _, cx| crate::tools_window::open(laqta_ports::ToolKind::GifMaker, vec![gif.clone()], cx),
                    cx,
                ));
            }
            if c.is_image {
                let (edit, text, pin) = (path.clone(), path.clone(), path.clone());
                bar = bar
                    .child(widgets::overlay_button(
                        group,
                        SharedString::from(format!("lib-edit-{}", c.id)),
                        IconName::SquarePen,
                        "Open in editor",
                        move |_, _, cx| crate::editor_window::open_file(Some(edit.clone()), cx),
                        cx,
                    ))
                    .child(widgets::overlay_button(
                        group,
                        SharedString::from(format!("lib-text-{}", c.id)),
                        IconName::ScanText,
                        "Copy text",
                        cx.listener(move |this, _, _, cx| this.text_item(text.clone(), cx)),
                        cx,
                    ))
                    .child(widgets::overlay_button(
                        group,
                        SharedString::from(format!("lib-pin-{}", c.id)),
                        IconName::Pin,
                        "Pin to screen",
                        cx.listener(move |this, _, _, cx| {
                            this.with_image(pin.clone(), cx, |_, image, cx| crate::pin_window::pin(image, cx))
                        }),
                        cx,
                    ));
            }
            bar = bar.child(widgets::overlay_button(
                group,
                SharedString::from(format!("lib-folder-{}", c.id)),
                IconName::FolderOpen,
                "Show in folder",
                open_path(path, true, cx),
                cx,
            ));
        }
        // A shortened upload copies its short link, as the clipboard got after the upload.
        if let Some(url) = c.short_url.clone().or_else(|| c.url.clone()) {
            let tip = if c.short_url.is_some() { "Copy short link" } else { "Copy link" };
            bar = bar.child(widgets::overlay_button(
                group,
                SharedString::from(format!("lib-link-{}", c.id)),
                IconName::Link,
                tip,
                cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
                    this.flash("Copied the link", cx);
                }),
                cx,
            ));
        }
        corner(bar, Some(remove))
    }

    fn list_row(&self, c: &LibraryCard, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let wash = theme::extra(cx).wash;
        let group = SharedString::from(format!("lib-row-{}", c.id));
        let thumb = div()
            .w(px(64.))
            .h(px(40.))
            .flex_none()
            .rounded(radius::SM)
            .overflow_hidden()
            .bg(t.foreground.opacity(0.04))
            .flex()
            .items_center()
            .justify_center()
            .child(match c.thumbnail.as_deref().and_then(|p| thumbnails::get(p, cx)) {
                _ if c.missing => widgets::icon(IconName::TriangleAlert, t.warning).into_any_element(),
                Some(image) => img(image).size_full().rounded(radius::SM).object_fit(gpui::ObjectFit::Cover).into_any_element(),
                None => widgets::icon(glyph_icon(c.glyph), t.muted_foreground).into_any_element(),
            });
        let meta = if c.missing { format!("File not found · {}", when_meta(c)) } else { when_meta(c) };
        let mut row = div()
            .id(SharedString::from(format!("lib-li-{}", c.id)))
            .group(group.clone())
            .relative()
            .flex()
            .items_center()
            .gap(space::S3)
            .p(space::S2)
            .pr(space::S3)
            .rounded(radius::XL)
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(move |s| s.bg(wash))
            .child(thumb)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().truncate().text_size(text::ROW).font_weight(FontWeight::MEDIUM).child(c.name.clone()))
                    .child(div().truncate().text_size(text::SMALL).text_color(t.muted_foreground).child(meta)),
            )
            .child(self.overlay_actions(c, &group, true, cx).relative().top(px(0.)).right(px(0.)));
        // A card whose file is gone has nothing to open, as in the grid.
        if !c.missing
            && let Some(open) = open_card(c, cx)
        {
            row = widgets::clickable(row, open, cx);
        }
        row.into_any_element()
    }
}

/// "Today 21:35 · 1192×488 · 43.0 KB".
fn when_meta(c: &LibraryCard) -> String {
    if c.meta.is_empty() { c.when.clone() } else { format!("{} · {}", c.when, c.meta) }
}

/// Clicking a card opens the file, or the link for link-only items.
fn open_card(c: &LibraryCard, cx: &App) -> Option<widgets::OnClick> {
    if let Some(path) = c.path.clone() {
        return Some(Box::new(open_path(path, false, cx)));
    }
    let url = c.url.clone()?;
    let shell = cx.global::<UiState>().services.shell.clone();
    Some(Box::new(move |_, _, _| {
        let _ = shell.open_url(&url);
    }))
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        // Content width decides the grid columns, so a narrow window reflows instead of squeezing.
        let content_w = f32::from(window.viewport_size().width) - f32::from(theme::SIDEBAR_W) - 2. * f32::from(space::S10);
        let capture_cols = if content_w >= 700. { 4 } else { 2 };
        // Library cards are at least 200px wide; a wide window shows a sixth column, not wider cards.
        let library_cols = ((content_w.min(1280.) + 16.) / 216.).floor().clamp(2., 6.) as u16;

        let settings = cx.global::<UiState>().services.app.settings();
        let hotkeys = settings.hotkey_bindings();
        // Where captures go and what runs after them, with a way to change it.
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let status = div()
            .pt(space::S3)
            .flex()
            .items_center()
            .gap(space::S2)
            .text_size(text::LABEL)
            .text_color(t.muted_foreground)
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(t.foreground).child("After capture"))
            .child(div().min_w_0().truncate().child(after_capture::summary(&settings, home.as_deref())))
            .child(widgets::pill(
                "after-change",
                "Change",
                Pill::Ghost,
                true,
                |_, _, cx| crate::settings_window::open_on(crate::settings_window::Link::AfterCapture, cx),
                cx,
            ));
        let mut grid = div().grid().grid_cols(capture_cols).gap(space::S3);
        for (i, c) in CAPTURES.iter().enumerate() {
            grid = grid.child(capture_card(c, i == 0, &hotkeys, cx));
        }

        // Uploading is occasional, so it is one quiet line: two small buttons and the drop hint.
        // The whole window takes dropped files and tints while something is dragged over it.
        let upload = div()
            .flex()
            .items_center()
            .gap(space::S2)
            .child(widgets::icon(IconName::CloudUpload, t.muted_foreground).size(px(16.)))
            .child(widgets::pill("up-file", "Upload file", Pill::Default, true, on_dispatch(Action::FileUpload, cx), cx))
            .child(widgets::pill("up-clip", "From clipboard", Pill::Default, true, on_dispatch(Action::ClipboardUpload, cx), cx))
            .child(div().min_w_0().truncate().text_size(text::SMALL).text_color(t.muted_foreground).child("or drop files anywhere here"));

        let activity = self.activity(cx);
        let header = self.library_header(cx);
        let capture_key = hotkey_label(&hotkeys, Action::PrintScreen, crate::host_os());
        let library = self.library(library_cols, capture_key.as_deref(), cx);
        let lower = div()
            .flex()
            .flex_col()
            .gap(space::S10)
            .children(activity)
            .child(div().flex().flex_col().gap(space::S5).child(header).child(library));

        let content = div().id("main-content").flex_1().min_w_0().h_full().overflow_y_scrollbar().child(
            div()
                .max_w(px(1360.))
                .mx_auto()
                .px(space::S10)
                .pt(space::S8)
                .pb(space::S10)
                .flex()
                .flex_col()
                .child(widgets::page_title("Capture", "Grab a region, a window or the whole screen. Every capture lands in History.", cx))
                .child(status)
                .child(div().pt(space::S8).child(grid))
                .child(div().pt(space::S4).child(upload))
                .child(div().pt(space::S10).child(lower)),
        );

        let app = cx.global::<UiState>().services.app.clone();
        let drop_tint = t.drop_target;
        let view = cx.entity().downgrade();
        widgets::tab_keys(crate::chrome::rounded(widgets::page(cx), window).bg(t.sidebar), &self.focus)
            .text_size(text::BODY)
            .id("main-drop")
            .drag_over::<gpui::ExternalPaths>(move |style, _, _, _| style.bg(drop_tint))
            .on_drop(move |paths: &gpui::ExternalPaths, _, cx| {
                // Through `dispatch`, which asks before a large batch, as the other upload routes do.
                let (app, paths, view) = (app.clone(), paths.paths().to_vec(), view.clone());
                let work = cx.background_spawn(async move {
                    let count = paths.len();
                    let result = app.dispatch_with(laqta_domain::Action::FileUpload, laqta_app::ActionInput::Files(paths), None).await;
                    match &result {
                        Ok(_) => tracing::info!(count, "dropped files submitted for upload"),
                        Err(e) => tracing::warn!("dropped files not uploaded: {e}"),
                    }
                    result.is_ok()
                });
                cx.spawn(async move |cx| {
                    let ok = work.await;
                    let _ = view.update(cx, |this, cx| {
                        if ok {
                            // A drop that worked answers an earlier one that failed.
                            Flash::clear_failure(this, cx);
                        } else {
                            Flash::fail(this, "Couldn't upload the dropped files", cx);
                        }
                    });
                })
                .detach();
            })
            .child(chrome::TitleBar::new().leading(chrome::wordmark(), theme::SIDEBAR_W))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(sidebar(cx))
                    .child(chrome::sheet(window, cx).flex_1().min_w_0().h_full().flex().child(content)),
            )
    }
}

#[cfg(test)]
mod tests {
    use laqta_domain::action::ActionCategory;

    use super::*;

    #[test]
    fn every_tool_has_a_way_in_from_the_main_window() {
        let rows =
            [Action::ImageEditor, Action::ImageEffects, Action::ColorPicker, Action::Ocr, Action::RemoveBackground, Action::AnalyzeImage];
        // Pins and the screen color picker have their own ways in; the window tools act on the active window,
        // which is this one; the highlighter is for recordings.
        let elsewhere = [
            Action::ScreenColorPicker,
            Action::PinToScreen,
            Action::PinToScreenFromScreen,
            Action::PinToScreenFromClipboard,
            Action::PinToScreenCloseAll,
            Action::QrCodeDecodeFromScreen,
            Action::BorderlessWindow,
            Action::ActiveWindowBorderless,
            Action::ActiveWindowTopMost,
            Action::InspectWindow,
            Action::MouseHighlighter,
        ];
        let menu: Vec<Action> = MORE_TOOLS.iter().flat_map(|g| g.iter().copied()).collect();
        for action in Action::ALL.iter().copied().filter(|a| a.category() == ActionCategory::Tools) {
            let places = [rows.contains(&action), menu.contains(&action), elsewhere.contains(&action)];
            assert_eq!(places.iter().filter(|p| **p).count(), 1, "{action:?}");
        }
    }
}
