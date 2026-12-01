//! The application's view of the upload module (`laqta_ports::Uploaders`): a registry that settings
//! can change at run time, plus downloads for "upload from URL".

use std::sync::{Arc, RwLock};

use laqta_ports::upload::Downloaded;
use laqta_ports::{BoxFuture, Destination, Sharer, Shortener, UploadError, Uploaders};

use crate::registry::Registry;

#[derive(Debug)]
pub struct SharedRegistry {
    inner: RwLock<Registry>,
}

impl SharedRegistry {
    pub fn new(registry: Registry) -> Arc<SharedRegistry> {
        Arc::new(SharedRegistry { inner: RwLock::new(registry) })
    }

    /// Runs `f` with write access (adding a custom uploader, a signed-in host, …).
    pub fn update<T>(&self, f: impl FnOnce(&mut Registry) -> T) -> T {
        match self.inner.write() {
            Ok(mut g) => f(&mut g),
            Err(p) => f(&mut p.into_inner()),
        }
    }

    fn read<T>(&self, f: impl FnOnce(&Registry) -> T) -> T {
        match self.inner.read() {
            Ok(g) => f(&g),
            Err(p) => f(&p.into_inner()),
        }
    }
}

/// A download's size isn't known before it starts, and a video takes more than the usual two minutes.
const DOWNLOAD_TIMEOUT_SECS: u64 = 60 * 60;

/// `https://x.y/a/b.png?q=1` → `b.png`; empty → `download`.
pub fn file_name_from_url(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let last = path.rsplit('/').next().unwrap_or("");
    let decoded = percent_encoding::percent_decode_str(last).decode_utf8_lossy();
    // An encoded slash (`images%2Fcat.png`) is a folder too.
    let name = decoded.rsplit(['/', '\\']).next().unwrap_or("");
    if matches!(name, "" | "." | "..") || name.contains("://") { "download".into() } else { name.to_owned() }
}

/// `name` with the extension of the type the server named, for a URL that ends in none (`/photo/1234`).
fn with_extension_of(name: String, mime: &str) -> String {
    let extension = match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        _ => return name,
    };
    if name.contains('.') { name } else { format!("{name}.{extension}") }
}

impl Uploaders for SharedRegistry {
    fn destination(&self, id: &str) -> Option<Arc<dyn Destination>> {
        self.read(|r| r.destination(id))
    }
    fn shortener(&self, id: &str) -> Option<Arc<dyn Shortener>> {
        self.read(|r| r.shortener(id))
    }
    fn sharer(&self, id: &str) -> Option<Arc<dyn Sharer>> {
        self.read(|r| r.sharer(id))
    }
    fn destination_list(&self) -> Vec<(String, String)> {
        self.read(|r| r.destination_ids())
    }
    fn custom_shortener_list(&self) -> Vec<(String, String)> {
        self.read(|r| r.custom_shortener_ids())
    }
    fn custom_sharer_list(&self) -> Vec<(String, String)> {
        self.read(|r| r.custom_sharer_ids())
    }
    fn download(&self, url: &str) -> BoxFuture<'_, Result<Downloaded, UploadError>> {
        let url = url.to_string();
        Box::pin(async move {
            let mut request = laqta_http::Request::new(laqta_http::Method::Get, url.clone());
            request.timeout_secs = DOWNLOAD_TIMEOUT_SECS;
            let resp = laqta_http::send(request).await.map_err(|e| UploadError::Network(e.to_string()))?;
            if !(200..300).contains(&resp.status) {
                return Err(UploadError::Server { status: resp.status, body: resp.text() });
            }
            let mime = resp.header("content-type").unwrap_or("application/octet-stream").split(';').next().unwrap_or("").trim().to_string();
            let name = with_extension_of(file_name_from_url(&resp.url), &mime);
            Ok((resp.body, name, mime))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_urls() {
        assert_eq!(file_name_from_url("https://x.y/a/b%20c.png?q=1#f"), "b c.png");
        assert_eq!(file_name_from_url("https://x.y/"), "download");
        assert_eq!(file_name_from_url("https://x.y/o/images%2Fcat.png?alt=media"), "cat.png");
        assert_eq!(file_name_from_url("https://x.y/a%2F..%2F.."), "download");
    }

    #[test]
    fn a_name_without_an_extension_takes_the_types() {
        assert_eq!(with_extension_of("1234".into(), "image/jpeg"), "1234.jpg");
        assert_eq!(with_extension_of("cat.png".into(), "image/jpeg"), "cat.png");
        assert_eq!(with_extension_of("1234".into(), "text/html"), "1234");
    }
}
