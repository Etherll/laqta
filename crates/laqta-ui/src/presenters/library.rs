//! The library on the main window: tabs, the query each tab runs, and the text on each card.
//! Receives `laqta-domain` values; never imports the library crate.

use std::path::PathBuf;

use jiff::civil::DateTime;
use laqta_domain::history::{HistoryItem, HistoryKind, HistoryQuery};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryTab {
    Recent,
    Images,
    Files,
    Uploads,
}

impl LibraryTab {
    pub const ALL: [LibraryTab; 4] = [LibraryTab::Recent, LibraryTab::Images, LibraryTab::Files, LibraryTab::Uploads];

    pub fn label(self) -> &'static str {
        match self {
            LibraryTab::Recent => "Recent",
            LibraryTab::Images => "Images",
            LibraryTab::Files => "Files",
            LibraryTab::Uploads => "Uploads",
        }
    }

    /// What an empty tab says.
    pub fn empty_text(self) -> (&'static str, &'static str) {
        match self {
            LibraryTab::Recent => ("No captures yet", "Press PrintScreen or pick a capture above."),
            LibraryTab::Images => ("No images yet", "Screenshots show up here."),
            LibraryTab::Files => ("No files yet", "Files you upload show up here."),
            LibraryTab::Uploads => ("Nothing uploaded yet", "Items with a link show up here."),
        }
    }
}

/// The history query behind a tab.
pub fn query(tab: LibraryTab, search: &str, limit: u32) -> HistoryQuery {
    let (text, tag) = super::history::search_terms(search);
    HistoryQuery {
        text,
        tag,
        kind: match tab {
            LibraryTab::Images => Some(HistoryKind::Image),
            LibraryTab::Files => Some(HistoryKind::File),
            LibraryTab::Recent | LibraryTab::Uploads => None,
        },
        uploaded: tab == LibraryTab::Uploads,
        limit,
        ..Default::default()
    }
}

/// What a library list shows in place of its cards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListState {
    /// The query has not returned yet.
    Loading,
    /// Nothing is saved yet; `hint` says how to start.
    Empty {
        hint: String,
    },
    /// The search matched nothing.
    NoMatch,
    /// The query failed: the reason, shown with a Try again action.
    Error(String),
    Rows,
}

/// The state of a list. `loaded` is whether the current query has returned, `rows` how many rows it
/// returned, `query` the search text and `error` why it failed. `shortcut` is the capture shortcut the
/// empty hint names. A failure replaces the rows, so the list never shows stale results under an error.
pub fn list_state(loaded: bool, rows: usize, query: &str, error: Option<&str>, shortcut: Option<&str>) -> ListState {
    if !loaded {
        return ListState::Loading;
    }
    if let Some(error) = error {
        return ListState::Error(error.to_string());
    }
    if rows > 0 {
        return ListState::Rows;
    }
    if !query.trim().is_empty() {
        return ListState::NoMatch;
    }
    let hint = match shortcut.map(str::trim).filter(|s| !s.is_empty()) {
        Some(key) => format!("Press {key} or pick a capture above."),
        None => "Pick a capture above.".into(),
    };
    ListState::Empty { hint }
}

/// What a card shows in place of a thumbnail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardGlyph {
    Image,
    Text,
    File,
    Video,
    Link,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LibraryCard {
    pub id: i64,
    /// The file name, or the link for link-only items.
    pub name: String,
    /// "Today 21:35", "Yesterday 09:12", "Wednesday 14:05", "8 Nov", "8 Nov 2025".
    pub when: String,
    /// The grid card's label: how long ago for a file ("2 min ago", "Today 14:03"), since every
    /// capture's name starts the same; the name for a link. The full name goes in the tooltip.
    pub label: String,
    /// "1192×488 · 43.0 KB".
    pub meta: String,
    pub glyph: CardGlyph,
    pub path: Option<PathBuf>,
    pub url: Option<String>,
    /// The shortened link, when the upload was shortened.
    pub short_url: Option<String>,
    pub thumbnail: Option<PathBuf>,
    pub is_image: bool,
    /// The file was moved or deleted since the capture. Filled in by the caller, which can check.
    pub missing: bool,
}

pub fn card(item: &HistoryItem, now: DateTime) -> LibraryCard {
    let row = super::history::row(item);
    let meta = [row.dimensions.clone(), row.size.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    LibraryCard {
        id: item.id,
        label: if row.path.is_some() { ago(item.time, now) } else { row.title.clone() },
        name: row.title,
        when: relative_when(item.time, now),
        meta,
        glyph: row.glyph,
        path: row.path,
        url: row.url,
        short_url: row.short_url,
        thumbnail: row.thumbnail,
        is_image: item.kind == HistoryKind::Image,
        missing: false,
    }
}

/// What stands for `item` when it has no thumbnail.
pub fn glyph(item: &HistoryItem) -> CardGlyph {
    match item.kind {
        HistoryKind::Image => CardGlyph::Image,
        HistoryKind::Text => CardGlyph::Text,
        HistoryKind::File if is_video(&item.file_name) => CardGlyph::Video,
        HistoryKind::File => CardGlyph::File,
        HistoryKind::Url => CardGlyph::Link,
    }
}

/// A recording or another video, told by its extension.
pub(crate) fn is_video(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["mp4", "webm", "mkv", "mov", "avi", "m4v"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// How long ago, for the last hour ("Just now", "5 min ago"); `relative_when` after that.
pub fn ago(time: DateTime, now: DateTime) -> String {
    let minutes = now.since(time).ok().and_then(|span| span.total(jiff::Unit::Minute).ok()).unwrap_or(f64::MAX);
    match minutes {
        m if (0.0..1.0).contains(&m) => "Just now".into(),
        m if (1.0..60.0).contains(&m) => format!("{} min ago", m.floor() as i64),
        _ => relative_when(time, now),
    }
}

/// A short, human time: today and yesterday with the time, the past week by weekday and time, then a date.
pub fn relative_when(time: DateTime, now: DateTime) -> String {
    let hm = format!("{:02}:{:02}", time.hour(), time.minute());
    let days = now.date().since(time.date()).map(|span| span.get_days()).unwrap_or(i32::MAX);
    match days {
        0 => format!("Today {hm}"),
        1 => format!("Yesterday {hm}"),
        2..=6 => format!("{} {hm}", weekday(time)),
        _ if time.year() == now.year() => format!("{} {}", time.day(), MONTHS[time.month() as usize - 1]),
        _ => format!("{} {} {}", time.day(), MONTHS[time.month() as usize - 1], time.year()),
    }
}

fn weekday(time: DateTime) -> &'static str {
    use jiff::civil::Weekday::*;
    match time.weekday() {
        Monday => "Monday",
        Tuesday => "Tuesday",
        Wednesday => "Wednesday",
        Thursday => "Thursday",
        Friday => "Friday",
        Saturday => "Saturday",
        Sunday => "Sunday",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn ago_counts_minutes_then_falls_back() {
        let now = date(2026, 11, 8).at(21, 35, 0, 0);
        assert_eq!(ago(date(2026, 11, 8).at(21, 34, 30, 0), now), "Just now");
        assert_eq!(ago(date(2026, 11, 8).at(21, 30, 0, 0), now), "5 min ago");
        assert_eq!(ago(date(2026, 11, 8).at(20, 0, 0, 0), now), "Today 20:00");
    }

    #[test]
    fn relative_times() {
        let now = date(2026, 11, 8).at(21, 40, 0, 0);
        assert_eq!(relative_when(date(2026, 11, 8).at(21, 35, 0, 0), now), "Today 21:35");
        assert_eq!(relative_when(date(2026, 11, 7).at(9, 5, 0, 0), now), "Yesterday 09:05");
        assert_eq!(relative_when(date(2026, 11, 4).at(12, 0, 0, 0), now), "Wednesday 12:00");
        assert_eq!(relative_when(date(2026, 10, 2).at(12, 0, 0, 0), now), "2 Oct");
        assert_eq!(relative_when(date(2025, 10, 2).at(12, 0, 0, 0), now), "2 Oct 2025");
    }

    #[test]
    fn list_state_follows_load_rows_query_and_error() {
        assert_eq!(list_state(false, 0, "", None, Some("PrintScreen")), ListState::Loading);
        assert_eq!(list_state(false, 0, "cat", None, None), ListState::Loading);
        assert_eq!(
            list_state(true, 0, "", None, Some("PrintScreen")),
            ListState::Empty { hint: "Press PrintScreen or pick a capture above.".into() }
        );
        assert_eq!(list_state(true, 0, "  cat ", None, None), ListState::NoMatch);
        assert_eq!(list_state(true, 0, "   ", None, None), ListState::Empty { hint: "Pick a capture above.".into() });
        assert_eq!(list_state(true, 0, "", Some("disk full"), None), ListState::Error("disk full".into()));
        assert_eq!(list_state(true, 2, "", Some("disk full"), None), ListState::Error("disk full".into()));
        assert_eq!(list_state(true, 3, "cat", None, None), ListState::Rows);
    }

    #[test]
    fn the_empty_hint_drops_a_blank_shortcut() {
        assert_eq!(list_state(true, 0, "", None, Some("  ")), ListState::Empty { hint: "Pick a capture above.".into() });
        assert_eq!(list_state(true, 0, "", None, Some(" ⌘⇧4 ")), ListState::Empty { hint: "Press ⌘⇧4 or pick a capture above.".into() });
    }

    #[test]
    fn tabs_filter_by_kind_and_link() {
        assert_eq!(query(LibraryTab::Images, "", 24).kind, Some(HistoryKind::Image));
        assert_eq!(query(LibraryTab::Recent, "  cat ", 24).text.as_deref(), Some("cat"));
        // A #tag filters by tag, as in the history window.
        let tagged = query(LibraryTab::Recent, "#bug cat", 24);
        assert_eq!((tagged.text.as_deref(), tagged.tag.as_deref()), (Some("cat"), Some("bug")));
        let uploads = query(LibraryTab::Uploads, "", 24);
        assert!(uploads.uploaded);
        assert_eq!(uploads.limit, 24);
        assert!(!query(LibraryTab::Recent, "", 24).uploaded);
        let item = HistoryItem {
            id: 1,
            time: date(2026, 11, 8).at(0, 0, 0, 0),
            kind: HistoryKind::Image,
            file_name: "a.png".into(),
            path: None,
            url: None,
            thumbnail_url: None,
            deletion_url: None,
            short_url: None,
            host: None,
            width: Some(10),
            height: Some(5),
            size_bytes: Some(2048),
            thumbnail_path: None,
            tags: vec![],
        };
        let c = card(&item, date(2026, 11, 8).at(12, 0, 0, 0));
        assert_eq!(c.meta, "10×5 · 2.0 KB");
        let video = HistoryItem { kind: HistoryKind::File, file_name: "Laqta_1.MP4".into(), ..item.clone() };
        assert_eq!(card(&video, date(2026, 11, 8).at(12, 0, 0, 0)).glyph, CardGlyph::Video);
        let file = HistoryItem { kind: HistoryKind::File, file_name: "notes.zip".into(), ..item.clone() };
        assert_eq!(card(&file, date(2026, 11, 8).at(12, 0, 0, 0)).glyph, CardGlyph::File);
        assert_eq!(c.when, "Today 00:00");
        assert_eq!(c.short_url, None);
        let shortened = HistoryItem { url: Some("https://h/a.png".into()), short_url: Some("https://s/x".into()), ..item };
        let c = card(&shortened, date(2026, 11, 8).at(12, 0, 0, 0));
        assert_eq!((c.url.as_deref(), c.short_url.as_deref()), (Some("https://h/a.png"), Some("https://s/x")));
    }
}
