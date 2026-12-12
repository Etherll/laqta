//! History rows and paging. Receives `laqta-domain` values; never imports the library crate.

use std::path::PathBuf;

use laqta_domain::history::{HistoryItem, HistoryKind, HistoryQuery, HistoryStats};

pub const PAGE_SIZE: u32 = 50;

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryRow {
    pub id: i64,
    pub title: String,
    pub when: String,
    pub size: String,
    pub dimensions: String,
    pub kind: &'static str,
    pub path: Option<PathBuf>,
    pub url: Option<String>,
    /// The shortened link, when the upload was shortened.
    pub short_url: Option<String>,
    pub thumbnail: Option<PathBuf>,
    pub tags: Vec<String>,
    /// The file was moved or deleted since. Filled in by the caller, which can check.
    pub missing: bool,
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", UNITS[unit]) }
}

pub fn kind_label(kind: &HistoryKind) -> &'static str {
    match kind {
        HistoryKind::Image => "Image",
        HistoryKind::Text => "Text",
        HistoryKind::File => "File",
        HistoryKind::Url => "URL",
    }
}

pub fn row(item: &HistoryItem) -> HistoryRow {
    let t = item.time;
    HistoryRow {
        id: item.id,
        title: if item.file_name.is_empty() { item.url.clone().unwrap_or_default() } else { item.file_name.clone() },
        when: format!("{:04}-{:02}-{:02} {:02}:{:02}", t.year(), t.month(), t.day(), t.hour(), t.minute()),
        size: item.size_bytes.map(format_size).unwrap_or_default(),
        dimensions: match (item.width, item.height) {
            (Some(w), Some(h)) => format!("{w}×{h}"),
            _ => String::new(),
        },
        kind: if item.kind == HistoryKind::File && super::library::is_video(&item.file_name) { "Video" } else { kind_label(&item.kind) },
        path: item.path.clone(),
        url: item.url.clone(),
        short_url: item.short_url.clone(),
        thumbnail: item.thumbnail_path.clone().or_else(|| if item.kind == HistoryKind::Image { item.path.clone() } else { None }),
        tags: item.tags.clone(),
        missing: false,
    }
}

/// The title of the tag editor for one item.
pub fn tags_title(title: &str) -> String {
    format!("Tags for “{title}”")
}

/// Why the pager's Previous and Next are unavailable, as `(previous, next)`. `first` is whether this is
/// the first page; `more` whether another page may follow.
pub fn page_reason(first: bool, more: bool) -> (Result<(), &'static str>, Result<(), &'static str>) {
    let previous = if first { Err("Already on the first page") } else { Ok(()) };
    let next = if more { Ok(()) } else { Err("No more captures") };
    (previous, next)
}

/// "1,204 items · 980 images · 1.2 GB".
pub fn stats_line(stats: &HistoryStats) -> String {
    let images = stats.by_kind.iter().find(|(k, _)| *k == HistoryKind::Image).map(|(_, n)| *n).unwrap_or(0);
    use super::copy::count;
    format!(
        "{} · {} · {}",
        count(stats.total as usize, "item", "items"),
        count(images as usize, "image", "images"),
        format_size(stats.total_bytes)
    )
}

/// Tags typed as "work, bug 12, todo" → trimmed, non-empty, de-duplicated, in order.
pub fn parse_tags(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in text.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if !out.iter().any(|o| o == t) {
            out.push(t.to_string());
        }
    }
    out
}

/// A search box's text as `(text, tag)`: a `#tag` word filters by tag, the other words by name.
pub fn search_terms(text: &str) -> (Option<String>, Option<String>) {
    let mut tag = None;
    let words: Vec<&str> = text
        .split_whitespace()
        .filter(|w| match w.strip_prefix('#') {
            Some(t) if !t.is_empty() => {
                tag = Some(t.to_string());
                false
            }
            _ => true,
        })
        .collect();
    let text = words.join(" ");
    ((!text.is_empty()).then_some(text), tag)
}

/// The query for one page of the history view. `page` starts at 0.
pub fn page_query(text: &str, images_only: bool, page: u32) -> HistoryQuery {
    let (text, tag) = search_terms(text);
    HistoryQuery {
        text,
        tag,
        kind: images_only.then_some(HistoryKind::Image),
        offset: page * PAGE_SIZE,
        // One past the page, so the window knows whether a next page has anything on it.
        limit: PAGE_SIZE + 1,
        ..HistoryQuery::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn tags_and_stats() {
        assert_eq!(parse_tags(" work, ,bug 12,work "), vec!["work".to_string(), "bug 12".to_string()]);
        let st = HistoryStats { total: 3, by_kind: vec![(HistoryKind::Image, 2), (HistoryKind::Text, 1)], total_bytes: 2048 };
        assert_eq!(stats_line(&st), "3 items · 2 images · 2.0 KB");
        let one = HistoryStats { total: 1, by_kind: vec![(HistoryKind::Image, 1)], total_bytes: 512 };
        assert_eq!(stats_line(&one), "1 item · 1 image · 512 B");
    }

    #[test]
    fn tags_title_and_page_reasons() {
        assert_eq!(tags_title("a.png"), "Tags for “a.png”");
        assert_eq!(page_reason(true, true), (Err("Already on the first page"), Ok(())));
        assert_eq!(page_reason(false, false), (Ok(()), Err("No more captures")));
        assert_eq!(page_reason(true, false), (Err("Already on the first page"), Err("No more captures")));
        assert_eq!(page_reason(false, true), (Ok(()), Ok(())));
    }

    #[test]
    fn a_recording_reads_as_a_video() {
        let item = HistoryItem {
            id: 1,
            time: jiff::civil::date(2026, 12, 1).at(9, 0, 0, 0),
            kind: HistoryKind::File,
            file_name: "Laqta_1.webm".into(),
            path: None,
            url: None,
            thumbnail_url: None,
            deletion_url: None,
            short_url: None,
            host: None,
            width: None,
            height: None,
            size_bytes: None,
            thumbnail_path: None,
            tags: vec![],
        };
        assert_eq!(row(&item).kind, "Video");
        assert_eq!(row(&HistoryItem { file_name: "notes.zip".into(), ..item }).kind, "File");
    }

    #[test]
    fn paging() {
        let q = page_query("  cat ", true, 2);
        assert_eq!(q.text.as_deref(), Some("cat"));
        assert_eq!(q.kind, Some(HistoryKind::Image));
        assert_eq!((q.offset, q.limit), (100, PAGE_SIZE + 1));
        assert_eq!(page_query("", false, 0).text, None);
    }
}
