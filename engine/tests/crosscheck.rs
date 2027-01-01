//! TL.14 checks on the PC (numbers for PROGRESS). Runs on the 2,000-page set (corpus/set.pdf: FAILS if
//! missing) and on synthetic sheets built in code.

mod common;

use std::time::{Duration, Instant};

use common::{need_corpus, serial};
use greenline_engine::api::{AnnotData, AnnotKind, EditOp, EditStep, Event, Measure, Request};
use greenline_engine::worker::Engine;

fn recv(engine: &Engine) -> Event {
    loop {
        match engine.events().recv_timeout(Duration::from_secs(120)).expect("event") {
            Event::Progress { .. } => continue,
            e => return e,
        }
    }
}

fn rss_mb() -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) / 1024.0
}

/// What a scale change for "All sheets" asks of the engine when the page lists every sheet's markups
/// with `annots(page)` (TL.10 as built): one `Annots` per page of the 2,000-page set, 40 of them marked.
#[test]
fn all_sheets_reads_every_page_of_the_set() {
    let _g = serial();
    let set = need_corpus("set.pdf");
    let e = Engine::start().unwrap();
    e.send(Request::Open { path: set.to_string_lossy().into_owned(), journal: None, password: None });
    let pages = match recv(&e) {
        Event::Opened { pages, .. } => pages,
        other => panic!("{other:?}"),
    };
    for (i, page) in (0..pages).step_by(50).enumerate() {
        let mut d = AnnotData::new(AnnotKind::Line);
        d.points = vec![[100.0, 100.0], [300.0, 100.0]];
        d.width = 1.0;
        d.text = "7.056 m".into();
        d.measure = Some(Measure { kind: "measure-length".into(), fmt: "{}".into(), size: 10.0, auto_label: true, group: String::new(), subject: "Length".into() });
        e.send(Request::Edit { seq: i as u64 + 1, step: EditStep { ops: vec![EditOp::Add { page, name: String::new(), data: d }] } });
        assert!(matches!(recv(&e), Event::Edited { .. }));
    }
    let rss0 = rss_mb();
    let lists0 = e.stats().lists_built;
    let t0 = Instant::now();
    let mut slowest = 0f64;
    let mut marked = 0;
    for page in 0..pages {
        let t = Instant::now();
        e.send(Request::Annots { page });
        match recv(&e) {
            Event::Annots { items, .. } => {
                if !items.is_empty() {
                    marked += 1;
                }
            }
            other => panic!("page {page}: {other:?}"),
        }
        slowest = slowest.max(t.elapsed().as_secs_f64() * 1000.0);
    }
    let total = t0.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "TL14 all-sheets: {pages} pages, {marked} marked, Annots total {total:.0} ms, slowest page {slowest:.1} ms, RSS {rss0:.0} -> {:.0} MB, lists built {}",
        rss_mb(),
        e.stats().lists_built - lists0
    );
    assert_eq!(marked, (pages + 49) / 50);
    assert_eq!(e.stats().lists_built, lists0, "no page content read");
}

const PT_M: f64 = 0.0254 / 72.0;

fn measured(kind: AnnotKind, mkind: &str, pts: Vec<[f32; 2]>, text: &str) -> AnnotData {
    let mut d = AnnotData::new(kind);
    d.points = pts;
    d.width = 1.0;
    d.color = [0.86, 0.15, 0.15];
    d.text = text.into();
    d.font_size = 10.0;
    d.arrow = kind == AnnotKind::Line;
    d.arrow_start = kind == AnnotKind::Line;
    d.measure = Some(Measure { kind: mkind.into(), fmt: "{}".into(), size: 10.0, auto_label: true, group: String::new(), subject: "Length".into() });
    d
}

/// The files the PC cross-check looks at (written to $GL_TL14_OUT, default <tmp>/tl14): a synthetic
/// two-sheet drawing (the second turned 90), marked as the phone marks it (a measured length on each
/// sheet, an area, a cloud), saved as a copy (the engine's incremental save), and the same file saved
/// INTO twice (saveback.rs, as the app does: the original's bytes stay, two tails in turn).
#[test]
fn phone_made_files_for_the_pc_cross_check() {
    use greenline_engine::saveback::{apply, base_fingerprint, check, FdFile};
    use std::os::fd::AsRawFd;
    let _g = serial();
    let out = std::env::var("GL_TL14_OUT").map(std::path::PathBuf::from).unwrap_or_else(|_| std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("tl14"));
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let content = b"0 0 0 RG 1 w 50 50 742 495 re S 100 300 m 400 300 l S\n".to_vec();
    let objs = vec![
        common::obj("<< /Type /Catalog /Pages 2 0 R >>"),
        common::obj("<< /Type /Pages /Count 2 /Kids [4 0 R 5 0 R] >>"),
        common::stream("<< >>", content),
        common::obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] /Contents 3 0 R >>"),
        common::obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] /Rotate 90 /Contents 3 0 R >>"),
    ];
    let original = out.join("tl14-original.pdf");
    std::fs::write(&original, common::build_pdf(&objs)).unwrap();

    let e = Engine::start().unwrap();
    e.send(Request::Open { path: original.to_string_lossy().into_owned(), journal: None, password: None });
    assert!(matches!(recv(&e), Event::Opened { pages: 2, .. }));
    let mut seq = 0;
    let mut step = |ops: Vec<EditOp>| {
        seq += 1;
        e.send(Request::Edit { seq, step: EditStep { ops } });
        match recv(&e) {
            Event::Edited { .. } => {}
            other => panic!("{other:?}"),
        }
    };
    // the file's scale, as the phone writes it (This sheet / All sheets = "*"), 1:100 at turn 0
    let k = PT_M * 100.0;
    step(vec![EditOp::SetScales { json: format!("{{\"*\":{{\"k\":{k},\"label\":\"1:100\",\"rot\":0}}}}") }]);
    // 100 pt across at 1:100 = 3.528 m; the area 200 x 100 pt = 24.89 m2, perimeter 21.167 m
    step(vec![EditOp::Add { page: 0, name: String::new(), data: measured(AnnotKind::Line, "measure-length", vec![[100.0, 200.0], [200.0, 200.0]], "3.528 m") }]);
    step(vec![EditOp::Add {
        page: 0,
        name: String::new(),
        data: measured(AnnotKind::Polygon, "measure-area", vec![[300.0, 300.0], [500.0, 300.0], [500.0, 400.0], [300.0, 400.0]], "24.89 m² · P 21.167 m"),
    }]);
    let mut cloud = AnnotData::new(AnnotKind::Square);
    cloud.rect = [550.0, 100.0, 750.0, 250.0];
    cloud.color = [0.86, 0.15, 0.15];
    cloud.width = 1.5;
    cloud.cloud = true;
    step(vec![EditOp::Add { page: 0, name: String::new(), data: cloud }]);
    // on the turned sheet (page space as shown): 100 pt up-down
    step(vec![EditOp::Add { page: 1, name: String::new(), data: measured(AnnotKind::Line, "measure-length", vec![[150.0, 100.0], [150.0, 200.0]], "3.528 m") }]);

    let copy = out.join("tl14-copy.pdf");
    e.send(Request::Save { path: copy.to_string_lossy().into_owned() });
    let saved = loop {
        match recv(&e) {
            Event::SaveProgress { .. } => continue,
            ev => break ev,
        }
    };
    assert!(matches!(saved, Event::Saved { incremental: true, .. }), "{saved:?}");
    e.send(Request::SaveDone { ok: true });

    // "Save into the original" twice, as the app does it (saveinto_core: check then apply)
    let into = out.join("tl14-into.pdf");
    std::fs::copy(&original, &into).unwrap();
    let read = std::fs::File::open(&into).unwrap();
    let base = std::fs::metadata(&into).unwrap().len();
    let base_fp = base_fingerprint(&FdFile { fd: read.as_raw_fd() }, base).unwrap();
    let base_sha = greenline_engine::sha256::sha256(&std::fs::read(&original).unwrap());
    let mut tail = 0u64;
    for round in 1..=2 {
        if round == 2 {
            let mut more = AnnotData::new(AnnotKind::Square);
            more.rect = [100.0, 450.0, 250.0, 520.0];
            more.color = [0.0, 0.4, 0.8];
            more.width = 1.0;
            step(vec![EditOp::Add { page: 0, name: String::new(), data: more }]);
        }
        let temp = out.join(format!("tl14-temp{round}.pdf"));
        let _ = std::fs::remove_file(&temp);
        e.send(Request::Save { path: temp.to_string_lossy().into_owned() });
        loop {
            match recv(&e) {
                Event::SaveProgress { .. } => continue,
                Event::Saved { incremental: true, .. } => break,
                other => panic!("{other:?}"),
            }
        }
        let write = std::fs::OpenOptions::new().read(true).write(true).open(&into).unwrap();
        let plan = check(read.as_raw_fd(), write.as_raw_fd(), base, base_fp, base + tail, &temp).expect("checks pass");
        apply(&mut FdFile { fd: write.as_raw_fd() }, &FdFile { fd: read.as_raw_fd() }, &plan, "recent-1", &out.join("into.marker"), &out.join("into.backup")).expect("applied");
        tail = plan.tail.len() as u64;
        e.send(Request::SaveDone { ok: true });
        let now = std::fs::read(&into).unwrap();
        let same_base = greenline_engine::sha256::sha256(&now[..base as usize]) == base_sha;
        let same_as_temp = greenline_engine::sha256::sha256(&now) == greenline_engine::sha256::sha256(&std::fs::read(&temp).unwrap());
        eprintln!("TL14 save into #{round}: base {base} B, file {} B, SHA-256 of the first base bytes unchanged: {same_base}, file SHA-256 = temp file's: {same_as_temp}", now.len());
        assert!(same_base && same_as_temp);
    }
    eprintln!("TL14 files in {}", out.display());
}