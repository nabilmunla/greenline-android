//! TL.1: the edit model and the annotation commands (PLAN-TOOLS 2.1, TL.1).
//!
//! Engine level (`edit::Editor` on a `Doc`) for the data round trips, and through the worker for the
//! messages and the 500-edit run on the 1,000,000-line sheet (corpus/lines.pdf: FAILS if missing).

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{build_pdf, need_corpus, obj, serial, stream, write_tmp};
use greenline_engine::api::{AnnotData, AnnotId, AnnotItem, AnnotKind, EditOp, EditStep, ErrorCode, Event, Request};
use greenline_engine::edit::Editor;
use greenline_engine::worker::Engine;
use greenline_engine::{Doc, Error};

const TOL: f32 = 0.05;

/// Page 0: plain 612 x 792. Page 1: the same with /Rotate 90. Page 2: MediaBox 0 0 612 792 with an
/// offset CropBox [100 50 512 742]. Page 3: its page object is not a dictionary (the integer 42), so
/// MuPDF throws when an annotation is added there. Page 4: holds a Square annotation that is already in
/// the file.
fn pages_pdf(name: &str) -> PathBuf {
    let content = b"0 0 1 rg 100 100 200 100 re f\n".to_vec();
    write_tmp(
        name,
        &build_pdf(&[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Count 5 /Kids [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] >>"),
            stream("<< >>", content),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 3 0 R >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate 90 /Contents 3 0 R >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /CropBox [100 50 512 742] /Contents 3 0 R >>"),
            obj("42"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 3 0 R /Annots [9 0 R] >>"),
            obj("<< /Type /Annot /Subtype /Square /Rect [300 300 400 380] /C [0 0.5 0] /BS << /W 2 >> /F 4 /P 8 0 R >>"),
        ]),
    )
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() <= TOL
}

fn pts_close(a: &[[f32; 2]], b: &[[f32; 2]]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(p, q)| close(p[0], q[0]) && close(p[1], q[1]))
}

/// The fields a kind keeps, compared with a tolerance (computed rects are not compared).
fn same(kind: AnnotKind, got: &AnnotData, want: &AnnotData) -> Result<(), String> {
    let fail = |what: &str| Err(format!("{kind:?}: {what} differs: got {got:?}, want {want:?}"));
    if got.kind != want.kind {
        return fail("kind");
    }
    match kind {
        AnnotKind::Square | AnnotKind::FreeText | AnnotKind::Text => {
            if !(0..4).all(|i| close(got.rect[i], want.rect[i])) {
                return fail("rect");
            }
        }
        AnnotKind::Line | AnnotKind::Polygon | AnnotKind::PolyLine => {
            if !pts_close(&got.points, &want.points) {
                return fail("points");
            }
        }
        AnnotKind::Ink => {
            if got.ink.len() != want.ink.len() || !got.ink.iter().zip(&want.ink).all(|(a, b)| pts_close(a, b)) {
                return fail("ink");
            }
        }
        AnnotKind::Other => {}
    }
    if !(0..3).all(|i| close(got.color[i], want.color[i])) {
        return fail("color");
    }
    if matches!(kind, AnnotKind::Line | AnnotKind::PolyLine) && got.arrow != want.arrow {
        return fail("arrow");
    }
    if matches!(kind, AnnotKind::Polygon | AnnotKind::Square) && got.cloud != want.cloud {
        return fail("cloud");
    }
    if !matches!(kind, AnnotKind::Text | AnnotKind::FreeText) && !close(got.width, want.width) {
        return fail("width");
    }
    if kind == AnnotKind::FreeText && !close(got.font_size, want.font_size) {
        return fail("font size");
    }
    if !close(got.opacity, want.opacity) {
        return fail("opacity");
    }
    if got.text != want.text {
        return fail("text");
    }
    Ok(())
}

fn sample(kind: AnnotKind, dx: f32) -> AnnotData {
    let mut d = AnnotData::new(kind);
    d.color = [1.0, 0.0, 0.0];
    d.width = 3.0;
    match kind {
        AnnotKind::Ink => d.ink = vec![vec![[100.0 + dx, 100.0], [150.0 + dx, 140.0], [200.0 + dx, 120.0]], vec![[110.0 + dx, 300.0], [160.0 + dx, 320.0]]],
        AnnotKind::Line => {
            d.points = vec![[100.0 + dx, 400.0], [300.0 + dx, 450.0]];
            d.arrow = true;
        }
        AnnotKind::Square => {
            d.rect = [120.0 + dx, 200.0, 260.0 + dx, 330.0];
            d.fill = Some([1.0, 1.0, 0.0]);
        }
        AnnotKind::Polygon => {
            d.points = vec![[300.0 + dx, 100.0], [450.0 + dx, 120.0], [420.0 + dx, 260.0], [310.0 + dx, 230.0]];
            d.cloud = true;
        }
        AnnotKind::PolyLine => d.points = vec![[50.0 + dx, 600.0], [150.0 + dx, 650.0], [250.0 + dx, 610.0]],
        AnnotKind::FreeText => {
            d.rect = [300.0 + dx, 500.0, 520.0 + dx, 560.0];
            d.text = "Check this joint".into();
            d.font_size = 14.0;
            d.color = [0.0, 0.0, 1.0];
        }
        AnnotKind::Text => {
            d.rect = [500.0 + dx, 700.0, 520.0 + dx, 720.0];
            d.text = "Snag 12: crack".into();
            d.color = [1.0, 0.8, 0.0];
        }
        AnnotKind::Other => {}
    }
    d
}

fn add(page: i32, data: AnnotData) -> EditStep {
    EditStep { ops: vec![EditOp::Add { page, name: String::new(), data }] }
}

fn only(items: &[AnnotItem]) -> &AnnotItem {
    assert_eq!(items.len(), 1, "one annotation expected, got {items:?}");
    &items[0]
}

const KINDS: [AnnotKind; 7] =
    [AnnotKind::Ink, AnnotKind::Line, AnnotKind::Square, AnnotKind::Polygon, AnnotKind::PolyLine, AnnotKind::FreeText, AnnotKind::Text];

#[test]
fn every_kind_adds_changes_deletes_undoes_and_redoes() {
    let _g = serial();
    for kind in KINDS {
        let doc = Doc::open(pages_pdf("edit-kinds.pdf")).expect("open");
        let mut ed = Editor::new(&doc).expect("editor");
        let a = sample(kind, 0.0);
        ed.apply(&doc, add(0, a.clone())).unwrap_or_else(|e| panic!("{kind:?} add: {e}"));
        let items = ed.annots(&doc, 0).unwrap();
        let it = only(&items).clone();
        same(kind, &it.data, &a).unwrap();
        let AnnotId::Name(name) = &it.id else { panic!("{kind:?}: a new annotation is addressed by name, got {:?}", it.id) };
        assert!(name.starts_with("gl-") && name.len() == 19 && name[3..].chars().all(|c| c.is_ascii_hexdigit()), "{kind:?}: name {name}");

        // change: moved, recoloured, thicker, see-through, other text
        let mut b = sample(kind, 25.0);
        b.color = [0.0, 0.6, 0.0];
        b.width = 5.0;
        b.opacity = 0.5;
        if matches!(kind, AnnotKind::FreeText | AnnotKind::Text) {
            b.text = "Changed".into();
        }
        ed.apply(&doc, EditStep { ops: vec![EditOp::Change { page: 0, id: it.id.clone(), data: b.clone() }] }).expect("change");
        same(kind, &only(&ed.annots(&doc, 0).unwrap()).data, &b).unwrap();

        ed.undo(&doc).expect("undo change");
        same(kind, &only(&ed.annots(&doc, 0).unwrap()).data, &a).unwrap();
        ed.redo(&doc).expect("redo change");
        same(kind, &only(&ed.annots(&doc, 0).unwrap()).data, &b).unwrap();

        ed.apply(&doc, EditStep { ops: vec![EditOp::Delete { page: 0, id: it.id.clone() }] }).expect("delete");
        assert!(ed.annots(&doc, 0).unwrap().is_empty(), "{kind:?}: deleted");
        ed.undo(&doc).expect("undo delete");
        let back = ed.annots(&doc, 0).unwrap();
        assert_eq!(only(&back).id, it.id, "{kind:?}: same id after undoing the delete");
        same(kind, &back[0].data, &b).unwrap();
        ed.redo(&doc).expect("redo delete");
        assert!(ed.annots(&doc, 0).unwrap().is_empty(), "{kind:?}: deleted again");
        // back to the very start
        ed.undo(&doc).unwrap();
        ed.undo(&doc).unwrap();
        ed.undo(&doc).unwrap();
        assert!(ed.annots(&doc, 0).unwrap().is_empty(), "{kind:?}: all undone");
        assert!(ed.undo(&doc).is_err(), "{kind:?}: nothing left to undo");
    }
}

/// Red pixels of `doc` page `page` at 1 px/pt inside the page-space box (x0, y0, x1, y1). New markups
/// are live, so they are drawn in the layer (TL.2), at the same pixel origin as the page's tiles.
fn red_in(doc: &Doc, page: i32, b: [f32; 4]) -> usize {
    let bounds = doc.page_bounds(page).unwrap();
    let (w, h) = (bounds.width().round() as u32, bounds.height().round() as u32);
    let img = doc.render_layer(page, 1.0, 0, 0, w, h, None).unwrap().expect("a layer").image;
    let mut n = 0;
    for y in b[1].max(0.0) as u32..(b[3] as u32).min(img.height) {
        for x in b[0].max(0.0) as u32..(b[2] as u32).min(img.width) {
            let p = &img.data[((y * img.width + x) * 4) as usize..][..4];
            if p[3] > 128 && p[0] > 200 && p[1] < 80 && p[2] < 80 {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn points_come_back_in_page_space_on_rotated_and_cropped_pages() {
    let _g = serial();
    for page in [0, 1, 2] {
        let doc = Doc::open(pages_pdf("edit-space.pdf")).expect("open");
        let mut ed = Editor::new(&doc).expect("editor");
        let b = doc.page_bounds(page).unwrap();
        for kind in [AnnotKind::Line, AnnotKind::Polygon, AnnotKind::Ink, AnnotKind::Square, AnnotKind::PolyLine] {
            let mut d = sample(kind, 0.0);
            d.fill = None;
            // keep everything inside the smallest page (the cropped one, 412 x 692)
            let fit = |p: [f32; 2]| [p[0] * 0.6 + 10.0, p[1] * 0.6 + 10.0];
            d.points = d.points.iter().map(|p| fit(*p)).collect();
            d.ink = d.ink.iter().map(|s| s.iter().map(|p| fit(*p)).collect()).collect();
            d.rect = [d.rect[0] * 0.6 + 10.0, d.rect[1] * 0.6 + 10.0, d.rect[2] * 0.6 + 10.0, d.rect[3] * 0.6 + 10.0];
            ed.apply(&doc, add(page, d.clone())).unwrap();
            let items = ed.annots(&doc, page).unwrap();
            let got = items.iter().find(|i| i.data.kind == kind).unwrap();
            same(kind, &got.data, &d).unwrap_or_else(|e| panic!("page {page} ({}x{}): {e}", b.width(), b.height()));
        }
        // The square is drawn where page space says it is (top-left origin, after rotation and crop).
        let sq = ed.annots(&doc, page).unwrap().into_iter().find(|i| i.data.kind == AnnotKind::Square).unwrap().data.rect;
        assert!(red_in(&doc, page, [sq[0] - 3.0, sq[1] - 3.0, sq[0] + 3.0, sq[3] + 3.0]) > 50, "page {page}: square border not where page space puts it");
    }
}

#[test]
fn an_annotation_already_in_the_file_is_changed_deleted_and_restored() {
    let _g = serial();
    let doc = Doc::open(pages_pdf("edit-infile.pdf")).expect("open");
    let mut ed = Editor::new(&doc).expect("editor");
    let items = ed.annots(&doc, 4).unwrap();
    let it = only(&items).clone();
    assert_eq!(it.id, AnnotId::Obj(9), "an annotation in the file is addressed by its object number");
    assert_eq!(it.data.kind, AnnotKind::Square);
    assert!(close(it.data.color[1], 0.5), "colour read from the file: {:?}", it.data.color);
    // page space: PDF rect [300 300 400 380] on a 792 pt high page -> y from 412 to 492; MuPDF reports a
    // Square's rect inside its border (half the 2 pt width on each side): 301, 413, 399, 491.
    assert!(
        close(it.data.rect[0], 301.0) && close(it.data.rect[1], 413.0) && close(it.data.rect[2], 399.0) && close(it.data.rect[3], 491.0),
        "rect {:?}",
        it.data.rect
    );

    let mut red = it.data.clone();
    red.color = [1.0, 0.0, 0.0];
    ed.apply(&doc, EditStep { ops: vec![EditOp::Change { page: 4, id: it.id.clone(), data: red.clone() }] }).expect("change in-file");
    let now = ed.annots(&doc, 4).unwrap();
    assert_eq!(only(&now).id, AnnotId::Obj(9), "still the same object");
    assert!(close(now[0].data.color[0], 1.0));

    ed.apply(&doc, EditStep { ops: vec![EditOp::Delete { page: 4, id: it.id.clone() }] }).expect("delete in-file");
    assert!(ed.annots(&doc, 4).unwrap().is_empty());
    ed.undo(&doc).unwrap();
    let back = ed.annots(&doc, 4).unwrap();
    assert_eq!(only(&back).id, AnnotId::Obj(9), "the same object comes back");
    assert!(close(back[0].data.color[0], 1.0));
    ed.undo(&doc).unwrap();
    assert!(close(only(&ed.annots(&doc, 4).unwrap()).data.color[1], 0.5), "the file's colour is back");
}

#[test]
fn a_step_of_many_changes_undoes_as_one() {
    let _g = serial();
    let doc = Doc::open(pages_pdf("edit-many.pdf")).expect("open");
    let mut ed = Editor::new(&doc).expect("editor");
    ed.apply(&doc, add(0, sample(AnnotKind::Square, 0.0))).unwrap();
    let sq = only(&ed.annots(&doc, 0).unwrap()).clone();
    let mut moved = sq.data.clone();
    moved.rect = [10.0, 10.0, 60.0, 60.0];
    let mut ops: Vec<EditOp> = (0..5).map(|i| EditOp::Add { page: 0, name: String::new(), data: sample(AnnotKind::Line, i as f32 * 10.0) }).collect();
    ops.push(EditOp::Change { page: 0, id: sq.id.clone(), data: moved });
    ops.push(EditOp::Add { page: 1, name: String::new(), data: sample(AnnotKind::Ink, 0.0) });
    let out = ed.apply(&doc, EditStep { ops }).unwrap();
    assert_eq!(out.page, -1, "a step over two pages reports page -1");
    assert_eq!(ed.annots(&doc, 0).unwrap().len(), 6);
    assert_eq!(ed.annots(&doc, 1).unwrap().len(), 1);
    ed.undo(&doc).unwrap();
    let left = ed.annots(&doc, 0).unwrap();
    assert_eq!(only(&left).id, sq.id);
    same(AnnotKind::Square, &left[0].data, &sq.data).unwrap();
    assert!(ed.annots(&doc, 1).unwrap().is_empty());
}

#[test]
fn a_mupdf_throw_is_edit_failed_and_leaves_the_document_unchanged() {
    let _g = serial();
    let doc = Doc::open(pages_pdf("edit-throw.pdf")).expect("open");
    let mut ed = Editor::new(&doc).expect("editor");
    ed.apply(&doc, add(0, sample(AnnotKind::Line, 0.0))).unwrap();
    let rev = ed.rev();
    let before: Vec<AnnotItem> = ed.annots(&doc, 0).unwrap();
    // The first two ops are fine, the third makes MuPDF throw (page 3's /Annots is not an array).
    let step = EditStep {
        ops: vec![
            EditOp::Add { page: 0, name: String::new(), data: sample(AnnotKind::Square, 0.0) },
            EditOp::Change { page: 0, id: before[0].id.clone(), data: sample(AnnotKind::Line, 40.0) },
            EditOp::Add { page: 3, name: String::new(), data: sample(AnnotKind::Square, 0.0) },
        ],
    };
    match ed.apply(&doc, step) {
        Err(Error::Mupdf(_)) => {}
        other => panic!("expected a MuPDF error, got {other:?}"),
    }
    assert_eq!(ed.annots(&doc, 0).unwrap().len(), 1, "the first op was taken back");
    same(AnnotKind::Line, &ed.annots(&doc, 0).unwrap()[0].data, &before[0].data).unwrap();
    assert_eq!(ed.rev(), rev, "no revision for a failed step");
    // and the undo history is as it was: one undo removes the first line
    ed.undo(&doc).unwrap();
    assert!(ed.annots(&doc, 0).unwrap().is_empty());
}

#[test]
fn memory_caps_pen_points_and_undo_steps() {
    let _g = serial();
    let doc = Doc::open(pages_pdf("edit-caps.pdf")).expect("open");
    let mut ed = Editor::new(&doc).expect("editor");
    let mut big = AnnotData::new(AnnotKind::Ink);
    big.ink = vec![(0..5001).map(|i| [10.0 + (i % 500) as f32, 10.0 + (i / 500) as f32]).collect()];
    assert!(ed.apply(&doc, add(0, big.clone())).is_err(), "a pen annotation over 5,000 points is refused");
    big.ink[0].truncate(5000);
    ed.apply(&doc, add(0, big)).expect("5,000 points are fine");
    for i in 0..(greenline_engine::edit::UNDO_CAP + 10) {
        let mut d = sample(AnnotKind::Line, 0.0);
        d.points[0][1] = 10.0 + i as f32;
        ed.apply(&doc, add(1, d)).unwrap();
    }
    let mut undone = 0;
    while ed.undo(&doc).is_ok() {
        undone += 1;
    }
    assert_eq!(undone, greenline_engine::edit::UNDO_CAP, "undo keeps the last 200 steps");
    assert_eq!(ed.annots(&doc, 1).unwrap().len(), 10, "the 10 oldest steps can no longer be undone");
}

fn recv(engine: &Engine) -> Event {
    loop {
        match engine.events().recv_timeout(Duration::from_secs(60)).expect("event") {
            Event::Progress { .. } => continue,
            e => return e,
        }
    }
}

#[test]
fn messages_annots_edit_undo_redo() {
    let _g = serial();
    let engine = Engine::start().expect("engine");
    engine.send(Request::Open { path: pages_pdf("edit-msg.pdf").to_string_lossy().into_owned(), journal: None, password: None });
    assert!(matches!(recv(&engine), Event::Opened { pages: 5, .. }));
    engine.send(Request::Undo);
    assert_eq!(recv(&engine), Event::Error { code: ErrorCode::InvalidRequest, tile: None }, "nothing to undo");
    engine.send(Request::Edit { seq: 7, step: add(2, sample(AnnotKind::Line, 0.0)) });
    assert_eq!(recv(&engine), Event::Edited { seq: 7, page: 2, rev: 1, relist: false });
    engine.send(Request::Annots { page: 2 });
    let Event::Annots { page: 2, items } = recv(&engine) else { panic!("Annots expected") };
    same(AnnotKind::Line, &only(&items).data, &sample(AnnotKind::Line, 0.0)).unwrap();
    engine.send(Request::Undo);
    assert_eq!(recv(&engine), Event::Edited { seq: 0, page: 2, rev: 2, relist: false });
    engine.send(Request::Redo);
    assert_eq!(recv(&engine), Event::Edited { seq: 0, page: 2, rev: 3, relist: false });
    // an annotation of a kind the tools do not make cannot be changed
    engine.send(Request::Annots { page: 4 });
    let Event::Annots { items, .. } = recv(&engine) else { panic!() };
    let mut d = items[0].data.clone();
    d.kind = AnnotKind::Other;
    engine.send(Request::Edit { seq: 8, step: EditStep { ops: vec![EditOp::Change { page: 4, id: items[0].id.clone(), data: d }] } });
    assert_eq!(recv(&engine), Event::Error { code: ErrorCode::NotEditable, tile: None });
    engine.send(Request::Edit { seq: 9, step: add(3, sample(AnnotKind::Square, 0.0)) });
    assert_eq!(recv(&engine), Event::Error { code: ErrorCode::EditFailed, tile: None });
    engine.send(Request::Edit { seq: 10, step: add(9, sample(AnnotKind::Square, 0.0)) });
    assert_eq!(recv(&engine), Event::Error { code: ErrorCode::PageOutOfRange, tile: None });
    engine.shutdown();
}

#[test]
fn five_hundred_edits_on_the_million_line_sheet() {
    let _g = serial();
    let path = need_corpus("lines.pdf");
    let engine = Engine::start().expect("engine");
    engine.send(Request::Open { path: path.to_string_lossy().into_owned(), journal: None, password: None });
    assert!(matches!(recv(&engine), Event::Opened { .. }));
    engine.send(Request::ShowPage { page: 0, fit_width: 1600 });
    loop {
        if let Event::Fit { .. } = recv(&engine) {
            break;
        }
    }
    let lists = engine.stats().lists_built;
    assert_eq!(lists, 1);
    let mut worst = 0.0f64;
    let mut ids: Vec<AnnotId> = Vec::new();
    for i in 0..500u64 {
        let x = 100.0 + (i % 50) as f32 * 60.0;
        let y = 100.0 + (i / 50) as f32 * 200.0;
        let mut d = AnnotData::new(AnnotKind::Line);
        d.points = vec![[x, y], [x + 40.0, y + 30.0]];
        d.color = [1.0, 0.0, 0.0];
        let step = if i % 5 == 4 && !ids.is_empty() {
            EditStep { ops: vec![EditOp::Change { page: 0, id: ids[ids.len() - 1].clone(), data: d }] }
        } else {
            add(0, d)
        };
        let t = Instant::now();
        engine.send(Request::Edit { seq: i + 1, step });
        match recv(&engine) {
            Event::Edited { seq, .. } => assert_eq!(seq, i + 1),
            e => panic!("edit {i}: {e:?}"),
        }
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        worst = worst.max(ms);
        if i % 5 == 3 {
            engine.send(Request::Annots { page: 0 });
            let Event::Annots { items, .. } = recv(&engine) else { panic!() };
            ids = items.into_iter().map(|i| i.id).collect();
        }
    }
    eprintln!("TL1 500 edits on lines.pdf: worst {worst:.1} ms");
    assert!(worst <= 100.0, "worst edit took {worst:.1} ms (limit 100)");
    assert_eq!(engine.stats().lists_built, lists, "an edit must not read the page again");
    engine.shutdown();
}
