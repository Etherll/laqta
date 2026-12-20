//! The tools window: one panel per `ToolKind`. Each panel picks its inputs (files, a folder,
//! a few fields, a choice), runs the matching `laqta_app::tools` function off the UI thread, and
//! shows the outcome as text or an image.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, RenderImage,
    SharedString, Styled as _, Window, WindowOptions, div, img, px,
};
use gpui_component::input::{Input, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, Root};
use laqta_app as t;
use laqta_domain::{Bitmap, ImageFormat, PixelFormat};
use laqta_ports::{ClipboardContent, ToolKind};

use crate::presenters::tool_fields;
use crate::runtime::UiState;
use crate::widgets::{self, Pill};

pub(crate) fn title(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::ColorPicker => "Color picker",
        ToolKind::ImageViewer => "Image viewer",
        ToolKind::ImageComparer => "Image comparer",
        ToolKind::IconConverter => "Icon converter",
        ToolKind::ImageCombiner => "Image combiner",
        ToolKind::ImageSplitter => "Image splitter",
        ToolKind::ImageResizer => "Image resizer",
        ToolKind::ImageConverter => "Image converter",
        ToolKind::ImageWatermark => "Image watermark",
        ToolKind::ImageThumbnailer => "Image thumbnailer",
        ToolKind::VideoConverter => "Video converter",
        ToolKind::VideoTrimmer => "Video trimmer",
        ToolKind::VideoThumbnailer => "Video thumbnailer",
        ToolKind::GifMaker => "Animated GIF maker",
        ToolKind::GifTrimmer => "Animated GIF trimmer",
        ToolKind::QrCode => "QR code",
        ToolKind::HashCheck => "Hash checker",
        ToolKind::Metadata => "Metadata viewer",
        ToolKind::StripMetadata => "Metadata stripper",
        ToolKind::IndexFolder => "Directory indexer",
        ToolKind::ClipboardViewer => "Clipboard viewer",
        ToolKind::BorderlessWindow => "Borderless window",
        ToolKind::MonitorTest => "Monitor test",
        ToolKind::NetworkMonitor => "Network monitor",
    }
}

/// What a panel asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pick {
    Nothing,
    OneFile,
    Files,
    Folder,
}

struct Spec {
    pick: Pick,
    /// A second file (the comparer's other image, the watermark image).
    second: Option<&'static str>,
    /// Up to three text fields: (label, default).
    fields: &'static [(&'static str, &'static str)],
    choices: &'static [&'static str],
    run: Option<&'static str>,
    help: &'static str,
}

/// A field's first value where the settings hold one: the GIF maker starts from the GIF recording's
/// frame rate and width, so a GIF made from a video matches a recorded one.
fn setting_default(kind: ToolKind, field: usize, cx: &App) -> Option<String> {
    let recording = cx.try_global::<UiState>()?.services.app.settings().defaults.recording;
    match (kind, field) {
        (ToolKind::GifMaker, 0) => Some(recording.gif_fps.to_string()),
        (ToolKind::GifMaker, 1) => Some(recording.gif_max_width.to_string()),
        _ => None,
    }
}

fn spec(kind: ToolKind) -> Spec {
    let s = |pick, second, fields, choices, run, help| Spec { pick, second, fields, choices, run, help };
    match kind {
        ToolKind::ColorPicker => s(
            Pick::Nothing,
            None,
            &[("Color (hex, rgb(), hsl(), name)", "#3b82f6")],
            &[],
            Some("Show"),
            "Type a color, or pick one from the screen.",
        ),
        ToolKind::ImageViewer => s(Pick::OneFile, None, &[], &[], None, "Open an image to view it."),
        ToolKind::ImageComparer => {
            s(Pick::OneFile, Some("Second image"), &[("Tolerance (0–255)", "0")], &[], Some("Compare"), "Changed pixels show in red.")
        }
        ToolKind::IconConverter => {
            s(Pick::OneFile, None, &[("Sizes", "16,24,32,48,64,128,256")], &[], Some("Make .ico"), "Writes an icon file next to the image.")
        }
        ToolKind::ImageCombiner => s(
            Pick::Files,
            None,
            &[("Spacing (px)", "0")],
            &["Vertical", "Horizontal"],
            Some("Combine"),
            "Joins the images in order into combined.png next to the first.",
        ),
        ToolKind::ImageSplitter => {
            s(Pick::OneFile, None, &[("Rows", "2"), ("Columns", "2")], &[], Some("Split"), "Writes the pieces next to the image.")
        }
        ToolKind::ImageResizer => s(
            Pick::Files,
            None,
            &[("Width", "1280"), ("Height", "720")],
            &["Keep aspect ratio", "Stretch"],
            Some("Resize"),
            "Writes resized copies next to the originals.",
        ),
        ToolKind::ImageConverter => s(
            Pick::Files,
            None,
            &[("Quality (JPEG/WebP)", "90")],
            &["PNG", "JPEG", "WebP", "GIF", "BMP", "TIFF"],
            Some("Convert"),
            "Writes converted copies next to the originals.",
        ),
        ToolKind::ImageWatermark => s(
            Pick::Files,
            Some("Watermark image"),
            &[("Opacity (0–1)", "0.5")],
            &["Bottom right", "Bottom left", "Top right", "Top left", "Centre"],
            Some("Apply"),
            "Writes watermarked copies next to the originals.",
        ),
        ToolKind::ImageThumbnailer => s(
            Pick::Files,
            None,
            &[("Max width", "320"), ("Max height", "240")],
            &[],
            Some("Make thumbnails"),
            "Writes thumbnails next to the originals.",
        ),
        ToolKind::VideoConverter => s(
            Pick::OneFile,
            None,
            &[("Output extension", "mp4"), ("Width (empty = same)", "")],
            &["H.264", "H.265", "VP9", "AV1"],
            Some("Convert"),
            "Uses FFmpeg; writes next to the input.",
        ),
        ToolKind::VideoTrimmer | ToolKind::GifTrimmer => s(
            Pick::OneFile,
            None,
            &[("Start (s)", "0"), ("Duration (s)", "10")],
            &[],
            Some("Trim"),
            "Writes a trimmed copy next to the video.",
        ),
        ToolKind::VideoThumbnailer => {
            s(Pick::OneFile, None, &[("How many", "6")], &[], Some("Make thumbnails"), "Evenly spaced frames, written next to the video.")
        }
        ToolKind::GifMaker => s(
            Pick::OneFile,
            None,
            &[("Frame rate", "15"), ("Maximum width", "1280")],
            &[],
            Some("Make GIF"),
            "Turns a video into an animated GIF. A wider video is scaled down; 0 keeps the full size.",
        ),
        ToolKind::QrCode => s(
            Pick::Nothing,
            None,
            &[("Text", "https://")],
            &["Generate", "Decode a file"],
            Some("Generate code"),
            "Generate a code from text, or decode one from an image file.",
        ),
        ToolKind::HashCheck => s(
            Pick::OneFile,
            None,
            &[("Expected hash (optional)", "")],
            &[],
            Some("Hash file"),
            "CRC32, MD5, SHA-1/256/384/512, BLAKE3, XXH64, XXH3.",
        ),
        ToolKind::Metadata => {
            s(Pick::OneFile, None, &[], &[], Some("Read metadata"), "EXIF for images; container tags for video and audio.")
        }
        ToolKind::StripMetadata => {
            s(Pick::Files, None, &[], &[], Some("Strip metadata"), "Writes copies without metadata next to the originals.")
        }
        ToolKind::IndexFolder => s(
            Pick::Folder,
            None,
            &[("Depth (empty = all)", "")],
            &["Text", "HTML", "JSON", "XML"],
            Some("List folder"),
            "Lists the folder's tree; copy or save the result.",
        ),
        ToolKind::ClipboardViewer => s(Pick::Nothing, None, &[], &[], Some("Refresh"), "What the clipboard holds now."),
        ToolKind::BorderlessWindow => s(
            Pick::Nothing,
            None,
            &[("Window title contains", "")],
            &["Borderless", "Restore border"],
            Some("Apply"),
            "X11, Windows and sway; other Wayland compositors don't allow it.",
        ),
        ToolKind::MonitorTest => s(
            Pick::Nothing,
            None,
            &[],
            &[],
            None,
            "Click the panel to step through test colors; maximize the window for a full-screen test.",
        ),
        ToolKind::NetworkMonitor => {
            s(Pick::Nothing, None, &[], &[], None, "Traffic per interface, sampled once a second while this window is open.")
        }
    }
}

use crate::gpu_image::render_image;

fn list(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return "Nothing was written.".into();
    }
    format!(
        "Wrote {}:\n{}",
        crate::presenters::copy::count(paths.len(), "file", "files"),
        paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")
    )
}

fn dir_of(path: &Path) -> PathBuf {
    path.parent().map(Path::to_path_buf).unwrap_or_else(|| ".".into())
}

fn with_suffix(path: &Path, suffix: &str, ext: Option<&str>) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "output".into());
    let ext = ext.map(str::to_owned).or_else(|| path.extension().map(|e| e.to_string_lossy().into_owned())).unwrap_or_default();
    dir_of(path).join(if ext.is_empty() { format!("{stem}{suffix}") } else { format!("{stem}{suffix}.{ext}") })
}

/// The monitor test's colours, in order.
const TEST_COLOURS: [(u32, &str); 8] = [
    (0x000000, "Black"),
    (0xffffff, "White"),
    (0xff0000, "Red"),
    (0x00ff00, "Green"),
    (0x0000ff, "Blue"),
    (0x808080, "Grey 50%"),
    (0xffff00, "Yellow"),
    (0x00ffff, "Cyan"),
];

/// The monitor test: every monitor shows the same colour.
struct ColourTest {
    step: usize,
    windows: Vec<gpui::AnyWindowHandle>,
}

/// Opens `kind`'s window, on `files` when a command line named them (`-Metadata shot.png`).
pub(crate) fn open(kind: ToolKind, files: Vec<PathBuf>, cx: &mut App) {
    if kind != ToolKind::MonitorTest {
        open_on(None, kind, files, None, cx);
        return;
    }
    // On Linux a window cannot say which monitor it fills, so there is one.
    let displays = if cfg!(target_os = "linux") { vec![None] } else { cx.displays().into_iter().map(Some).collect() };
    open_colour_test(displays, cx);
}

fn open_colour_test(displays: Vec<Option<std::rc::Rc<dyn gpui::PlatformDisplay>>>, cx: &mut App) {
    let test = cx.new(|_| ColourTest { step: 0, windows: Vec::new() });
    for display in displays {
        if let Some(window) = open_on(display, ToolKind::MonitorTest, Vec::new(), Some(test.clone()), cx) {
            test.update(cx, |test, _| test.windows.push(window));
        }
    }
}

/// Opens a tool's window, in the middle of `display` (the primary one when none is named).
fn open_on(
    display: Option<std::rc::Rc<dyn gpui::PlatformDisplay>>,
    kind: ToolKind,
    files: Vec<PathBuf>,
    test: Option<Entity<ColourTest>>,
    cx: &mut App,
) -> Option<gpui::AnyWindowHandle> {
    let big = matches!(kind, ToolKind::ImageViewer | ToolKind::ImageComparer | ToolKind::MonitorTest | ToolKind::IndexFolder);
    let (width, height) = if big { (960., 720.) } else { (680., 560.) };
    let options = WindowOptions {
        window_bounds: Some(match &display {
            Some(display) => crate::chrome::centered_in(display.visible_bounds(), width, height),
            None => crate::chrome::centered(width, height, cx),
        }),
        display_id: display.map(|display| display.id()),
        titlebar: Some(crate::chrome::titlebar(title(kind))),
        window_decorations: crate::chrome::decorations(),
        app_owns_titlebar_drag: true,
        app_id: Some(crate::APP_ID.into()),
        focus: true,
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        crate::runtime::dismiss_on_escape(window, cx);
        // A test colour has to fill the screen to show a dead or stuck pixel anywhere on it.
        if kind == ToolKind::MonitorTest {
            window.toggle_fullscreen();
        }
        let view = cx.new(|cx| ToolsWindow::new(kind, files, test, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    });
    match opened {
        Ok(window) => Some(window.into()),
        Err(e) => {
            tracing::error!("tool window failed: {e:#}");
            None
        }
    }
}

struct ToolsWindow {
    focus: gpui::FocusHandle,
    kind: ToolKind,
    files: Vec<PathBuf>,
    second: Option<PathBuf>,
    fields: Vec<Entity<InputState>>,
    choice: usize,
    output: String,
    /// The choice the shown output was made with: Save names the index after it, not after the
    /// radio, which can change after Run.
    output_choice: usize,
    image: Option<Arc<RenderImage>>,
    /// The picture a tool made, for Copy image.
    made: Option<Bitmap>,
    /// The files the last run wrote, for Show in folder.
    written: Vec<PathBuf>,
    busy: bool,
    /// Counts the runs: only the newest one's result is shown.
    runs: u64,
    /// The output is a failure line, drawn in the danger colour.
    failed: bool,
    /// What became of the last Copy image or Save, until the next result.
    note: Option<SharedString>,
    /// The monitor test this window is part of.
    test: Option<Entity<ColourTest>>,
    /// Network monitor rows: (interface, received/s, sent/s, total received, total sent).
    net: Vec<(String, u64, u64, u64, u64)>,
}

impl ToolsWindow {
    fn new(kind: ToolKind, files: Vec<PathBuf>, test: Option<Entity<ColourTest>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let fields = spec(kind)
            .fields
            .iter()
            .enumerate()
            .map(|(i, (_, default))| {
                let value = setting_default(kind, i, cx).unwrap_or_else(|| (*default).to_owned());
                cx.new(|cx| InputState::new(window, cx).default_value(value))
            })
            .collect();
        let given = !files.is_empty();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        if let Some(test) = &test {
            cx.observe(test, |_, _, cx| cx.notify()).detach();
            // Closing one window ends the test on every monitor.
            cx.on_release(|this, cx| {
                let Some(test) = this.test.take() else { return };
                let windows = test.update(cx, |test, _| std::mem::take(&mut test.windows));
                cx.defer(move |cx| {
                    for window in windows {
                        let _ = window.update(cx, |_, window, _| window.remove_window());
                    }
                });
            })
            .detach();
        }
        let mut this = ToolsWindow {
            focus,
            kind,
            files,
            second: None,
            fields,
            choice: 0,
            output: String::new(),
            output_choice: 0,
            image: None,
            made: None,
            written: Vec::new(),
            busy: false,
            runs: 0,
            note: None,
            failed: false,
            test,
            net: Vec::new(),
        };
        match kind {
            ToolKind::NetworkMonitor => this.start_network(cx),
            ToolKind::ClipboardViewer => this.run(cx),
            // A given file is read at once by the tools that only read it; the others wait for their button.
            ToolKind::ImageViewer | ToolKind::HashCheck | ToolKind::Metadata if given => this.run(cx),
            ToolKind::QrCode if given => {
                this.choice = 1;
                this.run(cx);
            }
            _ => {}
        }
        this
    }

    fn field(&self, i: usize, cx: &App) -> String {
        self.fields.get(i).map(|f| f.read(cx).value().trim().to_string()).unwrap_or_default()
    }

    fn num<T: std::str::FromStr>(&self, i: usize, what: &str, cx: &App) -> Result<T, String> {
        self.field(i, cx).parse::<T>().map_err(|_| format!("{what} must be a number"))
    }

    fn pick(&mut self, second: bool, cx: &mut Context<Self>) {
        let mode = if second { Pick::OneFile } else { spec(self.kind).pick };
        let task = cx.background_spawn(async move {
            let d = rfd::AsyncFileDialog::new();
            match mode {
                Pick::Files => d.pick_files().await.map(|f| f.iter().map(|h| h.path().to_path_buf()).collect()),
                Pick::Folder => d.pick_folder().await.map(|f| vec![f.path().to_path_buf()]),
                _ => d.pick_file().await.map(|f| vec![f.path().to_path_buf()]),
            }
        });
        cx.spawn(async move |this, cx| {
            if let Some(paths) = task.await {
                let _ = this.update(cx, |this, cx| {
                    if second {
                        this.second = paths.into_iter().next();
                    } else {
                        this.files = paths;
                    }
                    // The result shown is the last choice's.
                    this.output.clear();
                    this.image = None;
                    this.made = None;
                    this.written.clear();
                    this.failed = false;
                    this.note = None;
                    if !second && this.kind == ToolKind::ImageViewer {
                        this.run(cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn start_network(&mut self, cx: &mut Context<Self>) {
        // Reading the counters walks /proc or the OS tables, so it runs on a background thread.
        let first = cx.background_spawn(async move { sysinfo::Networks::new_with_refreshed_list() });
        cx.spawn(async move |this, cx| {
            let Ok(mut networks) = first.await else {
                let _ = this.update(cx, |this, cx| {
                    this.net = vec![("Network counters are not available here".into(), 0, 0, 0, 0)];
                    cx.notify();
                });
                return;
            };
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                let sampled = cx.background_spawn(async move {
                    networks.refresh(true);
                    let mut rows: Vec<_> = networks
                        .iter()
                        .map(|(name, d)| {
                            (name.to_string_lossy().into_owned(), d.received(), d.transmitted(), d.total_received(), d.total_transmitted())
                        })
                        .collect();
                    rows.sort_by(|a, b| a.0.cmp(&b.0));
                    (networks, rows)
                });
                let rows;
                (networks, rows) = sampled.await;
                // The window closed: stop sampling.
                if this
                    .update(cx, |this, cx| {
                        this.net = rows;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn finish(&mut self, r: Result<(String, Option<Bitmap>, Vec<PathBuf>), String>, cx: &mut Context<Self>) {
        self.busy = false;
        self.note = None;
        self.failed = r.is_err();
        match r {
            Ok((text, image, written)) => {
                self.output = text;
                self.written = written;
                self.image = image.as_ref().and_then(render_image);
                self.made = image.filter(|_| matches!(self.kind, ToolKind::QrCode | ToolKind::ImageComparer));
            }
            Err(e) => {
                self.output = crate::presenters::notice::failure_line("The tool failed", &e.to_string());
                self.image = None;
                self.made = None;
                self.written.clear();
            }
        }
        cx.notify();
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        let services = cx.global::<UiState>().services.clone();
        let app = services.app.clone();
        let kind = self.kind;
        let files = self.files.clone();
        let second = self.second.clone();
        let choice = self.choice;
        let f: Vec<String> = (0..self.fields.len()).map(|i| self.field(i, cx)).collect();
        let first = files.first().cloned();
        let need = |p: Option<PathBuf>, what: &str| p.ok_or_else(|| format!("choose {what} first"));

        // Fields parsed up front so a typo is reported before any work starts.
        let parsed: Result<Job, String> = (|| {
            Ok(match kind {
                ToolKind::ColorPicker => Job::Colour(f[0].clone()),
                ToolKind::ImageViewer => Job::View(need(first, "an image")?),
                ToolKind::ImageComparer => {
                    Job::Compare(need(first, "an image")?, need(second, "the second image")?, tool_fields::tolerance(&f[0])?)
                }
                ToolKind::IconConverter => {
                    let sizes = tool_fields::icon_sizes(&f[0])?;
                    Job::Icon(need(first, "an image")?, sizes)
                }
                ToolKind::ImageCombiner => {
                    if files.len() < 2 {
                        return Err("choose two or more images".into());
                    }
                    Job::Combine(files.clone(), choice == 1, self.num(0, "Spacing", cx)?)
                }
                ToolKind::ImageSplitter => Job::Split(need(first, "an image")?, self.num(0, "Rows", cx)?, self.num(1, "Columns", cx)?),
                ToolKind::ImageResizer => Job::Resize(files.clone(), self.num(0, "Width", cx)?, self.num(1, "Height", cx)?, choice == 0),
                ToolKind::ImageConverter => {
                    let format =
                        [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP, ImageFormat::Gif, ImageFormat::Bmp, ImageFormat::Tiff]
                            [choice];
                    Job::Convert(files.clone(), format, self.num(0, "Quality", cx)?)
                }
                ToolKind::ImageWatermark => {
                    use laqta_domain::effects::draw::Placement as P;
                    let placement = [P::BottomRight, P::BottomLeft, P::TopRight, P::TopLeft, P::MiddleCenter][choice];
                    Job::Watermark(files.clone(), need(second, "the watermark image")?, placement, self.num(0, "Opacity", cx)?)
                }
                ToolKind::ImageThumbnailer => Job::Thumbs(files.clone(), self.num(0, "Max width", cx)?, self.num(1, "Max height", cx)?),
                ToolKind::VideoConverter => {
                    use laqta_domain::record::VideoCodec as C;
                    let codec = [C::X264, C::X265, C::Vp9, C::Av1][choice];
                    let width = if f[1].is_empty() { None } else { Some(self.num(1, "Width", cx)?) };
                    let ext = if f[0].is_empty() { "mp4".to_string() } else { f[0].trim_start_matches('.').to_string() };
                    Job::Video(need(first, "a video")?, ext, codec, width)
                }
                ToolKind::VideoTrimmer | ToolKind::GifTrimmer => {
                    Job::Trim(need(first, "a video")?, self.num(0, "Start", cx)?, self.num(1, "Duration", cx)?)
                }
                ToolKind::VideoThumbnailer => Job::VideoThumbs(need(first, "a video")?, self.num(0, "How many", cx)?),
                ToolKind::GifMaker => Job::Gif(need(first, "a video")?, self.num(0, "Frame rate", cx)?, self.num(1, "Maximum width", cx)?),
                ToolKind::QrCode if choice == 1 => Job::QrDecode,
                ToolKind::QrCode => Job::QrMake(f[0].clone()),
                ToolKind::HashCheck => Job::Hash(need(first, "a file")?, f[0].clone()),
                ToolKind::Metadata => Job::Meta(need(first, "a file")?),
                ToolKind::StripMetadata => Job::Strip(files.clone()),
                ToolKind::IndexFolder => {
                    let depth = if f[0].is_empty() { None } else { Some(self.num(0, "Depth", cx)?) };
                    Job::Index(need(first, "a folder")?, choice, depth)
                }
                ToolKind::ClipboardViewer => Job::Clipboard,
                ToolKind::BorderlessWindow => Job::Borderless(f[0].clone(), choice == 0),
                ToolKind::MonitorTest | ToolKind::NetworkMonitor => return Err("nothing to run".into()),
            })
        })();
        let job = match parsed {
            Ok(j) => j,
            Err(e) => return self.finish(Err(e), cx),
        };
        if let Job::QrDecode = job {
            // Decoding reads the file a command line gave, or picks one first.
            let given = self.files.first().cloned();
            let task = cx.background_spawn(async move {
                let file = match given {
                    Some(file) => file,
                    None => match rfd::AsyncFileDialog::new().pick_file().await {
                        Some(file) => file.path().to_path_buf(),
                        None => return Ok(None),
                    },
                };
                match app.run_tool(t::ToolJob::QrDecodeFile(file)).await {
                    Ok(t::ToolOutput::Lines(codes)) => Ok(Some(codes)),
                    Ok(_) => Ok(Some(Vec::new())),
                    Err(e) => Err(e.to_string()),
                }
            });
            self.busy = true;
            cx.spawn(async move |this, cx| {
                let r = task.await;
                let _ = this.update(cx, |this, cx| match r {
                    // The picker was cancelled: nothing ran, so the last result stays.
                    Ok(None) => {
                        this.busy = false;
                        cx.notify();
                    }
                    Ok(Some(codes)) if codes.is_empty() => this.finish(Ok(("No code found.".into(), None, Vec::new())), cx),
                    Ok(Some(codes)) => this.finish(Ok((codes.join("\n\n"), None, Vec::new())), cx),
                    Err(e) => this.finish(Err(e), cx),
                });
            })
            .detach();
            cx.notify();
            return;
        }
        self.busy = true;
        self.output = "Working…".into();
        // The last run's failure tone goes with its output.
        self.failed = false;
        self.output_choice = choice;
        cx.notify();
        self.runs += 1;
        let run = self.runs;
        let task = cx.background_spawn(async move { job.run(&app).await });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.runs == run {
                    this.finish(r, cx);
                }
            });
        })
        .detach();
    }
}

enum Job {
    Colour(String),
    View(PathBuf),
    Compare(PathBuf, PathBuf, u8),
    Icon(PathBuf, Vec<u32>),
    Combine(Vec<PathBuf>, bool, u32),
    Split(PathBuf, u32, u32),
    Resize(Vec<PathBuf>, u32, u32, bool),
    Convert(Vec<PathBuf>, ImageFormat, u8),
    Watermark(Vec<PathBuf>, PathBuf, laqta_domain::effects::draw::Placement, f32),
    Thumbs(Vec<PathBuf>, u32, u32),
    Video(PathBuf, String, laqta_domain::record::VideoCodec, Option<u32>),
    Trim(PathBuf, f64, f64),
    VideoThumbs(PathBuf, u32),
    Gif(PathBuf, u32, u32),
    QrMake(String),
    QrDecode,
    Hash(PathBuf, String),
    Meta(PathBuf),
    Strip(Vec<PathBuf>),
    Index(PathBuf, usize, Option<u32>),
    Clipboard,
    Borderless(String, bool),
}

impl Job {
    async fn run(self, app: &laqta_app::App) -> Result<(String, Option<Bitmap>, Vec<PathBuf>), String> {
        use t::{ToolJob as J, ToolOutput as O};
        let text = |s: String| Ok((s, None, Vec::new()));
        let wrote = |paths: Vec<PathBuf>| Ok((list(&paths), None, paths));
        let wrote_one = |path: PathBuf| Ok((format!("Wrote {}", path.display()), None, vec![path]));
        // One tool run through the app. `$out` names the output shape this job produces.
        macro_rules! run {
            ($job:expr, $out:path) => {
                match app.run_tool($job).await.map_err(|e| crate::presenters::notice::reason(&e))? {
                    $out(v) => v,
                    other => return Err(format!("unexpected tool output: {other:?}")),
                }
            };
        }
        match self {
            Job::Colour(s) => {
                let c = t::parse_color(&s).ok_or("not a color")?;
                let f = t::ColorFormats::from_rgba(c);
                let px: Vec<u8> = std::iter::repeat_n([c.r, c.g, c.b, 255], 96 * 48).flatten().collect();
                let swatch = Bitmap::new(96, 48, PixelFormat::Rgba8, px.into()).ok();
                Ok(([f.hex, f.rgb, f.rgba, f.hsl, f.hsv, f.cmyk, f.decimal, f.linear].join("\n"), swatch, Vec::new()))
            }
            Job::View(p) => {
                let b = app.decode_file(p.clone()).await.map_err(|e| crate::presenters::notice::reason(&e))?;
                Ok((format!("{} — {}×{}", p.display(), b.width(), b.height()), Some(b), Vec::new()))
            }
            Job::Compare(a, b, tol) => {
                let d = run!(J::Compare { a, b, tolerance: tol }, O::Diff);
                let pct = if d.total == 0 { 0.0 } else { d.changed as f64 * 100.0 / d.total as f64 };
                Ok((
                    format!("{} of {} pixels differ ({pct:.2}%); largest channel difference {}.", d.changed, d.total, d.max_delta),
                    Some(d.image),
                    Vec::new(),
                ))
            }
            Job::Icon(p, sizes) => {
                let out = with_suffix(&p, "", Some("ico"));
                let out = run!(J::Icon { path: p, sizes, out }, O::Path);
                wrote_one(out)
            }
            Job::Combine(paths, horizontal, spacing) => {
                use laqta_imaging::tools::combine::{Align, Orientation};
                let o = if horizontal { Orientation::Horizontal } else { Orientation::Vertical };
                let out = dir_of(&paths[0]).join("combined.png");
                let out = run!(J::Combine { paths, orientation: o, align: Align::Start, spacing, out }, O::Path);
                let img = app.decode_file(out.clone()).await.ok();
                Ok((format!("Wrote {}", out.display()), img, vec![out]))
            }
            Job::Split(p, rows, cols) => {
                let out_dir = dir_of(&p);
                wrote(run!(J::Split { path: p, rows, cols, out_dir }, O::Paths))
            }
            Job::Resize(paths, w, h, keep) => {
                let dir = dir_of(paths.first().ok_or("choose images first")?);
                wrote(run!(J::Resize { paths, width: w, height: h, keep_aspect: keep, out_dir: dir }, O::Paths))
            }
            Job::Convert(paths, format, q) => {
                let dir = dir_of(paths.first().ok_or("choose images first")?);
                wrote(run!(J::Convert { paths, format, quality: q, out_dir: dir }, O::Paths))
            }
            Job::Watermark(paths, mark, placement, opacity) => {
                let dir = dir_of(paths.first().ok_or("choose images first")?);
                wrote(run!(J::Watermark { paths, mark, placement, opacity, out_dir: dir }, O::Paths))
            }
            Job::Thumbs(paths, w, h) => {
                let dir = dir_of(paths.first().ok_or("choose images first")?);
                wrote(run!(J::Thumbnails { paths, max_width: w, max_height: h, out_dir: dir }, O::Paths))
            }
            Job::Video(p, ext, codec, width) => {
                let out = with_suffix(&p, "-converted", Some(&ext));
                let spec = laqta_ports::TranscodeSpec { codec: Some(codec), width, ..Default::default() };
                let out = run!(J::ConvertVideo { input: p, output: out, spec }, O::Path);
                wrote_one(out)
            }
            Job::Trim(p, start, dur) => {
                let out = with_suffix(&p, "-trimmed", None);
                let out = run!(J::TrimVideo { input: p, output: out, start_secs: start, duration_secs: dur }, O::Path);
                wrote_one(out)
            }
            Job::VideoThumbs(p, n) => {
                let out_dir = dir_of(&p);
                wrote(run!(J::VideoThumbnails { input: p, out_dir, count: n }, O::Paths))
            }
            Job::Gif(p, fps, w) => {
                let out = with_suffix(&p, "", Some("gif"));
                let out = run!(J::Gif { input: p, output: out, fps, width: w }, O::Path);
                wrote_one(out)
            }
            Job::QrMake(s) => {
                let b = t::qr_image(&s, 8).map_err(|e| e.to_string())?;
                Ok((s, Some(b), Vec::new()))
            }
            Job::QrDecode => text(String::new()),
            Job::Hash(p, expected) => {
                let rows = run!(J::Hash { path: p, kinds: t::HashKind::ALL.to_vec() }, O::Hashes);
                let mut out: Vec<String> = rows.iter().map(|(k, v)| format!("{k:?}: {v}")).collect();
                if !expected.is_empty() {
                    let hit = rows.iter().find(|(_, v)| t::compare_hash(&expected, v));
                    out.insert(
                        0,
                        match hit {
                            Some((k, _)) => format!("Match ({k:?})\n"),
                            None => "No match\n".into(),
                        },
                    );
                }
                text(out.join("\n"))
            }
            Job::Meta(p) => {
                let rows = run!(J::Metadata(p), O::Pairs);
                text(if rows.is_empty() {
                    "No metadata.".into()
                } else {
                    rows.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n")
                })
            }
            Job::Strip(paths) => {
                if paths.is_empty() {
                    return Err("choose files first".into());
                }
                // Each copy goes next to its own original, so files from several folders run per folder.
                let mut by_dir: std::collections::BTreeMap<PathBuf, Vec<PathBuf>> = std::collections::BTreeMap::new();
                for path in paths {
                    by_dir.entry(dir_of(&path)).or_default().push(path);
                }
                let mut written = Vec::new();
                for (dir, paths) in by_dir {
                    match app.run_tool(J::StripMetadata { paths, out_dir: dir.clone() }).await {
                        Ok(O::Paths(paths)) => written.extend(paths),
                        Ok(other) => return Err(format!("unexpected tool output: {other:?}")),
                        // The copies made in the folders before stay, so the error lists them too.
                        Err(e) if written.is_empty() => return Err(e.to_string()),
                        Err(e) => return Err(format!("{e} (in {})\n\nCopies made before it:\n{}", dir.display(), list(&written))),
                    }
                }
                wrote(written)
            }
            Job::Index(dir, choice, depth) => {
                let format = [t::IndexFormat::Text, t::IndexFormat::Html, t::IndexFormat::Json, t::IndexFormat::Xml][choice];
                let options = t::IndexOptions { max_depth: depth, ..Default::default() };
                text(run!(J::Index { dir, format, options }, O::Text))
            }
            Job::Clipboard => match run!(J::Clipboard, O::Clipboard) {
                None => text("The clipboard is empty.".into()),
                Some(ClipboardContent::Text(s)) => {
                    text(format!("Text ({}):\n\n{s}", crate::presenters::copy::count(s.chars().count(), "character", "characters")))
                }
                Some(ClipboardContent::Image(b)) => Ok((format!("Image {}×{}", b.width(), b.height()), Some(b), Vec::new())),
                Some(ClipboardContent::Files(f)) => text(format!(
                    "{}:\n{}",
                    crate::presenters::copy::count(f.len(), "file", "files"),
                    f.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")
                )),
            },
            Job::Borderless(title, on) => {
                let title = run!(J::Borderless { title, on }, O::Window).ok_or("no window has that title")?;
                text(format!("{} \"{}\".", if on { "Removed the border of" } else { "Restored the border of" }, title))
            }
        }
    }
}

fn rate(bytes: u64) -> String {
    format!("{}/s", crate::presenters::history::format_size(bytes))
}

impl Render for ToolsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sp = spec(self.kind);
        let mut body = div()
            .flex()
            .flex_col()
            .gap(crate::theme::space::S3)
            .px(crate::theme::space::S8)
            .pt(crate::theme::space::S6)
            .pb(crate::theme::space::S8)
            .child(div().pb(crate::theme::space::S2).child(widgets::page_title(title(self.kind), sp.help, cx)));

        if let Some(test) = &self.test {
            let (colour, name) = TEST_COLOURS[test.read(cx).step % TEST_COLOURS.len()];
            let fullscreen = window.is_fullscreen();
            return crate::chrome::rounded(widgets::page(cx), window)
                .when(!fullscreen, |page| page.child(crate::chrome::TitleBar::new().title(title(self.kind)).flat()))
                .child(
                    div()
                        .id("monitor-test")
                        .flex_1()
                        .flex()
                        .items_end()
                        .justify_center()
                        .p(px(12.))
                        .bg(gpui::rgb(colour))
                        .text_color(if colour == 0xffffff || colour == 0xffff00 || colour == 0x00ffff {
                            gpui::black()
                        } else {
                            gpui::white()
                        })
                        .child(format!("{name} — click for the next color · Esc closes"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(test) = &this.test {
                                    test.update(cx, |test, cx| {
                                        test.step += 1;
                                        cx.notify();
                                    });
                                }
                            }),
                        ),
                );
        }
        if self.kind == ToolKind::NetworkMonitor {
            let mut table = div().flex().flex_col().gap(px(4.)).text_sm();
            table = table.child(
                div()
                    .flex()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(div().w(px(160.)).child("Interface"))
                    .child(div().w(px(110.)).child("Down"))
                    .child(div().w(px(110.)).child("Up"))
                    .child(div().w(px(110.)).child("Total down"))
                    .child(div().w(px(110.)).child("Total up")),
            );
            if self.net.is_empty() {
                table = table.child(widgets::muted("Sampling…", cx));
            }
            for (name, rx, tx, trx, ttx) in &self.net {
                table = table.child(
                    div()
                        .flex()
                        .child(div().w(px(160.)).truncate().child(name.clone()))
                        .child(div().w(px(110.)).child(rate(*rx)))
                        .child(div().w(px(110.)).child(rate(*tx)))
                        .child(div().w(px(110.)).child(crate::presenters::history::format_size(*trx)))
                        .child(div().w(px(110.)).child(crate::presenters::history::format_size(*ttx))),
                );
            }
            return crate::chrome::rounded(widgets::page(cx), window)
                .child(crate::chrome::TitleBar::new().title(title(self.kind)).flat())
                .child(body.child(widgets::card(cx).p(crate::theme::space::S4).child(table)));
        }

        // The inputs sit in one card of settings-style rows: label and state on the left, the
        // control on the right.
        let mut inputs: Vec<gpui::AnyElement> = Vec::new();
        // A file chosen during a run would show that run's result under the new file.
        let wait: widgets::Enabled = if self.busy { Err("Wait for this to finish".into()) } else { Ok(()) };
        if sp.pick != Pick::Nothing {
            let (what, button) = pick_words(self.kind, sp.pick);
            let chosen = chosen_line(&self.files);
            inputs.push(
                widgets::row_with(
                    what,
                    Some(chosen),
                    widgets::Slot::Hug,
                    widgets::pill_with(
                        "pick",
                        button,
                        Pill::Default,
                        false,
                        wait.clone(),
                        cx.listener(|this, _, _, cx| this.pick(false, cx)),
                        cx,
                    ),
                    cx,
                )
                .into_any_element(),
            );
        }
        if let Some(what) = sp.second {
            let chosen = chosen_line(self.second.as_slice());
            inputs.push(
                widgets::row_with(
                    what,
                    Some(chosen),
                    widgets::Slot::Hug,
                    widgets::pill_with(
                        "pick2",
                        "Choose…",
                        Pill::Default,
                        false,
                        wait.clone(),
                        cx.listener(|this, _, _, cx| this.pick(true, cx)),
                        cx,
                    ),
                    cx,
                )
                .into_any_element(),
            );
        }
        for (i, (label, _)) in sp.fields.iter().enumerate() {
            inputs.push(widgets::row(*label, Input::new(&self.fields[i]), cx).into_any_element());
        }
        if !sp.choices.is_empty() {
            let options = sp
                .choices
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let view = cx.entity().downgrade();
                    widgets::Choice::new(*c, self.choice == i, move |_, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.choice = i;
                            cx.notify();
                        });
                    })
                })
                .collect();
            inputs.push(
                widgets::row_with(
                    choice_label(self.kind),
                    None::<SharedString>,
                    widgets::Slot::Hug,
                    widgets::choice("choice", options, cx),
                    cx,
                )
                .into_any_element(),
            );
        }
        if !inputs.is_empty() {
            let mut card = widgets::card(cx).flex().flex_col().px(crate::theme::space::S5).py(crate::theme::space::S2);
            for (i, row) in inputs.into_iter().enumerate() {
                if i > 0 {
                    card = card.child(widgets::divider_h(cx));
                }
                card = card.child(row);
            }
            body = body.child(card);
        }

        if (self.image.is_some() || !self.output.is_empty()) && self.kind != ToolKind::ImageViewer {
            body = body.child(div().pt(crate::theme::space::S4).child(widgets::group_title("Result", cx)));
        }
        if let Some(image) = &self.image {
            body = body.child(
                div()
                    .flex()
                    .justify_center()
                    .p(px(12.))
                    .bg(crate::theme::extra(cx).stage)
                    .rounded(crate::theme::radius::CARD)
                    .child(img(image.clone()).max_w_full().max_h(px(420.)).rounded(crate::theme::radius::MD)),
            );
        }
        if !self.output.is_empty() {
            let tone = if self.failed { cx.theme().danger } else { cx.theme().foreground };
            body = body.child(
                widgets::card(cx)
                    .p(crate::theme::space::S4)
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(crate::theme::text::LABEL)
                    .text_color(tone)
                    .whitespace_normal()
                    .child(self.output.clone()),
            );
        }

        // Footer: secondary actions, then the one primary that names what it does.
        let mut actions: Vec<widgets::FooterAction> = Vec::new();
        if !self.output.is_empty() && !self.failed && !self.busy {
            // The clipboard viewer's text describes the clipboard: copying it would replace what it shows.
            if self.kind != ToolKind::ClipboardViewer {
                let out = self.output.clone();
                actions.push(widgets::FooterAction::new("copy", "Copy result", Pill::Ghost, move |_, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(out.clone()));
                }));
            }
            if let Some(image) = &self.made {
                let image = image.clone();
                actions.push(widgets::FooterAction::new(
                    "copy-image",
                    "Copy image",
                    Pill::Default,
                    cx.listener(move |_, _, _, cx| {
                        let app = cx.global::<UiState>().services.app.clone();
                        let image = image.clone();
                        cx.spawn(async move |this, cx| {
                            let said = match app.copy_image(image).await {
                                Ok(()) => "Copied to the clipboard.".to_owned(),
                                Err(e) => crate::presenters::notice::failure_line("Couldn't copy the image", &e.to_string()),
                            };
                            let _ = this.update(cx, |this, cx| {
                                this.note = Some(said.into());
                                cx.notify();
                            });
                        })
                        .detach();
                    }),
                ));
            }
            if let Some(path) = self.written.first().cloned() {
                actions.push(widgets::FooterAction::new(
                    "reveal",
                    "Show in folder",
                    Pill::Default,
                    cx.listener(move |this, _, _, cx| {
                        let shell = cx.global::<UiState>().services.shell.clone();
                        if let Err(e) = shell.reveal(&path) {
                            this.note = Some(crate::presenters::notice::failure_line("Couldn't show the folder", &e.to_string()).into());
                            cx.notify();
                        }
                    }),
                ));
            }
            if self.kind == ToolKind::IndexFolder {
                let out = self.output.clone();
                let ext = ["txt", "html", "json", "xml"].get(self.output_choice).copied().unwrap_or("txt");
                actions.push(widgets::FooterAction::new(
                    "save",
                    "Save…",
                    Pill::Default,
                    cx.listener(move |_, _, _, cx| {
                        let out = out.clone();
                        let spawner = cx.global::<crate::runtime::UiState>().services.spawner.clone();
                        let task = cx.background_spawn(async move {
                            let file = rfd::AsyncFileDialog::new().set_file_name(format!("index.{ext}")).save_file().await?;
                            let path = file.path().to_path_buf();
                            let write = move || crate::presenters::output::write_file(&path, out.as_bytes());
                            Some(match crate::runtime::blocking(&spawner, write).await {
                                Ok(()) => format!("Saved to {}.", file.path().display()),
                                Err(e) => crate::presenters::notice::failure_line("Couldn't save the index", &e.to_string()),
                            })
                        });
                        cx.spawn(async move |this, cx| {
                            let Some(said) = task.await else { return };
                            let _ = this.update(cx, |this, cx| {
                                this.note = Some(said.into());
                                cx.notify();
                            });
                        })
                        .detach();
                    }),
                ));
            }
        }
        if self.kind == ToolKind::ColorPicker {
            actions.push(widgets::FooterAction::new("from-screen", "Pick from screen", Pill::Default, |_, _, cx| {
                let dispatch = cx.global::<UiState>().services.dispatch.clone();
                dispatch(laqta_domain::Action::ScreenColorPicker);
            }));
        }
        if let Some(run) = run_label(self.kind, sp.run, self.choice) {
            let mut action = widgets::FooterAction::new("run", run, Pill::Primary, cx.listener(|this, _, _, cx| this.run(cx)));
            action.enabled = if self.busy {
                Err("Wait for this to finish".into())
            } else if sp.pick != Pick::Nothing && self.files.is_empty() && !(self.kind == ToolKind::QrCode) {
                Err(format!("{} first", pick_words(self.kind, sp.pick).1.trim_end_matches('…')).into())
            } else {
                Ok(())
            };
            actions.push(action);
        }
        let note = if self.busy { Some(SharedString::from("Working…")) } else { self.note.clone() };
        let mut page = widgets::tab_keys(crate::chrome::rounded(widgets::page(cx), window), &self.focus)
            .child(crate::chrome::TitleBar::new().title(title(self.kind)).flat())
            .child(div().flex_1().min_h_0().overflow_y_scrollbar().child(body));
        if !actions.is_empty() {
            page = page.child(widgets::footer(note, actions, cx));
        }
        page
    }
}

/// What the file row is called and what its button says.
fn pick_words(kind: ToolKind, pick: Pick) -> (&'static str, &'static str) {
    let video = matches!(kind, ToolKind::VideoConverter | ToolKind::VideoTrimmer | ToolKind::VideoThumbnailer | ToolKind::GifMaker);
    match pick {
        Pick::Folder => ("Folder", "Choose folder…"),
        Pick::Files if matches!(kind, ToolKind::StripMetadata) => ("Files", "Choose files…"),
        Pick::Files => ("Images", "Choose images…"),
        _ if video => ("Video", "Choose video…"),
        _ if matches!(kind, ToolKind::GifTrimmer) => ("Animated GIF", "Choose GIF…"),
        _ if matches!(kind, ToolKind::HashCheck | ToolKind::Metadata) => ("File", "Choose file…"),
        _ => ("Image", "Choose image…"),
    }
}

/// The line under a file row: what is chosen, or that nothing is yet.
fn chosen_line(files: &[PathBuf]) -> SharedString {
    let name = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string());
    match files {
        [] => "Nothing chosen yet".into(),
        [one] => one.display().to_string().into(),
        [first, rest @ ..] => format!("{} and {} more", name(first), rest.len()).into(),
    }
}

/// The label of a tool's choice row.
fn choice_label(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::ImageCombiner => "Direction",
        ToolKind::ImageResizer => "Fit",
        ToolKind::ImageConverter | ToolKind::IndexFolder => "Format",
        ToolKind::ImageWatermark => "Position",
        ToolKind::VideoConverter => "Codec",
        ToolKind::BorderlessWindow => "Border",
        _ => "Mode",
    }
}

/// The primary button's label. The QR tool's names the chosen mode.
fn run_label(kind: ToolKind, run: Option<&'static str>, choice: usize) -> Option<&'static str> {
    match kind {
        ToolKind::QrCode => Some(if choice == 0 { "Generate code" } else { "Decode an image…" }),
        _ => run,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::headless_tests::{QueuedSpawner, install, services};

    /// `-HashCheck file` opens the hash checker on the file and hashes it straight away.
    #[gpui::test]
    fn a_given_file_is_read_at_once(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let spawner = QueuedSpawner::default();
        install(cx, services(spawner.clone(), dir.path()));
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"abc").unwrap();

        let window = cx.add_window(|window, cx| ToolsWindow::new(ToolKind::HashCheck, vec![file.clone()], None, window, cx));
        for _ in 0..4 {
            cx.run_until_parked();
            spawner.run_all();
        }

        let output = window.read_with(cx, |this, _| this.output.clone()).unwrap();
        // SHA-256 of "abc".
        assert!(output.contains("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"), "{output}");
        assert!(window.read_with(cx, |this, _| this.written.is_empty()).unwrap(), "hashing writes nothing to show");
    }

    /// A tool that fails says why in words, without the kind of error.
    #[gpui::test]
    fn a_failed_tool_says_why_without_the_error_kind(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let spawner = QueuedSpawner::default();
        install(cx, services(spawner.clone(), dir.path()));
        let file = dir.path().join("a.png");
        std::fs::write(&file, b"not a picture").unwrap();

        let window = cx.add_window(|window, cx| ToolsWindow::new(ToolKind::ImageViewer, vec![file.clone()], None, window, cx));
        for _ in 0..4 {
            cx.run_until_parked();
            spawner.run_all();
        }

        let (output, failed) = window.read_with(cx, |this, _| (this.output.clone(), this.failed)).unwrap();
        assert!(failed, "{output}");
        assert!(output.starts_with("The tool failed. "), "{output}");
        let why = output.trim_start_matches("The tool failed. ").to_lowercase();
        assert!(!["unreadable:", "i/o:", "unsupported:"].iter().any(|k| why.starts_with(k)), "{output}");
    }

    /// A run that wrote a file keeps its path, for Show in folder.
    #[gpui::test]
    fn a_written_file_can_be_shown(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let spawner = QueuedSpawner::default();
        install(cx, services(spawner.clone(), dir.path()));
        // A 1×1 BMP: file header, info header, one pixel padded to four bytes.
        let bmp = dir.path().join("a.bmp");
        let mut bytes = b"BM".to_vec();
        for v in [58u32, 0, 54, 40, 1, 1] {
            bytes.extend(v.to_le_bytes());
        }
        bytes.extend([1, 0, 24, 0]);
        for v in [0u32, 4, 2835, 2835, 0, 0] {
            bytes.extend(v.to_le_bytes());
        }
        bytes.extend([0, 0, 255, 0]);
        std::fs::write(&bmp, bytes).unwrap();

        let window = cx.add_window(|window, cx| ToolsWindow::new(ToolKind::ImageConverter, vec![bmp.clone()], None, window, cx));
        window.update(cx, |this, _, cx| this.run(cx)).unwrap();
        for _ in 0..4 {
            cx.run_until_parked();
            spawner.run_all();
        }

        let (output, written) = window.read_with(cx, |this, _| (this.output.clone(), this.written.clone())).unwrap();
        assert_eq!(written.len(), 1, "{output}");
        assert!(written[0].is_file(), "{output}");
    }

    /// The monitor test fills every monitor: a click changes the colour on all, and closing one closes all.
    #[gpui::test]
    fn the_monitor_test_is_one_test_on_every_monitor(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        install(cx, services(QueuedSpawner::default(), dir.path()));
        cx.update(|cx| {
            let display = cx.displays().into_iter().next();
            open_colour_test(vec![display.clone(), display], cx);
        });
        let windows = cx.windows();
        assert_eq!(windows.len(), 2);

        let mut first = gpui::VisualTestContext::from_window(windows[0], cx);
        first.update(|window, cx| window.draw(cx).clear(cx));
        first.simulate_click(gpui::point(px(400.), px(300.)), gpui::Modifiers::default());
        first.run_until_parked();
        let steps: Vec<usize> = windows
            .iter()
            .map(|window| {
                let root = window.downcast::<Root>().unwrap();
                root.read_with(cx, |root, cx| {
                    let tool = root.view().clone().downcast::<ToolsWindow>().unwrap();
                    tool.read(cx).test.as_ref().unwrap().read(cx).step
                })
                .unwrap()
            })
            .collect();
        assert_eq!(steps, [1, 1]);

        windows[1].update(cx, |_, window, _| window.remove_window()).unwrap();
        cx.run_until_parked();
        assert!(cx.windows().is_empty(), "closing one window ends the test on the other");
    }
}
