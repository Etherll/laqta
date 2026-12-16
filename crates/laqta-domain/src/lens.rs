//! Lens (ADR 035): what a capture can tell about itself, as data. Pure: no I/O, no clock.

use std::cmp::Reverse;

use serde::{Deserialize, Serialize};

use crate::color::Rgba;

/// What a span of recognised text is. Declaration order breaks ties between candidates of equal length.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EntityKind {
    /// `http://`, `https://` or `www.` up to whitespace.
    Url,
    /// `local@domain.tld`.
    Email,
    /// ISBN-10 or ISBN-13 with a valid checksum; hyphens allowed.
    Isbn,
    /// `YYYY-MM-DD`, `DD/MM/YYYY` or `DD.MM.YYYY`, a real calendar date.
    Date,
    /// Four octets from 0 to 255, no leading zeros.
    Ipv4,
    /// 8-4-4-4-12 hexadecimal digits.
    Uuid,
    /// `#rgb`, `#rrggbb` or `#rrggbbaa`.
    HexColor,
    /// A `/`-rooted path with two or more segments, or a Windows `X:\` path.
    FilePath,
    /// 7 to 15 digits, optionally with a leading `+` and single separators between groups.
    Phone,
}

/// One span of recognised text. `start..end` are byte offsets into the scanned text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entity {
    /// What the span is.
    pub kind: EntityKind,
    /// The span as it appears in the text.
    pub text: String,
    /// The canonical form, for copying or searching.
    pub normalized: String,
    /// Byte offset of the first byte.
    pub start: usize,
    /// Byte offset just past the last byte.
    pub end: usize,
}

/// Every entity in `text`, sorted by start and never overlapping. Where candidates overlap, the longer span
/// wins, then the earlier [`EntityKind`], then the earlier start.
pub fn extract_entities(text: &str) -> Vec<Entity> {
    let mut found = Vec::new();
    found.extend(urls(text));
    found.extend(emails(text));
    found.extend(isbns(text));
    found.extend(dates(text));
    found.extend(ipv4s(text));
    found.extend(uuids(text));
    found.extend(hex_colors(text));
    found.extend(file_paths(text));
    found.extend(phones(text));
    resolve(found)
}

/// Keeps the longest candidates first and drops any that overlaps one already kept.
fn resolve(mut candidates: Vec<Entity>) -> Vec<Entity> {
    candidates.sort_by_key(|e| (Reverse(e.end - e.start), e.kind as u8, e.start));
    let mut picked: Vec<Entity> = Vec::new();
    for candidate in candidates {
        if picked.iter().all(|p| candidate.end <= p.start || p.end <= candidate.start) {
            picked.push(candidate);
        }
    }
    picked.sort_by_key(|e| e.start);
    picked
}

fn entity(text: &str, kind: EntityKind, start: usize, end: usize, normalized: String) -> Entity {
    Entity { kind, text: text[start..end].to_owned(), normalized, start, end }
}

/// True when neither side of `start..end` is a letter, digit or underscore, so the span is not cut from a word.
fn bounded(text: &str, start: usize, end: usize) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text[..start].chars().next_back().is_none_or(|c| !word(c)) && text[end..].chars().next().is_none_or(|c| !word(c))
}

/// The byte index after the last character from `from` that satisfies `keep`, scanning a run.
fn run_end(text: &str, from: usize, keep: impl Fn(char) -> bool) -> usize {
    let mut end = from;
    for (offset, c) in text[from..].char_indices() {
        if !keep(c) {
            break;
        }
        end = from + offset + c.len_utf8();
    }
    end
}

const URL_TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '\'', '"'];

/// `s` without the punctuation that ends the sentence around it. A closing bracket stays when the URL opened it, as
/// in `wiki/Rust_(film)` or `http://[::1]`.
fn trim_url_end(s: &str) -> &str {
    let mut end = s.len();
    while let Some(c) = s[..end].chars().next_back() {
        let body = &s[..end];
        let opened = |open: char, close: char| body.matches(open).count() >= body.matches(close).count();
        if !URL_TRAILING.contains(&c) || (c == ')' && opened('(', ')')) || (c == ']' && opened('[', ']')) {
            break;
        }
        end -= c.len_utf8();
    }
    &s[..end]
}

/// Length of the URL prefix at the start of `s` (`https://`, `http://` or `www.`), if any.
fn url_prefix(s: &str) -> Option<usize> {
    let starts = |p: &str| s.get(..p.len()).is_some_and(|head| head.eq_ignore_ascii_case(p));
    if starts("https://") {
        Some(8)
    } else if starts("http://") {
        Some(7)
    } else if starts("www.") {
        Some(4)
    } else {
        None
    }
}

fn urls(text: &str) -> Vec<Entity> {
    let mut out = Vec::new();
    for (start, _) in text.char_indices() {
        let rest = &text[start..];
        let Some(prefix) = url_prefix(rest) else { continue };
        let run = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let body = trim_url_end(&rest[..run]);
        if !body.get(prefix..).is_some_and(|tail| tail.chars().any(char::is_alphanumeric)) {
            continue;
        }
        let end = start + body.len();
        if !bounded(text, start, end) {
            continue;
        }
        let normalized = if prefix == 4 { format!("https://{body}") } else { body.to_owned() };
        out.push(entity(text, EntityKind::Url, start, end, normalized));
    }
    out
}

fn is_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_domain_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

fn valid_domain(domain: &str) -> bool {
    let labels: Vec<&str> = domain.split('.').collect();
    let tld_ok = labels.last().is_some_and(|tld| tld.len() >= 2 && tld.bytes().all(|c| c.is_ascii_alphabetic()));
    labels.len() >= 2 && tld_ok && labels.iter().all(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-'))
}

fn emails(text: &str) -> Vec<Entity> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for (at, _) in text.match_indices('@') {
        let mut start = at;
        while start > 0 && is_local_byte(b[start - 1]) {
            start -= 1;
        }
        while start < at && b[start] == b'.' {
            start += 1;
        }
        let mut end = at + 1;
        while end < b.len() && is_domain_byte(b[end]) {
            end += 1;
        }
        while end > at + 1 && matches!(b[end - 1], b'.' | b'-') {
            end -= 1;
        }
        if start == at || !valid_domain(&text[at + 1..end]) || !bounded(text, start, end) {
            continue;
        }
        out.push(entity(text, EntityKind::Email, start, end, text[start..end].to_owned()));
    }
    out
}

/// Value of a run of ASCII digits, if the slice is non-empty and all digits.
fn digits(s: &[u8]) -> Option<u32> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(s.iter().fold(0, |n, &c| n * 10 + u32::from(c - b'0')))
}

fn isbn10_ok(s: &str) -> bool {
    let mut sum = 0u32;
    for (k, c) in s.bytes().enumerate() {
        let value = match c {
            b'0'..=b'9' => u32::from(c - b'0'),
            b'X' if k == 9 => 10,
            _ => return false,
        };
        sum += value * (10 - k as u32);
    }
    sum.is_multiple_of(11)
}

fn isbn13_ok(s: &str) -> bool {
    let mut sum = 0u32;
    for (k, c) in s.bytes().enumerate() {
        if !c.is_ascii_digit() {
            return false;
        }
        let value = u32::from(c - b'0');
        sum += if k.is_multiple_of(2) { value } else { 3 * value };
    }
    sum.is_multiple_of(10)
}

/// The compact ISBN (hyphens removed, `X` upper-cased) when the body is a valid ISBN-10 or ISBN-13.
fn isbn_compact(body: &str) -> Option<String> {
    if body.contains("--") {
        return None;
    }
    let compact: String = body.chars().filter(|&c| c != '-').map(|c| c.to_ascii_uppercase()).collect();
    let ok = match compact.len() {
        10 => isbn10_ok(&compact),
        13 => isbn13_ok(&compact),
        _ => false,
    };
    ok.then_some(compact)
}

fn isbns(text: &str) -> Vec<Entity> {
    let b = text.as_bytes();
    let run_byte = |c: u8| c.is_ascii_digit() || matches!(c, b'-' | b'X' | b'x');
    let mut out = Vec::new();
    for (start, &first) in b.iter().enumerate() {
        if !first.is_ascii_digit() || (start > 0 && run_byte(b[start - 1])) {
            continue;
        }
        let mut end = start;
        while end < b.len() && run_byte(b[end]) {
            end += 1;
        }
        while end > start && b[end - 1] == b'-' {
            end -= 1;
        }
        let Some(normalized) = isbn_compact(&text[start..end]) else { continue };
        if bounded(text, start, end) {
            out.push(entity(text, EntityKind::Isbn, start, end, normalized));
        }
    }
    out
}

/// Whether `y-m-d` is a real calendar date (leap years honoured).
fn valid_date(y: u32, m: u32, d: u32) -> bool {
    let leap = y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    (1..=days).contains(&d)
}

/// `YYYY-MM-DD` as the normalized date, when it is a real date.
fn iso_date(w: &[u8]) -> Option<String> {
    if w.get(4) != Some(&b'-') || w.get(7) != Some(&b'-') {
        return None;
    }
    let (y, m, d) = (digits(w.get(0..4)?)?, digits(w.get(5..7)?)?, digits(w.get(8..10)?)?);
    valid_date(y, m, d).then(|| format!("{y:04}-{m:02}-{d:02}"))
}

/// `DD/MM/YYYY` or `DD.MM.YYYY` as the normalized date, when it is a real date.
fn dotted_date(w: &[u8]) -> Option<String> {
    let sep = *w.get(2)?;
    if !matches!(sep, b'.' | b'/') || w.get(5) != Some(&sep) {
        return None;
    }
    let (d, m, y) = (digits(w.get(0..2)?)?, digits(w.get(3..5)?)?, digits(w.get(6..10)?)?);
    valid_date(y, m, d).then(|| format!("{y:04}-{m:02}-{d:02}"))
}

fn dates(text: &str) -> Vec<Entity> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for start in 0..b.len() {
        let Some(window) = b.get(start..start + 10) else { break };
        let Some(normalized) = iso_date(window).or_else(|| dotted_date(window)) else { continue };
        if bounded(text, start, start + 10) {
            out.push(entity(text, EntityKind::Date, start, start + 10, normalized));
        }
    }
    out
}

/// End of a dotted quad starting at `start`: four octets from 0 to 255 without leading zeros.
fn ipv4_end(b: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;
    for octet in 0..4 {
        let begin = pos;
        while pos < b.len() && b[pos].is_ascii_digit() && pos - begin < 3 {
            pos += 1;
        }
        let len = pos - begin;
        if len == 0 || (len > 1 && b[begin] == b'0') || digits(&b[begin..pos])? > 255 {
            return None;
        }
        if octet < 3 {
            if b.get(pos) != Some(&b'.') {
                return None;
            }
            pos += 1;
        }
    }
    if b.get(pos).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some(pos)
}

/// True when the span sits inside a longer dotted number, such as `1.2.3.4.5`.
fn dotted_neighbour(b: &[u8], start: usize, end: usize) -> bool {
    let after = b.get(end) == Some(&b'.') && b.get(end + 1).is_some_and(u8::is_ascii_digit);
    let before = start >= 2 && b[start - 1] == b'.' && b[start - 2].is_ascii_digit();
    after || before
}

fn ipv4s(text: &str) -> Vec<Entity> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for (start, &first) in b.iter().enumerate() {
        if !first.is_ascii_digit() {
            continue;
        }
        let Some(end) = ipv4_end(b, start) else { continue };
        if bounded(text, start, end) && !dotted_neighbour(b, start, end) {
            out.push(entity(text, EntityKind::Ipv4, start, end, text[start..end].to_owned()));
        }
    }
    out
}

fn uuids(text: &str) -> Vec<Entity> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for start in 0..b.len() {
        let Some(window) = b.get(start..start + 36) else { break };
        let shaped = window.iter().enumerate().all(|(k, &c)| if matches!(k, 8 | 13 | 18 | 23) { c == b'-' } else { c.is_ascii_hexdigit() });
        if shaped && bounded(text, start, start + 36) {
            let end = start + 36;
            out.push(entity(text, EntityKind::Uuid, start, end, text[start..end].to_ascii_lowercase()));
        }
    }
    out
}

fn hex_colors(text: &str) -> Vec<Entity> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for (start, _) in text.match_indices('#') {
        let mut end = start + 1;
        while end < b.len() && b[end].is_ascii_hexdigit() {
            end += 1;
        }
        let hex = text[start + 1..end].to_ascii_lowercase();
        let normalized = match hex.len() {
            3 => format!("#{}", hex.chars().flat_map(|c| [c, c]).collect::<String>()),
            6 | 8 => format!("#{hex}"),
            _ => continue,
        };
        if bounded(text, start, end) {
            out.push(entity(text, EntityKind::HexColor, start, end, normalized));
        }
    }
    out
}

fn is_path_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '~' | '+' | '@' | '%')
}

fn file_paths(text: &str) -> Vec<Entity> {
    let mut out = Vec::new();
    for (start, c) in text.char_indices() {
        let end = if c == '/' {
            let run = run_end(text, start, |ch| ch == '/' || is_path_char(ch));
            let body = text[start..run].trim_end_matches('.');
            let segments = body.split('/').filter(|s| !s.is_empty()).count();
            (segments >= 2).then_some(start + body.len())
        } else if c.is_ascii_alphabetic() && text.get(start + 1..).is_some_and(|rest| rest.starts_with(":\\")) {
            let run = run_end(text, start + 3, |ch| ch == '\\' || is_path_char(ch));
            let body = text[start..run].trim_end_matches('.');
            let has_segment = body[3..].split('\\').any(|s| !s.is_empty());
            has_segment.then_some(start + body.len())
        } else {
            None
        };
        let Some(end) = end.filter(|&e| bounded(text, start, e)) else { continue };
        out.push(entity(text, EntityKind::FilePath, start, end, text[start..end].to_owned()));
    }
    out
}

/// Whether the gap between two digit groups is one phone separator, with an optional closing `)` before and opening `(` after it.
fn valid_gap(gap: &str) -> bool {
    let inner = gap.strip_prefix(')').unwrap_or(gap);
    let inner = inner.strip_suffix('(').unwrap_or(inner);
    matches!(inner, "" | " " | "-" | ".")
}

/// The normalized phone number for a run that starts and ends with a digit, when the layout and digit count fit.
fn phone_normalized(body: &str) -> Option<String> {
    let first = body.find(|c: char| c.is_ascii_digit())?;
    let prefix = &body[..first];
    if !matches!(prefix, "" | "+" | "(" | "+(") {
        return None;
    }
    let mut digits = String::new();
    let mut gap = String::new();
    for c in body[first..].chars() {
        if c.is_ascii_digit() {
            if !gap.is_empty() && !valid_gap(&gap) {
                return None;
            }
            gap.clear();
            digits.push(c);
        } else {
            gap.push(c);
        }
    }
    if !(7..=15).contains(&digits.len()) {
        return None;
    }
    Some(if prefix.contains('+') { format!("+{digits}") } else { digits })
}

fn phones(text: &str) -> Vec<Entity> {
    let b = text.as_bytes();
    let in_run = |c: u8| c.is_ascii_digit() || matches!(c, b' ' | b'-' | b'.' | b'(' | b')' | b'+');
    let mut out = Vec::new();
    for (start, &first) in b.iter().enumerate() {
        let may_start = first.is_ascii_digit() || first == b'+' || first == b'(';
        // A candidate starts where its run of digits and separators starts: the tail of a longer number, such as the
        // last groups of a card number, is not a phone number of its own.
        let run_before = b[..start].iter().rev().take_while(|&&c| in_run(c)).any(u8::is_ascii_digit);
        if !may_start || run_before {
            continue;
        }
        let mut end = start;
        while end < b.len() && in_run(b[end]) {
            end += 1;
        }
        while end > start && !b[end - 1].is_ascii_digit() {
            end -= 1;
        }
        // "12:30" is a clock time, not the phone number "12".
        let clock = b.get(end) == Some(&b':') && b.get(end + 1).is_some_and(u8::is_ascii_digit);
        if clock || !bounded(text, start, end) {
            continue;
        }
        if let Some(normalized) = phone_normalized(&text[start..end]) {
            out.push(entity(text, EntityKind::Phone, start, end, normalized));
        }
    }
    out
}

/// A reverse image search engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SearchEngine {
    /// Google Lens.
    GoogleLens,
    /// Bing Visual Search.
    Bing,
    /// Yandex image search.
    Yandex,
    /// TinEye.
    TinEye,
    /// SauceNAO.
    SauceNao,
    /// trace.moe: the anime scene a frame comes from.
    TraceMoe,
}

impl SearchEngine {
    /// Every engine, in button order.
    pub const ALL: [SearchEngine; 6] = [Self::GoogleLens, Self::Bing, Self::Yandex, Self::TinEye, Self::SauceNao, Self::TraceMoe];

    /// A short name for UI element ids. Settings do not use it: they store the variant's name.
    pub fn id(self) -> &'static str {
        match self {
            Self::GoogleLens => "google-lens",
            Self::Bing => "bing-visual-search",
            Self::Yandex => "yandex",
            Self::TinEye => "tineye",
            Self::SauceNao => "saucenao",
            Self::TraceMoe => "trace-moe",
        }
    }

    /// The name shown on the engine's button.
    pub fn label(self) -> &'static str {
        match self {
            Self::GoogleLens => "Google Lens",
            Self::Bing => "Bing",
            Self::Yandex => "Yandex",
            Self::TinEye => "TinEye",
            Self::SauceNao => "SauceNAO",
            Self::TraceMoe => "trace.moe",
        }
    }

    /// The engine's search page for an image that is already on the web.
    pub fn by_url(self, image_url: &str) -> String {
        let u = percent_encode(image_url);
        match self {
            Self::GoogleLens => format!("https://lens.google.com/uploadbyurl?url={u}"),
            Self::Bing => format!("https://www.bing.com/images/search?view=detailv2&iss=sbi&q=imgurl:{u}"),
            Self::Yandex => format!("https://yandex.com/images/search?rpt=imageview&url={u}"),
            Self::TinEye => format!("https://tineye.com/search?url={u}"),
            Self::SauceNao => format!("https://saucenao.com/search.php?url={u}"),
            Self::TraceMoe => format!("https://trace.moe/?url={u}"),
        }
    }
}

/// A text search engine, for recognised text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextEngine {
    /// Web search.
    Web,
    /// Machine translation.
    Translate,
    /// Wikipedia search.
    Wikipedia,
}

impl TextEngine {
    /// Every text engine, in button order.
    pub const ALL: [TextEngine; 3] = [Self::Web, Self::Translate, Self::Wikipedia];

    /// The name shown on the engine's button.
    pub fn label(self) -> &'static str {
        match self {
            Self::Web => "Web search",
            Self::Translate => "Translate",
            Self::Wikipedia => "Wikipedia",
        }
    }

    /// The longest query sent, in characters: a full page of OCR text would make a URL that browsers and search
    /// engines refuse.
    pub const MAX_QUERY_CHARS: usize = 300;

    /// The engine's page for `text`, cut to its first `MAX_QUERY_CHARS` characters.
    pub fn url(self, text: &str) -> String {
        let query: String = text.trim().chars().take(Self::MAX_QUERY_CHARS).collect();
        let t = percent_encode(&query);
        match self {
            Self::Web => format!("https://www.google.com/search?q={t}"),
            Self::Translate => format!("https://translate.google.com/?sl=auto&op=translate&text={t}"),
            Self::Wikipedia => format!("https://en.wikipedia.org/w/index.php?search={t}"),
        }
    }
}

/// Percent-encodes `s` (RFC 3986): unreserved characters stay, every other UTF-8 byte becomes `%XX`.
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// One colour in a palette: its share of the counted pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Swatch {
    /// The mean colour of the box, opaque.
    pub color: Rgba,
    /// Fraction of the counted pixels, from 0 to 1.
    pub share: f32,
}

/// An object an image analyzer found. `bbox` is `x, y, w, h`, normalised to 0..=1 of the image.
#[derive(Clone, Debug, PartialEq)]
pub struct LensObject {
    /// What the object is, as the analyzer named it.
    pub label: String,
    /// Confidence from 0 to 1, when the analyzer gave one that is in range.
    pub confidence: Option<f32>,
    /// Bounding box, when it could be placed on the image.
    pub bbox: Option<[f32; 4]>,
}

/// How a reverse image search gets the image to the engine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchUpload {
    /// Upload straight to the engine where it allows that.
    #[default]
    Direct,
    /// Upload to the user's image host, then open the engine with its URL.
    ViaDestination,
}

/// Lens settings (ADR 035).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LensSettings {
    /// Ask the configured image analyzer for objects. Runs only when the analyzer is configured too.
    pub identify_objects: bool,
    /// The engine whose button comes first.
    pub default_engine: SearchEngine,
    /// How reverse image search uploads the image.
    pub upload: SearchUpload,
    /// Largest perceptual-hash distance that still counts as similar.
    pub similar_max_distance: u32,
    /// How many similar captures to show.
    pub similar_limit: usize,
}

impl Default for LensSettings {
    fn default() -> Self {
        LensSettings {
            identify_objects: false,
            default_engine: SearchEngine::GoogleLens,
            upload: SearchUpload::Direct,
            similar_max_distance: 10,
            similar_limit: 12,
        }
    }
}

impl LensSettings {
    /// Allowed range of `similar_max_distance`.
    pub const MAX_DISTANCE: std::ops::RangeInclusive<u32> = 0..=32;
    /// Allowed range of `similar_limit`.
    pub const LIMIT: std::ops::RangeInclusive<usize> = 1..=50;

    /// A copy with both numbers pulled into their ranges.
    pub fn clamped(&self) -> LensSettings {
        LensSettings {
            similar_max_distance: self.similar_max_distance.clamp(*Self::MAX_DISTANCE.start(), *Self::MAX_DISTANCE.end()),
            similar_limit: self.similar_limit.clamp(*Self::LIMIT.start(), *Self::LIMIT.end()),
            ..self.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(EntityKind, String)> {
        extract_entities(text).into_iter().map(|e| (e.kind, e.text)).collect()
    }

    fn kinds(text: &str) -> Vec<EntityKind> {
        extract_entities(text).into_iter().map(|e| e.kind).collect()
    }

    fn normalized(text: &str, kind: EntityKind) -> Vec<String> {
        extract_entities(text).into_iter().filter(|e| e.kind == kind).map(|e| e.normalized).collect()
    }

    #[test]
    fn a_url_keeps_a_closing_bracket_it_opened() {
        assert_eq!(
            normalized("see https://en.wikipedia.org/wiki/Rust_(programming_language).", EntityKind::Url),
            ["https://en.wikipedia.org/wiki/Rust_(programming_language)"]
        );
        assert_eq!(
            normalized("(https://en.wikipedia.org/wiki/Rust_(film))", EntityKind::Url),
            ["https://en.wikipedia.org/wiki/Rust_(film)"]
        );
        assert_eq!(normalized("at http://[::1], then", EntityKind::Url), ["http://[::1]"]);
    }

    #[test]
    fn urls_need_a_host_and_drop_trailing_punctuation() {
        assert_eq!(found("see https://example.com/a?b=1."), [(EntityKind::Url, "https://example.com/a?b=1".to_string())]);
        assert_eq!(normalized("(https://example.com).", EntityKind::Url), ["https://example.com"]);
        assert_eq!(normalized("www.example.com", EntityKind::Url), ["https://www.example.com"]);
        assert!(normalized("https:// and www. alone", EntityKind::Url).is_empty());
    }

    #[test]
    fn emails_need_a_dotted_domain_with_a_real_tld() {
        assert_eq!(normalized("mail jane.doe@example.org.", EntityKind::Email), ["jane.doe@example.org"]);
        assert!(normalized("root@localhost and a@b.c", EntityKind::Email).is_empty());
    }

    #[test]
    fn isbns_need_a_valid_checksum() {
        assert_eq!(normalized("ISBN 978-3-16-148410-0", EntityKind::Isbn), ["9783161484100"]);
        assert_eq!(normalized("ISBN 0-306-40615-2", EntityKind::Isbn), ["0306406152"]);
        assert!(normalized("978-3-16-148410-1", EntityKind::Isbn).is_empty());
    }

    #[test]
    fn dates_are_checked_for_month_day_and_leap_years() {
        assert_eq!(normalized("on 12.05.2024", EntityKind::Date), ["2024-05-12"]);
        assert_eq!(normalized("31/12/1999 and 2024-02-29", EntityKind::Date), ["1999-12-31", "2024-02-29"]);
        assert!(normalized("2023-02-29", EntityKind::Date).is_empty());
        assert!(normalized("31/04/2024", EntityKind::Date).is_empty());
    }

    #[test]
    fn ipv4_needs_four_octets_up_to_255_without_leading_zeros() {
        assert_eq!(normalized("host 192.168.100.200.", EntityKind::Ipv4), ["192.168.100.200"]);
        assert!(normalized("256.1.1.1 01.2.3.4 1.2.3.4.5", EntityKind::Ipv4).is_empty());
    }

    #[test]
    fn uuids_are_lowercased_and_exactly_36_characters() {
        assert_eq!(normalized("id 123E4567-e89b-12d3-a456-426614174000.", EntityKind::Uuid), ["123e4567-e89b-12d3-a456-426614174000"]);
        assert!(normalized("123e4567-e89b-12d3-a456-42661417400", EntityKind::Uuid).is_empty());
    }

    #[test]
    fn hex_colours_are_normalised_to_six_or_eight_digits() {
        assert_eq!(normalized("#fff #A1B2C3 #11223344", EntityKind::HexColor), ["#ffffff", "#a1b2c3", "#11223344"]);
        assert!(normalized("#ffff #ggg #abcdefgh", EntityKind::HexColor).is_empty());
    }

    #[test]
    fn file_paths_need_two_segments_or_a_drive_root() {
        assert_eq!(normalized("open /usr/local/bin now", EntityKind::FilePath), ["/usr/local/bin"]);
        assert_eq!(normalized(r"save C:\Users\me\a.txt.", EntityKind::FilePath), [r"C:\Users\me\a.txt"]);
        assert!(normalized("/usr and and/or 12/05", EntityKind::FilePath).is_empty());
    }

    #[test]
    fn the_tail_of_a_long_number_is_no_phone_number() {
        assert!(normalized("card 4111 1111 1111 1111 expires", EntityKind::Phone).is_empty());
        assert!(normalized("ref 2024-0001-555-123-4567-99", EntityKind::Phone).is_empty());
    }

    #[test]
    fn phones_allow_single_separators_and_normalise_to_digits() {
        assert_eq!(normalized("call +44 20 7946 0958", EntityKind::Phone), ["+442079460958"]);
        assert_eq!(normalized("(555) 123-4567", EntityKind::Phone), ["5551234567"]);
        assert!(normalized("1234 56 and 2024 is 2 years", EntityKind::Phone).is_empty());
    }

    #[test]
    fn equal_spans_go_to_the_earlier_kind() {
        assert_eq!(kinds("12.05.2024"), [EntityKind::Date]);
        assert_eq!(kinds("192.168.100.200"), [EntityKind::Ipv4]);
        assert_eq!(kinds("978-3-16-148410-0"), [EntityKind::Isbn]);
        assert_eq!(kinds("2024-05-12 10:30"), [EntityKind::Date]);
    }

    #[test]
    fn a_url_wins_over_the_path_inside_it() {
        assert_eq!(kinds("https://example.com/a/b"), [EntityKind::Url]);
    }

    #[test]
    fn spans_stay_on_char_boundaries_around_unicode() {
        let text = "Größe: https://example.com/ü), ünï 192.168.0.1 ü, jöhn@example.com";
        let entities = extract_entities(text);
        assert_eq!(entities.iter().map(|e| e.kind).collect::<Vec<_>>(), [EntityKind::Url, EntityKind::Ipv4]);
        assert_eq!(entities[0].text, "https://example.com/ü");
        for e in &entities {
            assert!(text.is_char_boundary(e.start) && text.is_char_boundary(e.end));
            assert_eq!(&text[e.start..e.end], e.text);
        }
        assert!(entities.windows(2).all(|w| w[0].end <= w[1].start));
    }

    #[test]
    fn search_urls_encode_the_query_once() {
        assert_eq!(percent_encode("a b&c?d#e/é-._~"), "a%20b%26c%3Fd%23e%2F%C3%A9-._~");
        assert_eq!(
            SearchEngine::GoogleLens.by_url("https://x.io/a.png?w=1&h=2"),
            "https://lens.google.com/uploadbyurl?url=https%3A%2F%2Fx.io%2Fa.png%3Fw%3D1%26h%3D2"
        );
        assert_eq!(TextEngine::Web.url("a&b #c"), "https://www.google.com/search?q=a%26b%20%23c");
        assert_eq!(SearchEngine::TraceMoe.by_url("https://x.io/a.png"), "https://trace.moe/?url=https%3A%2F%2Fx.io%2Fa.png");
    }

    #[test]
    fn clamped_pulls_both_numbers_into_range() {
        let high = LensSettings { similar_max_distance: 99, similar_limit: 500, ..LensSettings::default() }.clamped();
        assert_eq!((high.similar_max_distance, high.similar_limit), (32, 50));
        let low = LensSettings { similar_limit: 0, ..LensSettings::default() }.clamped();
        assert_eq!((low.similar_max_distance, low.similar_limit), (10, 1));
    }

    #[test]
    fn a_long_text_search_is_cut_to_the_query_limit() {
        let page = "word ".repeat(400);
        let url = TextEngine::Web.url(&page);
        let query = url.trim_start_matches("https://www.google.com/search?q=");
        // Each kept character is "word " (letters stay, the space becomes %20); the trimmed text ends on a letter.
        let kept = TextEngine::MAX_QUERY_CHARS;
        assert_eq!(query, percent_encode(&page.trim().chars().take(kept).collect::<String>()));
        assert!(url.len() < 600, "{} bytes", url.len());
        assert_eq!(TextEngine::Web.url("  cat  "), "https://www.google.com/search?q=cat");
    }
}
