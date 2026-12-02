//! The `.sxcu` Destination and Shortener: one custom uploader run through the engine and
//! `laqta_http::send_with_progress`. The answers to a bundled uploader's prompts (its key or server)
//! are remembered until the service refuses them, so an `{inputbox}` asks once instead of on every
//! evaluation. A user's own uploader asks once per upload: its prompt may be a title or a caption.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use laqta_http::HttpError;
use laqta_ports::{
    BoxFuture, Destination, PortError, ProgressCallback, Prompt, Rng, Sharer, Shortener, UploadData, UploadError, UploadKind,
    UploadRequest, UploadResult,
};

use crate::sxcu::{CustomUploader, Env, Input, build_request, parse_response};

/// A `.sxcu` file used as a Destination.
pub struct SxcuDestination {
    id: String,
    uploader: CustomUploader,
    prompt: Arc<dyn Prompt>,
    remembered: Remembered,
    rng: Arc<dyn Rng>,
    now_unix: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl SxcuDestination {
    pub fn new(
        id: impl Into<String>,
        uploader: CustomUploader,
        prompt: Arc<dyn Prompt>,
        rng: Arc<dyn Rng>,
        now_unix: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        SxcuDestination { id: id.into(), uploader, remembered: Remembered::new(prompt.clone()), prompt, rng, now_unix }
    }

    /// True when the file says where the response holds the link. An `{outputbox}` shows the response instead.
    fn expects_link(&self) -> bool {
        self.uploader.url.as_deref().is_some_and(|url| !url.trim().is_empty() && !url.contains("{outputbox"))
    }

    /// Builds the request, sends it and reads the response.
    async fn exchange(&self, input: &Input<'_>, progress: ProgressCallback) -> Result<UploadResult, UploadError> {
        let own;
        let prompt = if self.id.starts_with(CUSTOM_ID) {
            own = Remembered::new(self.prompt.clone());
            &own
        } else {
            &self.remembered
        };
        let env = Env { prompt, rng: self.rng.as_ref(), now_unix: (self.now_unix)() };
        let result = async {
            let request = build_request(&self.uploader, input, &env).await?;
            let response = laqta_http::send_with_progress(request, progress).await.map_err(http_error)?;
            parse_response(&self.uploader, &response, input, &env).await
        }
        .await;
        // The service refused it, maybe for a mistyped key: ask again next time. A question the user cancelled
        // says nothing about the answers already given.
        if result.as_ref().is_err_and(|error| !error.is_retryable() && !matches!(error, UploadError::Cancelled)) {
            prompt.forget();
        }
        result
    }
}

impl Destination for SxcuDestination {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        self.uploader.name.as_deref().unwrap_or(self.id.as_str())
    }

    fn upload(&self, request: UploadRequest, progress: ProgressCallback) -> BoxFuture<'_, Result<UploadResult, UploadError>> {
        Box::pin(async move {
            let data = match request.data {
                UploadData::Bytes(bytes) => bytes,
                UploadData::Path(path) => {
                    std::fs::read(&path).map_err(|error| UploadError::BadResponse(format!("cannot read {}: {error}", path.display())))?
                }
            };
            // A text upload is also the `{input}` of the file; images and files have none.
            let text = (request.kind == UploadKind::Text).then(|| String::from_utf8_lossy(&data).into_owned());
            let input = Input { file_name: &request.file_name, data: &data, mime: &request.mime, text: text.as_deref() };
            let result = self.exchange(&input, progress).await?;
            if result.url.is_none() && self.expects_link() {
                // An error the service answers with HTTP 200, or a template that doesn't fit the response.
                self.remembered.forget();
                let response: String = result.response.trim().chars().take(MAX_ERROR_CHARS).collect();
                return Err(UploadError::BadResponse(format!("the response has no link: {response}")));
            }
            Ok(result)
        })
    }
}

impl fmt::Debug for SxcuDestination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SxcuDestination").field("id", &self.id).finish_non_exhaustive()
    }
}

/// A `.sxcu` file used as a URL shortener. The URL to shorten is the file's `{input}`.
pub struct SxcuShortener {
    inner: SxcuDestination,
}

impl SxcuShortener {
    pub fn new(
        id: impl Into<String>,
        uploader: CustomUploader,
        prompt: Arc<dyn Prompt>,
        rng: Arc<dyn Rng>,
        now_unix: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        SxcuShortener { inner: SxcuDestination::new(id, uploader, prompt, rng, now_unix) }
    }
}

impl Shortener for SxcuShortener {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn shorten(&self, url: &str) -> BoxFuture<'_, Result<String, UploadError>> {
        let url = url.to_owned();
        Box::pin(async move {
            let input = Input { file_name: "", data: &[], mime: "text/plain", text: Some(url.as_str()) };
            let progress: ProgressCallback = Arc::new(|_: u64, _: Option<u64>| {});
            let result = self.inner.exchange(&input, progress).await?;
            result.url.ok_or_else(|| UploadError::BadResponse("the response has no short URL".into()))
        })
    }
}

/// A `.sxcu` URL sharing service: its request carries the URL as `{input}`, and the service does
/// the sharing, so there is no page to open.
pub struct SxcuSharer {
    inner: SxcuDestination,
}

impl SxcuSharer {
    pub fn new(
        id: impl Into<String>,
        uploader: CustomUploader,
        prompt: Arc<dyn Prompt>,
        rng: Arc<dyn Rng>,
        now_unix: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        SxcuSharer { inner: SxcuDestination::new(id, uploader, prompt, rng, now_unix) }
    }
}

impl Sharer for SxcuSharer {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn share_url(&self, url: &str) -> BoxFuture<'_, Result<Option<String>, UploadError>> {
        let url = url.to_owned();
        Box::pin(async move {
            let input = Input { file_name: "", data: &[], mime: "text/plain", text: Some(url.as_str()) };
            let progress: ProgressCallback = Arc::new(|_: u64, _: Option<u64>| {});
            self.inner.exchange(&input, progress).await?;
            Ok(None)
        })
    }
}

impl fmt::Debug for SxcuSharer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SxcuSharer").field("id", &self.inner.id).finish_non_exhaustive()
    }
}

impl fmt::Debug for SxcuShortener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SxcuShortener").field("id", &self.inner.id).finish_non_exhaustive()
    }
}

/// Transport failures that a retry can fix are `Network`; the rest of the transport errors mean the
/// exchange itself went wrong.
fn http_error(error: HttpError) -> UploadError {
    match error {
        HttpError::Connect(message) | HttpError::Network(message) => UploadError::Network(message),
        HttpError::Timeout => UploadError::Network("timed out".into()),
        other => UploadError::BadResponse(other.to_string()),
    }
}

/// How much of a response an error quotes.
const MAX_ERROR_CHARS: usize = 200;

/// What the id of a user's own uploader starts with.
const CUSTOM_ID: &str = "custom:";

/// Answers each `{inputbox}` title once, until `forget`. A cancelled or failed
/// question is asked again next time. `{select}`, `{outputbox}` and confirmations always reach the
/// user.
struct Remembered {
    inner: Arc<dyn Prompt>,
    answers: Mutex<HashMap<String, String>>,
}

impl Remembered {
    fn new(inner: Arc<dyn Prompt>) -> Self {
        Remembered { inner, answers: Mutex::new(HashMap::new()) }
    }

    fn forget(&self) {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

impl Prompt for Remembered {
    fn ask_text(&self, title: &str, default: &str) -> BoxFuture<'_, Result<String, PortError>> {
        let title = title.to_owned();
        let default = default.to_owned();
        Box::pin(async move {
            let known = self.answers.lock().unwrap_or_else(PoisonError::into_inner).get(&title).cloned();
            if let Some(answer) = known {
                return Ok(answer);
            }
            let answer = self.inner.ask_text(&title, &default).await?;
            self.answers.lock().unwrap_or_else(PoisonError::into_inner).insert(title, answer.clone());
            Ok(answer)
        })
    }

    fn choose(&self, title: &str, options: &[String]) -> BoxFuture<'_, Result<usize, PortError>> {
        self.inner.choose(title, options)
    }

    fn show_text(&self, title: &str, text: &str) -> BoxFuture<'_, Result<(), PortError>> {
        self.inner.show_text(title, text)
    }

    fn confirm(&self, title: &str, text: &str) -> BoxFuture<'_, Result<bool, PortError>> {
        self.inner.confirm(title, text)
    }
}
