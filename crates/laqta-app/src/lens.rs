//! Lens: one image, several answers. `App::lens` runs five sections side by side (text, codes, palette, similar
//! captures from the history, and objects from the analyzer) and sends each to the caller as it is ready. The search
//! buttons of the Lens window go through `lens_search` and `lens_text_search`.

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use futures_channel::oneshot;
use futures_lite::future::zip;
use laqta_domain::Bitmap;
use laqta_domain::lens::{Entity, LensObject, SearchEngine, SearchUpload, Swatch, TextEngine, extract_entities};
use laqta_ports::{
    AppError, BoxFuture, HistoryLookup, OcrResult, PortError, ProgressCallback, SearchPage, SimilarEntry, Spawner, UploadData, UploadKind,
    UploadRequest,
};

use crate::dispatcher::{App, Ports};
use crate::files;
use crate::task::{compute, panic_message, reason};

/// How many unfingerprinted history entries one Lens request tries to fingerprint.
const FINGERPRINT_BATCH: usize = 50;
/// How long a search's form page stays in the temp folder. The browser reads it as it opens; this is a wide margin.
const FORM_PAGE_LIFETIME: std::time::Duration = std::time::Duration::from_secs(300);
/// How many colours the palette section gives.
const PALETTE_SIZE: usize = 8;

/// The section of a Lens answer that a `LensUpdate::Failed` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LensSection {
    Text,
    Codes,
    Palette,
    Similar,
    Objects,
}

/// One piece of a Lens answer, sent as soon as it is ready. `Failed` names the section that could not be made; the
/// others still come. `Finished` is last.
#[derive(Clone, Debug, PartialEq)]
pub enum LensUpdate {
    Text(OcrResult),
    Entities(Vec<Entity>),
    Codes(Vec<String>),
    Palette(Vec<Swatch>),
    Similar(Vec<SimilarEntry>),
    Objects(Vec<LensObject>),
    Failed(LensSection, String),
    Finished,
}

/// What the analyzer is asked for the objects in an image. `parse_objects` reads its answer.
pub const OBJECTS_PROMPT: &str = "List the main objects in this image. Answer with JSON only, no other text, in the form \
{\"objects\":[{\"label\":\"...\",\"confidence\":0.0,\"box\":[x,y,w,h]}]}. \
confidence is from 0 to 1. box is the bounding box of the object, with x, y, width and height as fractions of the \
image's width and height, from 0 to 1.";

/// The objects in an answer to `OBJECTS_PROMPT`, for an image of `width` by `height` pixels. The JSON may sit in a code
/// fence or among other words. A box that is not made of fractions but fits the image is read as pixels; a box that
/// fits neither keeps its label without a box. An error when there is no JSON, or no list of objects in it.
pub fn parse_objects(answer: &str, width: u32, height: u32) -> Result<Vec<LensObject>, String> {
    // Prose can hold brackets before the JSON ("Sure [as asked]: {...}", "Found [2]: {...}"): each { or [ is tried in
    // turn, until one parses to a list of objects.
    let mut problem = "the answer has no JSON".to_owned();
    let mut items = None;
    for (start, _) in answer.match_indices(['{', '[']) {
        match serde_json::Deserializer::from_str(&answer[start..]).into_iter::<serde_json::Value>().next() {
            Some(Ok(value)) => match object_list(value) {
                Some(list) => {
                    items = Some(list);
                    break;
                }
                None => problem = "the JSON has no list of objects".to_owned(),
            },
            Some(Err(error)) if items.is_none() && problem == "the answer has no JSON" => {
                problem = format!("the answer is not valid JSON: {error}");
            }
            _ => {}
        }
    }
    let items = items.ok_or(problem)?;
    Ok(items.iter().filter_map(|item| object_from(item, width, height)).collect())
}

/// The list a parsed value holds: an `objects` array, or a non-empty bare array of JSON objects.
fn object_list(value: serde_json::Value) -> Option<Vec<serde_json::Value>> {
    match value {
        // A bare array counts only with objects in it: an empty or nested `[]` is not an answer.
        serde_json::Value::Array(items) if !items.is_empty() && items.iter().all(serde_json::Value::is_object) => Some(items),
        serde_json::Value::Object(mut fields) => match fields.remove("objects") {
            Some(serde_json::Value::Array(items)) => Some(items),
            _ => None,
        },
        _ => None,
    }
}

/// One object of the list, or `None` when it has no label.
fn object_from(item: &serde_json::Value, width: u32, height: u32) -> Option<LensObject> {
    let label = item.get("label")?.as_str()?.trim();
    if label.is_empty() {
        return None;
    }
    let confidence = item
        .get("confidence")
        .and_then(serde_json::Value::as_f64)
        .filter(|confidence| (0.0..=1.0).contains(confidence))
        .map(|confidence| confidence as f32);
    let bbox = item.get("box").or_else(|| item.get("bbox")).and_then(|value| bbox_from(value, width, height));
    Some(LensObject { label: label.to_owned(), confidence, bbox })
}

/// A box `[x, y, w, h]` as fractions of the image, clamped to it. `None` when it is not four numbers or fits the
/// image neither as fractions nor as pixels.
fn bbox_from(value: &serde_json::Value, width: u32, height: u32) -> Option<[f32; 4]> {
    let numbers = value.as_array()?.iter().map(serde_json::Value::as_f64).collect::<Option<Vec<f64>>>()?;
    let [x, y, w, h] = <[f64; 4]>::try_from(numbers.as_slice()).ok()?;
    let is_fraction = |value: f64| (0.0..=1.0).contains(&value);
    let (x, y, w, h) = if [x, y, w, h].into_iter().all(is_fraction) {
        (x, y, w, h)
    } else {
        let (pixels_w, pixels_h) = (f64::from(width), f64::from(height));
        let fits = width > 0 && height > 0 && [x, y, w, h].iter().all(|&value| value >= 0.0) && x + w <= pixels_w && y + h <= pixels_h;
        if !fits {
            return None;
        }
        (x / pixels_w, y / pixels_h, w / pixels_w, h / pixels_h)
    };
    let x = x.clamp(0.0, 1.0);
    let y = y.clamp(0.0, 1.0);
    let w = w.clamp(0.0, 1.0 - x);
    let h = h.clamp(0.0, 1.0 - y);
    (w > 0.0 && h > 0.0).then_some([x as f32, y as f32, w as f32, h as f32])
}

impl App {
    /// Tells Lens that the file at `path` was written again: a history entry that names it is fingerprinted anew.
    pub fn forget_fingerprint(&self, path: &Path) {
        // A file skipped as unreadable may read now.
        self.lens_skipped.lock().unwrap_or_else(PoisonError::into_inner).retain(|(_, skipped)| skipped != path);
        if let Some(lookup) = self.history_lookup.get()
            && let Err(error) = lookup.forget_fingerprint(path)
        {
            tracing::warn!(%error, "couldn't forget the fingerprint of {}", path.display());
        }
    }

    /// Gives the application the history the similar captures are found in. `main` calls it once, when history is on.
    pub fn attach_history_lookup(&self, lookup: Arc<dyn HistoryLookup>) {
        // The first one stays, as it does for `attach_history`.
        let _ = self.history_lookup.set(lookup);
    }

    /// The Lens answers for `image`: each is sent to `on` when it is ready, and `Finished` comes after the last. `source`
    /// is the file the image came from; its own history entry is left out of the similar captures. The settings are
    /// read once, when this is called.
    pub fn lens(&self, image: Bitmap, source: Option<PathBuf>, on: Arc<dyn Fn(LensUpdate) + Send + Sync>) -> BoxFuture<'static, ()> {
        let lens = self.settings.get().lens.clamped();
        let ports = Arc::clone(&self.ports);
        let (width, height) = (image.width(), image.height());

        let text = {
            let on = Arc::clone(&on);
            let read = self.recognize_text(image.clone());
            async move {
                match read.await {
                    Ok(result) => {
                        let entities = extract_entities(&result.text());
                        on(LensUpdate::Text(result));
                        on(LensUpdate::Entities(entities));
                    }
                    Err(error) => on(LensUpdate::Failed(LensSection::Text, reason(&error))),
                }
            }
        };

        let codes = {
            let (on, ports, image) = (Arc::clone(&on), Arc::clone(&ports), image.clone());
            async move {
                match crate::tools::qr_decode_image(&ports, image).await {
                    Ok(found) => on(LensUpdate::Codes(found)),
                    Err(error) => on(LensUpdate::Failed(LensSection::Codes, reason(&error))),
                }
            }
        };

        let palette = {
            let (on, ports, image) = (Arc::clone(&on), Arc::clone(&ports), image.clone());
            async move {
                let spawner = Arc::clone(&ports.spawner);
                let work = move || Ok(laqta_imaging::lens::palette(&image, PALETTE_SIZE));
                match compute(spawner.as_ref(), work).await {
                    Ok(swatches) => on(LensUpdate::Palette(swatches)),
                    Err(error) => on(LensUpdate::Failed(LensSection::Palette, reason(&error))),
                }
            }
        };

        let similar = {
            let (on, ports, skipped) = (Arc::clone(&on), Arc::clone(&ports), Arc::clone(&self.lens_skipped));
            let lookup = self.history_lookup.get().cloned();
            let (max_distance, limit) = (lens.similar_max_distance, lens.similar_limit);
            let image = image.clone();
            async move {
                let Some(lookup) = lookup else {
                    return on(LensUpdate::Failed(LensSection::Similar, "history is turned off".to_owned()));
                };
                let spawner = Arc::clone(&ports.spawner);
                let hash = move || Ok(laqta_imaging::lens::phash(&image));
                let fingerprint = match compute(spawner.as_ref(), hash).await {
                    Ok(fingerprint) => fingerprint,
                    Err(error) => return on(LensUpdate::Failed(LensSection::Similar, reason(&error))),
                };
                let found = similar_captures(&ports, &lookup, &skipped, fingerprint, source.as_deref(), max_distance, limit).await;
                match found {
                    Ok(entries) => on(LensUpdate::Similar(entries)),
                    Err(error) => on(LensUpdate::Failed(LensSection::Similar, reason(&error))),
                }
            }
        };

        // Only when the setting is on and the analyzer is configured; otherwise this section sends nothing.
        let objects = {
            let (on, ports, image) = (Arc::clone(&on), Arc::clone(&ports), image.clone());
            let asked = lens.identify_objects;
            async move {
                if !asked {
                    return;
                }
                // `configured` may read the system keyring, which can block: never on the caller's thread.
                let analyzer = Arc::clone(&ports.analyzer);
                let configured = blocking(ports.spawner.as_ref(), move || Ok(analyzer.configured())).await.unwrap_or(false);
                if !configured {
                    return;
                }
                match ports.analyzer.analyze(image, OBJECTS_PROMPT.to_owned()).await.map_err(AppError::from) {
                    Ok(text) => match parse_objects(&text, width, height) {
                        Ok(found) => on(LensUpdate::Objects(found)),
                        Err(message) => on(LensUpdate::Failed(LensSection::Objects, message)),
                    },
                    Err(error) => on(LensUpdate::Failed(LensSection::Objects, reason(&error))),
                }
            }
        };

        Box::pin(async move {
            zip(zip(text, codes), zip(palette, zip(similar, objects))).await;
            on(LensUpdate::Finished);
        })
    }

    /// The Lens window's image search. `image` goes to `engine` itself when the setting says so and the engine takes an
    /// upload; otherwise it goes to the image host of the defaults and the engine is asked about that link. The result
    /// page is opened in the browser. The copy left on the image host, if any, is returned so the user can delete it.
    pub fn lens_search(&self, image: Bitmap, engine: SearchEngine) -> BoxFuture<'static, Result<LensSearch, AppError>> {
        let ports = Arc::clone(&self.ports);
        let settings = self.settings.get();
        let upload = settings.lens.upload;
        let host = settings.defaults.upload.image_destination.clone();
        let needs_imgur_account = crate::task::imgur_needs_account(&host, &settings);
        Box::pin(async move {
            let spawner = Arc::clone(&ports.spawner);
            let encode = move || laqta_imaging::encode_png(&image).map_err(|error| AppError::Io(error.to_string()));
            let png = compute(spawner.as_ref(), encode).await?;

            let direct = match upload {
                SearchUpload::Direct => Some(ports.visual_search.search(engine, png.clone()).await),
                SearchUpload::ViaDestination => None,
            };
            match direct {
                Some(Ok(SearchPage::Url(page))) => {
                    return open_page(&ports, page).map(|page| LensSearch { page, hosted: None, opened: true });
                }
                Some(Ok(SearchPage::Form(html))) => {
                    // The browser has to make the upload itself: the page goes to a file it opens. Each search gets its
                    // own file, so two windows never swap images, and a name no one can guess ahead. The file holds the
                    // image, so only this user may read it (the temp folder is shared on Linux) and it is removed once
                    // the browser has long since read it. If the app quits first, it is left in the temp folder.
                    let unique = format!("{}-{:016x}", std::process::id(), ports.rng.next_u64());
                    let path = std::env::temp_dir().join(format!("laqta-lens-{}-{unique}.html", engine.id()));
                    files::save_private(ports.spawner.as_ref(), path.clone(), html.into_bytes())
                        .await
                        .map_err(|error| AppError::Io(error.to_string()))?;
                    let opened = ports.shell.open_path(&path).map_err(AppError::from);
                    let cleanup = Arc::clone(&ports);
                    let doomed = path.clone();
                    ports.spawner.spawn(Box::pin(async move {
                        cleanup.clock.sleep(FORM_PAGE_LIFETIME).await;
                        let _ = files::remove(cleanup.spawner.as_ref(), doomed).await;
                    }));
                    opened?;
                    return Ok(LensSearch { page: path.display().to_string(), hosted: None, opened: true });
                }
                Some(Err(PortError::Unsupported(_))) | None => {}
                Some(Err(error)) => return Err(AppError::from(error)),
            }

            if needs_imgur_account {
                // The bundled Imgur client id is a placeholder that Imgur rejects, as in `task/upload.rs`.
                return Err(AppError::Auth("Add an Imgur account in Settings → Uploads".to_owned()));
            }
            let destination = ports.uploaders.destination(&host).ok_or_else(|| AppError::Unsupported("no image host set".to_owned()))?;
            let request = UploadRequest {
                file_name: "lens.png".to_owned(),
                kind: UploadKind::Image,
                data: UploadData::Bytes(png),
                mime: "image/png".to_owned(),
            };
            let progress: ProgressCallback = Arc::new(|_, _| {});
            let uploaded = destination.upload(request, progress).await.map_err(AppError::from)?;
            let link = uploaded.url.ok_or_else(|| AppError::Network("the image host returned no link".to_owned()))?;
            let hosted = HostedCopy { host: destination.name().to_owned(), url: link.clone(), deletion_url: uploaded.deletion_url };
            // The copy is up and public whatever the browser does, so a page that fails to open still hands it back.
            let page = engine.by_url(&link);
            let opened = match ports.shell.open_url(&page) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(%error, "couldn't open the {} page", engine.label());
                    false
                }
            };
            Ok(LensSearch { page, hosted: Some(hosted), opened })
        })
    }

    /// Opens a text search of `text` with `engine` in the browser.
    pub fn lens_text_search(&self, text: &str, engine: TextEngine) -> Result<(), AppError> {
        self.ports.shell.open_url(&engine.url(text)).map_err(AppError::from)
    }
}

/// What an image search did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LensSearch {
    /// The result page opened in the browser, or the page that makes the upload from it.
    pub page: String,
    /// The copy uploaded to the user's image host on the way, when the engine was given a link.
    pub hosted: Option<HostedCopy>,
    /// Whether the browser opened `page`. Only a search with a `hosted` copy reports false; any other failure to open
    /// is an error.
    pub opened: bool,
}

/// An image Lens left on the user's image host. It is public until deleted, and no history entry records it, so the
/// window shows where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostedCopy {
    /// The image host's name.
    pub host: String,
    pub url: String,
    /// The host's link that deletes it, when the host gives one.
    pub deletion_url: Option<String>,
}

/// Opens `url` in the browser and returns it.
fn open_page(ports: &Ports, url: String) -> Result<String, AppError> {
    ports.shell.open_url(&url).map_err(AppError::from)?;
    Ok(url)
}

/// The history entries most like `fingerprint`, without `source`, nearest first. First the entries with no fingerprint
/// yet get one. A file that cannot be read or decoded is remembered in `skipped` and left out of later batches.
async fn similar_captures(
    ports: &Arc<Ports>,
    lookup: &Arc<dyn HistoryLookup>,
    skipped: &Mutex<HashSet<(i64, PathBuf)>>,
    fingerprint: u64,
    source: Option<&Path>,
    max_distance: u32,
    limit: usize,
) -> Result<Vec<SimilarEntry>, AppError> {
    // Keyed by id and path: SQLite reuses the id of a deleted newest entry, and the new capture must not inherit its skip.
    let remembered: HashSet<(i64, PathBuf)> = skipped.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let want = FINGERPRINT_BATCH + remembered.len();
    let unfingerprinted = {
        let lookup = Arc::clone(lookup);
        blocking(ports.spawner.as_ref(), move || lookup.unfingerprinted(want)).await?
    };
    let batch = unfingerprinted.into_iter().filter(|entry| !remembered.contains(entry)).take(FINGERPRINT_BATCH);
    for (id, path) in batch.collect::<Vec<_>>() {
        match fingerprint_file(ports, path.clone()).await {
            Ok(phash) => {
                let lookup = Arc::clone(lookup);
                blocking(ports.spawner.as_ref(), move || lookup.set_fingerprint(id, &path, phash)).await?;
            }
            // A file that can't be read or decoded stays that way: it is left out of later batches. Anything else
            // (a stopped pool, a cancelled call) is tried again next time.
            Err(AppError::Io(_) | AppError::Unreadable(_)) => {
                skipped.lock().unwrap_or_else(PoisonError::into_inner).insert((id, path));
            }
            Err(_) => {}
        }
    }
    let entries = {
        let lookup = Arc::clone(lookup);
        // Every match within the distance: the source and files deleted since are dropped below, and the list is cut to
        // the limit only after them. `similar` reads every fingerprint whatever the limit, so this costs no more.
        blocking(ports.spawner.as_ref(), move || lookup.similar(fingerprint, max_distance, usize::MAX)).await?
    };
    // The source may be named another way than its history entry (`..`, a link), so both are compared resolved. A
    // file deleted since it was fingerprinted resolves to nothing and has nothing to show or open.
    let source = match source {
        Some(path) => files::canonical(ports.spawner.as_ref(), path.to_path_buf()).await,
        None => None,
    };
    // The same file can be in the history more than once (uploaded again); it is one tile.
    let mut seen = HashSet::new();
    let mut kept = Vec::with_capacity(limit);
    for entry in entries {
        if kept.len() == limit {
            break;
        }
        if let Some(resolved) = files::canonical(ports.spawner.as_ref(), entry.path.clone()).await
            && Some(&resolved) != source.as_ref()
            && seen.insert(resolved)
        {
            kept.push(entry);
        }
    }
    Ok(kept)
}

/// The perceptual hash of the image file at `path`.
async fn fingerprint_file(ports: &Arc<Ports>, path: PathBuf) -> Result<u64, AppError> {
    let bytes = files::read(ports.spawner.as_ref(), path).await.map_err(|error| AppError::Io(error.to_string()))?;
    let spawner = Arc::clone(&ports.spawner);
    let worker = Arc::clone(ports);
    let work = move || {
        let image = worker.codecs.decode(&bytes).map_err(|error| AppError::Unreadable(error.to_string()))?;
        Ok(laqta_imaging::lens::phash(&image))
    };
    compute(spawner.as_ref(), work).await
}

/// Runs `work` on the blocking pool. A panic in it comes back as `AppError::Panic`, so the other sections of a Lens
/// answer keep running.
async fn blocking<T: Send + 'static>(
    spawner: &dyn Spawner,
    work: impl FnOnce() -> Result<T, PortError> + Send + 'static,
) -> Result<T, AppError> {
    let (tx, rx) = oneshot::channel();
    spawner
        .run_blocking(Box::new(move || {
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(work));
            let _ = tx.send(outcome);
        }))
        .await;
    match rx.await {
        Ok(Ok(result)) => result.map_err(AppError::from),
        Ok(Err(payload)) => Err(AppError::Panic(panic_message(&*payload))),
        Err(oneshot::Canceled) => Err(AppError::Cancelled),
    }
}
