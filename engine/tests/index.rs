//! TL.11: the comments list's index (`Request::AnnotIndex`): every annotation of the document, page by
//! page, stoppable, and never a page read. Runs on the 2,000-page set (corpus/set.pdf: FAILS if missing).

mod common;

use std::time::{Duration, Instant};

use common::{build_pdf, need_corpus, obj, serial, stream, write_tmp};
use greenline_engine::api::{AnnotData, AnnotId, AnnotIndexItem, AnnotKind, EditOp, EditStep, ErrorCode, Event, Measure, Request};
use greenline_engine::worker::Engine;

fn recv(engine: &Engine) -> Event {
    loop {
        match engine.events().recv_timeout(Duration::from_secs(60)).expect("event") {
            Event::Progress { .. } => continue,
            e => return e,
        }
    }
}

fn add(page: i32, data: AnnotData) -> Request {
    Request::Edit { seq: page as u64 + 1, step: EditStep { ops: vec![EditOp::Add { page, name: String::new(), data }] } }
}

fn open(engine: &Engine, path: &std::path::Path) -> i32 {
    engine.send(Request::Open { path: path.to_string_lossy().into_owned(), journal: None, password: None });
    match recv(engine) {
        Event::Opened { pages, .. } => pages,
        e => panic!("open: {e:?}"),
    }
}

/// Markups on scattered pages of the set: a text box, a note, a measured line and a square.
fn mark_set(engine: &Engine) {
    let mut t = AnnotData::new(AnnotKind::FreeText);
    t.rect = [100.0, 100.0, 300.0, 140.0];
    t.text = "Check this joint".into();
    t.font_size = 14.0;
    let mut n = AnnotData::new(AnnotKind::Text);
    n.rect = [200.0, 200.0, 220.0, 220.0];
    n.text = "Snag 12: crack".into();
    let mut l = AnnotData::new(AnnotKind::Line);
    l.points = vec![[100.0, 300.0], [200.0, 380.0]];
    l.text = "12.5 m".into();
    l.measure = Some(Measure { kind: "measure-length".into(), fmt: String::new(), size: 0.0, auto_label: false, group: String::new(), subject: String::new() });
    let mut s = AnnotData::new(AnnotKind::Square);
    s.rect = [120.0, 220.0, 260.0, 330.0];
    for (page, d) in [(3, t), (500, n), (1200, l), (1999, s)] {
        engine.send(add(page, d));
        match recv(engine) {
            Event::Edited { page: p, .. } => assert_eq!(p, page),
            e => panic!("edit on page {page}: {e:?}"),
        }
    }
}

#[test]
fn the_index_of_the_set_arrives_in_pages_and_loads_no_page_list() {
    let _g = serial();
    let engine = Engine::start().expect("engine");
    assert_eq!(open(&engine, &need_corpus("set.pdf")), 2000);
    mark_set(&engine);
    // a page is on screen: its list exists, and the index must not touch it or build another
    engine.send(Request::ShowPage { page: 0, fit_width: 800 });
    loop {
        if let Event::Fit { .. } = recv(&engine) {
            break;
        }
    }
    let lists = engine.stats().lists_built;
    assert_eq!(lists, 1);

    let t0 = Instant::now();
    engine.send(Request::AnnotIndex { run: 7 });
    let mut seen: Vec<(i32, Vec<AnnotIndexItem>)> = Vec::new();
    let done = loop {
        match recv(&engine) {
            Event::AnnotIndexPage { run, page, items } => {
                assert_eq!(run, 7);
                seen.push((page, items));
            }
            Event::AnnotIndexDone { run, pages, failed } => {
                assert_eq!(run, 7);
                break (pages, failed);
            }
            e => panic!("unexpected {e:?}"),
        }
    };
    eprintln!("TL11 index of 2,000 pages: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);
    assert_eq!(done, (2000, 0));
    let pages: Vec<i32> = seen.iter().map(|(p, _)| *p).collect();
    assert_eq!(pages, vec![3, 500, 1200, 1999], "only pages with markups, in order, one event each");
    let item = |p: i32| -> &AnnotIndexItem {
        let (_, v) = seen.iter().find(|(q, _)| *q == p).unwrap();
        assert_eq!(v.len(), 1);
        &v[0]
    };
    assert_eq!(item(3).kind, AnnotKind::FreeText);
    assert_eq!(item(3).text, "Check this joint");
    assert_eq!(item(3).measure, None);
    assert!(matches!(item(3).id, AnnotId::Name(_)));
    assert_eq!(item(500).kind, AnnotKind::Text);
    assert_eq!(item(500).text, "Snag 12: crack");
    assert_eq!(item(1200).kind, AnnotKind::Line);
    assert_eq!(item(1200).measure.as_deref(), Some("measure-length"));
    assert_eq!(item(1200).text, "12.5 m");
    assert_eq!(item(1999).kind, AnnotKind::Square);
    // the rect is what centres the markup: the engine-made one of a line covers its two points
    let r = item(1200).rect;
    assert!(r[0] <= 100.5 && r[1] <= 300.5 && r[2] >= 199.5 && r[3] >= 379.5, "line rect {r:?}");
    let r = item(3).rect;
    assert!((r[0] - 100.0).abs() < 0.1 && (r[3] - 140.0).abs() < 0.1, "text box rect {r:?}");

    assert_eq!(engine.stats().lists_built, lists, "the index must not read any page content");
    // the shown page still works after it (its list was not dropped)
    engine.send(Request::Tile { id: 1, page: 0, zoom: 1.0, x0: 0, y0: 0, gen: 1 });
    assert!(matches!(recv(&engine), Event::Tile { id: 1, .. }));
    assert_eq!(engine.stats().lists_built, lists);
    engine.shutdown();
}

#[test]
fn the_index_can_be_cancelled_within_300_ms() {
    let _g = serial();
    let engine = Engine::start().expect("engine");
    assert_eq!(open(&engine, &need_corpus("set.pdf")), 2000);
    mark_set(&engine);
    // a full run, for the time it takes
    let t0 = Instant::now();
    engine.send(Request::AnnotIndex { run: 1 });
    while !matches!(recv(&engine), Event::AnnotIndexDone { .. }) {}
    let full = t0.elapsed();
    eprintln!("TL11 full index {:.2} ms", full.as_secs_f64() * 1000.0);

    // now stop one after its first page has arrived
    engine.send(Request::AnnotIndex { run: 2 });
    loop {
        match recv(&engine) {
            Event::AnnotIndexPage { run: 2, page: 3, .. } => break,
            Event::AnnotIndexPage { .. } => {}
            e => panic!("unexpected {e:?}"),
        }
    }
    let t = Instant::now();
    engine.cancel();
    let mut later = Vec::new();
    loop {
        match recv(&engine) {
            Event::Cancelled => break,
            e => later.push(e),
        }
    }
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    eprintln!("TL11 cancel answered after {ms:.1} ms");
    assert!(ms <= 300.0, "cancel took {ms:.1} ms");
    assert!(!later.iter().any(|e| matches!(e, Event::AnnotIndexDone { .. })), "a stopped run is not Done");
    // nothing of the stopped run follows the Cancelled
    assert!(engine.events().recv_timeout(Duration::from_millis(300)).is_err(), "no event after Cancelled");
    // and the engine still answers
    engine.send(Request::AnnotIndex { run: 3 });
    let mut pages = 0;
    loop {
        match recv(&engine) {
            Event::AnnotIndexPage { run: 3, .. } => pages += 1,
            Event::AnnotIndexDone { run: 3, pages: 2000, failed: 0 } => break,
            e => panic!("unexpected {e:?}"),
        }
    }
    assert_eq!(pages, 4);
    engine.shutdown();
}

#[test]
fn a_newer_index_stops_the_older_one() {
    let _g = serial();
    let engine = Engine::start().expect("engine");
    assert_eq!(open(&engine, &need_corpus("set.pdf")), 2000);
    mark_set(&engine);
    engine.send(Request::AnnotIndex { run: 1 });
    loop {
        match recv(&engine) {
            Event::AnnotIndexPage { run: 1, page: 3, .. } => break,
            Event::AnnotIndexPage { .. } => {}
            e => panic!("unexpected {e:?}"),
        }
    }
    let t = Instant::now();
    engine.send(Request::AnnotIndex { run: 2 });
    let mut ev = Vec::new();
    loop {
        let e = recv(&engine);
        let end = matches!(e, Event::AnnotIndexDone { run: 2, .. });
        ev.push(e);
        if end {
            break;
        }
    }
    eprintln!("TL11 newer index done after {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    assert!(!ev.iter().any(|e| matches!(e, Event::AnnotIndexDone { run: 1, .. })), "the older run is not Done");
    // once run 2 has sent anything, nothing of run 1 follows
    let first2 = ev.iter().position(|e| matches!(e, Event::AnnotIndexPage { run: 2, .. })).expect("run 2 pages");
    assert!(ev[first2..].iter().all(|e| matches!(e, Event::AnnotIndexPage { run: 2, .. } | Event::AnnotIndexDone { run: 2, .. })));
    let pages2 = ev.iter().filter(|e| matches!(e, Event::AnnotIndexPage { run: 2, .. })).count();
    assert_eq!(pages2, 4, "the newer run lists everything");
    engine.shutdown();
}

#[test]
fn a_small_file_lists_what_is_in_it_and_refuses_when_there_is_nothing() {
    let _g = serial();
    let engine = Engine::start().expect("engine");
    engine.send(Request::AnnotIndex { run: 1 });
    assert_eq!(recv(&engine), Event::Error { code: ErrorCode::NoDocument, tile: None });

    // page 1 holds a Square, a Link, a Popup and a Widget that were in the file: only the Square is listed
    let path = write_tmp(
        "index-small.pdf",
        &build_pdf(&[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Count 3 /Kids [4 0 R 5 0 R 6 0 R] >>"),
            stream("<< >>", b"0 0 1 rg 100 100 200 100 re f\n".to_vec()),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 3 0 R >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 3 0 R /Annots [7 0 R 8 0 R 9 0 R 10 0 R] >>"),
            obj("42"),
            obj("<< /Type /Annot /Subtype /Square /Rect [300 300 400 380] /C [0 0.5 0] /Contents (Wall too thick) /F 4 /P 5 0 R >>"),
            obj("<< /Type /Annot /Subtype /Link /Rect [10 10 50 50] /Border [0 0 0] /P 5 0 R >>"),
            obj("<< /Type /Annot /Subtype /Popup /Rect [400 300 500 380] /Parent 7 0 R /P 5 0 R >>"),
            obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (f1) /Rect [10 100 90 120] /P 5 0 R >>"),
        ]),
    );
    assert_eq!(open(&engine, &path), 3);
    engine.send(Request::AnnotIndex { run: 5 });
    let Event::AnnotIndexPage { run: 5, page: 1, items } = recv(&engine) else { panic!("page 1 expected") };
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].id, AnnotId::Obj(7));
    assert_eq!(items[0].kind, AnnotKind::Square);
    assert_eq!(items[0].text, "Wall too thick");
    // page space (origin top left): the file's y 300..380 on a 792 high page is 412..492 here, give or take the border\n    let r = items[0].rect;\n    assert!((r[0] - 300.0).abs() < 1.0 && (r[1] - 412.0).abs() < 1.0 && (r[2] - 400.0).abs() < 1.0 && (r[3] - 492.0).abs() < 1.0, "rect {r:?}");
    // page 2's object is not a dictionary: it lists as empty, and every page was looked at
    assert_eq!(recv(&engine), Event::AnnotIndexDone { run: 5, pages: 3, failed: 0 });
    engine.shutdown();
}

/// `pages` pages with `per` Square annotations each (a markup-heavy file: the index has real work to do).
fn heavy_pdf(pages: usize, per: usize) -> std::path::PathBuf {
    let first_annot = 4 + pages;
    let mut v = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj(format!("<< /Type /Pages /Count {pages} /Kids [{}] >>", (0..pages).map(|i| format!("{} 0 R", 4 + i)).collect::<Vec<_>>().join(" "))),
        stream("<< >>", b"0 0 1 rg 100 100 200 100 re f\n".to_vec()),
    ];
    for p in 0..pages {
        let list: Vec<String> = (0..per).map(|k| format!("{} 0 R", first_annot + p * per + k)).collect();
        v.push(obj(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 3 0 R /Annots [{}] >>", list.join(" "))));
    }
    for p in 0..pages {
        for k in 0..per {
            let (x, y) = (10 + (k % 20) * 25, 10 + (k / 20) * 25);
            v.push(obj(format!(
                "<< /Type /Annot /Subtype /Square /Rect [{x} {y} {} {}] /C [1 0 0] /Contents (note {p}-{k}) /F 4 /P {} 0 R >>",
                x + 20,
                y + 20,
                4 + p
            )));
        }
    }
    write_tmp("index-heavy.pdf", &build_pdf(&v))
}

#[test]
fn a_run_with_real_work_stops_within_300_ms_of_a_cancel() {
    let _g = serial();
    let engine = Engine::start().expect("engine");
    assert_eq!(open(&engine, &heavy_pdf(300, 300)), 300);
    let t0 = Instant::now();
    engine.send(Request::AnnotIndex { run: 1 });
    let mut n = 0;
    loop {
        match recv(&engine) {
            Event::AnnotIndexPage { run: 1, items, .. } => n += items.len(),
            Event::AnnotIndexDone { run: 1, pages: 300, failed: 0 } => break,
            e => panic!("unexpected {e:?}"),
        }
    }
    let full = t0.elapsed().as_secs_f64() * 1000.0;
    eprintln!("TL11 heavy full index: {n} annotations in {full:.0} ms");
    assert_eq!(n, 90_000);

    engine.send(Request::AnnotIndex { run: 2 });
    let mut got = 0;
    loop {
        match recv(&engine) {
            Event::AnnotIndexPage { run: 2, .. } => {
                got += 1;
                if got == 20 {
                    break;
                }
            }
            e => panic!("unexpected {e:?}"),
        }
    }
    let t = Instant::now();
    engine.cancel();
    let mut more = 0;
    loop {
        match recv(&engine) {
            Event::AnnotIndexPage { run: 2, .. } => more += 1,
            Event::Cancelled => break,
            e => panic!("unexpected {e:?}"),
        }
    }
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    eprintln!("TL11 heavy cancel answered after {ms:.1} ms ({more} more pages after the cancel was sent)");
    assert!(ms <= 300.0, "cancel took {ms:.1} ms");
    assert!(more < 280, "the run did not stop: {more} more pages");
    assert!(engine.events().recv_timeout(Duration::from_millis(300)).is_err(), "nothing follows the Cancelled");

    // a newer index stops an older one the same way: run 3 is stopped by run 4, which finishes
    engine.send(Request::AnnotIndex { run: 3 });
    loop {
        if let Event::AnnotIndexPage { run: 3, .. } = recv(&engine) {
            break;
        }
    }
    engine.send(Request::AnnotIndex { run: 4 });
    let mut pages4 = 0;
    let mut run3_after_4 = false;
    loop {
        match recv(&engine) {
            Event::AnnotIndexPage { run: 3, .. } => run3_after_4 |= pages4 > 0,
            Event::AnnotIndexPage { run: 4, .. } => pages4 += 1,
            Event::AnnotIndexDone { run: 4, pages: 300, failed: 0 } => break,
            Event::AnnotIndexDone { run: 3, .. } => panic!("the older run must not be Done"),
            e => panic!("unexpected {e:?}"),
        }
    }
    assert!(!run3_after_4);
    assert_eq!(pages4, 300);
    engine.shutdown();
}