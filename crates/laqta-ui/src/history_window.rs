//! The history view: search, images-only filter, paging, and per-item actions. Reads history
//! through `laqta-library` on a background thread; rows come from the history presenter.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, WindowOptions, div,
    img, prelude::FluentBuilder as _, px, size,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Root};

use laqta_domain::Bitmap;

use crate::assets::IconName;
use crate::flash::{Flash, HasFlash};
use crate::presenters::history::{self, HistoryRow, PAGE_SIZE};
use crate::presenters::library::CardGlyph;
use crate::runtime::{UiState, activate};
use crate::theme::{self, radius, space, text};
use crate::thumbnails;
use crate::widgets::{self, Pill};

pub(crate) fn open(images_only: bool, cx: &mut App) {
    let open = if images_only { cx.global::<UiState>().image_history } else { cx.global::<UiState>().history };
    if activate(open, cx) {
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(crate::chrome::centered(1080., 740., cx)),
        window_min_size: Some(size(px(640.), px(420.))),
        titlebar: Some(crate::chrome::titlebar(if images_only { "Laqta image history" } else { "Laqta history" })),
        window_decorations: crate::chrome::decorations(),
        app_owns_titlebar_drag: true,
        app_id: Some(crate::APP_ID.into()),
        ..Default::default()
    };
    match cx.open_window(options, |window, cx| {
        crate::runtime::dismiss_on_escape(window, cx);
        let view = cx.new(|cx| HistoryWindow::new(images_only, window, cx));
        let focus = view.read(cx).focus.clone();
        let root = cx.new(|cx| Root::new(view, window, cx));
        // Focus the page after Root, which takes focus when it is built, so Tab reaches it.
        window.focus(&focus, cx);
        root
    }) {
        Ok(handle) => {
            let state = cx.global_mut::<UiState>();
            *(if images_only { &mut state.image_history } else { &mut state.history }) = Some(handle.into());
        }
        Err(e) => tracing::error!("history window failed: {e:#}"),
    }
}

struct HistoryWindow {
    search: Entity<InputState>,
    tags: Entity<InputState>,
    editing_tags: Option<i64>,
    grid: bool,
    stats: String,
    images_only: bool,
    page: u32,
    rows: Vec<HistoryRow>,
    /// Whether anything comes after this page.
    more: bool,
    /// Counts queries, so only the newest one fills the list when an older one answers late.
    reloads: u64,
    /// The task list's count of library changes at the last reload.
    library_generation: u64,
    error: Option<String>,
    /// History is turned off in Settings: nothing to load, and nothing failed.
    off: bool,
    /// Whether the first query has returned, so an empty list before it reads "Loading…", not "No captures yet".
    loaded: bool,
    /// A short confirmation ("Copied", "Removed from history") shown under the title for a moment.
    flash: Flash,
    focus: FocusHandle,
}

impl HasFlash for HistoryWindow {
    fn flash(&mut self) -> &mut Flash {
        &mut self.flash
    }
}

impl HistoryWindow {
    fn new(images_only: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search by name, link or #tag"));
        let tags = cx.new(|cx| InputState::new(window, cx).placeholder("Tags, separated by commas"));
        cx.subscribe(&search, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.page = 0;
                this.reload(cx);
            }
        })
        .detach();
        // Enter in the tags field saves them, as the Save tags button does.
        cx.subscribe(&tags, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.save_tags(cx);
            }
        })
        .detach();
        crate::vanish::restore_on_activation(window, cx).detach();
        let tasks = cx.global::<UiState>().tasks.clone();
        let library_generation = tasks.read(cx).library_generation();
        cx.observe(&tasks, |this, tasks, cx| {
            let generation = tasks.read(cx).library_generation();
            if generation != this.library_generation {
                this.library_generation = generation;
                this.reload(cx);
            }
        })
        .detach();
        let mut this = HistoryWindow {
            search,
            tags,
            editing_tags: None,
            grid: images_only,
            stats: String::new(),
            images_only,
            page: 0,
            rows: Vec::new(),
            more: false,
            reloads: 0,
            library_generation,
            error: None,
            off: false,
            loaded: false,
            flash: Flash::default(),
            focus: cx.focus_handle(),
        };
        this.reload(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(store) = cx.global::<UiState>().services.history.clone() else {
            // Not a failure: the user turned history off. The body says so and links to the switch.
            self.off = true;
            self.loaded = true;
            return;
        };
        self.off = false;
        self.reloads += 1;
        let reload = self.reloads;
        let q = history::page_query(&self.search.read(cx).value(), self.images_only, self.page);
        let task = cx.background_spawn(async move {
            let rows = store.query(&q).map(|items| {
                items
                    .iter()
                    .map(|i| {
                        let mut row = history::row(i);
                        row.missing = row.path.as_ref().is_some_and(|p| !p.exists());
                        row
                    })
                    .collect::<Vec<_>>()
            });
            // A failed count leaves the list usable; the line says the totals are missing instead of going blank.
            let stats = store.stats().map(|s| history::stats_line(&s)).unwrap_or_else(|_| "Couldn't count the items".into());
            rows.map(|r| (r, stats))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                // A search or page the window has moved on from.
                if this.reloads != reload {
                    return;
                }
                this.loaded = true;
                match result {
                    // A removal emptied the last page: show the page before it instead.
                    Ok((rows, _)) if rows.is_empty() && this.page > 0 => {
                        this.page -= 1;
                        return this.reload(cx);
                    }
                    Ok((mut rows, stats)) => {
                        this.more = rows.len() > PAGE_SIZE as usize;
                        rows.truncate(PAGE_SIZE as usize);
                        this.rows = rows;
                        this.stats = stats;
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn edit_tags(&mut self, id: i64, current: &[String], window: &mut Window, cx: &mut Context<Self>) {
        self.editing_tags = Some(id);
        let text = current.join(", ");
        self.tags.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Puts `text` in the search and lists from the first page; `set_value` sends no Change event.
    fn set_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value(text.to_owned(), window, cx));
        self.page = 0;
        self.reload(cx);
    }

    fn save_tags(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.editing_tags.take() else { return };
        let typed = self.tags.read(cx).value().to_string();
        let tags = history::parse_tags(&typed);
        // The write goes through the app (off the UI thread); the list reloads once it is in.
        let write = cx.global::<UiState>().services.app.history_set_tags(id, tags);
        let task = cx.background_spawn(async move { write.await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    Flash::notice(this, crate::presenters::notice::Notice::failure_text("Couldn't save the tags", &e), cx);
                    // The editor opens again with what was typed, so a retry need not retype it.
                    if this.editing_tags.is_none() {
                        this.editing_tags = Some(id);
                    }
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Removes the history entry only; the file stays where it is.
    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let write = cx.global::<UiState>().services.app.history_delete(id);
        let task = cx.background_spawn(async move { write.await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => this.flash("Removed from history", cx),
                    Err(e) => {
                        Flash::notice(this, crate::presenters::notice::Notice::failure_text("Couldn't remove it from history", &e), cx)
                    }
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Shows `text` under the title for a moment.
    fn flash(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        Flash::show(self, text, cx);
    }
}

/// Opens a capture's file, or shows it in its folder, for the library and History alike. A file
/// that is gone, or that no app opens, says why in the window.
pub(crate) fn open_capture<V: HasFlash>(path: PathBuf, reveal: bool, cx: &mut Context<V>) {
    let services = &cx.global::<UiState>().services;
    let (shell, spawner) = (services.shell.clone(), services.spawner.clone());
    let file = path.clone();
    // A file that can't be looked at (no permission) is there as far as this goes: opening it says why.
    let there = crate::runtime::blocking(&spawner, move || Ok(file.try_exists().unwrap_or(true)));
    cx.spawn(async move |this, cx| {
        let there = there.await.unwrap_or(true);
        let _ = this.update(cx, |this, cx| {
            let opened = match (there, reveal) {
                (false, _) => Err("It may have been moved or deleted.".to_owned()),
                (true, true) => shell.reveal(&path).map_err(|e| e.to_string()),
                (true, false) => shell.open_path(&path).map_err(|e| e.to_string()),
            };
            if let Err(reason) = opened {
                let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                let title = format!("Couldn't open {name}");
                Flash::notice(this, crate::presenters::notice::Notice::failure_text(&title, &reason), cx);
            }
        });
    })
    .detach();
}

/// Reads and decodes an image file off the UI thread, then hands it to `then`, for the library and
/// History alike; a file that won't open says why in the window.
pub(crate) fn with_image<V: HasFlash>(path: PathBuf, cx: &mut Context<V>, then: impl FnOnce(&mut V, Bitmap, &mut Context<V>) + 'static) {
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

/// Opens a capture in the image editor, for the library and History alike.
pub(crate) fn edit_capture<V: HasFlash>(path: PathBuf, cx: &mut Context<V>) {
    with_image(path.clone(), cx, move |_, image, cx| crate::editor_window::open(Some(image), None, Some(path), cx));
}

/// Pins a capture to the screen, for the library and History alike.
pub(crate) fn pin_capture<V: HasFlash>(path: PathBuf, cx: &mut Context<V>) {
    with_image(path, cx, |_, image, cx| crate::pin_window::pin(image, cx));
}

/// Opens an upload's link in the browser, for the library and History alike; a failure says why.
pub(crate) fn open_link<V: HasFlash>(view: &mut V, url: &str, cx: &mut Context<V>) {
    if let Err(e) = cx.global::<UiState>().services.shell.open_url(url) {
        let notice = crate::presenters::notice::Notice::failure_text("Couldn't open the link", &e.to_string());
        Flash::notice(view, notice, cx);
    }
}

/// What copying `path` puts on the clipboard, as its button says it.
pub(crate) fn copy_label(path: &Path) -> &'static str {
    if is_picture(path) { "Copy image" } else { "Copy path" }
}

/// Copies a capture for the library and History alike: the picture of an image, read off the UI
/// thread, or the path of anything else.
pub(crate) fn copy_capture<V: HasFlash>(view: &mut V, path: PathBuf, cx: &mut Context<V>) {
    if !is_picture(&path) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.display().to_string()));
        Flash::show(view, "Copied the file path", cx);
        return;
    }
    let app = cx.global::<UiState>().services.app.clone();
    cx.spawn(async move |this, cx| {
        let result = app.copy_image_file(path).await;
        let _ = this.update(cx, |this, cx| match result {
            Ok(()) => Flash::show(this, "Copied the image", cx),
            Err(e) => Flash::notice(this, crate::presenters::notice::Notice::failure("Couldn't copy the image", &e), cx),
        });
    })
    .detach();
}

/// True for a file whose picture can be put on the clipboard.
pub(crate) fn is_picture(path: &Path) -> bool {
    let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or_default().to_ascii_lowercase();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff")
}

/// A 32px round ghost icon button with a tooltip. `danger` turns it red on hover.
fn icon_button(
    id: impl Into<SharedString>,
    glyph: IconName,
    label: &'static str,
    danger: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let t = cx.theme();
    let (hover_bg, hover_fg) = if danger { (t.danger.opacity(0.12), t.danger) } else { (theme::extra(cx).wash, t.foreground) };
    let el = div()
        .id(id.into())
        .size(px(32.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(radius::PILL)
        .border_1()
        .border_color(gpui::transparent_black())
        .text_color(t.muted_foreground)
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .child(gpui_component::Icon::new(glyph).size(px(16.)));
    widgets::clickable(el, on_click, cx).tooltip(move |window, cx| Tooltip::new(label).build(window, cx)).into_any_element()
}

impl Render for HistoryWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let x = theme::extra(cx);
        let wash = x.wash;

        let view_seg = |label: &'static str, grid: bool, this: &Self, cx: &mut Context<Self>| widgets::Segment {
            id: SharedString::from(format!("view-{label}")),
            label: label.into(),
            selected: this.grid == grid,
            on_click: Box::new(cx.listener(move |this, _, _, cx| {
                this.grid = grid;
                cx.notify();
            })),
        };
        let kind_seg = |label: &'static str, images: bool, this: &Self, cx: &mut Context<Self>| widgets::Segment {
            id: SharedString::from(format!("kind-{label}")),
            label: label.into(),
            selected: this.images_only == images,
            on_click: Box::new(cx.listener(move |this, _, _, cx| {
                this.images_only = images;
                this.page = 0;
                this.reload(cx);
            })),
        };
        let views = vec![view_seg("List", false, self, cx), view_seg("Grid", true, self, cx)];
        let kinds = vec![kind_seg("All", false, self, cx), kind_seg("Images", true, self, cx)];

        // The stats line doubles as the place a short confirmation appears; a failure gets its own
        // line below the title, in the danger tone with its reason and Dismiss.
        let failed = self.flash.current().is_some_and(|n| n.error);
        let subtitle: SharedString = match self.flash.current() {
            Some(n) if !n.error => n.title.clone().into(),
            _ => self.stats.clone().into(),
        };
        let failure = if failed { self.flash.render(cx.listener(|this, _, _, cx| Flash::dismiss(this, cx)), cx) } else { None };
        let header = div()
            .flex()
            .flex_col()
            .gap(space::S5)
            .px(space::S8)
            .pt(space::S4)
            .pb(space::S4)
            .child(widgets::page_title("History", subtitle, cx))
            .children(failure)
            // Search and filters have nothing to act on while history is off.
            .children((!self.off).then(|| {
                div()
                    .flex()
                    .items_center()
                    .gap(space::S3)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .max_w(px(480.))
                            .child(Input::new(&self.search).prefix(widgets::icon(IconName::Search, t.muted_foreground))),
                    )
                    .child(div().flex_1())
                    .child(widgets::segmented(kinds, cx))
                    .child(widgets::segmented(views, cx))
            }));

        let mut body = div().flex().flex_col().gap(space::S3);
        let query = self.search.read(cx).value().to_string();
        let state = if self.off {
            // Shown below instead of any list state.
            crate::presenters::library::ListState::Rows
        } else {
            crate::presenters::library::list_state(self.loaded, self.rows.len(), &query, self.error.as_deref(), None)
        };
        if self.off {
            let dispatch = cx.global::<UiState>().services.dispatch.clone();
            let off = widgets::empty_state(
                IconName::Database,
                "History is off",
                "Turn on Keep history in Settings → General. It starts with Laqta's next launch.",
                cx,
            )
            .child(div().pt(space::S3).child(widgets::pill(
                "history-open-settings",
                "Open settings",
                Pill::Default,
                false,
                move |_, _, _| dispatch(laqta_domain::Action::OpenSettings),
                cx,
            )));
            body = body.child(widgets::card(cx).child(off));
        }
        if !matches!(state, crate::presenters::library::ListState::Empty { .. } | crate::presenters::library::ListState::Rows) {
            let shown = widgets::list_state(
                &state,
                "No captures yet",
                cx.listener(|this, _, window, cx| this.set_search("", window, cx)),
                cx.listener(|this, _, _, cx| {
                    this.error = None;
                    this.reload(cx);
                }),
                cx,
            );
            body = body.children(shown.map(|s| widgets::card(cx).child(s)));
        }
        if matches!(state, crate::presenters::library::ListState::Empty { .. }) {
            let empty = {
                let dispatch = cx.global::<UiState>().services.dispatch.clone();
                widgets::empty_state(IconName::Images, "No captures yet", "Captures, recordings and uploads land here.", cx).child(
                    div().pt(space::S3).child(widgets::pill(
                        "empty-capture",
                        "Capture a region",
                        Pill::Primary,
                        false,
                        move |_, window, cx| {
                            crate::vanish::then_dispatch(laqta_domain::Action::RectangleRegion, dispatch.clone(), window, cx);
                        },
                        cx,
                    )),
                )
            };
            body = body.child(widgets::card(cx).child(empty));
        }
        if let Some(id) = self.editing_tags {
            let title = self.rows.iter().find(|r| r.id == id).map(|r| history::tags_title(&r.title)).unwrap_or_else(|| "Tags".into());
            body = body.child(
                widgets::card(cx)
                    .id("tags-editor")
                    .flex()
                    .items_center()
                    .gap(space::S3)
                    .p(space::S3)
                    .pl(space::S5)
                    .child(widgets::icon(IconName::Tag, t.muted_foreground))
                    .child(widgets::muted(title, cx))
                    .child(div().flex_1().child(Input::new(&self.tags)))
                    .child(widgets::pill(
                        "tags-cancel",
                        "Cancel",
                        Pill::Ghost,
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.editing_tags = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                    .child(widgets::pill(
                        "tags-save",
                        "Save tags",
                        Pill::Dark,
                        false,
                        cx.listener(|this, _, _, cx| this.save_tags(cx)),
                        cx,
                    )),
            );
        }

        // A thumbnail with a hairline ring; `r` is the corner radius.
        let thumb = |row: &HistoryRow, image: Option<std::sync::Arc<gpui::RenderImage>>, w: Option<f32>, h: f32, r: gpui::Pixels| {
            let mut frame = div()
                .h(px(h))
                .rounded(r)
                .bg(t.muted)
                .border_1()
                .border_color(x.ring)
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center();
            frame = match w {
                Some(w) => frame.w(px(w)).flex_none(),
                None => frame.w_full(),
            };
            match image {
                _ if row.missing => frame.child(widgets::icon(IconName::TriangleAlert, t.warning)),
                // The grid's cards are big enough for the video mark; the list's small ones are not.
                Some(image) if w.is_none() && row.glyph == crate::presenters::library::CardGlyph::Video => frame
                    .relative()
                    .child(img(image).size_full().rounded(r).object_fit(gpui::ObjectFit::Cover))
                    .child(widgets::video_badge()),
                Some(image) => frame.child(img(image).size_full().rounded(r).object_fit(gpui::ObjectFit::Cover)),
                None => frame.child(widgets::icon(crate::main_window::glyph_icon(row.glyph), t.muted_foreground)),
            }
        };

        // Rows only under the Rows state: an error replaces them, so stale rows never sit under it.
        let show_rows = matches!(state, crate::presenters::library::ListState::Rows) && !self.off;
        if self.grid && show_rows {
            let mut grid = div().grid().grid_cols(4).gap(space::S5);
            for r in &self.rows {
                let title = r.title.clone();
                let (id, group) = (r.id, SharedString::from(format!("g-group-{}", r.id)));
                // As on the list's rows: a file that is gone keeps only its removal.
                let mut bar = div().flex().justify_end().gap(space::S1);
                if let Some(path) = r.path.clone().filter(|_| !r.missing) {
                    let copy = path.clone();
                    bar = bar.child(widgets::overlay_button(
                        &group,
                        SharedString::from(format!("g-copy-{id}")),
                        IconName::Copy,
                        copy_label(&path),
                        cx.listener(move |this, _, _, cx| copy_capture(this, copy.clone(), cx)),
                        cx,
                    ));
                    if r.glyph == CardGlyph::Video {
                        let gif = path.clone();
                        bar = bar.child(widgets::overlay_button(
                            &group,
                            SharedString::from(format!("g-gif-{id}")),
                            IconName::Film,
                            "Make a GIF",
                            move |_, _, cx| crate::tools_window::open(laqta_ports::ToolKind::GifMaker, vec![gif.clone()], cx),
                            cx,
                        ));
                    }
                    if r.glyph == CardGlyph::Image {
                        let (edit, pin) = (path.clone(), path.clone());
                        bar = bar
                            .child(widgets::overlay_button(
                                &group,
                                SharedString::from(format!("g-edit-{id}")),
                                IconName::SquarePen,
                                "Open in editor",
                                cx.listener(move |_, _, _, cx| edit_capture(edit.clone(), cx)),
                                cx,
                            ))
                            .child(widgets::overlay_button(
                                &group,
                                SharedString::from(format!("g-pin-{id}")),
                                IconName::Pin,
                                "Pin to screen",
                                cx.listener(move |_, _, _, cx| pin_capture(pin.clone(), cx)),
                                cx,
                            ));
                    }
                    bar = bar.child(widgets::overlay_button(
                        &group,
                        SharedString::from(format!("g-folder-{id}")),
                        IconName::FolderOpen,
                        "Show in folder",
                        cx.listener(move |_, _, _, cx| open_capture(path.clone(), true, cx)),
                        cx,
                    ));
                }
                // As on the library's cards: an upload copies its link, the short one when there is one.
                if let Some(url) = r.short_url.clone().or_else(|| r.url.clone()) {
                    let tip = if r.short_url.is_some() { "Copy short link" } else { "Copy link" };
                    bar = bar.child(widgets::overlay_button(
                        &group,
                        SharedString::from(format!("g-link-{id}")),
                        IconName::Link,
                        tip,
                        cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
                            this.flash("Copied the link", cx);
                        }),
                        cx,
                    ));
                }
                let remove = widgets::overlay_button(
                    &group,
                    SharedString::from(format!("g-del-{id}")),
                    IconName::Trash,
                    "Remove from history (keeps the file)",
                    cx.listener(move |this, _, _, cx| this.delete(id, cx)),
                    cx,
                );
                let corner = div()
                    .absolute()
                    .inset_0()
                    .p(space::S2)
                    .flex()
                    .flex_col()
                    .justify_between()
                    .child(bar)
                    .child(div().flex().child(remove));
                let mut tile = div()
                    .id(SharedString::from(format!("g-{}", r.id)))
                    .group(group.clone())
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .p(space::S1)
                    .rounded(radius::LG)
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .hover(move |s| s.bg(wash))
                    .child(
                        div()
                            .relative()
                            .child(thumb(r, r.thumbnail.as_deref().and_then(|p| thumbnails::get(p, cx)), None, 132., radius::MD))
                            .child(corner),
                    )
                    .child(
                        div()
                            .px(space::S1)
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            // A link with no file is named by its link, as in the library; the time goes below.
                            .child(div().truncate().text_size(text::LABEL).font_weight(FontWeight::MEDIUM).child(if r.path.is_some() {
                                r.when.clone()
                            } else {
                                r.title.clone()
                            }))
                            .child(
                                div().truncate().text_size(text::SMALL).text_color(t.muted_foreground).child(
                                    r.missing
                                        .then(|| "File not found".to_owned())
                                        .into_iter()
                                        .chain(r.path.is_none().then(|| r.when.clone()))
                                        .chain([r.dimensions.clone(), r.size.clone()])
                                        .filter(|s| !s.is_empty())
                                        .collect::<Vec<_>>()
                                        .join(" · "),
                                ),
                            ),
                    );
                if let Some(path) = r.path.clone().filter(|_| !r.missing) {
                    tile = widgets::clickable(tile, cx.listener(move |_, _, _, cx| open_capture(path.clone(), false, cx)), cx);
                } else if let Some(url) = r.url.clone().filter(|_| r.path.is_none()) {
                    tile = widgets::clickable(tile, cx.listener(move |this, _, _, cx| open_link(this, &url, cx)), cx);
                }
                // The full file name lives in a tooltip; the time is the readable title.
                grid = grid.child(tile.tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx)));
            }
            body = body.child(grid);
        }

        if !self.grid && show_rows {
            let mut list = widgets::card(cx).p(space::S1).flex().flex_col().gap(px(2.));
            for r in &self.rows {
                let id = r.id;
                let gone = r.missing.then(|| "File not found".to_owned());
                let meta: Vec<String> =
                    gone.into_iter().chain([r.when.clone(), r.dimensions.clone(), r.size.clone()]).filter(|s| !s.is_empty()).collect();
                let group = SharedString::from(format!("row-{id}"));
                // Copy, Copy link and Open stay visible; the icon actions appear while the row is hovered.
                let mut hover_actions = div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .opacity(crate::theme::QUIET_OPACITY)
                    .group_hover(group.clone(), |s| s.opacity(1.));
                let mut actions = div().flex().flex_none().items_center().gap(space::S1);
                let line = div()
                    .id(SharedString::from(format!("row-{id}")))
                    .group(group.clone())
                    .flex()
                    .items_center()
                    .gap(space::S3)
                    .min_h(px(60.))
                    .px(space::S2)
                    .py(px(10.))
                    .rounded(radius::XL)
                    .hover(move |s| s.bg(wash))
                    .child(thumb(r, r.thumbnail.as_deref().and_then(|p| thumbnails::get(p, cx)), Some(64.), 40., radius::SM))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().truncate().text_size(text::ROW).font_weight(FontWeight::MEDIUM).child(r.title.clone()))
                            .child(div().truncate().text_size(text::LABEL).text_color(t.muted_foreground).child(meta.join(" · ")))
                            .when(!r.tags.is_empty(), |d| {
                                let mut chips = div().flex().gap(space::S1).pt(px(2.));
                                // A tag filters by itself, as typing it in the search does; a tag with a
                                // space can't be searched for, so its chip stays a label.
                                for tag in &r.tags {
                                    let query = format!("#{tag}");
                                    let chip = widgets::badge(query.clone(), widgets::Tone::Neutral, cx);
                                    if tag.contains(char::is_whitespace) {
                                        chips = chips.child(chip);
                                        continue;
                                    }
                                    let chip = chip
                                        .id(SharedString::from(format!("tag-{id}-{tag}")))
                                        .border_1()
                                        .border_color(gpui::transparent_black())
                                        .hover(|s| s.bg(cx.theme().secondary_hover));
                                    chips = chips.child(widgets::clickable(
                                        chip,
                                        cx.listener(move |this, _, window, cx| this.set_search(&query, window, cx)),
                                        cx,
                                    ));
                                }
                                d.child(chips)
                            }),
                    );
                // A file that is gone keeps only what still works: its link, tags and removal.
                if let Some(path) = r.path.clone().filter(|_| !r.missing) {
                    if r.glyph == CardGlyph::Video {
                        let gif = path.clone();
                        hover_actions = hover_actions.child(icon_button(
                            format!("gif-{id}"),
                            IconName::Film,
                            "Make a GIF",
                            false,
                            move |_, _, cx| crate::tools_window::open(laqta_ports::ToolKind::GifMaker, vec![gif.clone()], cx),
                            cx,
                        ));
                    }
                    if r.glyph == CardGlyph::Image {
                        let (edit, pin) = (path.clone(), path.clone());
                        hover_actions = hover_actions
                            .child(icon_button(
                                format!("edit-{id}"),
                                IconName::SquarePen,
                                "Open in editor",
                                false,
                                cx.listener(move |_, _, _, cx| edit_capture(edit.clone(), cx)),
                                cx,
                            ))
                            .child(icon_button(
                                format!("pin-{id}"),
                                IconName::Pin,
                                "Pin to screen",
                                false,
                                cx.listener(move |_, _, _, cx| pin_capture(pin.clone(), cx)),
                                cx,
                            ));
                    }
                    let (p1, p2, p3, p4) = (path.clone(), path.clone(), path.clone(), path);
                    hover_actions = hover_actions
                        .child(icon_button(
                            format!("folder-{id}"),
                            IconName::FolderOpen,
                            "Show in folder",
                            false,
                            cx.listener(move |_, _, _, cx| open_capture(p2.clone(), true, cx)),
                            cx,
                        ))
                        .child(icon_button(
                            format!("path-{id}"),
                            IconName::Clipboard,
                            "Copy path",
                            false,
                            cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(p3.display().to_string()));
                                this.flash("Copied the file path", cx);
                            }),
                            cx,
                        ));
                    // A short label keeps the rows' actions in one column; the grid's tooltip names it.
                    actions = actions.child(widgets::pill(
                        SharedString::from(format!("copy-{id}")),
                        "Copy",
                        Pill::Default,
                        true,
                        cx.listener(move |this, _, _, cx| copy_capture(this, p4.clone(), cx)),
                        cx,
                    ));
                    if let Some(url) = r.url.clone() {
                        actions = actions.child(widgets::pill(
                            SharedString::from(format!("link-{id}")),
                            "Copy link",
                            Pill::Default,
                            true,
                            cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
                                this.flash("Copied the link", cx);
                            }),
                            cx,
                        ));
                    }
                    actions = actions.child(widgets::pill(
                        SharedString::from(format!("open-{id}")),
                        "Open",
                        Pill::Default,
                        true,
                        cx.listener(move |_, _, _, cx| open_capture(p1.clone(), false, cx)),
                        cx,
                    ));
                } else if let Some(url) = r.url.clone() {
                    // An upload with no local file (text, URL): the link is the item.
                    let u1 = url.clone();
                    actions = actions
                        .child(widgets::pill(
                            SharedString::from(format!("link-{id}")),
                            "Copy link",
                            Pill::Default,
                            true,
                            cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(u1.clone()));
                                this.flash("Copied the link", cx);
                            }),
                            cx,
                        ))
                        .child(widgets::pill(
                            SharedString::from(format!("url-{id}")),
                            "Open",
                            Pill::Default,
                            true,
                            cx.listener(move |this, _, _, cx| open_link(this, &url, cx)),
                            cx,
                        ));
                }
                if let Some(short) = r.short_url.clone() {
                    actions = actions.child(widgets::pill(
                        SharedString::from(format!("short-{id}")),
                        "Copy short link",
                        Pill::Default,
                        true,
                        cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(short.clone()));
                            this.flash("Copied the short link", cx);
                        }),
                        cx,
                    ));
                }
                let current = r.tags.clone();
                hover_actions = hover_actions
                    .child(icon_button(
                        format!("tags-{id}"),
                        IconName::Tag,
                        "Edit tags",
                        false,
                        cx.listener(move |this, _, window, cx| this.edit_tags(id, &current, window, cx)),
                        cx,
                    ))
                    .child(icon_button(
                        format!("del-{id}"),
                        IconName::Trash,
                        "Remove from history (keeps the file)",
                        true,
                        cx.listener(move |this, _, _, cx| this.delete(id, cx)),
                        cx,
                    ));
                list = list.child(line.child(hover_actions).child(actions));
            }
            body = body.child(list);
        }

        // Paging: hidden when everything fits on the first page.
        let more = self.more;
        let first = self.page == 0;
        let pager = (!first || more).then(|| {
            let (can_prev, can_next) = history::page_reason(first, more);
            let prev = widgets::icon_button_with(
                "prev",
                IconName::ChevronLeft,
                "Previous page",
                false,
                can_prev.map_err(SharedString::from),
                cx.listener(|this, _, _, cx| {
                    this.page = this.page.saturating_sub(1);
                    this.reload(cx);
                }),
                cx,
            );
            let next = widgets::icon_button_with(
                "next",
                IconName::ChevronRight,
                "Next page",
                false,
                can_next.map_err(SharedString::from),
                cx.listener(|this, _, _, cx| {
                    this.page += 1;
                    this.reload(cx);
                }),
                cx,
            );
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(space::S1)
                .px(space::S8)
                .py(space::S2)
                .border_t_1()
                .border_color(t.border)
                .child(div().pr(space::S2).text_size(text::LABEL).text_color(t.muted_foreground).child(format!("Page {}", self.page + 1)))
                .child(prev)
                .child(next)
        });

        // A text field hands on an Escape it has no use for. Here it cancels the tag edit, or empties
        // a search with text as in Settings; only an Escape with neither closes the window.
        let escape = cx.listener(|this, _: &gpui_component::input::Escape, window, cx| {
            if this.editing_tags.take().is_some() {
                cx.notify();
            } else if !this.search.read(cx).value().is_empty() && gpui::Focusable::focus_handle(this.search.read(cx), cx).is_focused(window)
            {
                this.set_search("", window, cx);
            } else {
                cx.propagate();
            }
        });
        // An Escape with the tags field unfocused (a click elsewhere, a failed save) still cancels
        // the edit first, rather than closing the window with the typed tags.
        let escape_key = cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
            if ev.keystroke.key == "escape" && this.editing_tags.take().is_some() {
                cx.notify();
                cx.stop_propagation();
            }
        });
        widgets::tab_keys(crate::chrome::rounded(widgets::page(cx), window), &self.focus)
            .on_action(escape)
            .on_key_down(escape_key)
            .child(crate::chrome::TitleBar::new().flat())
            .child(header)
            .child(div().id("history-scroll").flex_1().overflow_y_scrollbar().child(div().px(space::S8).pb(space::S6).child(body)))
            .children(pager)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use gpui::TestAppContext;

    use super::*;
    use crate::headless_tests::{QueuedSpawner, install, services};

    /// Opening a capture whose file was deleted says so and starts nothing.
    #[gpui::test]
    fn opening_a_file_that_is_gone_says_so(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        install(cx, services(QueuedSpawner::default(), dir.path()));
        let mut view = None;
        cx.update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let history = cx.new(|cx| HistoryWindow::new(false, window, cx));
                view = Some(history.clone());
                cx.new(|cx| Root::new(history, window, cx))
            })
            .unwrap()
        });
        let view = view.unwrap();
        view.update(cx, |_, cx| open_capture(dir.path().join("gone.png"), false, cx));
        cx.run_until_parked();
        let shown = view.read_with(cx, |this, _| this.flash.current().cloned()).unwrap();
        assert_eq!((shown.title.as_str(), shown.reason.as_deref()), ("Couldn't open gone.png", Some("It may have been moved or deleted.")));
        assert!(shown.error);
    }

    /// A capture whose file was deleted is marked, so its row offers only what still works.
    #[gpui::test]
    fn a_capture_whose_file_is_gone_is_marked(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("kept.png");
        std::fs::write(&kept, b"png").unwrap();
        let store = laqta_library::History::open_in_memory().unwrap();
        for path in [kept, dir.path().join("gone.png")] {
            store
                .add(&laqta_domain::history::NewHistoryItem {
                    time: jiff::civil::date(2026, 12, 1).at(9, 0, 0, 0),
                    kind: laqta_domain::history::HistoryKind::Image,
                    file_name: path.file_name().unwrap().to_string_lossy().into_owned(),
                    path: Some(path),
                    url: None,
                    thumbnail_url: None,
                    deletion_url: None,
                    short_url: None,
                    host: None,
                    width: None,
                    height: None,
                    size_bytes: None,
                    thumbnail_path: None,
                    tags: vec![],
                })
                .unwrap();
        }
        let mut s = services(QueuedSpawner::default(), dir.path());
        s.history = Some(std::sync::Arc::new(store));
        install(cx, s);
        let mut view = None;
        cx.update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let history = cx.new(|cx| HistoryWindow::new(false, window, cx));
                view = Some(history.clone());
                cx.new(|cx| Root::new(history, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        let mut rows = view.unwrap().read_with(cx, |this, _| this.rows.iter().map(|r| (r.title.clone(), r.missing)).collect::<Vec<_>>());
        rows.sort();
        assert_eq!(rows, [("gone.png".to_owned(), true), ("kept.png".to_owned(), false)]);
    }
}
