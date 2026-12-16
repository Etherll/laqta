//! Reverse image search by direct upload (Google Lens, Bing, Yandex, SauceNao, trace.moe). Each engine takes the PNG as one
//! multipart `POST`. Google Lens and Bing tie their result page to the session that uploaded, so for them this
//! builds a page that makes the upload from the user's browser; Yandex is uploaded to here, and its JSON reply names
//! a result page any browser can open. trace.moe has a result page only for a search by link, so its page posts the
//! PNG to trace.moe's API from the browser and lists the matches itself. SauceNao's upload is a plain form whose reply
//! is the result page, so its page posts the form like Google Lens's. TinEye has no direct upload: the application
//! uploads through the user's image host for it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use laqta_domain::lens::{SearchEngine, percent_encode};
use laqta_http::{Body, HttpError, Method, Part, Request, Response};
use laqta_ports::{BoxFuture, PortError, SearchPage, VisualSearch};

/// The site roots the uploads go to. The defaults are the production sites; tests point them at a local server.
#[derive(Clone, Debug)]
pub struct Endpoints {
    /// Google Lens, `https://lens.google.com` in production.
    pub google: String,
    /// Bing, `https://www.bing.com` in production.
    pub bing: String,
    /// Yandex, `https://yandex.com` in production.
    pub yandex: String,
    /// SauceNao, `https://saucenao.com` in production.
    pub saucenao: String,
    /// trace.moe's API, `https://api.trace.moe` in production.
    pub trace_moe: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            google: "https://lens.google.com".to_owned(),
            bing: "https://www.bing.com".to_owned(),
            yandex: "https://yandex.com".to_owned(),
            saucenao: "https://saucenao.com".to_owned(),
            trace_moe: "https://api.trace.moe".to_owned(),
        }
    }
}

/// Uploads an image to a reverse image search and returns the URL of the result page it lands on.
#[derive(Debug)]
pub struct VisualSearcher {
    endpoints: Endpoints,
}

impl VisualSearcher {
    /// A searcher that uploads to `endpoints`.
    pub fn new(endpoints: Endpoints) -> Self {
        VisualSearcher { endpoints }
    }

    async fn run(&self, engine: SearchEngine, png: Vec<u8>) -> Result<SearchPage, PortError> {
        let label = engine.label();
        match engine {
            // Google Lens and Bing tie the result page to the session that uploaded: a page the browser opens and
            // submits itself, so the upload and its cookie are the browser's own (checked live, ADR 035).
            SearchEngine::GoogleLens => {
                let action = format!("{}/v3/upload", self.endpoints.google);
                Ok(SearchPage::Form(form_page(label, &action, FormField::File("encoded_image"), &png)))
            }
            SearchEngine::Bing => {
                let action = format!("{}/images/search?view=detailv2&iss=sbiupload", self.endpoints.bing);
                Ok(SearchPage::Form(form_page(label, &action, FormField::Base64("imageBin"), &png)))
            }
            SearchEngine::Yandex => {
                let block = percent_encode(r#"{"blocks":[{"block":"b-page_type_search-by-image__link"}]}"#);
                let upload = format!("{}/images/search?rpt=imageview&format=json&request={block}", self.endpoints.yandex);
                let mut request = Request::new(Method::Post, upload);
                request.body = Body::Multipart(vec![png_file("upfile", png)]);
                let response = send_checked(label, request).await?;
                let reply: serde_json::Value = serde_json::from_slice(&response.body)
                    .map_err(|error| PortError::Failed(format!("{label}: unreadable reply: {error}")))?;
                // The reply named the result page's query in `url`; since late 2026 it names only the upload's
                // `cbirId`, which the result page takes as `cbir_id` (checked live, ADR 035).
                let text = |pointer: &str| reply.pointer(pointer).and_then(serde_json::Value::as_str).filter(|value| !value.is_empty());
                let query = text("/blocks/0/params/url")
                    .map(str::to_owned)
                    .or_else(|| text("/blocks/0/params/cbirId").map(|id| format!("rpt=imageview&cbir_id={}", percent_encode(id))))
                    .ok_or_else(|| PortError::Failed(format!("{label}: the reply names no result page")))?;
                Ok(SearchPage::Url(format!("{}/images/search?{query}", self.endpoints.yandex)))
            }
            // trace.moe takes an upload, but its API answers with JSON matches and its site has a result page only for
            // a search by link: a page that posts the PNG from the browser and lists what comes back. The API allows
            // a page opened from a file (`Access-Control-Allow-Origin: null`, checked 2026-12-16).
            SearchEngine::TraceMoe => Ok(SearchPage::Form(trace_moe_page(label, &self.endpoints.trace_moe, &png))),
            // SauceNao's own upload form posts `file` to `search.php`, and the reply is the result page.
            SearchEngine::SauceNao => {
                let action = format!("{}/search.php", self.endpoints.saucenao);
                Ok(SearchPage::Form(form_page(label, &action, FormField::File("file"), &png)))
            }
            SearchEngine::TinEye => Err(PortError::Unsupported(format!("{label} has no direct upload"))),
        }
    }
}

impl VisualSearch for VisualSearcher {
    fn search(&self, engine: SearchEngine, png: Vec<u8>) -> BoxFuture<'_, Result<SearchPage, PortError>> {
        Box::pin(self.run(engine, png))
    }
}

/// The PNG as one file part.
fn png_file(name: &str, png: Vec<u8>) -> Part {
    Part::File { name: name.to_owned(), file_name: "image.png".to_owned(), mime: "image/png".to_owned(), data: png }
}

/// Sends an upload. A non-2xx status is `Failed`.
async fn send_checked(label: &str, request: Request) -> Result<Response, PortError> {
    let response = laqta_http::send(request).await.map_err(|error| transport(label, error))?;
    if (200..300).contains(&response.status) {
        return Ok(response);
    }
    Err(PortError::Failed(format!("{label}: HTTP {}", response.status)))
}

/// How the form sends the PNG.
enum FormField {
    /// A file input, filled by the page's script.
    File(&'static str),
    /// A text field holding the PNG as base64.
    Base64(&'static str),
}

/// A page that posts `png` to `action` as multipart form data as soon as the browser opens it. The PNG travels inside
/// the page as base64; a script turns it into the file the form sends. Without scripts the page shows a button, which
/// is enough for a base64 field and does nothing for a file.
fn form_page(label: &str, action: &str, field: FormField, png: &[u8]) -> String {
    let data = STANDARD.encode(png);
    let action = html_escape(action);
    let label = html_escape(label);
    let (input, fill) = match field {
        FormField::File(name) => (
            format!(r#"<input type="file" name="{name}" id="image" hidden>"#),
            r#"const bytes = Uint8Array.from(atob(DATA), (c) => c.charCodeAt(0));
const files = new DataTransfer();
files.items.add(new File([bytes], "image.png", { type: "image/png" }));
document.getElementById("image").files = files.files;"#,
        ),
        FormField::Base64(name) => (format!(r#"<input type="hidden" name="{name}" value="{data}">"#), ""),
    };
    format!(
        r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><meta name="referrer" content="no-referrer"><title>Laqta Lens: {label}</title></head>
<body>
<p>Sending the image to {label}…</p>
<form id="search" method="post" enctype="multipart/form-data" action="{action}">{input}<noscript><button>Search {label}</button></noscript></form>
<script>
const DATA = "{data}";
{fill}
document.getElementById("search").submit();
</script>
</body>
</html>
"#
    )
}

/// A page that posts `png` to trace.moe's `/search` (`api` is the API's root) from the browser and lists the
/// matches: the title from AniList, the episode, the scene's time, how similar it is, and a muted preview clip. Every
/// value from the reply goes in as text, never as markup; a preview plays only from an `https` link and never for an
/// adult title.
fn trace_moe_page(label: &str, api: &str, png: &[u8]) -> String {
    // A JSON string is a valid JavaScript string literal; `<` is escaped so it cannot close the script.
    let api = serde_json::to_string(api).unwrap_or_else(|_| "\"\"".to_owned()).replace('<', "\\u003c");
    TRACE_MOE_PAGE.replace("__LABEL__", &html_escape(label)).replace("__API__", &api).replace("__DATA__", &STANDARD.encode(png))
}

const TRACE_MOE_PAGE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="referrer" content="no-referrer">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Laqta Lens: __LABEL__</title>
<style>
:root { color-scheme: light dark; --muted: #6b6b6b; --line: rgb(0 0 0 / 0.1); }
@media (prefers-color-scheme: dark) { :root { --muted: #a0a0a0; --line: rgb(255 255 255 / 0.1); } }
body { margin: 0 auto; max-width: 760px; padding: 32px 20px; font: 15px/1.5 system-ui, sans-serif; }
header { display: flex; gap: 16px; align-items: center; margin-bottom: 24px; }
header img { width: 120px; max-height: 90px; object-fit: contain; border-radius: 8px; outline: 1px solid var(--line); outline-offset: -1px; }
h1 { margin: 0; font-size: 20px; font-weight: 600; }
#status { margin: 4px 0 0; color: var(--muted); }
ol { list-style: none; margin: 0; padding: 0; display: grid; gap: 12px; }
li { display: flex; gap: 16px; padding: 12px; border: 1px solid var(--line); border-radius: 12px; }
video { width: 200px; aspect-ratio: 16 / 9; flex: none; border-radius: 8px; background: #000; }
.title { font-weight: 600; color: inherit; }
.native, .meta { color: var(--muted); }
.score { margin-top: 4px; font-variant-numeric: tabular-nums; }
footer { margin-top: 24px; color: var(--muted); }
@media (max-width: 520px) { li { flex-direction: column; } video { width: 100%; } }
</style>
</head>
<body>
<header>
<img id="query" alt="The image you searched with">
<div><h1>__LABEL__</h1><p id="status">Searching __LABEL__…</p></div>
</header>
<ol id="results"></ol>
<footer>Results from <a href="https://trace.moe" rel="noreferrer">trace.moe</a>. Titles link to AniList.</footer>
<noscript><p>This page needs JavaScript to send the image. Open trace.moe and drop the image there instead.</p></noscript>
<script>
const DATA = "__DATA__";
const API = __API__;
const status = document.getElementById("status");
const list = document.getElementById("results");
document.getElementById("query").src = "data:image/png;base64," + DATA;

const el = (tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};
const time = (seconds) => {
  const s = Math.max(0, Math.floor(Number(seconds) || 0));
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), rest = String(s % 60).padStart(2, "0");
  return h ? h + ":" + String(m).padStart(2, "0") + ":" + rest : m + ":" + rest;
};

function show(match) {
  const anime = match.anilist && typeof match.anilist === "object" ? match.anilist : null;
  const titles = (anime && anime.title) || {};
  const title = titles.english || titles.romaji || titles.native || String(match.filename || "Unknown title");
  const item = el("li");
  const clip = typeof match.video === "string" ? match.video : "";
  if (!(anime && anime.isAdult) && clip.startsWith("https://")) {
    const video = el("video");
    video.src = clip + (clip.includes("?") ? "&" : "?") + "size=m";
    video.muted = true;
    video.autoplay = true;
    video.loop = true;
    video.playsInline = true;
    item.append(video);
  }
  const body = el("div");
  const name = el(anime ? "a" : "span", "title", title);
  if (anime) {
    name.href = "https://anilist.co/anime/" + Number(anime.id);
    name.rel = "noreferrer";
  }
  body.append(name);
  if (titles.native && titles.native !== title) body.append(el("div", "native", titles.native));
  const meta = [];
  if (match.episode !== null && match.episode !== undefined && match.episode !== "") meta.push("Episode " + match.episode);
  meta.push(time(match.from) + "–" + time(match.to));
  body.append(el("div", "meta", meta.join(" · ")));
  body.append(el("div", "score", (Number(match.similarity) * 100).toFixed(1) + "% similar"));
  item.append(body);
  list.append(item);
}

(async () => {
  const bytes = Uint8Array.from(atob(DATA), (c) => c.charCodeAt(0));
  const form = new FormData();
  form.append("image", new Blob([bytes], { type: "image/png" }), "image.png");
  let reply;
  try {
    const response = await fetch(API + "/search?anilistInfo&cutBorders", { method: "POST", body: form });
    reply = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(reply.error || "HTTP " + response.status);
  } catch (error) {
    status.textContent = "Couldn't search __LABEL__. " + error.message;
    return;
  }
  const matches = Array.isArray(reply.result) ? reply.result : [];
  status.textContent = matches.length ? matches.length + (matches.length === 1 ? " match" : " matches") : "No anime scene like this image.";
  matches.forEach(show);
})();
</script>
</body>
</html>
"#;

/// `text` safe inside an HTML attribute or element.
fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A transport failure as the port's own kind, as `laqta-cloud` maps them.
fn transport(label: &str, error: HttpError) -> PortError {
    match error {
        HttpError::Connect(message) => PortError::Unreachable(message),
        HttpError::Timeout => PortError::TimedOut,
        HttpError::Cancelled => PortError::Cancelled,
        other => PortError::Failed(format!("{label}: {other}")),
    }
}
