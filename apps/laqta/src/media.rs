//! FFmpeg on first use (ADR 005): found on PATH, at the configured path, or in the data folder;
//! otherwise Laqta asks once and downloads the pinned build through verified fetch. A recording asks in `prepare`,
//! before anything of it is on screen; `start` only uses what is on disk.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use laqta_domain::record::RecordSpec;
use laqta_domain::workflow::ToastOptions;
use laqta_media::{FfmpegMedia, FfmpegPaths};
use laqta_ports::{BoxFuture, Media, MediaInfo, Notifier, PortError, Prompt, RecordingHandle, RecordingInput, Toast, TranscodeSpec};

/// The title of the download toasts.
const TITLE: &str = "FFmpeg";

/// Looks for FFmpeg on this computer: the configured path, then the data folder, then `PATH`.
type Find = fn(&str, &Path) -> Option<FfmpegPaths>;

pub struct LazyMedia {
    data: PathBuf,
    configured: Arc<dyn Fn() -> String + Send + Sync>,
    prompt: Arc<dyn Prompt>,
    /// Where the download is reported, as toasts.
    notifier: Arc<dyn Notifier>,
    find: Find,
    /// The resolved FFmpeg, with the configured path it was resolved from.
    ready: Mutex<Option<(String, Arc<FfmpegMedia>)>>,
    /// Held while one call resolves FFmpeg, so calls that start together ask and download once. It holds
    /// how many attempts have ended, whether the last one was declined, and the path it was for.
    resolving: async_lock::Mutex<(u64, bool, String)>,
    /// The attempt count, readable without waiting for the lock.
    attempts: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for LazyMedia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyMedia").finish_non_exhaustive()
    }
}

impl LazyMedia {
    /// `ui` asks before a download and shows its progress as toasts.
    pub fn new<U: Prompt + Notifier + 'static>(data: PathBuf, configured: Arc<dyn Fn() -> String + Send + Sync>, ui: Arc<U>) -> Self {
        LazyMedia {
            data,
            configured,
            prompt: ui.clone(),
            notifier: ui,
            find: laqta_media::find_ffmpeg,
            ready: Mutex::new(None),
            resolving: async_lock::Mutex::new((0, false, String::new())),
            attempts: 0.into(),
        }
    }

    /// The resolved FFmpeg when it was resolved from `configured`.
    fn ready_for(&self, configured: &str) -> Option<Arc<FfmpegMedia>> {
        self.ready.lock().ok().and_then(|g| g.clone()).filter(|(from, _)| from == configured).map(|(_, m)| m)
    }

    /// The FFmpeg resolved last, whatever path it was resolved from.
    fn prepared(&self) -> Option<Arc<FfmpegMedia>> {
        self.ready.lock().ok().and_then(|g| g.clone()).map(|(_, m)| m)
    }

    /// The FFmpeg on this computer, without asking or downloading.
    fn on_disk(&self, configured: &str) -> Option<Arc<FfmpegMedia>> {
        self.ready_for(configured).or_else(|| Some(self.store(configured, (self.find)(configured, &self.data)?)))
    }

    fn store(&self, configured: &str, paths: FfmpegPaths) -> Arc<FfmpegMedia> {
        let media = Arc::new(FfmpegMedia::new(paths, self.data.join("recordings-tmp")));
        if let Ok(mut g) = self.ready.lock() {
            *g = Some((configured.to_owned(), media.clone()));
        }
        media
    }

    /// FFmpeg, asked for and downloaded when it is not on this computer. `downloading` is the toast shown while it
    /// downloads. Dropping the future stops the download.
    async fn get(&self, downloading: &str) -> Result<Arc<FfmpegMedia>, PortError> {
        // A changed path in the settings resolves again, so the next recording uses it.
        let configured = (self.configured)();
        if let Some(m) = self.ready_for(&configured) {
            return Ok(m);
        }
        let seen = self.attempts.load(Ordering::SeqCst);
        let mut resolving = self.resolving.lock().await;
        // Another call may have resolved it while this one waited.
        if let Some(m) = self.ready_for(&configured) {
            return Ok(m);
        }
        // Or tried and failed: the calls that waited for it share its outcome instead of asking again. A
        // call for another path (the setting changed meanwhile) tries that one.
        if resolving.0 != seen && resolving.2 == configured {
            return Err(if resolving.1 {
                PortError::Cancelled
            } else {
                PortError::Failed("FFmpeg could not be set up; try again, or choose its location in Settings > Recording.".into())
            });
        }
        let result = self.resolve(&configured, downloading).await;
        resolving.0 += 1;
        resolving.1 = matches!(result, Err(PortError::Cancelled));
        resolving.2.clone_from(&configured);
        self.attempts.store(resolving.0, Ordering::SeqCst);
        result
    }

    async fn resolve(&self, configured: &str, downloading: &str) -> Result<Arc<FfmpegMedia>, PortError> {
        let paths = match (self.find)(configured, &self.data) {
            Some(p) => p,
            // No pinned build to download (macOS): say how to get one, not offer a download.
            None if !laqta_media::can_download_ffmpeg() => {
                return Err(PortError::Failed(
                    "Recording and video tools need FFmpeg, and none was found. Install it (with Homebrew: brew install ffmpeg), \
                     or choose its location in Settings > Recording."
                        .into(),
                ));
            }
            None => {
                let ok = self
                    .prompt
                    .confirm(
                        "FFmpeg is needed",
                        "Recording and video tools use FFmpeg. Download the pinned FFmpeg 9.0.2 build now (about 190 MB)?",
                    )
                    .await?;
                if !ok {
                    return Err(PortError::Cancelled);
                }
                let toast = Toast {
                    title: TITLE.to_owned(),
                    body: downloading.to_owned(),
                    image: None,
                    path: None,
                    url: None,
                    options: ToastOptions { duration_ms: 6000, ..ToastOptions::default() },
                };
                if let Err(error) = self.notifier.toast(toast) {
                    tracing::warn!(%error, "the download notice was not shown");
                }
                let progress = crate::models::toast_progress(&self.notifier, TITLE, "FFmpeg");
                laqta_media::download_ffmpeg(&self.data, progress, Arc::new(AtomicBool::new(false))).await?
            }
        };
        Ok(self.store(configured, paths))
    }
}

/// The toast while FFmpeg downloads for a recording, and for a video tool.
const FOR_RECORDING: &str = "Downloading FFmpeg. The recording continues when it is ready; start it again to cancel.";
const FOR_TOOL: &str = "Downloading FFmpeg. This can take a few minutes.";

impl Media for LazyMedia {
    fn prepare(&self, _spec: RecordSpec) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async move { self.get(FOR_RECORDING).await.map(drop) })
    }
    /// Never asks or downloads: the recording's windows are already on screen.
    fn start(
        &self,
        input: RecordingInput,
        spec: RecordSpec,
        output: PathBuf,
    ) -> BoxFuture<'_, Result<Box<dyn RecordingHandle>, PortError>> {
        Box::pin(async move {
            // A path set since `prepare` that holds no FFmpeg leaves the one `prepare` found.
            let m = self
                .on_disk(&(self.configured)())
                .or_else(|| self.prepared())
                .ok_or_else(|| PortError::Failed("FFmpeg is not set up. Record again to set it up.".into()))?;
            m.start(input, spec, output).await
        })
    }
    fn transcode(&self, input: &Path, output: &Path, spec: TranscodeSpec) -> BoxFuture<'_, Result<(), PortError>> {
        let (i, o) = (input.to_path_buf(), output.to_path_buf());
        Box::pin(async move {
            let m = self.get(FOR_TOOL).await?;
            m.transcode(&i, &o, spec).await
        })
    }
    fn probe(&self, input: &Path) -> BoxFuture<'_, Result<MediaInfo, PortError>> {
        let i = input.to_path_buf();
        Box::pin(async move {
            let m = self.get(FOR_TOOL).await?;
            m.probe(&i).await
        })
    }
}

/// FFmpeg, or the native Windows recorder when the settings choose it. A recording the
/// native recorder refuses (an area, another codec, the camera, custom arguments) or fails to
/// start reopens the screen stream and records with FFmpeg instead.
pub struct SwitchingMedia {
    ffmpeg: Arc<dyn Media>,
    native: Option<Arc<dyn Media>>,
    stream: Arc<dyn laqta_ports::ScreenStream>,
    /// The native recorder did not start a recording `prepare` gave it, so the next `prepare` gets FFmpeg too.
    native_failed: AtomicBool,
}

impl SwitchingMedia {
    pub fn new(ffmpeg: Arc<dyn Media>, native: Option<Arc<dyn Media>>, stream: Arc<dyn laqta_ports::ScreenStream>) -> Self {
        SwitchingMedia { ffmpeg, native, stream, native_failed: AtomicBool::new(false) }
    }
}

impl laqta_ports::Media for SwitchingMedia {
    /// FFmpeg is made ready for what the native recorder refuses, and after the native recorder failed to start:
    /// `start` cannot ask for FFmpeg, so recording again does.
    fn prepare(&self, spec: RecordSpec) -> BoxFuture<'_, Result<(), PortError>> {
        Box::pin(async move {
            if spec.backend == laqta_domain::record::RecorderBackend::Native
                && let Some(native) = &self.native
                && native.prepare(spec.clone()).await.is_ok()
                && !self.native_failed.load(Ordering::SeqCst)
            {
                return Ok(());
            }
            let result = self.ffmpeg.prepare(spec).await;
            // Cleared once it was asked for and answered, not when a stop dropped this future in the middle. After a
            // no, the native recorder gets another try.
            self.native_failed.store(false, Ordering::SeqCst);
            result
        })
    }
    fn start(
        &self,
        input: laqta_ports::RecordingInput,
        spec: laqta_domain::record::RecordSpec,
        output: std::path::PathBuf,
    ) -> laqta_ports::BoxFuture<'_, Result<Box<dyn laqta_ports::RecordingHandle>, laqta_ports::PortError>> {
        Box::pin(async move {
            let native = spec.backend == laqta_domain::record::RecorderBackend::Native;
            if let (true, Some(n)) = (native, &self.native) {
                match n.start(input, spec.clone(), output.clone()).await {
                    // A refusal: the recording needs something only FFmpeg does.
                    Err(laqta_ports::PortError::Unsupported(why)) => {
                        self.native_failed.store(true, Ordering::SeqCst);
                        tracing::info!("native recorder declined ({why}); recording with FFmpeg");
                        let input = self.stream.open(spec.area, spec.show_cursor, spec.fps, &spec.audio).await?;
                        return self.ffmpeg.start(input, spec, output).await;
                    }
                    // A failure before the recording exists (no encoder, a lost device): FFmpeg gets a
                    // try, and if it fails too the error keeps the native recorder's cause.
                    Err(laqta_ports::PortError::Failed(why)) => {
                        self.native_failed.store(true, Ordering::SeqCst);
                        tracing::warn!("native recorder failed to start ({why}); recording with FFmpeg");
                        let input = self.stream.open(spec.area, spec.show_cursor, spec.fps, &spec.audio).await?;
                        return match self.ffmpeg.start(input, spec, output).await {
                            Err(laqta_ports::PortError::Failed(ffmpeg)) => {
                                Err(laqta_ports::PortError::Failed(format!("{why}. FFmpeg could not record either: {ffmpeg}")))
                            }
                            other => other,
                        };
                    }
                    other => return other,
                }
            }
            self.ffmpeg.start(input, spec, output).await
        })
    }
    fn transcode(
        &self,
        input: &std::path::Path,
        output: &std::path::Path,
        spec: laqta_ports::TranscodeSpec,
    ) -> laqta_ports::BoxFuture<'_, Result<(), laqta_ports::PortError>> {
        self.ffmpeg.transcode(input, output, spec)
    }
    fn probe(&self, input: &std::path::Path) -> laqta_ports::BoxFuture<'_, Result<laqta_ports::MediaInfo, laqta_ports::PortError>> {
        self.ffmpeg.probe(input)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use futures_lite::future::{block_on, poll_once};
    use laqta_domain::geometry::PhysRect;
    use laqta_domain::record::{Quality, RecorderBackend, VideoCodec};
    use laqta_ports::ScreenStream as _;
    use laqta_ports::fakes::FakeScreenStream;

    use super::*;

    /// Counts the questions, and answers no to them or leaves them open.
    #[derive(Default)]
    struct Ui {
        asked: std::sync::atomic::AtomicUsize,
        says_no: AtomicBool,
    }

    impl Prompt for Ui {
        fn ask_text(&self, _: &str, _: &str) -> BoxFuture<'_, Result<String, PortError>> {
            Box::pin(async { Err(PortError::Cancelled) })
        }
        fn choose(&self, _: &str, _: &[String]) -> BoxFuture<'_, Result<usize, PortError>> {
            Box::pin(async { Err(PortError::Cancelled) })
        }
        fn show_text(&self, _: &str, _: &str) -> BoxFuture<'_, Result<(), PortError>> {
            Box::pin(async { Err(PortError::Cancelled) })
        }
        fn confirm(&self, _: &str, _: &str) -> BoxFuture<'_, Result<bool, PortError>> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            if self.says_no.load(Ordering::SeqCst) {
                return Box::pin(async { Ok(false) });
            }
            Box::pin(std::future::pending())
        }
    }

    impl Notifier for Ui {
        fn toast(&self, _: Toast) -> Result<(), PortError> {
            Ok(())
        }
    }

    /// The FFmpeg adapter on a computer without FFmpeg.
    fn without_ffmpeg(data: PathBuf) -> (LazyMedia, Arc<Ui>) {
        let ui = Arc::new(Ui::default());
        let mut media = LazyMedia::new(data, Arc::new(String::new), ui.clone());
        media.find = |_, _| None;
        (media, ui)
    }

    fn spec(backend: RecorderBackend) -> RecordSpec {
        RecordSpec {
            area: PhysRect { x: 0, y: 0, width: 4, height: 4 },
            codec: VideoCodec::X264,
            fps: 30,
            quality: Quality::Default,
            show_cursor: false,
            audio: Vec::new(),
            custom_args: String::new(),
            camera: None,
            gif_max_width: 0,
            backend,
        }
    }

    /// The recording's windows are on screen by the time `start` runs, so it must not wait for an answer or a
    /// download: it fails at once.
    #[test]
    fn start_never_asks_for_ffmpeg() {
        let root = tempfile::tempdir().unwrap();
        let (media, ui) = without_ffmpeg(root.path().to_path_buf());
        let stream = FakeScreenStream::default();
        let input = block_on(stream.open(PhysRect { x: 0, y: 0, width: 4, height: 4 }, false, 30, &[])).unwrap();

        let started = block_on(poll_once(media.start(input, spec(RecorderBackend::Ffmpeg), root.path().join("a.mp4"))));
        assert!(matches!(started, Some(Err(PortError::Failed(_)))), "start waited");
        assert_eq!(ui.asked.load(Ordering::SeqCst), 0);
    }

    /// Asking is `prepare`'s, and a prepare that is dropped (the recording was stopped) leaves nothing that blocks
    /// the next one.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_dropped_prepare_lets_the_next_one_ask() {
        let root = tempfile::tempdir().unwrap();
        let (media, ui) = without_ffmpeg(root.path().to_path_buf());
        for asked in 1..=2 {
            let mut prepare = media.prepare(spec(RecorderBackend::Ffmpeg));
            assert!(block_on(poll_once(&mut prepare)).is_none(), "it waits for the answer");
            assert_eq!(ui.asked.load(Ordering::SeqCst), asked);
        }
    }

    /// A native recorder that takes every recording, or refuses each one.
    #[cfg(any(windows, target_os = "linux"))]
    struct Native {
        takes: bool,
    }

    #[cfg(any(windows, target_os = "linux"))]
    impl Media for Native {
        fn prepare(&self, _: RecordSpec) -> BoxFuture<'_, Result<(), PortError>> {
            Box::pin(std::future::ready(if self.takes { Ok(()) } else { Err(PortError::Unsupported("the codec".into())) }))
        }
        fn start(&self, _: RecordingInput, _: RecordSpec, _: PathBuf) -> BoxFuture<'_, Result<Box<dyn RecordingHandle>, PortError>> {
            Box::pin(std::future::ready(Err(PortError::Failed("no encoder".into()))))
        }
        fn transcode(&self, _: &Path, _: &Path, _: TranscodeSpec) -> BoxFuture<'_, Result<(), PortError>> {
            Box::pin(std::future::pending())
        }
        fn probe(&self, _: &Path) -> BoxFuture<'_, Result<MediaInfo, PortError>> {
            Box::pin(std::future::pending())
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn ffmpeg_is_asked_for_only_when_it_will_record() {
        // (recorder chosen, native takes it, asks for FFmpeg)
        let cases = [(RecorderBackend::Ffmpeg, true, true), (RecorderBackend::Native, true, false), (RecorderBackend::Native, false, true)];
        for (backend, takes, asks) in cases {
            let root = tempfile::tempdir().unwrap();
            let (ffmpeg, ui) = without_ffmpeg(root.path().to_path_buf());
            let media = SwitchingMedia::new(Arc::new(ffmpeg), Some(Arc::new(Native { takes })), Arc::new(FakeScreenStream::default()));
            let prepared = block_on(poll_once(media.prepare(spec(backend))));
            assert_eq!(prepared.is_none(), asks, "{backend:?}, takes {takes}");
            assert_eq!(ui.asked.load(Ordering::SeqCst), usize::from(asks), "{backend:?}, takes {takes}");
        }
    }

    /// The native recorder takes the recording and cannot start it, and FFmpeg is not here: the recording fails at
    /// once, and recording again asks for FFmpeg, until the question is answered.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn recording_again_asks_for_ffmpeg_after_the_native_recorder_failed() {
        let root = tempfile::tempdir().unwrap();
        let (ffmpeg, ui) = without_ffmpeg(root.path().to_path_buf());
        let stream = Arc::new(FakeScreenStream::default());
        let media = SwitchingMedia::new(Arc::new(ffmpeg), Some(Arc::new(Native { takes: true })), stream.clone());
        let native = || spec(RecorderBackend::Native);

        assert!(matches!(block_on(poll_once(media.prepare(native()))), Some(Ok(()))));
        let input = block_on(stream.open(native().area, false, 30, &[])).unwrap();
        let Some(Err(PortError::Failed(why))) = block_on(poll_once(media.start(input, native(), root.path().join("a.mp4")))) else {
            panic!("start waited or started");
        };
        assert!(why.contains("no encoder") && why.contains("Record again"), "{why}");
        assert_eq!(ui.asked.load(Ordering::SeqCst), 0);

        for asked in 1..=2 {
            assert!(block_on(poll_once(media.prepare(native()))).is_none(), "it asks for FFmpeg, and asks again after a stop");
            assert_eq!(ui.asked.load(Ordering::SeqCst), asked);
        }
        ui.says_no.store(true, Ordering::SeqCst);
        assert!(matches!(block_on(poll_once(media.prepare(native()))), Some(Err(PortError::Cancelled))));
        assert!(matches!(block_on(poll_once(media.prepare(native()))), Some(Ok(()))), "the native recorder gets another try");
    }

    /// A path that was changed to one without FFmpeg after `prepare` does not fail the recording it prepared.
    #[test]
    fn a_path_changed_after_prepare_keeps_the_ffmpeg_it_found() {
        let root = tempfile::tempdir().unwrap();
        let found = fake_ffmpeg(root.path(), "first");
        let setting = Arc::new(Mutex::new(found.to_string_lossy().into_owned()));
        let read = setting.clone();
        let mut media = LazyMedia::new(root.path().join("data"), Arc::new(move || read.lock().unwrap().clone()), Arc::new(Ui::default()));
        // Only the configured folder is looked in: the computer running the test may have FFmpeg on its PATH.
        media.find = |configured, data| Path::new(configured).is_dir().then(|| laqta_media::find_ffmpeg(configured, data)).flatten();
        block_on(media.prepare(spec(RecorderBackend::Ffmpeg))).unwrap();

        *setting.lock().unwrap() = root.path().join("nothing here").to_string_lossy().into_owned();
        let input = block_on(FakeScreenStream::default().open(PhysRect { x: 0, y: 0, width: 4, height: 4 }, false, 30, &[])).unwrap();
        // The stand-in is not a program, so FFmpeg fails to run; what matters is that it was used.
        let Err(error) = block_on(media.start(input, spec(RecorderBackend::Ffmpeg), root.path().join("a.mp4"))) else {
            panic!("the stand-in started");
        };
        assert!(!error.to_string().contains("not set up"), "{error}");
    }

    /// A folder holding stand-ins for both binaries; nothing runs them.
    fn fake_ffmpeg(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for exe in ["ffmpeg", "ffprobe"] {
            let file = if cfg!(windows) { format!("{exe}.exe") } else { exe.to_owned() };
            std::fs::write(dir.join(file), b"").unwrap();
        }
        dir
    }

    /// A saved FFmpeg path replaces the one resolved earlier, and an unchanged path keeps it.
    #[test]
    fn a_changed_ffmpeg_path_resolves_again() {
        let root = tempfile::tempdir().unwrap();
        let (first, second) = (fake_ffmpeg(root.path(), "first"), fake_ffmpeg(root.path(), "second"));
        let setting = Arc::new(Mutex::new(first.to_string_lossy().into_owned()));
        let read = setting.clone();
        let media = LazyMedia::new(root.path().join("data"), Arc::new(move || read.lock().unwrap().clone()), Arc::new(Ui::default()));
        let ffmpeg_dir = |m: Arc<FfmpegMedia>| m.paths().ffmpeg.parent().unwrap().to_path_buf();

        let a = block_on(media.get("")).unwrap();
        assert_eq!(ffmpeg_dir(a.clone()), first);
        let again = block_on(media.get("")).unwrap();
        assert!(Arc::ptr_eq(&a, &again), "an unchanged path reuses the resolved FFmpeg");

        *setting.lock().unwrap() = second.to_string_lossy().into_owned();
        let b = block_on(media.get("")).unwrap();
        assert_eq!(ffmpeg_dir(b), second);
    }
}
