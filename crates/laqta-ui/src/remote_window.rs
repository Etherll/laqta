//! The remote storage browser: the S3, FTP and SFTP accounts from the Uploads settings,
//! listed, uploaded to, downloaded from, renamed and deleted through the `RemoteStorage` port.

use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Window, WindowOptions, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, Icon, Root, Selectable as _, Sizable as _};
use laqta_ports::{RemoteEntry, RemoteStorage};

use crate::assets::IconName;
use crate::flash::{Flash, HasFlash};
use crate::presenters::library::ListState;
use crate::presenters::notice::Notice;
use crate::runtime::UiState;
use crate::widgets;

pub(crate) fn open(cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(crate::chrome::centered(820., 620., cx)),
        titlebar: Some(crate::chrome::titlebar("Remote storage")),
        window_decorations: crate::chrome::decorations(),
        app_owns_titlebar_drag: true,
        app_id: Some(crate::APP_ID.into()),
        focus: true,
        ..Default::default()
    };
    if let Err(e) = cx.open_window(options, |window, cx| {
        crate::runtime::dismiss_on_escape(window, cx);
        let view = cx.new(|cx| RemoteWindow::new(window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    }) {
        tracing::error!("remote storage window failed: {e:#}");
    }
}

struct RemoteWindow {
    focus: gpui::FocusHandle,
    stores: Vec<(String, Arc<dyn RemoteStorage>)>,
    current: usize,
    /// "" is the account's start folder.
    dir: String,
    entries: Vec<RemoteEntry>,
    name: Entity<InputState>,
    flash: Flash,
    /// What is running ("Upload"), so the buttons it blocks can say why. One job runs at a time.
    busy: Option<&'static str>,
    /// Counts listings, so only the newest one fills the list when an older one answers late.
    listing: u64,
    /// Why the list is empty: not listed yet, listed, or the listing failed.
    listed: Option<Result<(), String>>,
}

fn parent(dir: &str) -> String {
    let t = dir.trim_end_matches('/');
    match t.rfind('/') {
        Some(i) => t[..i].to_owned(),
        None => String::new(),
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_owned() } else { format!("{}/{name}", dir.trim_end_matches('/')) }
}

impl HasFlash for RemoteWindow {
    fn flash(&mut self) -> &mut Flash {
        &mut self.flash
    }
}

impl RemoteWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let stores = (cx.global::<UiState>().services.remote_storages)();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("New name or folder name"));
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut this = RemoteWindow {
            focus,
            stores,
            current: 0,
            dir: String::new(),
            entries: Vec::new(),
            name,
            flash: Flash::default(),
            busy: None,
            listing: 0,
            listed: None,
        };
        this.refresh(cx);
        this
    }

    fn store(&self) -> Option<Arc<dyn RemoteStorage>> {
        self.stores.get(self.current).map(|(_, s)| s.clone())
    }

    /// Says to wait, and returns true, while a job runs.
    fn refuse_while_busy(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(running) = self.busy else { return false };
        Flash::show(self, format!("Wait for the current {} to finish", running.to_lowercase()), cx);
        cx.notify();
        true
    }

    /// Runs `job` on the background executor, then lists the folder again. Refused while another runs:
    /// each job ends by clearing `busy`, which must not free the buttons while a second still runs.
    fn run(
        &mut self,
        label: &'static str,
        job: impl std::future::Future<Output = Result<String, String>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_while_busy(cx) {
            return;
        }
        self.busy = Some(label);
        cx.notify();
        let task = cx.background_spawn(job);
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match r {
                    Ok(done) => Flash::show(this, done, cx),
                    Err(e) => Flash::notice(this, Notice::failure_text(format!("{label} failed"), &e), cx),
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store() else {
            // The window shows an empty state with a way to Settings.
            return cx.notify();
        };
        let dir = self.dir.clone();
        self.listing += 1;
        let listing = self.listing;
        let task = cx.background_spawn(async move { store.list(dir).await });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                // A listing of a folder or account the window has left since.
                if this.listing != listing {
                    return;
                }
                match r {
                    Ok(mut entries) => {
                        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
                        this.entries = entries;
                        this.listed = Some(Ok(()));
                    }
                    Err(e) => {
                        this.entries.clear();
                        let error = laqta_ports::AppError::from(e);
                        this.listed = Some(Err(crate::presenters::notice::reason(&error)));
                        Flash::notice(this, Notice::failure("Couldn't list the folder", &error), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Goes to another folder or account. The old rows go first: their paths are not this one's.
    fn go(&mut self, dir: String, cx: &mut Context<Self>) {
        self.dir = dir;
        self.entries.clear();
        self.listed = None;
        self.refresh(cx);
    }

    fn upload(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store() else { return };
        let dir = self.dir.clone();
        self.run(
            "Upload",
            async move {
                let Some(files) = rfd::AsyncFileDialog::new().pick_files().await else { return Ok("Nothing uploaded.".into()) };
                let mut n = 0;
                for f in files {
                    store.upload(f.path().to_path_buf(), dir.clone()).await.map_err(|e| match n {
                        0 => e.to_string(),
                        _ => format!("{e} ({} uploaded before it)", crate::presenters::copy::count(n, "file", "files")),
                    })?;
                    n += 1;
                }
                Ok(format!("Uploaded {}.", crate::presenters::copy::count(n, "file", "files")))
            },
            cx,
        );
    }

    fn download(&mut self, entry: RemoteEntry, cx: &mut Context<Self>) {
        let Some(store) = self.store() else { return };
        self.run(
            "Download",
            async move {
                let Some(f) = rfd::AsyncFileDialog::new().set_file_name(entry.name.clone()).save_file().await else {
                    return Ok("Nothing downloaded.".into());
                };
                let dest = f.path().to_path_buf();
                store.download(entry.path, dest.clone()).await.map_err(|e| e.to_string())?;
                Ok(format!("Saved {}", dest.display()))
            },
            cx,
        );
    }

    fn rename(&mut self, entry: RemoteEntry, cx: &mut Context<Self>) {
        let Some(store) = self.store() else { return };
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() || name.contains('/') {
            Flash::fail(self, "Type the new name in the box first", cx);
            return cx.notify();
        }
        let to = join(&parent(&entry.path), &name);
        self.run("Rename", async move { store.rename(entry.path, to).await.map(|()| "Renamed.".into()).map_err(|e| e.to_string()) }, cx);
    }

    fn confirm_delete(&mut self, entry: RemoteEntry, window: &mut Window, cx: &mut Context<Self>) {
        let message = format!("Delete “{}”?", entry.name);
        let detail = if entry.is_dir {
            "The folder is deleted from the server. This can't be undone."
        } else {
            "The file is deleted from the server. This can't be undone."
        };
        let account = self.current;
        let answer = window.prompt(gpui::PromptLevel::Warning, &message, Some(detail), &["Delete", "Cancel"], cx);
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if this.current == account {
                    this.delete(entry, cx);
                }
            });
        })
        .detach();
    }

    fn delete(&mut self, entry: RemoteEntry, cx: &mut Context<Self>) {
        let Some(store) = self.store() else { return };
        self.run("Delete", async move { store.delete(entry.path).await.map(|()| "Deleted.".into()).map_err(|e| e.to_string()) }, cx);
    }

    fn mkdir(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store() else { return };
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            Flash::fail(self, "Type the folder name in the box first", cx);
            return cx.notify();
        }
        let path = join(&self.dir, &name);
        self.run("New folder", async move { store.mkdir(path).await.map(|()| "Folder created.".into()).map_err(|e| e.to_string()) }, cx);
    }
}

impl Render for RemoteWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.stores.is_empty() {
            let dispatch = cx.global::<UiState>().services.dispatch.clone();
            return widgets::tab_keys(crate::chrome::rounded(widgets::page(cx), window), &self.focus)
                .child(crate::chrome::TitleBar::new().title("Remote storage").flat())
                .child(
                    widgets::empty_state(
                        IconName::CloudUpload,
                        "No remote storage yet",
                        "Add an S3, FTP or SFTP account in Settings → Uploads.",
                        cx,
                    )
                    .child(div().pt(crate::theme::space::S3).child(widgets::pill(
                        "remote-settings",
                        "Open settings",
                        widgets::Pill::Default,
                        false,
                        move |_, _, _| dispatch(laqta_domain::Action::OpenSettings),
                        cx,
                    ))),
                );
        }
        let mut accounts = div().flex().flex_wrap().gap(px(4.));
        for (i, (label, _)) in self.stores.iter().enumerate() {
            accounts = accounts.child(
                Button::new(SharedString::from(format!("acct-{i}"))).label(label.clone()).small().selected(self.current == i).on_click(
                    cx.listener(move |this, _, _, cx| {
                        // A running job's result and listing belong to the account it started on.
                        if this.current != i && this.refuse_while_busy(cx) {
                            return;
                        }
                        this.current = i;
                        this.go(String::new(), cx);
                    }),
                ),
            );
        }
        // A disabled button says what it is waiting for.
        let busy_tip: Option<SharedString> =
            self.busy.map(|label| format!("Wait for the current {} to finish", label.to_lowercase()).into());
        let bar = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(widgets::pill_with(
                "up",
                "Up",
                widgets::Pill::Default,
                true,
                if self.dir.is_empty() { Err("Already at the account's top folder".into()) } else { Ok(()) },
                cx.listener(|this, _, _, cx| {
                    this.go(parent(&this.dir), cx);
                }),
                cx,
            ))
            .child(Button::new("refresh").label("Refresh").small().on_click(cx.listener(|this, _, _, cx| this.refresh(cx))))
            .child(widgets::pill_with(
                "upload",
                "Upload…",
                widgets::Pill::Primary,
                true,
                busy_tip.clone().map_or(Ok(()), Err),
                cx.listener(|this, _, _, cx| this.upload(cx)),
                cx,
            ))
            .child(div().w(px(200.)).child(Input::new(&self.name).small()))
            .child(widgets::pill_with(
                "mkdir",
                "New folder",
                widgets::Pill::Default,
                true,
                busy_tip.map_or(Ok(()), Err),
                cx.listener(|this, _, _, cx| this.mkdir(cx)),
                cx,
            ))
            .child(div().flex_1())
            .child(widgets::muted(format!("/{}", self.dir), cx));
        let mut list = div().flex().flex_col();
        if self.entries.is_empty() {
            let state = match &self.listed {
                Some(Ok(())) => ListState::Empty { hint: "Upload files, or type a name above and choose New folder.".into() },
                Some(Err(reason)) => ListState::Error(reason.clone()),
                None => ListState::Loading,
            };
            let retry = cx.listener(|this, _, _, cx| this.refresh(cx));
            list = list.children(widgets::list_state(&state, "This folder is empty", |_, _, _| {}, retry, cx));
        }
        for (i, e) in self.entries.clone().into_iter().enumerate() {
            let size = e.size.map(crate::presenters::history::format_size).unwrap_or_default();
            let (open, dl, rn, del) = (e.clone(), e.clone(), e.clone(), e.clone());
            let mut row = div().flex().items_center().gap(px(6.)).py(px(2.)).border_b_1().border_color(cx.theme().border);
            row = if e.is_dir {
                row.child(
                    Button::new(SharedString::from(format!("open-{i}")))
                        .label(e.name.clone())
                        .icon(Icon::new(IconName::Folder))
                        .small()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.go(open.path.clone(), cx);
                        })),
                )
            } else {
                row.child(
                    div()
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(widgets::icon(IconName::File, cx.theme().muted_foreground))
                        .child(e.name.clone()),
                )
            };
            row =
                row.child(div().flex_1()).child(widgets::muted(size, cx)).child(widgets::muted(e.modified.clone().unwrap_or_default(), cx));
            if !e.is_dir {
                row = row.child(
                    Button::new(SharedString::from(format!("dl-{i}")))
                        .label("Download")
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| this.download(dl.clone(), cx))),
                );
            }
            row = row
                .child(
                    Button::new(SharedString::from(format!("rn-{i}")))
                        .label("Rename")
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| this.rename(rn.clone(), cx))),
                )
                .child(
                    Button::new(SharedString::from(format!("rm-{i}")))
                        .label("Delete")
                        .xsmall()
                        .ghost()
                        .debug_selector(move || format!("rm-{i}"))
                        .on_click(cx.listener(move |this, _, window, cx| this.confirm_delete(del.clone(), window, cx))),
                );
            list = list.child(row);
        }
        widgets::tab_keys(crate::chrome::rounded(widgets::page(cx), window), &self.focus)
            .child(crate::chrome::TitleBar::new().title("Remote storage").flat())
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(12.))
                    .child(accounts)
                    .child(bar)
                    .child(div().flex_1().overflow_y_scrollbar().child(list))
                    .children(self.busy.map(|label| widgets::muted(format!("{label}…"), cx)))
                    .children(self.flash.render(cx.listener(|this, _, _, cx| Flash::dismiss(this, cx)), cx)),
            )
    }
}
