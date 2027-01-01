//! TL.2: baked and live drawing, the layer (PLAN-TOOLS 2.2, TL.2).
//!
//! Live annotations (made or changed in this session) are drawn only in the layer, a see-through RGBA
//! image (straight alpha) of the visible area; everything else (baked) stays in the page list and the
//! tiles. With nothing live the drawing is exactly what it was before TL.2 (golden hashes below were
//! taken from the build before the change, commit a99e4e7 + TL.1).

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{build_pdf, obj, serial, stream, write_tmp};
use greenline_engine::api::{AnnotData, AnnotId, AnnotKind, EditOp, EditStep, Event, Request};
use greenline_engine::edit::Editor;
use greenline_engine::worker::Engine;
use greenline_engine::{Doc, Rgba};

/// FNV-1a 64 over the RGBA bytes: a stable fingerprint for the golden images.
fn fnv(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &x in b {
        h ^= x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// One 612 x 792 page with a drawing and three annotations already in the file: a red Square (no
/// appearance stream: MuPDF makes one), a blue Line with an appearance stream, a green Square.
fn annotated_pdf(name: &str) -> PathBuf {
    let content = b"0 0 1 rg 100 100 300 150 re f 0 0 0 RG 2 w 50 700 m 550 700 l S\n".to_vec();
    let ap = b"0 0 1 RG 4 w 100 600 m 400 650 l S\n".to_vec();
    write_tmp(
        name,
        &build_pdf(&[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Count 1 /Kids [3 0 R] >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [5 0 R 6 0 R 8 0 R] >>"),
            stream("<< >>", content),
            obj("<< /Type /Annot /Subtype /Square /Rect [300 300 450 400] /C [1 0 0] /BS << /W 4 >> /F 4 /P 3 0 R >>"),
            obj("<< /Type /Annot /Subtype /Line /Rect [90 590 410 660] /L [100 600 400 650] /C [0 0 1] /BS << /W 4 >> /F 4 /P 3 0 R /AP << /N 7 0 R >> >>"),
            stream("<< /Type /XObject /Subtype /Form /BBox [90 590 410 660] >>", ap),
            obj("<< /Type /Annot /Subtype /Square /Rect [60 450 200 560] /C [0 0.6 0] /IC [0.8 1 0.8] /BS << /W 3 >> /F 4 /P 3 0 R >>"),
        ]),
    )
}

fn recv(engine: &Engine) -> Event {
    loop {
        match engine.events().recv_timeout(Duration::from_secs(60)).expect("event") {
            Event::Progress { .. } => continue,
            e => return e,
        }
    }
}

fn open_and_show(engine: &Engine, path: &PathBuf) -> Vec<u8> {
    engine.send(Request::Open { path: path.to_string_lossy().into_owned(), journal: None, password: None });
    assert!(matches!(recv(engine), Event::Opened { .. }));
    engine.send(Request::ShowPage { page: 0, fit_width: 1600 });
    loop {
        if let Event::Fit { rgba, .. } = recv(engine) {
            return rgba;
        }
    }
}

fn tile(engine: &Engine, id: u64, zoom: f32, x0: i32, y0: i32) -> Vec<u8> {
    engine.send(Request::Region { id, page: 0, zoom, x0, y0, w: 1024, h: 1024, gen: id });
    match recv(engine) {
        Event::Tile { rgba, .. } => rgba,
        e => panic!("tile expected, got {e:?}"),
    }
}

const GOLDEN_FIT: u64 = 0xa08e71319e92d34c;
const GOLDEN_TILE: u64 = 0x3208d3d973ff5aa5;

fn red(rgba: &[u8]) -> usize {
    rgba.chunks_exact(4).filter(|p| p[0] > 200 && p[1] < 60 && p[2] < 60).count()
}

#[test]
fn nothing_live_draws_exactly_as_before() {
    let _g = serial();
    let engine = Engine::start().expect("engine");
    let fit = open_and_show(&engine, &annotated_pdf("layer-golden.pdf"));
    let t = tile(&engine, 1, 2.0, 200, 600);
    let (hf, ht) = (fnv(&fit), fnv(&t));
    eprintln!("TL2 golden: fit {hf:#x} tile {ht:#x}");
    assert!(red(&fit) > 1000, "the file's red square is in the fit image");
    assert_eq!(hf, GOLDEN_FIT, "fit image differs from the pre-TL.2 build");
    assert_eq!(ht, GOLDEN_TILE, "tile differs from the pre-TL.2 build");
    // nothing is live: a layer request is answered without drawing
    engine.send(Request::Layer { id: 9, page: 0, zoom: 1.0, x0: 0, y0: 0, w: 612, h: 792, gen: 1, rev: 0 });
    assert_eq!(recv(&engine), Event::LayerSkipped { id: 9, gen: 1 });
    engine.shutdown();
}

fn square(rect: [f32; 4], c: [f32; 3], opacity: f32) -> EditStep {
    let mut d = AnnotData::new(AnnotKind::Square);
    d.rect = rect;
    d.color = c;
    d.fill = Some(c);
    d.width = 2.0;
    d.opacity = opacity;
    EditStep { ops: vec![EditOp::Add { page: 0, name: String::new(), data: d }] }
}

fn count(rgba: &[u8], f: impl Fn(&[u8]) -> bool) -> usize {
    rgba.chunks_exact(4).filter(|p| f(p)).count()
}

fn magenta(p: &[u8]) -> bool {
    p[0] > 200 && p[1] < 60 && p[2] > 200
}

/// `layer` (straight alpha) over the opaque `base`.
fn over(base: &Rgba, layer: &Rgba) -> Rgba {
    let mut out = base.clone();
    for (o, l) in out.data.chunks_exact_mut(4).zip(layer.data.chunks_exact(4)) {
        let a = l[3] as f32 / 255.0;
        for c in 0..3 {
            o[c] = (l[c] as f32 * a + o[c] as f32 * (1.0 - a)).round() as u8;
        }
    }
    out
}

#[test]
fn a_new_markup_is_in_the_layer_not_in_the_tiles() {
    let _g = serial();
    let doc = Doc::open(annotated_pdf("layer-new.pdf")).expect("open");
    let mut ed = Editor::new(&doc).expect("editor");
    let region = |d: &Doc| d.build_display_list(0).unwrap().list.render_region_cookie(2.0, 0, 0, 1224, 1584, None).unwrap().image;
    let before = region(&doc);
    ed.apply(&doc, square([400.0, 100.0, 560.0, 250.0], [1.0, 0.0, 1.0], 1.0)).expect("add");

    // A list read after the edit (a tile) leaves the new markup out: byte-identical to before.
    let after = region(&doc);
    assert!(after.data == before.data, "the new markup must not be in any tile");
    assert_eq!(count(&after.data, magenta), 0);

    let layer = doc.render_layer(0, 2.0, 0, 0, 1224, 1584, None).unwrap().expect("a layer");
    assert_eq!((layer.image.width, layer.image.height), (1224, 1584));
    assert!(count(&layer.image.data, |p| magenta(p) && p[3] == 255) > 50_000, "the markup is in the layer, opaque");
    assert_eq!(layer.image.data[3], 0, "transparent where nothing is drawn");
    assert_eq!(count(&layer.image.data, |p| p[3] > 0 && !magenta(p)), 0, "only the live markup is in the layer");

    // list + layer = a plain fz_run_page of the same document (saved, opened fresh: nothing live).
    let saved = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("layer-new-saved.pdf");
    std::fs::write(&saved, b"").unwrap();
    doc.save_incremental(&saved).expect("save");
    let fresh = Doc::open(&saved).expect("fresh");
    let reference = region(&fresh);
    let composite = over(&after, &layer.image);
    let (n, max) = common::diff(&composite, &reference, 8);
    eprintln!("TL2 composite vs plain run: {n} px differ by more than 8 (max {max})");
    assert!(n < 300, "list + layer must match the plain drawing: {n} pixels differ (max {max})");
}

#[test]
fn changing_a_markup_from_the_file_moves_it_from_the_tiles_to_the_layer() {
    let _g = serial();
    let engine = Engine::start().expect("engine");
    open_and_show(&engine, &annotated_pdf("layer-change.pdf"));
    assert_eq!(engine.stats().lists_built, 1);
    // the file's red square: PDF [300 300 450 400] -> page space x 300..450, y 392..492
    let t0 = tile(&engine, 1, 1.0, 280, 370);
    assert!(red(&t0) > 1000, "the red square is in the tile before the change");
    engine.send(Request::Annots { page: 0 });
    let Event::Annots { items, .. } = recv(&engine) else { panic!("Annots") };
    let sq = items.iter().find(|i| i.id == AnnotId::Obj(5)).expect("object 5").clone();
    let mut d = sq.data.clone();
    d.color = [1.0, 0.0, 1.0];
    engine.send(Request::Edit { seq: 1, step: EditStep { ops: vec![EditOp::Change { page: 0, id: sq.id, data: d }] } });
    assert_eq!(recv(&engine), Event::Edited { seq: 1, page: 0, rev: 1, relist: true });

    let t1 = tile(&engine, 2, 1.0, 280, 370);
    assert_eq!(engine.stats().lists_built, 2, "the page is read once more");
    assert_eq!(red(&t1) + count(&t1, magenta), 0, "the changed square left the tiles");
    engine.send(Request::Layer { id: 3, page: 0, zoom: 1.0, x0: 280, y0: 370, w: 1024, h: 1024, gen: 1, rev: 1 });
    let Event::Layer { rgba, rev: 1, .. } = recv(&engine) else { panic!("Layer") };
    assert!(count(&rgba, |p| magenta(p) && p[3] == 255) > 1000, "the changed square is in the layer");
    // a second change of the same markup reads nothing again
    let t2 = tile(&engine, 4, 1.0, 280, 370);
    assert!(t2 == t1);
    assert_eq!(engine.stats().lists_built, 2);
    engine.shutdown();
}

#[test]
fn a_half_see_through_markup_has_half_alpha_and_its_own_colour() {
    let _g = serial();
    let doc = Doc::open(annotated_pdf("layer-alpha.pdf")).expect("open");
    let mut ed = Editor::new(&doc).expect("editor");
    ed.apply(&doc, square([400.0, 100.0, 560.0, 250.0], [1.0, 0.0, 0.0], 0.5)).expect("add");
    let l = doc.render_layer(0, 1.0, 0, 0, 612, 792, None).unwrap().expect("layer").image;
    let i = ((175 * l.width + 480) * 4) as usize;
    let p = &l.data[i..i + 4];
    // Plan: 127 or 128. MuPDF's draw device gives 126 for /ca 0.5 (its 8-bit alpha arithmetic), so the
    // test takes 126..=128; a premultiplied or doubly applied opacity would be far off (R 127, or A 64).
    assert!((126..=128).contains(&p[3]), "alpha {} (want about 127.5)", p[3]);
    assert!(p[0] >= 252 && p[1] <= 3 && p[2] <= 3, "straight colour {:?} (want 255, 0, 0)", &p[..3]);
}

#[test]
fn edits_and_layers_go_before_queued_tiles() {
    let _g = serial();
    let path = common::need_corpus("lines.pdf");
    let engine = Engine::start().expect("engine");
    engine.send(Request::Open { path: path.to_string_lossy().into_owned(), journal: None, password: None });
    assert!(matches!(recv(&engine), Event::Opened { .. }));
    // A page read in flight, four tiles queued behind it, then an edit.
    engine.send(Request::ShowPage { page: 0, fit_width: 1600 });
    for i in 0..4 {
        engine.send(Request::Tile { id: 10 + i, page: 0, zoom: 4.0, x0: 1024 * i as i32, y0: 0, gen: 1 });
    }
    engine.send(Request::Edit { seq: 1, step: square([100.0, 100.0, 300.0, 300.0], [1.0, 0.0, 0.0], 1.0) });
    let mut order = Vec::new();
    while order.len() < 7 {
        match recv(&engine) {
            Event::LowRes { .. } => order.push("lowres"),
            Event::Fit { .. } => order.push("fit"),
            Event::Edited { .. } => order.push("edited"),
            Event::Tile { .. } => order.push("tile"),
            e => panic!("unexpected {e:?}"),
        }
    }
    assert_eq!(order, ["lowres", "fit", "edited", "tile", "tile", "tile", "tile"], "the read finishes first, then the edit, then the tiles");
    engine.shutdown();
}

#[test]
fn a_hundred_markups_in_a_full_size_layer() {
    let _g = serial();
    let doc = Doc::open(common::need_corpus("lines.pdf")).expect("open");
    let mut ed = Editor::new(&doc).expect("editor");
    for i in 0..100 {
        let (x, y) = (50.0 + (i % 10) as f32 * 220.0, 50.0 + (i / 10) as f32 * 220.0);
        let mut d = AnnotData::new([AnnotKind::Square, AnnotKind::Line, AnnotKind::Ink, AnnotKind::Polygon][i % 4]);
        d.color = [1.0, 0.0, 0.0];
        d.width = 3.0;
        d.rect = [x, y, x + 150.0, y + 100.0];
        d.points = vec![[x, y], [x + 150.0, y + 100.0], [x, y + 100.0]];
        if d.kind == AnnotKind::Line {
            d.points.truncate(2);
        }
        d.ink = vec![(0..50).map(|k| [x + k as f32 * 3.0, y + (k as f32 * 0.3).sin() * 40.0 + 50.0]).collect()];
        ed.apply(&doc, EditStep { ops: vec![EditOp::Add { page: 0, name: String::new(), data: d }] }).unwrap();
    }
    let t = Instant::now();
    let l = doc.render_layer(0, 1.8, 0, 0, 4096, 4096, None).unwrap().expect("layer");
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    eprintln!("TL2 100 markups, 4096 x 4096 layer: {ms:.0} ms (render {:.0}, convert {:.0})", l.timings.render_ms, l.timings.convert_ms);
    assert!(count(&l.image.data, |p| p[3] == 255) > 100_000);
    // 150 ms is the mark for an optimised build (cargo test --release); a debug build gets 10 times that.
    let limit = if cfg!(debug_assertions) { 1500.0 } else { 150.0 };
    assert!(ms <= limit, "layer took {ms:.0} ms (limit {limit})");
}

/// TL2-1: a failed layer's `Error` carries the layer's own id (the app gives Tile, Region and Layer ids
/// from one counter and finds the waiter by it).
#[test]
fn a_failed_layer_answers_an_error_with_its_own_id() {
    use greenline_engine::api::ErrorCode;
    let _g = serial();
    let engine = Engine::start().expect("engine");
    // No document open.
    engine.send(Request::Layer { id: 41, page: 0, zoom: 1.0, x0: 0, y0: 0, w: 100, h: 100, gen: 1, rev: 0 });
    assert_eq!(recv(&engine), Event::Error { code: ErrorCode::NoDocument, tile: Some(41) });
    // A page that does not exist, with a markup live on page 0 (so the layer is not merely skipped).
    open_and_show(&engine, &annotated_pdf("layer-error-id.pdf"));
    engine.send(Request::Edit { seq: 1, step: square([400.0, 100.0, 560.0, 250.0], [1.0, 0.0, 1.0], 1.0) });
    assert!(matches!(recv(&engine), Event::Edited { .. }));
    engine.send(Request::Layer { id: 42, page: 99, zoom: 1.0, x0: 0, y0: 0, w: 100, h: 100, gen: 2, rev: 1 });
    assert_eq!(recv(&engine), Event::Error { code: ErrorCode::PageOutOfRange, tile: Some(42) });
    engine.send(Request::Layer { id: 43, page: -1, zoom: 1.0, x0: 0, y0: 0, w: 100, h: 100, gen: 3, rev: 1 });
    assert_eq!(recv(&engine), Event::Error { code: ErrorCode::PageOutOfRange, tile: Some(43) });
    // and a good one after them still answers with its own id
    engine.send(Request::Layer { id: 44, page: 0, zoom: 1.0, x0: 0, y0: 0, w: 612, h: 792, gen: 4, rev: 1 });
    assert!(matches!(recv(&engine), Event::Layer { id: 44, gen: 4, rev: 1, .. }));
    engine.shutdown();
}