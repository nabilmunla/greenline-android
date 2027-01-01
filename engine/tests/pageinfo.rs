//! TL.22 (TL6-1): `Request::PageInfo{page}` -> `Event::PageInfo{page, rotate}`, the page's turn for
//! measuring. Pages built in code; no page content is read.

mod common;

use std::time::Duration;

use common::{build_pdf, obj, serial, write_tmp};
use greenline_engine::api::{ErrorCode, Event, Request};
use greenline_engine::worker::Engine;

fn recv(engine: &Engine) -> Event {
    loop {
        match engine.events().recv_timeout(Duration::from_secs(60)).expect("event") {
            Event::Progress { .. } => continue,
            e => return e,
        }
    }
}

/// Pages with `/Rotate` 0, 90, 180, 270, -90, 450 and 45, one without the key under a `/Pages` node
/// with `/Rotate 270` (inherited), and one with no `/Rotate` anywhere. Expected answers alongside.
fn turned_pages() -> (std::path::PathBuf, Vec<i32>) {
    let own = ["0", "90", "180", "270", "-90", "450", "45"];
    let want_own = [0, 90, 180, 270, 270, 90, 0];
    // objects: 1 catalog, 2 root /Pages, 3..=9 the pages with their own /Rotate, 10 inner /Pages,
    // 11 the page that inherits, 12 a plain page
    let mut v = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Count 9 /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R 12 0 R] >>"),
    ];
    for r in own {
        v.push(obj(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate {r} >>")));
    }
    v.push(obj("<< /Type /Pages /Parent 2 0 R /Count 1 /Rotate 270 /Kids [11 0 R] >>"));
    v.push(obj("<< /Type /Page /Parent 10 0 R /MediaBox [0 0 612 792] >>"));
    v.push(obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>"));
    let mut want = want_own.to_vec();
    want.extend([270, 0]);
    (write_tmp("tl22-turned.pdf", &build_pdf(&v)), want)
}

#[test]
fn page_info_gives_each_page_its_turn_and_reads_no_drawing() {
    let _g = serial();
    let (path, want) = turned_pages();
    let engine = Engine::start().unwrap();
    engine.send(Request::Open { path: path.to_string_lossy().into_owned(), journal: None, password: None });
    let pages = match recv(&engine) {
        Event::Opened { pages, .. } => pages,
        e => panic!("open: {e:?}"),
    };
    assert_eq!(pages as usize, want.len());
    let before = engine.stats();
    for (i, w) in want.iter().enumerate() {
        engine.send(Request::PageInfo { page: i as i32 });
        assert_eq!(recv(&engine), Event::PageInfo { page: i as i32, rotate: *w }, "page {i}");
    }
    for bad in [-1, pages] {
        engine.send(Request::PageInfo { page: bad });
        assert!(matches!(recv(&engine), Event::Error { code: ErrorCode::PageOutOfRange, .. }), "page {bad}");
    }
    let after = engine.stats();
    assert_eq!(after.lists_built, before.lists_built, "no page was read");
    assert_eq!(after.store_bytes, before.store_bytes, "memory after the calls is as before them");
    engine.shutdown();
}

#[test]
fn page_info_without_a_document_is_an_error() {
    let _g = serial();
    let engine = Engine::start().unwrap();
    engine.send(Request::PageInfo { page: 0 });
    assert!(matches!(recv(&engine), Event::Error { code: ErrorCode::NoDocument, .. }));
    engine.shutdown();
}
