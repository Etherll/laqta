//! Reverse image search uploads (`VisualSearcher`) against the local test server: the request each
//! engine gets, where its result page is read from, and the failures. No network.
#![allow(clippy::unwrap_used)]

use crate::support::{Canned, Server};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_lite::future::block_on;
use laqta_domain::lens::SearchEngine;
use laqta_ports::{PortError, SearchPage, VisualSearch};
use laqta_upload::visual_search::{Endpoints, VisualSearcher};

/// A PNG signature and a few bytes after it: the searcher sends the bytes unchanged.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nimage";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// Every engine points at `server`; the paths tell them apart.
fn endpoints(server: &Server) -> Endpoints {
    Endpoints { google: server.url(""), bing: server.url(""), yandex: server.url(""), saucenao: server.url(""), trace_moe: server.url("") }
}

fn search(searcher: &VisualSearcher, engine: SearchEngine) -> Result<SearchPage, PortError> {
    block_on(searcher.search(engine, PNG.to_vec()))
}

/// The form page an engine answers with; panics on anything else.
fn form(searcher: &VisualSearcher, engine: SearchEngine) -> String {
    match search(searcher, engine) {
        Ok(SearchPage::Form(html)) => html,
        other => panic!("expected a form page for {engine:?}, got {other:?}"),
    }
}

/// Google Lens ties its result page to the uploading session: the browser makes the upload, from a page that turns
/// the PNG back into a file and posts it.
#[test]
fn google_lens_gives_a_page_that_posts_the_png_from_the_browser() {
    let upload = Server::start(Vec::new());
    let searcher = VisualSearcher::new(endpoints(&upload));

    let html = form(&searcher, SearchEngine::GoogleLens);

    assert!(html.contains(&format!(r#"action="{}/v3/upload""#, upload.url(""))), "{html}");
    assert!(html.contains(r#"enctype="multipart/form-data""#));
    assert!(html.contains(r#"<input type="file" name="encoded_image""#));
    assert!(html.contains(&format!(r#"const DATA = "{}";"#, STANDARD.encode(PNG))));
    assert!(html.contains("new DataTransfer()") && html.contains(".submit()"));
    assert!(upload.finish().is_empty(), "nothing is sent from here");
}

#[test]
fn bing_gives_a_page_that_posts_the_png_as_base64_from_the_browser() {
    let upload = Server::start(Vec::new());
    let searcher = VisualSearcher::new(endpoints(&upload));

    let html = form(&searcher, SearchEngine::Bing);

    assert!(html.contains(&format!(r#"action="{}/images/search?view=detailv2&amp;iss=sbiupload""#, upload.url(""))), "{html}");
    assert!(html.contains(&format!(r#"<input type="hidden" name="imageBin" value="{}">"#, STANDARD.encode(PNG))));
    assert!(html.contains("<noscript><button>"), "without scripts a button still sends it");
    assert!(upload.finish().is_empty(), "nothing is sent from here");
}

#[test]
fn yandex_posts_the_png_and_returns_the_result_query_its_reply_names() {
    let upload = Server::start(vec![Canned::ok(
        serde_json::json!({"blocks": [{"params": {"url": "rpt=imageview&url=https%3A%2F%2Fx.test%2Fa.png"}}]}).to_string(),
    )]);
    let expected = format!("{}/images/search?rpt=imageview&url=https%3A%2F%2Fx.test%2Fa.png", upload.url(""));
    let searcher = VisualSearcher::new(endpoints(&upload));

    let found = search(&searcher, SearchEngine::Yandex).unwrap();

    assert_eq!(found, SearchPage::Url(expected));
    let sent = upload.finish();
    assert_eq!(sent[0].method, "POST");
    assert_eq!(
        sent[0].target,
        "/images/search?rpt=imageview&format=json&request=%7B%22blocks%22%3A%5B%7B%22block%22%3A%22b-page_type_search-by-image__link%22%7D%5D%7D"
    );
    assert!(contains(&sent[0].body, b"name=\"upfile\"; filename=\"image.png\""));
    assert!(contains(&sent[0].body, PNG));
}

#[test]
fn a_failed_status_is_a_failure_that_names_the_engine() {
    let upload = Server::start(vec![Canned::new(500, "down")]);
    let searcher = VisualSearcher::new(endpoints(&upload));

    match search(&searcher, SearchEngine::Yandex) {
        Err(PortError::Failed(message)) => assert!(message.starts_with("Yandex: "), "{message}"),
        other => panic!("expected a failure, got {other:?}"),
    }
    upload.finish();
}

#[test]
fn a_yandex_reply_that_is_not_json_is_a_failure_that_names_the_engine() {
    let upload = Server::start(vec![Canned::ok("not json")]);
    let searcher = VisualSearcher::new(endpoints(&upload));

    match search(&searcher, SearchEngine::Yandex) {
        Err(PortError::Failed(message)) => assert!(message.starts_with("Yandex: "), "{message}"),
        other => panic!("expected a failure, got {other:?}"),
    }
    upload.finish();
}

#[test]
fn tineye_has_no_direct_upload_and_sends_nothing() {
    let upload = Server::start(Vec::new());
    let searcher = VisualSearcher::new(endpoints(&upload));

    match search(&searcher, SearchEngine::TinEye) {
        Err(PortError::Unsupported(message)) => assert_eq!(message, "TinEye has no direct upload"),
        other => panic!("expected Unsupported, got {other:?}"),
    }
    assert!(upload.finish().is_empty());
}

/// SauceNao's own upload form: the PNG as `file`, posted to `search.php`, whose reply is the result page.
#[test]
fn saucenao_gives_a_page_that_posts_the_png_to_its_search_form() {
    let upload = Server::start(Vec::new());
    let searcher = VisualSearcher::new(endpoints(&upload));

    let html = form(&searcher, SearchEngine::SauceNao);

    assert!(html.contains(&format!(r#"action="{}/search.php""#, upload.url(""))), "{html}");
    assert!(html.contains(r#"<input type="file" name="file""#));
    assert!(html.contains(&format!(r#"const DATA = "{}";"#, STANDARD.encode(PNG))));
    assert!(upload.finish().is_empty(), "nothing is sent from here");
}

/// trace.moe has a result page only for a search by link: its page posts the PNG to the API from the browser and
/// lists the matches as text.
#[test]
fn trace_moe_gives_a_page_that_posts_the_png_to_its_api_and_lists_the_matches() {
    let upload = Server::start(Vec::new());
    let searcher = VisualSearcher::new(endpoints(&upload));

    let html = form(&searcher, SearchEngine::TraceMoe);

    assert!(html.contains(&format!(r#"const API = "{}";"#, upload.url(""))), "{html}");
    assert!(html.contains(r#"fetch(API + "/search?anilistInfo&cutBorders", { method: "POST", body: form })"#));
    assert!(html.contains(r#"form.append("image""#));
    assert!(html.contains(&format!(r#"const DATA = "{}";"#, STANDARD.encode(PNG))));
    assert!(!html.contains("innerHTML"), "the reply goes in as text");
    assert!(upload.finish().is_empty(), "nothing is sent from here");
}

#[test]
fn the_trace_moe_page_keeps_its_api_root_inside_the_script() {
    let points = Endpoints { trace_moe: "https://x.test/</script><b>".to_owned(), ..Endpoints::default() };
    let html = form(&VisualSearcher::new(points), SearchEngine::TraceMoe);

    assert_eq!(html.matches("</script>").count(), 1, "{html}");
}

/// The reply Yandex sends since late 2026: no `url`, only the upload's `cbirId`, which the result page takes.
#[test]
fn yandex_builds_the_result_page_from_the_cbir_id_when_the_reply_has_no_url() {
    let upload = Server::start(vec![Canned::ok(
        serde_json::json!({"blocks": [{"params": {"originalImageUrl": "https://x.test/orig", "cbirId": "9464410/2PM1mg"}}]}).to_string(),
    )]);
    let searcher = VisualSearcher::new(endpoints(&upload));

    let found = search(&searcher, SearchEngine::Yandex).unwrap();

    assert_eq!(found, SearchPage::Url(format!("{}/images/search?rpt=imageview&cbir_id=9464410%2F2PM1mg", upload.url(""))));
}

/// Live: uploads the PNG at `LAQTA_LENS_LIVE_IMAGE` to the real Yandex and prints the result page. Google Lens and
/// Bing upload from the browser, so their pages are checked by opening them there. Manual only (network, third-party
/// sites; ADR 035):
/// `LAQTA_LENS_LIVE_IMAGE=card.png cargo nextest run -p laqta-upload --run-ignored only -E 'test(live_)' --no-capture`.
#[test]
#[ignore = "uploads an image to a third-party site"]
fn live_yandex_upload_lands_on_a_result_page() {
    let path = std::env::var("LAQTA_LENS_LIVE_IMAGE").expect("set LAQTA_LENS_LIVE_IMAGE to a PNG");
    let png = std::fs::read(path).unwrap();
    let searcher = VisualSearcher::new(Endpoints::default());
    for engine in [SearchEngine::GoogleLens, SearchEngine::Bing] {
        let Ok(SearchPage::Form(html)) = block_on(searcher.search(engine, png.clone())) else { panic!("{engine:?} gives a form page") };
        let out = std::env::temp_dir().join(format!("laqta-lens-live-{}.html", engine.id()));
        std::fs::write(&out, html).unwrap();
        println!("LIVE {}: open {} in a browser", engine.id(), out.display());
    }
    let page = block_on(searcher.search(SearchEngine::Yandex, png)).unwrap();
    println!("LIVE yandex: {page:?}");
    assert!(matches!(page, SearchPage::Url(url) if url.contains("cbir_id=") || url.contains("url=")));
}
