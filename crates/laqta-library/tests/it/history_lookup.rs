#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use jiff::civil::{DateTime, date};
use laqta_domain::history::{HistoryKind, NewHistoryItem};
use laqta_library::History;
use laqta_ports::{HistoryEdit, HistoryLookup, SimilarEntry};

/// An entry of `kind` at `time`, with `path` as its file when there is one.
fn item(time: DateTime, kind: HistoryKind, path: Option<&str>) -> NewHistoryItem {
    NewHistoryItem {
        time,
        kind,
        file_name: path.unwrap_or("note").to_owned(),
        path: path.map(PathBuf::from),
        url: None,
        thumbnail_url: None,
        deletion_url: None,
        short_url: None,
        host: None,
        width: None,
        height: None,
        size_bytes: None,
        thumbnail_path: None,
        tags: Vec::new(),
    }
}

/// The ids and distances of `found`, in order.
fn ids_and_distances(found: &[SimilarEntry]) -> Vec<(i64, u32)> {
    found.iter().map(|entry| (entry.id, entry.distance)).collect()
}

/// How many fingerprint rows the file holds for `id`, read through a connection of its own.
fn fingerprint_rows(path: &Path, id: i64) -> i64 {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM history_fingerprints WHERE history_id = ?1", [id], |row| row.get(0)).unwrap()
}

/// The schema version the file records.
fn user_version(path: &Path) -> i64 {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap()
}

#[test]
fn unfingerprinted_lists_unhashed_image_files_newest_first() {
    let db = History::open_in_memory().unwrap();
    let port: &dyn HistoryLookup = &db;
    let old = db.add(&item(date(2026, 11, 1).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/a.png"))).unwrap();
    let new = db.add(&item(date(2026, 11, 3).at(10, 0, 0, 0), HistoryKind::Image, Some("/shots/b.png"))).unwrap();
    let hashed = db.add(&item(date(2026, 11, 4).at(10, 0, 0, 0), HistoryKind::Image, Some("/shots/c.png"))).unwrap();
    // Not an image, no file, or an empty file name: never listed.
    db.add(&item(date(2026, 11, 5).at(10, 0, 0, 0), HistoryKind::Text, Some("/notes/d.txt"))).unwrap();
    db.add(&item(date(2026, 11, 6).at(10, 0, 0, 0), HistoryKind::Image, None)).unwrap();
    db.add(&item(date(2026, 11, 7).at(10, 0, 0, 0), HistoryKind::Image, Some(""))).unwrap();
    port.set_fingerprint(hashed, Path::new("/shots/c.png"), 7).unwrap();

    assert_eq!(port.unfingerprinted(10).unwrap(), vec![(new, PathBuf::from("/shots/b.png")), (old, PathBuf::from("/shots/a.png"))]);
    assert_eq!(port.unfingerprinted(1).unwrap(), vec![(new, PathBuf::from("/shots/b.png"))]);
}

/// SQLite gives a new entry the id of a deleted newest one: a fingerprint worked out for the old file must not land
/// on the new entry.
#[test]
fn a_fingerprint_for_a_deleted_entry_does_not_land_on_the_entry_that_reuses_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = History::open(&path).unwrap();
    let port: &dyn HistoryLookup = &db;
    let old = db.add(&item(date(2026, 11, 1).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/a.png"))).unwrap();
    let listed = port.unfingerprinted(10).unwrap();
    HistoryEdit::delete(&db, old).unwrap();
    let new = db.add(&item(date(2026, 11, 2).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/b.png"))).unwrap();
    assert_eq!(new, old, "the id is reused");

    let (id, file) = listed[0].clone();
    port.set_fingerprint(id, &file, 7).unwrap();

    assert_eq!(fingerprint_rows(&path, new), 0, "b.png was never fingerprinted");
}

#[test]
fn a_file_written_again_is_fingerprinted_anew() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = History::open(&path).unwrap();
    let port: &dyn HistoryLookup = &db;
    let edited = db.add(&item(date(2026, 11, 1).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/a.png"))).unwrap();
    let other = db.add(&item(date(2026, 11, 2).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/b.png"))).unwrap();
    port.set_fingerprint(edited, Path::new("/shots/a.png"), 7).unwrap();
    port.set_fingerprint(other, Path::new("/shots/b.png"), 9).unwrap();

    port.forget_fingerprint(Path::new("/shots/a.png")).unwrap();

    assert_eq!(port.unfingerprinted(10).unwrap(), vec![(edited, PathBuf::from("/shots/a.png"))]);
    assert_eq!(fingerprint_rows(&path, other), 1, "another file keeps its fingerprint");
}

#[test]
fn a_new_entry_for_a_path_drops_the_old_fingerprint_of_that_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = History::open(&path).unwrap();
    let port: &dyn HistoryLookup = &db;
    let old = db.add(&item(date(2026, 11, 1).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/a.png"))).unwrap();
    let other = db.add(&item(date(2026, 11, 1).at(10, 0, 0, 0), HistoryKind::Image, Some("/shots/b.png"))).unwrap();
    port.set_fingerprint(old, Path::new("/shots/a.png"), 7).unwrap();
    port.set_fingerprint(other, Path::new("/shots/b.png"), 9).unwrap();

    db.add(&item(date(2026, 11, 2).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/a.png"))).unwrap();

    assert_eq!(fingerprint_rows(&path, old), 0, "the file was written again");
    assert_eq!(fingerprint_rows(&path, other), 1);
}

#[test]
fn a_version_2_database_upgrades_with_its_rows_intact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let kept = {
        let db = History::open(&path).unwrap();
        db.add(&item(date(2026, 11, 1).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/a.png"))).unwrap()
    };
    // Version 2 has no fingerprint table: drop it and record version 2, as the older build left the file.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("DROP TABLE history_fingerprints; PRAGMA user_version = 2;").unwrap();
    }

    let db = History::open(&path).unwrap();
    assert_eq!(user_version(&path), 3);
    assert_eq!(db.get(kept).unwrap().unwrap().path, Some(PathBuf::from("/shots/a.png")));
    let port: &dyn HistoryLookup = &db;
    assert_eq!(port.unfingerprinted(10).unwrap(), vec![(kept, PathBuf::from("/shots/a.png"))]);
}

#[test]
fn similar_orders_by_distance_then_newest_and_applies_threshold_and_limit() {
    let db = History::open_in_memory().unwrap();
    let port: &dyn HistoryLookup = &db;
    let add = |time: DateTime, path: &str, phash: u64| {
        let id = db.add(&item(time, HistoryKind::Image, Some(path))).unwrap();
        port.set_fingerprint(id, Path::new(path), phash).unwrap();
        id
    };
    let same = add(date(2026, 11, 1).at(9, 0, 0, 0), "/s/same.png", 0);
    let one_old = add(date(2026, 11, 1).at(10, 0, 0, 0), "/s/one-old.png", 0b1);
    let one_new = add(date(2026, 11, 1).at(11, 0, 0, 0), "/s/one-new.png", 0b1);
    let top_bit = add(date(2026, 11, 1).at(7, 0, 0, 0), "/s/top-bit.png", 1 << 63);
    let three = add(date(2026, 11, 1).at(12, 0, 0, 0), "/s/three.png", 0b111);

    // Distances from 0: same 0, one-new 1, one-old 1, top-bit 1, three 3.
    assert_eq!(ids_and_distances(&port.similar(0, 3, 10).unwrap()), vec![(same, 0), (one_new, 1), (one_old, 1), (top_bit, 1), (three, 3)]);
    assert_eq!(ids_and_distances(&port.similar(0, 2, 10).unwrap()), vec![(same, 0), (one_new, 1), (one_old, 1), (top_bit, 1)]);
    assert_eq!(ids_and_distances(&port.similar(0, 3, 2).unwrap()), vec![(same, 0), (one_new, 1)]);

    // The top bit survives the trip through the database.
    let found = port.similar(1 << 63, 0, 10).unwrap();
    assert_eq!(ids_and_distances(&found), vec![(top_bit, 0)]);
    assert_eq!(found[0].path, PathBuf::from("/s/top-bit.png"));
}

#[test]
fn setting_a_fingerprint_again_replaces_the_earlier_one() {
    let db = History::open_in_memory().unwrap();
    let port: &dyn HistoryLookup = &db;
    let id = db.add(&item(date(2026, 11, 1).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/a.png"))).unwrap();
    port.set_fingerprint(id, Path::new("/shots/a.png"), 0b1).unwrap();
    port.set_fingerprint(id, Path::new("/shots/a.png"), 0b1111).unwrap();

    assert!(port.similar(0b1, 0, 10).unwrap().is_empty());
    assert_eq!(ids_and_distances(&port.similar(0b1111, 0, 10).unwrap()), vec![(id, 0)]);
    assert!(port.unfingerprinted(10).unwrap().is_empty());
}

#[test]
fn fingerprinting_an_unknown_entry_is_not_an_error() {
    let db = History::open_in_memory().unwrap();
    let port: &dyn HistoryLookup = &db;
    port.set_fingerprint(42, Path::new("/shots/a.png"), 7).unwrap();
    assert!(port.similar(7, 0, 10).unwrap().is_empty());
}

#[test]
fn deleting_an_entry_removes_its_fingerprint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = History::open(&path).unwrap();
    let port: &dyn HistoryLookup = &db;
    let id = db.add(&item(date(2026, 11, 1).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/a.png"))).unwrap();
    port.set_fingerprint(id, Path::new("/shots/a.png"), 5).unwrap();
    assert_eq!(fingerprint_rows(&path, id), 1);

    HistoryEdit::delete(&db, id).unwrap();
    assert_eq!(fingerprint_rows(&path, id), 0);
    assert!(db.get(id).unwrap().is_none());
}

#[test]
fn trimming_old_entries_removes_their_fingerprints() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = History::open(&path).unwrap();
    let port: &dyn HistoryLookup = &db;
    let old = db.add(&item(date(2026, 11, 1).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/a.png"))).unwrap();
    let new = db.add(&item(date(2026, 11, 2).at(9, 0, 0, 0), HistoryKind::Image, Some("/shots/b.png"))).unwrap();
    port.set_fingerprint(old, Path::new("/shots/a.png"), 1).unwrap();
    port.set_fingerprint(new, Path::new("/shots/b.png"), 2).unwrap();

    assert_eq!(db.trim(1).unwrap(), 1);
    assert_eq!(fingerprint_rows(&path, old), 0);
    assert_eq!(fingerprint_rows(&path, new), 1);
}
