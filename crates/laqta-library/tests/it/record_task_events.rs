#![allow(clippy::unwrap_used)]

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;
use std::sync::Arc;

use futures_lite::future::block_on;
use jiff::civil::date;
use laqta_domain::history::{HistoryKind, HistoryQuery};
use laqta_library::{History, record_task_events};
use laqta_ports::fakes::ManualClock;
use laqta_ports::{Clock, TaskEvent, TaskId, TaskStatus};

/// A solid-colour RGBA PNG of the given size.
fn write_png(path: &Path, width: u32, height: u32) {
    let writer = BufWriter::new(File::create(path).unwrap());
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&vec![0x80_u8; (width * height * 4) as usize]).unwrap();
    writer.finish().unwrap();
}

fn assert_send<T: Send>(_: &T) {}

#[test]
fn saved_files_become_history_entries_until_the_channel_closes() {
    let dir = tempfile::tempdir().unwrap();
    let png_path = dir.path().join("Laqta_2026-11-07_14-03-22.png");
    write_png(&png_path, 64, 32);
    let notes_path = dir.path().join("notes.md");
    fs::write(&notes_path, "hello").unwrap();
    let missing_path = dir.path().join("deleted.png");

    let history = Arc::new(History::open_in_memory().unwrap());
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(date(2026, 11, 7).at(14, 3, 22, 0)));
    let (sender, receiver) = async_broadcast::broadcast::<TaskEvent>(16);

    block_on(async {
        let id = TaskId(1);
        sender.broadcast(TaskEvent::StatusChanged { id, status: TaskStatus::Working }).await.unwrap();
        sender.broadcast(TaskEvent::Saved { id, path: png_path.clone() }).await.unwrap();
        sender.broadcast(TaskEvent::Saved { id: TaskId(2), path: notes_path.clone() }).await.unwrap();
        // The file is gone: the entry is still recorded, just without a size.
        sender.broadcast(TaskEvent::Saved { id: TaskId(3), path: missing_path.clone() }).await.unwrap();
        drop(sender);
    });

    let future = record_task_events(Arc::clone(&history), receiver, clock, || 0);
    assert_send(&future);
    block_on(future);

    // Newest first. All three share the clock's time, so insert order decides.
    let items = history.query(&HistoryQuery::default()).unwrap();
    assert_eq!(items.len(), 3);

    let missing = &items[0];
    assert_eq!(missing.file_name, "deleted.png");
    assert_eq!(missing.path.as_deref(), Some(missing_path.as_path()));
    assert_eq!(missing.size_bytes, None);

    let notes = &items[1];
    assert_eq!(notes.kind, HistoryKind::Text);
    assert_eq!(notes.file_name, "notes.md");
    assert_eq!(notes.path.as_deref(), Some(notes_path.as_path()));
    assert_eq!(notes.size_bytes, Some(5));
    assert_eq!((notes.width, notes.height), (None, None));
    assert_eq!(notes.time, date(2026, 11, 7).at(14, 3, 22, 0));

    let shot = &items[2];
    assert_eq!(shot.kind, HistoryKind::Image);
    assert_eq!(shot.file_name, "Laqta_2026-11-07_14-03-22.png");
    assert_eq!(shot.path.as_deref(), Some(png_path.as_path()));
    assert_eq!((shot.width, shot.height), (Some(64), Some(32)));
    assert_eq!(shot.size_bytes, Some(fs::metadata(&png_path).unwrap().len()));
    assert!(shot.tags.is_empty() && shot.url.is_none());
}

#[test]
fn a_non_png_image_name_gets_no_dimensions() {
    let dir = tempfile::tempdir().unwrap();
    let jpg_path = dir.path().join("photo.jpg");
    fs::write(&jpg_path, b"not really a jpeg").unwrap();

    let history = Arc::new(History::open_in_memory().unwrap());
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(date(2026, 11, 7).at(9, 0, 0, 0)));
    let (sender, receiver) = async_broadcast::broadcast::<TaskEvent>(4);
    block_on(async {
        sender.broadcast(TaskEvent::Saved { id: TaskId(1), path: jpg_path.clone() }).await.unwrap();
        drop(sender);
    });
    block_on(record_task_events(Arc::clone(&history), receiver, clock, || 0));

    let items = history.query(&HistoryQuery::default()).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, HistoryKind::Image);
    assert_eq!((items[0].width, items[0].height), (None, None));
}

/// The first bytes of 300 x 200 files.
#[test]
fn every_saved_format_gets_its_dimensions() {
    let jpeg =
        [&[0xff, 0xd8, 0xff, 0xe0, 0, 16][..], b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0", &[0xff, 0xc2, 0, 17, 8, 0, 200, 1, 44, 3]].concat();
    let bmp = [&b"BM"[..], &[0; 12], &[40, 0, 0, 0, 44, 1, 0, 0], &(-200i32).to_le_bytes()].concat();
    let webp = |tail: &[u8]| [&b"RIFF\0\0\0\0WEBP"[..], tail].concat();
    let files = [
        ("a.jpg", jpeg.clone()),
        ("a.JPEG", jpeg),
        ("a.gif", b"GIF89a\x2c\x01\xc8\0".to_vec()),
        ("a.bmp", bmp),
        ("lossy.webp", webp(b"VP8 \0\0\0\0\x30\x01\0\x9d\x01\x2a\x2c\x01\xc8\0")),
        ("lossless.webp", webp(b"VP8L\0\0\0\0\x2f\x2b\xc1\x31\0\0\0\0\0\0")),
        ("alpha.webp", webp(b"VP8X\x0a\0\0\0\x10\0\0\0\x2b\x01\0\xc7\0\0")),
    ];
    let dir = tempfile::tempdir().unwrap();
    let history = Arc::new(History::open_in_memory().unwrap());
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(date(2026, 11, 7).at(9, 0, 0, 0)));
    let (sender, receiver) = async_broadcast::broadcast::<TaskEvent>(16);
    for (n, (name, bytes)) in (1..).zip(&files) {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        block_on(sender.broadcast(TaskEvent::Saved { id: TaskId(n), path })).unwrap();
    }
    drop(sender);
    block_on(record_task_events(Arc::clone(&history), receiver, clock, || 0));
    let items = history.query(&HistoryQuery::default()).unwrap();
    assert_eq!(items.len(), files.len());
    for item in items {
        assert_eq!((item.width, item.height), (Some(300), Some(200)), "{}", item.file_name);
    }
}

/// A recording names its picture size in its container: MP4 and MOV in a track header, which
/// may come after the media data and after a sound track's; MKV and WebM in their Tracks.
#[test]
fn a_saved_recording_gets_its_dimensions() {
    let mp4_box = |kind: &[u8], body: &[u8]| [&(8 + body.len() as u32).to_be_bytes()[..], kind, body].concat();
    let tkhd = |w: u32, h: u32| mp4_box(b"tkhd", &[&[0; 4 + 20 + 52][..], &(w << 16).to_be_bytes(), &(h << 16).to_be_bytes()].concat());
    let tracks = [mp4_box(b"trak", &tkhd(0, 0)), mp4_box(b"trak", &tkhd(300, 200))].concat();
    let mp4 = [mp4_box(b"ftyp", b"isom\0\0\x02\0"), mp4_box(b"mdat", &[0; 32]), mp4_box(b"moov", &tracks)].concat();
    let video = [&[0xe0, 0x87, 0xb0, 0x82, 0x01, 0x2c, 0xba, 0x81, 0xc8][..]].concat();
    let mkv = [
        &[0x1a, 0x45, 0xdf, 0xa3, 0x84, 0x42, 0x86, 0x81, 0x01][..],
        // A segment of unknown size, its info, a sound track, then the video track.
        &[0x18, 0x53, 0x80, 0x67, 0xff, 0x15, 0x49, 0xa9, 0x66, 0x83, 1, 2, 3],
        &[0x16, 0x54, 0xae, 0x6b, 0x90, 0xae, 0x83, 0x83, 0x81, 0x02, 0xae, 0x89],
        &video,
    ]
    .concat();
    let files = [("a.mp4", mp4.clone()), ("a.MOV", mp4.clone()), ("a.mkv", mkv.clone()), ("a.webm", mkv), ("a.mp3", mp4)];
    let dir = tempfile::tempdir().unwrap();
    let history = Arc::new(History::open_in_memory().unwrap());
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(date(2026, 11, 7).at(9, 0, 0, 0)));
    let (sender, receiver) = async_broadcast::broadcast::<TaskEvent>(16);
    for (n, (name, bytes)) in (1..).zip(&files) {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        block_on(sender.broadcast(TaskEvent::Saved { id: TaskId(n), path })).unwrap();
    }
    drop(sender);
    block_on(record_task_events(Arc::clone(&history), receiver, clock, || 0));
    for item in history.query(&HistoryQuery::default()).unwrap() {
        let expected = if item.file_name == "a.mp3" { (None, None) } else { (Some(300), Some(200)) };
        assert_eq!((item.width, item.height), expected, "{}", item.file_name);
    }
}

#[test]
fn max_items_keeps_only_the_newest_entries() {
    let dir = tempfile::tempdir().unwrap();
    let history = Arc::new(History::open_in_memory().unwrap());
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(date(2026, 11, 7).at(9, 0, 0, 0)));
    let (sender, receiver) = async_broadcast::broadcast::<TaskEvent>(8);
    block_on(async {
        for n in 1..=3 {
            let path = dir.path().join(format!("shot-{n}.jpg"));
            fs::write(&path, b"x").unwrap();
            sender.broadcast(TaskEvent::Saved { id: TaskId(n), path }).await.unwrap();
        }
        drop(sender);
    });
    block_on(record_task_events(Arc::clone(&history), receiver, clock, || 2));

    let names: Vec<String> = history.query(&HistoryQuery::default()).unwrap().into_iter().map(|i| i.file_name).collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(!names.contains(&"shot-1.jpg".to_owned()), "the oldest entry stayed: {names:?}");
}

/// A shortened link joins its upload's entry; a link shortened on its own gets an entry of its own.
#[test]
fn shortened_links_are_kept_with_their_upload() {
    let dir = tempfile::tempdir().unwrap();
    let png_path = dir.path().join("shot.png");
    write_png(&png_path, 4, 4);
    let history = Arc::new(History::open_in_memory().unwrap());
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(date(2026, 11, 7).at(14, 3, 22, 0)));
    let (sender, receiver) = async_broadcast::broadcast::<TaskEvent>(16);

    block_on(async {
        let id = TaskId(1);
        sender.broadcast(TaskEvent::Saved { id, path: png_path.clone() }).await.unwrap();
        let uploaded = TaskEvent::Uploaded {
            id,
            url: "https://h.example/a.png".into(),
            thumbnail_url: None,
            deletion_url: None,
            path: None,
            file_name: "a.png".into(),
        };
        sender.broadcast(uploaded).await.unwrap();
        sender.broadcast(TaskEvent::Shortened { id, url: "https://s.example/x".into() }).await.unwrap();
        sender.broadcast(TaskEvent::Shortened { id: TaskId(2), url: "https://s.example/y".into() }).await.unwrap();
        drop(sender);
    });
    block_on(record_task_events(Arc::clone(&history), receiver, clock, || 0));

    let items = history.query(&HistoryQuery::default()).unwrap();
    assert_eq!(items.len(), 2);
    let alone = &items[0];
    assert_eq!((alone.kind, alone.short_url.as_deref()), (HistoryKind::Url, Some("https://s.example/y")));
    let upload = &items[1];
    assert_eq!(upload.url.as_deref(), Some("https://h.example/a.png"));
    assert_eq!(upload.short_url.as_deref(), Some("https://s.example/x"));
}

/// A file uploaded from disk (CLI, drag and drop, watch folder) has no Saved event; its entry is the
/// file's, with its path, kind and size, and the upload's link.
#[test]
fn a_file_uploaded_from_disk_gets_a_file_entry() {
    let dir = tempfile::tempdir().unwrap();
    let png_path = dir.path().join("shot.png");
    write_png(&png_path, 4, 4);
    let history = Arc::new(History::open_in_memory().unwrap());
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(date(2026, 11, 7).at(14, 3, 22, 0)));
    let (sender, receiver) = async_broadcast::broadcast::<TaskEvent>(16);

    block_on(async {
        let uploaded = TaskEvent::Uploaded {
            id: TaskId(1),
            url: "https://h.example/AbC123".into(),
            thumbnail_url: None,
            deletion_url: None,
            path: Some(png_path.clone()),
            file_name: "shot.png".into(),
        };
        sender.broadcast(uploaded).await.unwrap();
        drop(sender);
    });
    block_on(record_task_events(Arc::clone(&history), receiver, clock, || 0));

    let items = history.query(&HistoryQuery::default()).unwrap();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!((item.kind, item.file_name.as_str(), item.path.as_deref()), (HistoryKind::Image, "shot.png", Some(png_path.as_path())));
    assert_eq!(item.url.as_deref(), Some("https://h.example/AbC123"));
    assert_eq!((item.width, item.height), (Some(4), Some(4)));
}

fn uploaded(id: u64, url: &str, path: &Path) -> TaskEvent {
    TaskEvent::Uploaded {
        id: TaskId(id),
        url: url.into(),
        thumbnail_url: None,
        deletion_url: None,
        path: Some(path.to_path_buf()),
        file_name: "a.png".into(),
    }
}

/// A capture saved both to its folder and through the dialog uploads the folder's file: the link goes
/// to that file's entry, not to the one saved last.
#[test]
fn an_upload_links_to_the_entry_of_the_file_it_sent() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("shot.png");
    let chosen = dir.path().join("chosen.png");
    write_png(&plain, 4, 4);
    write_png(&chosen, 4, 4);
    let history = Arc::new(History::open_in_memory().unwrap());
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(date(2026, 11, 7).at(14, 3, 22, 0)));
    let (sender, receiver) = async_broadcast::broadcast::<TaskEvent>(16);
    block_on(async {
        sender.broadcast(TaskEvent::Saved { id: TaskId(1), path: plain.clone() }).await.unwrap();
        sender.broadcast(TaskEvent::Saved { id: TaskId(1), path: chosen.clone() }).await.unwrap();
        sender.broadcast(uploaded(1, "https://h.example/AbC", &plain)).await.unwrap();
        drop(sender);
    });
    block_on(record_task_events(Arc::clone(&history), receiver, clock, || 0));

    let items = history.query(&HistoryQuery::default()).unwrap();
    assert_eq!(items.len(), 2);
    let url_of = |path: &Path| items.iter().find(|i| i.path.as_deref() == Some(path)).unwrap().url.clone();
    assert_eq!(url_of(&plain).as_deref(), Some("https://h.example/AbC"));
    assert_eq!(url_of(&chosen), None);
}

/// The entry of a file still uploading is deleted, and the next save takes its row id: the upload
/// must not link to that other file.
#[test]
fn an_upload_does_not_link_to_a_newer_entry_that_reused_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.png");
    let second = dir.path().join("second.png");
    write_png(&first, 4, 4);
    write_png(&second, 4, 4);
    let history = Arc::new(History::open_in_memory().unwrap());
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(date(2026, 11, 7).at(14, 3, 22, 0)));
    let (sender, receiver) = async_broadcast::broadcast::<TaskEvent>(16);
    let recorder = record_task_events(Arc::clone(&history), receiver, clock, || 0);
    let entry_of = |path: &Path| history.query(&HistoryQuery::default()).unwrap().into_iter().find(|i| i.path.as_deref() == Some(path));
    let driver = async {
        sender.broadcast(TaskEvent::Saved { id: TaskId(1), path: first.clone() }).await.unwrap();
        while entry_of(&first).is_none() {
            futures_lite::future::yield_now().await;
        }
        let gone = entry_of(&first).unwrap().id;
        history.delete(gone).unwrap();
        sender.broadcast(TaskEvent::Saved { id: TaskId(2), path: second.clone() }).await.unwrap();
        while entry_of(&second).is_none() {
            futures_lite::future::yield_now().await;
        }
        assert_eq!(entry_of(&second).unwrap().id, gone, "SQLite gives the new entry the deleted one's id");
        sender.broadcast(uploaded(1, "https://h.example/first", &first)).await.unwrap();
        drop(sender);
    };
    block_on(futures_lite::future::zip(recorder, driver));

    assert_eq!(entry_of(&second).unwrap().url, None, "the other file's entry keeps no link");
    let items = history.query(&HistoryQuery::default()).unwrap();
    assert!(items.iter().any(|i| i.url.as_deref() == Some("https://h.example/first")), "the upload still gets an entry");
}

/// The entry of an upload being shortened is deleted, and the next save takes its row id: the short
/// link must not land on that other file.
#[test]
fn a_short_link_does_not_land_on_a_newer_entry_that_reused_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.png");
    let second = dir.path().join("second.png");
    write_png(&first, 4, 4);
    write_png(&second, 4, 4);
    let history = Arc::new(History::open_in_memory().unwrap());
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(date(2026, 11, 7).at(14, 3, 22, 0)));
    let (sender, receiver) = async_broadcast::broadcast::<TaskEvent>(16);
    let recorder = record_task_events(Arc::clone(&history), receiver, clock, || 0);
    let entry_of = |path: &Path| history.query(&HistoryQuery::default()).unwrap().into_iter().find(|i| i.path.as_deref() == Some(path));
    let driver = async {
        sender.broadcast(TaskEvent::Saved { id: TaskId(1), path: first.clone() }).await.unwrap();
        sender.broadcast(uploaded(1, "https://h.example/first", &first)).await.unwrap();
        while entry_of(&first).is_none_or(|e| e.url.is_none()) {
            futures_lite::future::yield_now().await;
        }
        let gone = entry_of(&first).unwrap().id;
        history.delete(gone).unwrap();
        sender.broadcast(TaskEvent::Saved { id: TaskId(2), path: second.clone() }).await.unwrap();
        while entry_of(&second).is_none() {
            futures_lite::future::yield_now().await;
        }
        assert_eq!(entry_of(&second).unwrap().id, gone, "SQLite gives the new entry the deleted one's id");
        sender.broadcast(TaskEvent::Shortened { id: TaskId(1), url: "https://s.example/f".into() }).await.unwrap();
        drop(sender);
    };
    block_on(futures_lite::future::zip(recorder, driver));

    assert_eq!(entry_of(&second).unwrap().short_url, None, "the other file's entry keeps no short link");
    let items = history.query(&HistoryQuery::default()).unwrap();
    assert!(items.iter().any(|i| i.short_url.as_deref() == Some("https://s.example/f")), "the short link still gets an entry");
}
