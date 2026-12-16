//! Image files read and decoded for the app. The file read goes through `files`; the decode and the
//! thumbnail run on the compute pool.

use std::path::{Path, PathBuf};

use laqta_domain::Bitmap;
use laqta_domain::history::is_video_name;
use laqta_ports::{AppError, TranscodeSpec};

use crate::dispatcher::App;
use crate::files;
use crate::task::compute;

impl App {
    /// Reads the image file at `path` and decodes it. A file that can be read but not decoded is `Unreadable`.
    pub async fn decode_file(&self, path: PathBuf) -> Result<Bitmap, AppError> {
        let bytes = files::read(self.ports.spawner.as_ref(), path).await.map_err(|error| AppError::Io(error.to_string()))?;
        let codecs = self.ports.codecs.clone();
        let work = move || -> Result<Bitmap, AppError> { codecs.decode(&bytes).map_err(|error| AppError::Unreadable(error.to_string())) };
        compute(self.ports.spawner.as_ref(), work).await
    }

    /// Reads the image file at `path` and returns it scaled to fit `max_side` by `max_side`, keeping its aspect ratio.
    /// For a video it is a frame from a second in (the first frame of a shorter one), taken through FFmpeg.
    pub async fn thumbnail_file(&self, path: PathBuf, max_side: u32) -> Result<Bitmap, AppError> {
        let video = path.file_name().and_then(|name| name.to_str()).is_some_and(is_video_name);
        let bytes = if video { self.video_frame(&path).await? } else { self.read_bytes(path).await? };
        let codecs = self.ports.codecs.clone();
        let work = move || -> Result<Bitmap, AppError> {
            let decoded = codecs.decode(&bytes).map_err(|error| AppError::Unreadable(error.to_string()))?;
            Ok(laqta_imaging::thumbnail(&decoded, max_side, max_side))
        };
        compute(self.ports.spawner.as_ref(), work).await
    }

    async fn read_bytes(&self, path: PathBuf) -> Result<Vec<u8>, AppError> {
        files::read(self.ports.spawner.as_ref(), path).await.map_err(|error| AppError::Io(error.to_string()))
    }

    /// One frame of `video` as PNG bytes. FFmpeg writes it to a temporary file, removed afterwards.
    async fn video_frame(&self, video: &Path) -> Result<Vec<u8>, AppError> {
        let spawner = self.ports.spawner.as_ref();
        let unique = format!("{}-{:016x}", std::process::id(), self.ports.rng.next_u64());
        let frame = std::env::temp_dir().join(format!("laqta-frame-{unique}.png"));
        let mut made = Ok(());
        // A second in skips a countdown or a first black frame; a shorter video has nothing there.
        for at in [1.0, 0.0] {
            let spec = TranscodeSpec { start_secs: Some(at), single_frame: true, ..TranscodeSpec::default() };
            made = self.ports.media.transcode(video, &frame, spec).await;
            if made.is_ok() {
                break;
            }
        }
        let bytes = match made {
            Ok(()) => self.read_bytes(frame.clone()).await,
            Err(error) => Err(AppError::from(error)),
        };
        // Also after a failure: FFmpeg may have written part of the file.
        let _ = files::remove(spawner, frame).await;
        bytes
    }

    /// Puts `image` on the clipboard through the `Clipboard` port, as a capture's copy step does, so
    /// every program that pastes pictures can paste it. The port call blocks, so it runs on the
    /// blocking pool.
    pub async fn copy_image(&self, image: Bitmap) -> Result<(), AppError> {
        let clipboard = self.ports.clipboard.clone();
        let (tx, rx) = futures_channel::oneshot::channel();
        self.ports
            .spawner
            .run_blocking(Box::new(move || {
                let _ = tx.send(clipboard.set_image(&image));
            }))
            .await;
        rx.await.map_err(|_| AppError::Io("the clipboard call did not finish".to_owned()))?.map_err(AppError::from)
    }

    /// Reads the image file at `path` and puts the picture on the clipboard.
    pub async fn copy_image_file(&self, path: PathBuf) -> Result<(), AppError> {
        let image = self.decode_file(path).await?;
        self.copy_image(image).await
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::unwrap_used)]

    use std::sync::Arc;

    use futures_lite::future::block_on;
    use laqta_domain::{Bitmap, PixelFormat, Settings};
    use laqta_ports::fakes::{
        ClipboardBehaviour, CountingRng, FakeClipboard, FakeHoverSource, FakeNotifier, FakeOverlay, FakeScreen, FakeShell, InlineSpawner,
        ManualClock,
    };
    use laqta_ports::{AppError, HostInfo};
    use tempfile::TempDir;

    use super::App;
    use crate::dispatcher::Ports;

    fn in_compute_pool<R: Send>(body: impl FnOnce() -> R + Send) -> R {
        rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap().install(body)
    }

    fn app() -> Arc<App> {
        app_with(Arc::new(laqta_ports::fakes::FakeMedia::default()))
    }

    fn app_with(media: Arc<dyn laqta_ports::Media>) -> Arc<App> {
        App::new(
            Ports {
                screen: Arc::new(FakeScreen::new(Vec::new())),
                clipboard: Arc::new(FakeClipboard::new(ClipboardBehaviour::Succeed)),
                shell: Arc::new(FakeShell::default()),
                clock: Arc::new(ManualClock::new(jiff::civil::date(2026, 11, 7).at(14, 3, 22, 0))),
                spawner: Arc::new(InlineSpawner::default()),
                overlay: Arc::new(FakeOverlay::default()),
                tools: Arc::new(laqta_ports::fakes::FakeToolHost::default()),
                prompt: Arc::new(laqta_ports::fakes::FakePrompt::default()),
                editor: Arc::new(laqta_ports::fakes::FakeEditorHost::default()),
                media,
                stream: Arc::new(laqta_ports::fakes::FakeScreenStream::default()),
                ocr: Arc::new(laqta_ports::fakes::FakeOcr::default()),
                window_ops: Arc::new(laqta_ports::fakes::FakeWindowOps::default()),
                input: Arc::new(laqta_ports::fakes::FakeInputSynth::default()),
                highlighter: Arc::new(laqta_ports::fakes::FakeHighlighter::default()),
                background: Arc::new(laqta_ports::fakes::FakeBackgroundRemover::default()),
                analyzer: Arc::new(laqta_ports::fakes::FakeAnalyzer::default()),
                inpainter: Arc::new(laqta_ports::fakes::FakeInpainter),
                watcher: Arc::new(laqta_ports::fakes::FakeFileWatcher::default()),
                uploaders: Arc::new(laqta_ports::fakes::FakeUploaders::default()),
                hover: Arc::new(FakeHoverSource::new(Vec::new())),
                notifier: Arc::new(FakeNotifier::default()),
                rng: Arc::new(CountingRng::default()),
                host: HostInfo::default(),
                codecs: laqta_imaging::Codecs::builtin(),
            },
            Settings::default(),
        )
    }

    fn solid(width: u32, height: u32) -> Bitmap {
        let pixels: Vec<u8> = std::iter::repeat_n([10, 20, 30, 255], width as usize * height as usize).flatten().collect();
        Bitmap::new(width, height, PixelFormat::Rgba8, pixels.into()).unwrap()
    }

    #[test]
    fn decode_file_round_trips_a_png() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("pixels.png");
        let pixels: Vec<u8> = (0..24).collect();
        let original = Bitmap::new(3, 2, PixelFormat::Rgba8, pixels.into()).unwrap();
        let png = in_compute_pool(|| laqta_imaging::encode_png(&original).unwrap());
        std::fs::write(&path, png).unwrap();

        let decoded = in_compute_pool(|| block_on(app().decode_file(path))).unwrap();

        assert_eq!((decoded.width(), decoded.height()), (3, 2));
        assert_eq!(decoded.pixels(), original.pixels());
    }

    #[test]
    fn thumbnail_file_fits_the_side_and_keeps_the_aspect() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("wide.png");
        let png = in_compute_pool(|| laqta_imaging::encode_png(&solid(4000, 3000)).unwrap());
        std::fs::write(&path, png).unwrap();

        let thumb = in_compute_pool(|| block_on(app().thumbnail_file(path, 256))).unwrap();

        assert_eq!((thumb.width(), thumb.height()), (256, 192));
    }

    #[test]
    fn thumbnail_file_keeps_an_image_that_already_fits() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("small.png");
        let png = in_compute_pool(|| laqta_imaging::encode_png(&solid(4, 3)).unwrap());
        std::fs::write(&path, png).unwrap();

        let thumb = in_compute_pool(|| block_on(app().thumbnail_file(path, 256))).unwrap();

        assert_eq!((thumb.width(), thumb.height()), (4, 3));
    }

    #[test]
    fn missing_file_is_an_io_error() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing.png");

        let result = in_compute_pool(|| block_on(app().decode_file(missing)));

        assert!(matches!(result, Err(AppError::Io(_))));
    }

    #[test]
    fn a_file_that_is_no_image_is_unsupported() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("notes.png");
        std::fs::write(&path, b"not a picture").unwrap();

        let result = in_compute_pool(|| block_on(app().decode_file(path)));

        assert!(matches!(result, Err(AppError::Unreadable(_))));
    }

    #[test]
    fn copy_image_reaches_the_clipboard_port() {
        let image = Bitmap::new(1, 1, PixelFormat::Rgba8, Arc::from(vec![0u8; 4])).unwrap();
        assert!(block_on(app().copy_image(image)).is_ok());
    }

    #[test]
    fn a_video_thumbnail_is_a_frame_ffmpeg_takes_from_it() {
        let media = Arc::new(laqta_ports::fakes::FakeMedia::default());
        *media.frame.lock().unwrap() = Some(in_compute_pool(|| laqta_imaging::encode_png(&solid(1920, 1080)).unwrap()));
        let app = app_with(media.clone());

        let thumb = in_compute_pool(|| block_on(app.thumbnail_file(std::path::PathBuf::from("/v/Laqta 1.mp4"), 400))).unwrap();

        assert_eq!((thumb.width(), thumb.height()), (400, 225));
        let calls = media.calls.lock().unwrap();
        let frame = calls[0].strip_prefix("transcode /v/Laqta 1.mp4 ").expect("the video went to FFmpeg");
        assert!(!std::path::Path::new(frame).is_file(), "the frame file is removed");
    }
}
