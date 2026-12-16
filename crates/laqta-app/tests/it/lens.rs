#![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::unwrap_used)]

//! The Lens use case on `App` over the fakes: the answers it sends, the search round trips, the objects parser and
//! the route that opens the Lens window.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures_lite::future::block_on;
use laqta_app::lens::{HostedCopy, LensSearch, LensSection, LensUpdate, OBJECTS_PROMPT, parse_objects};
use laqta_app::{ActionInput, App, Ports};
use laqta_domain::lens::{EntityKind, LensObject, SearchEngine, SearchUpload, TextEngine};
use laqta_domain::{Action, Bitmap, PhysRect, PixelFormat, Settings};
use laqta_ports::fakes::{
    FakeAnalyzer, FakeDestination, FakeHistoryLookup, FakeOcr, FakeShell, FakeToolHost, FakeUploaders, FakeVisualSearch,
};
use laqta_ports::{AppError, OcrLine, OcrResult, PortError, UploadResult};

/// A 2x2 image: red, green, blue and white.
fn image() -> Bitmap {
    let px = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];
    Bitmap::new(2, 2, PixelFormat::Rgba8, px.to_vec().into()).unwrap()
}

/// The imaging calls that assert they run on the compute pool run on a two-thread pool here.
fn in_pool<T: Send>(body: impl FnOnce() -> T + Send) -> T {
    rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap().install(body)
}

fn ocr_result(text: &str) -> OcrResult {
    let rect = PhysRect { x: 0, y: 0, width: 8, height: 4 };
    OcrResult { lines: vec![OcrLine { rect, text: text.into(), confidence: 0.9, words: Vec::new(), vertical: false }] }
}

/// Runs Lens on `image` and returns every update, in the order it was sent.
fn run_lens(app: &App, image: Bitmap, source: Option<PathBuf>) -> Vec<LensUpdate> {
    let sink = Arc::new(Mutex::new(Vec::new()));
    let on_sink = Arc::clone(&sink);
    let on: Arc<dyn Fn(LensUpdate) + Send + Sync> = Arc::new(move |update| on_sink.lock().unwrap().push(update));
    in_pool(|| block_on(app.lens(image, source, on)));
    sink.lock().unwrap().clone()
}

fn has(updates: &[LensUpdate], wanted: impl Fn(&LensUpdate) -> bool) -> bool {
    updates.iter().any(wanted)
}

fn close(found: [f32; 4], wanted: [f32; 4]) -> bool {
    found.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 1e-5)
}

#[test]
fn lens_sends_every_section_then_finished_when_objects_are_off() {
    let ocr = Arc::new(FakeOcr { result: Mutex::new(ocr_result("Visit https://example.com")), ..Default::default() });
    let analyzer = Arc::new(FakeAnalyzer::default());
    let ports = Ports { ocr, analyzer: analyzer.clone(), ..Ports::fakes() };
    let app = App::new(ports, Settings::default());
    app.attach_history_lookup(Arc::new(FakeHistoryLookup::default()));

    let updates = run_lens(&app, image(), None);

    assert!(has(&updates, |u| matches!(u, LensUpdate::Text(_))));
    assert!(has(&updates, |u| matches!(u, LensUpdate::Entities(e) if e.iter().any(|x| x.kind == EntityKind::Url))));
    assert!(has(&updates, |u| matches!(u, LensUpdate::Codes(_))));
    assert!(has(&updates, |u| matches!(u, LensUpdate::Palette(p) if !p.is_empty())));
    assert!(has(&updates, |u| matches!(u, LensUpdate::Similar(_))));
    assert!(!has(&updates, |u| matches!(u, LensUpdate::Objects(_) | LensUpdate::Failed(..))));
    assert_eq!(updates.last(), Some(&LensUpdate::Finished));
    assert!(analyzer.prompts.lock().unwrap().is_empty());
}

#[test]
fn objects_need_the_setting_and_a_configured_analyzer() {
    let answer = "```json\n{\"objects\":[{\"label\":\"cat\",\"confidence\":0.9,\"box\":[0.1,0.2,0.3,0.4]}]}\n```";
    let objects_of = |updates: &[LensUpdate]| {
        updates.iter().find_map(|u| match u {
            LensUpdate::Objects(found) => Some(found.clone()),
            _ => None,
        })
    };

    // The setting is off: the analyzer is not asked.
    let analyzer = Arc::new(FakeAnalyzer::default());
    *analyzer.answer.lock().unwrap() = answer.to_owned();
    let app = App::new(Ports { analyzer: analyzer.clone(), ..Ports::fakes() }, Settings::default());
    let updates = run_lens(&app, image(), None);
    assert!(analyzer.prompts.lock().unwrap().is_empty());
    assert!(objects_of(&updates).is_none());

    // On, but the analyzer is not configured: it is not asked, and nothing is sent for objects.
    let analyzer = Arc::new(FakeAnalyzer::default());
    *analyzer.answer.lock().unwrap() = answer.to_owned();
    *analyzer.configured.lock().unwrap() = false;
    let mut settings = Settings::default();
    settings.lens.identify_objects = true;
    let app = App::new(Ports { analyzer: analyzer.clone(), ..Ports::fakes() }, settings.clone());
    let updates = run_lens(&app, image(), None);
    assert!(analyzer.prompts.lock().unwrap().is_empty());
    assert!(!has(&updates, |u| matches!(u, LensUpdate::Objects(_) | LensUpdate::Failed(LensSection::Objects, _))));

    // On and configured: the answer's fenced JSON becomes objects.
    let analyzer = Arc::new(FakeAnalyzer::default());
    *analyzer.answer.lock().unwrap() = answer.to_owned();
    let app = App::new(Ports { analyzer: analyzer.clone(), ..Ports::fakes() }, settings);
    let updates = run_lens(&app, image(), None);
    assert_eq!(analyzer.prompts.lock().unwrap().as_slice(), [OBJECTS_PROMPT.to_owned()]);
    let found = objects_of(&updates).expect("objects were sent");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].label, "cat");
    assert_eq!(found[0].confidence, Some(0.9));
    assert!(matches!(found[0].bbox, Some(b) if close(b, [0.1, 0.2, 0.3, 0.4])));
}

#[test]
fn a_failing_section_is_named_and_the_others_still_arrive() {
    let ocr = Arc::new(FakeOcr { error: Mutex::new(Some(PortError::Failed("the model is missing".into()))), ..Default::default() });
    let app = App::new(Ports { ocr, ..Ports::fakes() }, Settings::default());
    app.attach_history_lookup(Arc::new(FakeHistoryLookup::default()));

    let updates = run_lens(&app, image(), None);

    assert!(has(&updates, |u| matches!(u, LensUpdate::Failed(LensSection::Text, _))));
    assert!(!has(&updates, |u| matches!(u, LensUpdate::Text(_) | LensUpdate::Entities(_))));
    assert!(has(&updates, |u| matches!(u, LensUpdate::Codes(_))));
    assert!(has(&updates, |u| matches!(u, LensUpdate::Palette(_))));
    assert!(has(&updates, |u| matches!(u, LensUpdate::Similar(_))));
    assert_eq!(updates.last(), Some(&LensUpdate::Finished));
}

#[test]
fn similar_says_history_is_off_without_a_lookup() {
    let app = App::new(Ports::fakes(), Settings::default());
    let updates = run_lens(&app, image(), None);
    assert!(updates.contains(&LensUpdate::Failed(LensSection::Similar, "history is turned off".to_owned())));
}

#[test]
fn the_source_entry_is_left_out_of_the_similar_captures() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = in_pool(|| laqta_imaging::encode_png(&image()).unwrap());
    let source = dir.path().join("source.png");
    let other = dir.path().join("other.png");
    std::fs::write(&source, &bytes).unwrap();
    std::fs::write(&other, &bytes).unwrap();
    let lookup = FakeHistoryLookup { entries: Mutex::new(vec![(2, source.clone(), None), (1, other.clone(), None)]) };
    let app = App::new(Ports::fakes(), Settings::default());
    app.attach_history_lookup(Arc::new(lookup));

    let updates = run_lens(&app, image(), Some(source));

    let similar = updates
        .iter()
        .find_map(|u| match u {
            LensUpdate::Similar(entries) => Some(entries.clone()),
            _ => None,
        })
        .expect("similar was sent");
    let paths: Vec<PathBuf> = similar.into_iter().map(|entry| entry.path).collect();
    assert_eq!(paths, vec![other]);
}

/// A source named through `..` is still the capture its history entry names, and is not similar to itself.
#[test]
fn the_source_named_another_way_is_not_listed_as_similar_to_itself() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let capture = dir.path().join("cap.png");
    std::fs::write(&capture, b"cap").unwrap();
    let phash = in_pool(|| laqta_imaging::lens::phash(&image()));
    let app = App::new(Ports::fakes(), Settings::default());
    app.attach_history_lookup(Arc::new(FakeHistoryLookup { entries: Mutex::new(vec![(1, capture, Some(phash))]) }));

    let updates = run_lens(&app, image(), Some(dir.path().join("sub/../cap.png")));

    let similar = updates.iter().find_map(|u| match u {
        LensUpdate::Similar(entries) => Some(entries.clone()),
        _ => None,
    });
    assert_eq!(similar.map(|entries| entries.len()), Some(0));
}

/// A file in the history twice (uploaded again) is one tile, not two that crowd out other matches.
#[test]
fn a_file_in_the_history_twice_is_one_similar_capture() {
    let dir = tempfile::tempdir().unwrap();
    let (twice, other) = (dir.path().join("twice.png"), dir.path().join("other.png"));
    std::fs::write(&twice, b"twice").unwrap();
    std::fs::write(&other, b"other").unwrap();
    let phash = in_pool(|| laqta_imaging::lens::phash(&image()));
    let entries = vec![(3, twice.clone(), Some(phash)), (2, twice.clone(), Some(phash)), (1, other.clone(), Some(phash ^ 1))];
    let mut settings = Settings::default();
    settings.lens.similar_limit = 2;
    let app = App::new(Ports::fakes(), settings);
    app.attach_history_lookup(Arc::new(FakeHistoryLookup { entries: Mutex::new(entries) }));

    let updates = run_lens(&app, image(), None);

    let similar = updates
        .iter()
        .find_map(|u| match u {
            LensUpdate::Similar(entries) => Some(entries.clone()),
            _ => None,
        })
        .expect("similar was sent");
    let paths: Vec<PathBuf> = similar.into_iter().map(|entry| entry.path).collect();
    assert_eq!(paths, vec![twice, other]);
}

/// A capture saved over in place is fingerprinted again by the next Lens.
#[test]
fn a_forgotten_fingerprint_is_read_again() {
    let path = PathBuf::from("/shots/a.png");
    let lookup = Arc::new(FakeHistoryLookup { entries: Mutex::new(vec![(1, path.clone(), Some(7))]) });
    let app = App::new(Ports::fakes(), Settings::default());
    app.attach_history_lookup(lookup.clone());

    app.forget_fingerprint(&path);

    assert_eq!(lookup.entries.lock().unwrap()[0].2, None);
}

/// A capture skipped as unreadable and then saved over with a good image is fingerprinted again.
#[test]
fn a_skipped_file_written_again_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cap.png");
    std::fs::write(&file, b"not a png").unwrap();
    let lookup = Arc::new(FakeHistoryLookup { entries: Mutex::new(vec![(1, file.clone(), None)]) });
    let app = App::new(Ports::fakes(), Settings::default());
    app.attach_history_lookup(lookup.clone());
    run_lens(&app, image(), None);
    assert_eq!(lookup.entries.lock().unwrap()[0].2, None, "the broken file was skipped");

    std::fs::write(&file, in_pool(|| laqta_imaging::encode_png(&image())).unwrap()).unwrap();
    app.forget_fingerprint(&file);
    run_lens(&app, image(), None);

    assert!(lookup.entries.lock().unwrap()[0].2.is_some(), "the rewritten file was fingerprinted");
}

/// Deleted files nearer than a real match do not crowd it out of a short list.
#[test]
fn deleted_files_do_not_crowd_a_real_match_out_of_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("kept.png");
    std::fs::write(&kept, b"kept").unwrap();
    let phash = in_pool(|| laqta_imaging::lens::phash(&image()));
    let mut entries: Vec<(i64, PathBuf, Option<u64>)> =
        (2..=5).map(|id| (id, dir.path().join(format!("gone-{id}.png")), Some(phash))).collect();
    entries.push((1, kept.clone(), Some(phash ^ 0b1111)));
    let mut settings = Settings::default();
    settings.lens.similar_limit = 1;
    let app = App::new(Ports::fakes(), settings);
    app.attach_history_lookup(Arc::new(FakeHistoryLookup { entries: Mutex::new(entries) }));

    let updates = run_lens(&app, image(), None);

    let similar = updates
        .iter()
        .find_map(|u| match u {
            LensUpdate::Similar(entries) => Some(entries.clone()),
            _ => None,
        })
        .expect("similar was sent");
    let paths: Vec<PathBuf> = similar.into_iter().map(|entry| entry.path).collect();
    assert_eq!(paths, vec![kept]);
}

/// A capture whose file was deleted after it was fingerprinted has nothing to show or open.
#[test]
fn a_similar_capture_whose_file_is_gone_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("kept.png");
    let gone = dir.path().join("gone.png");
    std::fs::write(&kept, b"kept").unwrap();
    let phash = in_pool(|| laqta_imaging::lens::phash(&image()));
    let lookup = FakeHistoryLookup { entries: Mutex::new(vec![(2, gone, Some(phash)), (1, kept.clone(), Some(phash))]) };
    let app = App::new(Ports::fakes(), Settings::default());
    app.attach_history_lookup(Arc::new(lookup));

    let updates = run_lens(&app, image(), None);

    let similar = updates
        .iter()
        .find_map(|u| match u {
            LensUpdate::Similar(entries) => Some(entries.clone()),
            _ => None,
        })
        .expect("similar was sent");
    let paths: Vec<PathBuf> = similar.into_iter().map(|entry| entry.path).collect();
    assert_eq!(paths, vec![kept]);
}

#[test]
fn a_direct_engine_opens_its_page_and_the_rest_go_through_the_image_host() {
    let shell = Arc::new(FakeShell::default());
    let visual = Arc::new(FakeVisualSearch::default());
    let host = Arc::new(FakeDestination::new(
        "catbox",
        vec![Ok(UploadResult {
            url: Some("https://img.test/a.png".into()),
            thumbnail_url: None,
            deletion_url: Some("https://img.test/delete/a".into()),
            response: String::new(),
        })],
    ));
    let uploaders = Arc::new(FakeUploaders::default());
    uploaders.destinations.lock().unwrap().push(host.clone());
    let ports = Ports { shell: shell.clone(), visual_search: visual.clone(), uploaders: uploaders.clone(), ..Ports::fakes() };
    let app = App::new(ports, host_settings("catbox"));

    let google = format!("https://search.test/{}", SearchEngine::GoogleLens.id());
    let opened = in_pool(|| block_on(app.lens_search(image(), SearchEngine::GoogleLens)));
    assert_eq!(opened.ok(), Some(LensSearch { page: google.clone(), hosted: None, opened: true }));
    assert_eq!(shell.urls.lock().unwrap().as_slice(), [google]);
    assert!(host.requests.lock().unwrap().is_empty());

    let tineye = SearchEngine::TinEye.by_url("https://img.test/a.png");
    let opened = in_pool(|| block_on(app.lens_search(image(), SearchEngine::TinEye)));
    let hosted =
        HostedCopy { host: "catbox".into(), url: "https://img.test/a.png".into(), deletion_url: Some("https://img.test/delete/a".into()) };
    assert_eq!(
        opened.ok(),
        Some(LensSearch { page: tineye.clone(), hosted: Some(hosted), opened: true }),
        "the copy on the host is reported"
    );
    assert_eq!(shell.urls.lock().unwrap().last(), Some(&tineye));
    let requests = host.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].mime, "image/png");
    assert_eq!(requests[0].file_name, "lens.png");
}

#[test]
fn a_search_through_the_image_host_needs_a_host() {
    let app = App::new(Ports::fakes(), host_settings("catbox"));
    let outcome = in_pool(|| block_on(app.lens_search(image(), SearchEngine::TinEye)));
    assert!(matches!(outcome, Err(AppError::Unsupported(_))), "got {outcome:?}");
}

#[test]
fn via_destination_uploads_even_for_an_engine_that_takes_a_direct_upload() {
    let visual = Arc::new(FakeVisualSearch::default());
    let host = Arc::new(FakeDestination::new(
        "catbox",
        vec![Ok(UploadResult {
            url: Some("https://img.test/b.png".into()),
            thumbnail_url: None,
            deletion_url: None,
            response: String::new(),
        })],
    ));
    let uploaders = Arc::new(FakeUploaders::default());
    uploaders.destinations.lock().unwrap().push(host.clone());
    let ports = Ports { visual_search: visual.clone(), uploaders, ..Ports::fakes() };
    let mut settings = host_settings("catbox");
    settings.lens.upload = SearchUpload::ViaDestination;
    let app = App::new(ports, settings);

    let opened = in_pool(|| block_on(app.lens_search(image(), SearchEngine::Bing)));

    assert_eq!(opened.map(|found| found.page).ok(), Some(SearchEngine::Bing.by_url("https://img.test/b.png")));
    assert!(visual.calls.lock().unwrap().is_empty());
    assert_eq!(host.requests.lock().unwrap().len(), 1);
}

#[test]
fn a_page_that_fails_to_open_still_hands_back_the_uploaded_copy() {
    let shell = Arc::new(FakeShell::default());
    shell.refuse_urls.store(true, std::sync::atomic::Ordering::Relaxed);
    let host = Arc::new(FakeDestination::new(
        "catbox",
        vec![Ok(UploadResult {
            url: Some("https://img.test/c.png".into()),
            thumbnail_url: None,
            deletion_url: Some("https://img.test/delete/c".into()),
            response: String::new(),
        })],
    ));
    let uploaders = Arc::new(FakeUploaders::default());
    uploaders.destinations.lock().unwrap().push(host.clone());
    let app = App::new(Ports { shell: shell.clone(), uploaders, ..Ports::fakes() }, host_settings("catbox"));

    let found = in_pool(|| block_on(app.lens_search(image(), SearchEngine::TinEye))).expect("the upload went through");

    let hosted =
        HostedCopy { host: "catbox".into(), url: "https://img.test/c.png".into(), deletion_url: Some("https://img.test/delete/c".into()) };
    assert_eq!(found, LensSearch { page: SearchEngine::TinEye.by_url("https://img.test/c.png"), hosted: Some(hosted), opened: false });
}

/// Settings whose image uploads go to `destination`.
fn host_settings(destination: &str) -> Settings {
    let mut settings = Settings::default();
    settings.defaults.upload.image_destination = destination.into();
    settings
}

#[test]
fn imgur_without_an_account_asks_for_one_and_sends_nothing() {
    let host = Arc::new(FakeDestination::new("imgur", Vec::new()));
    let uploaders = Arc::new(FakeUploaders::default());
    uploaders.destinations.lock().unwrap().push(host.clone());
    let app = App::new(Ports { uploaders, ..Ports::fakes() }, host_settings("imgur"));
    let outcome = in_pool(|| block_on(app.lens_search(image(), SearchEngine::TinEye)));
    assert!(matches!(outcome, Err(AppError::Auth(_))), "got {outcome:?}");
    assert!(host.requests.lock().unwrap().is_empty());
}

#[test]
fn a_text_search_opens_the_engine_page_for_the_text() {
    let shell = Arc::new(FakeShell::default());
    let app = App::new(Ports { shell: shell.clone(), ..Ports::fakes() }, Settings::default());
    app.lens_text_search("red panda", TextEngine::Wikipedia).unwrap();
    assert_eq!(shell.urls.lock().unwrap().as_slice(), [TextEngine::Wikipedia.url("red panda")]);
}

#[test]
fn parse_objects_skips_a_bracket_in_the_prose_before_the_json() {
    let answer = "Sure [as requested]: {\"objects\":[{\"label\":\"dog\"}]}";
    let found = parse_objects(answer, 10, 10).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].label, "dog");
}

#[test]
fn parse_objects_reads_fenced_prose_wrapped_and_bare_answers() {
    let fenced = "```json\n{\"objects\":[{\"label\":\"cat\",\"confidence\":0.5,\"box\":[0.1,0.1,0.2,0.2]}]}\n```";
    let found = parse_objects(fenced, 100, 100).unwrap();
    assert_eq!(found[0].label, "cat");
    assert_eq!(found[0].confidence, Some(0.5));
    assert!(matches!(found[0].bbox, Some(b) if close(b, [0.1, 0.1, 0.2, 0.2])));

    let prose = "Here you go: {\"objects\":[{\"label\":\"cat\"}]} hope it helps";
    let found = parse_objects(prose, 100, 100).unwrap();
    assert_eq!(found, vec![LensObject { label: "cat".into(), confidence: None, bbox: None }]);

    let bare = "[{\"label\":\"dog\",\"bbox\":[0,0,0.5,0.5]}]";
    let found = parse_objects(bare, 100, 100).unwrap();
    assert_eq!(found[0].label, "dog");
    assert!(matches!(found[0].bbox, Some(b) if close(b, [0.0, 0.0, 0.5, 0.5])));
}

#[test]
fn parse_objects_reads_pixel_boxes_and_clamps_the_rest() {
    let pixels = "{\"objects\":[{\"label\":\"hat\",\"box\":[20,10,40,30]}]}";
    let found = parse_objects(pixels, 200, 100).unwrap();
    assert!(matches!(found[0].bbox, Some(b) if close(b, [0.1, 0.1, 0.2, 0.3])));

    let off = "{\"objects\":[{\"label\":\"sky\",\"box\":[1.5,-2,3,4]},{\"label\":\"edge\",\"box\":[0.9,0.9,0.5,0.5]}]}";
    let found = parse_objects(off, 100, 100).unwrap();
    assert_eq!(found[0].label, "sky");
    assert_eq!(found[0].bbox, None);
    assert!(matches!(found[1].bbox, Some(b) if close(b, [0.9, 0.9, 0.1, 0.1])));

    let confidence = "{\"objects\":[{\"label\":\"cat\",\"confidence\":1.5},{\"label\":\"  \"}]}";
    let found = parse_objects(confidence, 100, 100).unwrap();
    assert_eq!(found, vec![LensObject { label: "cat".into(), confidence: None, bbox: None }]);
}

#[test]
fn parse_objects_fails_without_json_or_with_a_broken_one() {
    assert!(parse_objects("no objects here", 1, 1).is_err());
    assert!(parse_objects("{\"objects\": [", 1, 1).is_err());
    assert!(parse_objects("{\"items\": []}", 1, 1).is_err());
}

#[test]
fn the_lens_action_with_a_file_opens_the_window_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shot.png");
    let bytes = in_pool(|| laqta_imaging::encode_png(&image()).unwrap());
    std::fs::write(&path, bytes).unwrap();
    let tools = Arc::new(FakeToolHost::default());
    let app = App::new(Ports { tools: tools.clone(), ..Ports::fakes() }, Settings::default());

    let outcome = block_on(app.dispatch_with(Action::Lens, ActionInput::Files(vec![path.clone()]), None));

    assert!(outcome.is_ok(), "got {outcome:?}");
    assert_eq!(tools.lens.lock().unwrap().as_slice(), [(2, 2, Some(path))]);
}

#[test]
fn parse_objects_skips_json_that_holds_no_object_list() {
    let found = parse_objects("Found [2]: {\"objects\":[{\"label\":\"cup\"}]}", 10, 10).unwrap();
    assert_eq!(found.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["cup"]);
    assert_eq!(parse_objects("[1, 2]", 10, 10), Err("the JSON has no list of objects".to_owned()));
}

#[test]
fn a_direct_search_that_fails_does_not_fall_back_to_the_image_host() {
    let visual = Arc::new(FakeVisualSearch::default());
    *visual.fail.lock().unwrap() = Some(PortError::Unreachable("no network".into()));
    let host = Arc::new(FakeDestination::new("catbox", Vec::new()));
    let uploaders = Arc::new(FakeUploaders::default());
    uploaders.destinations.lock().unwrap().push(host.clone());
    let app = App::new(Ports { visual_search: visual, uploaders, ..Ports::fakes() }, host_settings("catbox"));

    let outcome = in_pool(|| block_on(app.lens_search(image(), SearchEngine::GoogleLens)));

    assert!(matches!(outcome, Err(AppError::Unreachable(_))), "got {outcome:?}");
    assert!(host.requests.lock().unwrap().is_empty(), "an unreachable engine is not a reason to upload elsewhere");
}

#[test]
fn a_history_file_that_cannot_be_read_is_skipped_until_its_entry_changes() {
    let dir = tempfile::tempdir().unwrap();
    let png = in_pool(|| laqta_imaging::encode_png(&image()).unwrap());
    let broken = dir.path().join("broken.png");
    std::fs::write(&broken, b"not an image").unwrap();
    let lookup = Arc::new(FakeHistoryLookup::default());
    lookup.entries.lock().unwrap().push((1, broken.clone(), None));
    let app = App::new(Ports::fakes(), Settings::default());
    app.attach_history_lookup(lookup.clone());

    run_lens(&app, image(), None);
    assert_eq!(lookup.entries.lock().unwrap()[0].2, None, "the broken file has no fingerprint");

    // The file is readable now, but the same entry at the same path is remembered as skipped: it is not read again.
    std::fs::write(&broken, &png).unwrap();
    run_lens(&app, image(), None);
    assert_eq!(lookup.entries.lock().unwrap()[0].2, None, "a skipped entry is not retried");

    // The entry now names another file (a deleted entry's id reused): it is no longer skipped.
    let good = dir.path().join("good.png");
    std::fs::write(&good, &png).unwrap();
    lookup.entries.lock().unwrap()[0].1 = good;
    run_lens(&app, image(), None);
    assert!(lookup.entries.lock().unwrap()[0].2.is_some(), "the new file was fingerprinted");
}

#[test]
fn a_form_page_is_written_to_a_file_the_browser_opens() {
    let shell = Arc::new(FakeShell::default());
    let visual = Arc::new(FakeVisualSearch::default());
    *visual.form.lock().unwrap() = Some("<form>posts the image</form>".into());
    let app = App::new(Ports { shell: shell.clone(), visual_search: visual, ..Ports::fakes() }, Settings::default());

    let found = in_pool(|| block_on(app.lens_search(image(), SearchEngine::GoogleLens))).unwrap();

    let path = PathBuf::from(&found.page);
    assert_eq!(path.parent(), Some(std::env::temp_dir().as_path()));
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("laqta-lens-google-lens-") && name.ends_with(".html"), "got {name}");
    assert_eq!((found.hosted, found.opened), (None, true));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "<form>posts the image</form>");
    assert_eq!(shell.opened.lock().unwrap().as_slice(), std::slice::from_ref(&path), "the browser opens the page, which makes the upload");
    assert!(shell.urls.lock().unwrap().is_empty());
    let _ = std::fs::remove_file(path);
}

/// Two windows searching one engine at once each send their own image.
#[test]
fn each_form_search_writes_its_own_page() {
    let visual = Arc::new(FakeVisualSearch::default());
    *visual.form.lock().unwrap() = Some("<form>posts the image</form>".into());
    let app = App::new(Ports { visual_search: visual, ..Ports::fakes() }, Settings::default());

    let first = in_pool(|| block_on(app.lens_search(image(), SearchEngine::Bing))).unwrap();
    let second = in_pool(|| block_on(app.lens_search(image(), SearchEngine::Bing))).unwrap();

    assert_ne!(first.page, second.page);
    let _ = std::fs::remove_file(first.page);
    let _ = std::fs::remove_file(second.page);
}

/// The page holds the whole capture and sits in the temp folder, which other users share on Linux: only this user may
/// read it.
#[cfg(unix)]
#[test]
fn the_form_page_is_readable_by_this_user_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let visual = Arc::new(FakeVisualSearch::default());
    *visual.form.lock().unwrap() = Some("<form>posts the image</form>".into());
    let app = App::new(Ports { visual_search: visual, ..Ports::fakes() }, Settings::default());

    let found = in_pool(|| block_on(app.lens_search(image(), SearchEngine::Bing))).unwrap();

    let mode = std::fs::metadata(&found.page).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "mode {mode:o} lets others read the capture");
}
