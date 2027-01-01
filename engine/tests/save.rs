//! TL.0 proofs 2-5: saving markups (PLAN-TOOLS 3.2, 3.3, 3.6; AUDIT D3-D6).
//!
//! All incremental saves go through `greenline_engine::save_incremental` (MuPDF's snapshot save, D8).
//!
//! 2. A document read through a read-only fd (the original is mode 0444) takes a rectangle and saves
//!    incrementally to an empty file: the new file is the original, byte for byte, plus a tail.
//! 3. Three markups, three saves from the same open document, each to a new empty file, on a classic
//!    xref table (set.pdf) and on a code-built xref stream: every file is the original + one tail that
//!    starts at orig_len and chains to the original's xref, opens without repair, and holds 1, 2, 3
//!    markups; the document still draws after each save (the base length 3.6 relies on).
//! 4. A file MuPDF had to repair cannot be saved incrementally; a full save opens clean. Peak memory and
//!    time are printed.
//! 5. Numbers only (ignored; run by hand): big.pdf, and with GL_REAL_DIR corpus #0 (f00) and #1 (f01).
//!
//! Uses corpus/set.pdf (synthetic, 2,000 pages, git-ignored): the tests FAIL when it is missing.
//!
//! History: with a plain incremental save (`save_with_options`, incremental) test 3 FAILS: the second
//! file's /Prev is the first file's xref offset, so it opens only by repair (OPEN-QUESTIONS TL0-1).

mod common;

use std::fs::{File, Permissions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use common::{need_corpus, serial};
use greenline_engine::{mem, open_fd_document};
use mupdf::pdf::{PdfAnnotationType, PdfDocument, PdfWriteOptions};
use mupdf::color::AnnotationColor;
use mupdf::{Colorspace, Matrix, Rect};

fn tmp(name: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// A copy of `src` with file mode 0444 (nobody may write it).
fn read_only_copy(src: &Path, name: &str) -> PathBuf {
    let p = tmp(name);
    let _ = std::fs::remove_file(&p);
    std::fs::copy(src, &p).expect("copy");
    std::fs::set_permissions(&p, Permissions::from_mode(0o444)).expect("chmod 0444");
    p
}

/// A new empty file (an incremental save appends to what is there, so the target must be empty).
fn empty_file(name: &str) -> PathBuf {
    let p = tmp(name);
    let _ = std::fs::remove_file(&p);
    std::fs::write(&p, b"").expect("create empty");
    p
}

/// Open `path` read-only and hand its fd to the engine's pread stream, as the app does with an SAF fd.
fn open_ro(path: &Path) -> (File, PdfDocument) {
    let f = File::open(path).expect("open read-only");
    let doc = open_fd_document(f.as_raw_fd()).expect("engine fd open");
    let pdf = PdfDocument::try_from(doc).expect("a PDF");
    (f, pdf)
}

fn add_square(pdf: &PdfDocument, page: i32, r: Rect, name: &str) {
    let mut p = pdf.load_pdf_page(page).expect("page");
    let mut a = p.create_annotation(PdfAnnotationType::Square).expect("create");
    a.set_rect(r).expect("rect");
    a.set_color(AnnotationColor::Rgb { red: 1.0, green: 0.0, blue: 0.0 }).expect("colour");
    a.set_border_width(6.0).expect("width");
    a.object().dict_put("NM", pdf.new_string(name).expect("string")).expect("NM");
    a.update().expect("update");
}

/// The incremental save every test here uses: the engine's (MuPDF's snapshot save, D8). A plain
/// `save_with_options` with incremental set fails test 3 (the second file opens only by repair).
fn save_incremental(pdf: &PdfDocument, out: &Path) {
    greenline_engine::save_incremental(pdf, out).expect("save");
}

/// Names (/NM) of the annotations on `page` of a freshly opened file.
fn names_on(path: &Path, page: i32) -> Vec<String> {
    let pdf = PdfDocument::open(path.to_str().unwrap()).expect("fresh open");
    let p = pdf.load_pdf_page(page).expect("page");
    p.annotations()
        .map(|a| a.object().get_dict("NM").ok().flatten().and_then(|o| o.as_string().ok()).unwrap_or_default())
        .collect()
}

/// True if a fresh open of `path` did not need MuPDF's repair (a repaired file cannot be saved incrementally).
fn opens_clean(path: &Path) -> bool {
    PdfDocument::open(path.to_str().unwrap()).expect("fresh open").can_be_saved_incrementally()
}

fn page_count(path: &Path) -> i32 {
    PdfDocument::open(path.to_str().unwrap()).expect("fresh open").page_count().expect("count")
}

/// The number after the last `startxref` in `bytes`.
fn last_startxref(bytes: &[u8]) -> usize {
    let key = b"startxref";
    let at = bytes.windows(key.len()).rposition(|w| w == key).expect("startxref");
    let rest = std::str::from_utf8(&bytes[at + key.len()..]).unwrap_or("");
    rest.split_whitespace().next().and_then(|n| n.parse().ok()).expect("startxref number")
}

/// All `/Prev N` values in `bytes` (the tail's trailers or xref stream dictionaries).
fn prevs(bytes: &[u8]) -> Vec<usize> {
    let key = b"/Prev";
    let mut out = Vec::new();
    for (i, w) in bytes.windows(key.len()).enumerate() {
        if w == key {
            let rest = &bytes[i + key.len()..(i + key.len() + 24).min(bytes.len())];
            let s: String = rest.iter().map(|&b| b as char).collect();
            if let Some(n) = s.split(|c: char| !c.is_ascii_digit()).find(|t| !t.is_empty()).and_then(|t| t.parse().ok()) {
                out.push(n);
            }
        }
    }
    out
}

/// Red pixels in page `page` drawn from `pdf` at 0.5 px/pt (proves the document still draws, markups included).
fn red_pixels(pdf: &PdfDocument, page: i32) -> usize {
    let p = pdf.load_page(page).expect("page");
    let pm = p.to_pixmap(&Matrix::new_scale(0.5, 0.5), &Colorspace::device_rgb(), false, true).expect("draw");
    let n = pm.n() as usize;
    pm.samples().chunks_exact(n).filter(|c| c[0] > 200 && c[1] < 60 && c[2] < 60).count()
}

/// Checks of one incremental save against the original bytes: starts with them, tail starts at their end
/// (its xref section points back to the original's own xref), returns the tail length.
fn check_tail(orig: &[u8], saved: &[u8], what: &str) -> usize {
    assert!(saved.len() > orig.len(), "{what}: saved file not longer than the original");
    assert!(saved[..orig.len()] == orig[..], "{what}: the first orig_len bytes differ from the original");
    let orig_xref = last_startxref(orig);
    let new_xref = last_startxref(saved);
    assert!(new_xref >= orig.len(), "{what}: new xref at {new_xref} is inside the original ({})", orig.len());
    let tail_prevs = prevs(&saved[orig.len()..]);
    assert_eq!(tail_prevs, vec![orig_xref], "{what}: the tail must chain to the original's xref only");
    saved.len() - orig.len()
}

#[test]
fn incremental_save_from_a_read_only_fd() {
    let _g = serial();
    let src = need_corpus("set.pdf");
    let orig_path = read_only_copy(&src, "save2-orig.pdf");
    let orig = std::fs::read(&orig_path).unwrap();
    let (_f, pdf) = open_ro(&orig_path);
    assert!(pdf.can_be_saved_incrementally(), "set.pdf must be saveable incrementally");
    add_square(&pdf, 2, Rect { x0: 200.0, y0: 200.0, x1: 900.0, y1: 700.0 }, "gl-00000000000000a1");

    let out = empty_file("save2-out.pdf");
    let t = Instant::now();
    save_incremental(&pdf, &out);
    let save_ms = t.elapsed().as_secs_f64() * 1000.0;
    let saved = std::fs::read(&out).unwrap();
    let tail = check_tail(&orig, &saved, "save 1");

    assert_eq!(page_count(&out), 2000, "page count after save");
    assert_eq!(names_on(&out, 2), vec!["gl-00000000000000a1".to_string()], "page 3 annotations");
    assert!(names_on(&out, 1).is_empty() && names_on(&out, 3).is_empty(), "no annotation elsewhere");
    assert!(std::fs::read(&orig_path).unwrap() == orig, "the original changed");
    eprintln!("TL0.2 set.pdf orig {} B, tail {tail} B, save {save_ms:.0} ms", orig.len());
}

/// Test 3: three markups, each followed by a save from the SAME open document to a new empty file. Every
/// file must be the original + one tail that starts at orig_len and chains to the original's own xref,
/// open without repair, and hold 1, 2, 3 markups; the open document must still draw after each save.
fn three_saves(orig_path: &Path, label: &str, pages: i32, rects: [Rect; 3]) {
    let orig = std::fs::read(orig_path).unwrap();
    let (_f, pdf) = open_ro(orig_path);
    assert!(pdf.can_be_saved_incrementally(), "{label}: must be saveable incrementally");
    let mut red = red_pixels(&pdf, 2);
    let mut names: Vec<String> = Vec::new();
    for (i, r) in rects.iter().enumerate() {
        let name = format!("gl-{label:0>14}{i:02}");
        add_square(&pdf, 2, *r, &name);
        names.push(name);
        let out = empty_file(&format!("save3-{label}-{i}.pdf"));
        save_incremental(&pdf, &out);
        let now = red_pixels(&pdf, 2);
        assert!(now > red + 50, "{label} save {i}: the open document must still draw its markups ({red} -> {now})");
        red = now;

        let saved = std::fs::read(&out).unwrap();
        let what = format!("{label} save {i}");
        assert!(
            opens_clean(&out),
            "{what}: a fresh open needs repair (startxref {}, tail /Prev {:?}, original's xref at {})",
            last_startxref(&saved),
            prevs(saved.get(orig.len()..).unwrap_or(&[])),
            last_startxref(&orig)
        );
        let tail = check_tail(&orig, &saved, &what);
        let mut got = names_on(&out, 2);
        got.sort();
        assert_eq!(got, names, "{what}: markups on page 3");
        assert_eq!(page_count(&out), pages, "{what}: page count");
        eprintln!("TL0.3 {what}: tail {tail} B from orig_len {}", orig.len());
    }
    assert!(std::fs::read(orig_path).unwrap() == orig, "{label}: the original changed");
}

#[test]
fn three_saves_from_one_document_classic_xref_table() {
    let _g = serial();
    let orig = read_only_copy(&need_corpus("set.pdf"), "save3-set-orig.pdf");
    three_saves(
        &orig,
        "set",
        2000,
        [
            Rect { x0: 200.0, y0: 200.0, x1: 900.0, y1: 700.0 },
            Rect { x0: 1200.0, y0: 900.0, x1: 1800.0, y1: 1400.0 },
            Rect { x0: 300.0, y0: 1000.0, x1: 1000.0, y1: 1500.0 },
        ],
    );
}

#[test]
fn three_saves_from_one_document_xref_stream() {
    let _g = serial();
    let bytes = common::build_pdf_xref_stream(&common::simple_pages(4));
    let built = common::write_tmp("save3-xrefstm-src.pdf", &bytes);
    let orig = read_only_copy(&built, "save3-xrefstm-orig.pdf");
    // The file really uses a cross-reference stream and opens without repair.
    assert!(opens_clean(&orig), "the built xref-stream file must open without repair");
    three_saves(
        &orig,
        "xrefstm",
        4,
        [
            Rect { x0: 40.0, y0: 40.0, x1: 200.0, y1: 200.0 },
            Rect { x0: 300.0, y0: 300.0, x1: 500.0, y1: 450.0 },
            Rect { x0: 100.0, y0: 500.0, x1: 400.0, y1: 700.0 },
        ],
    );
}

/// set.pdf with its `startxref` number damaged, so MuPDF has to rebuild the xref by scanning the file.
fn broken_copy(src: &Path, name: &str) -> PathBuf {
    let mut b = std::fs::read(src).unwrap();
    let key = b"startxref";
    let at = b.windows(key.len()).rposition(|w| w == key).unwrap() + key.len();
    // "\n69291xxx\n" -> "\n1      \n": points into the header, not at an xref.
    let mut i = at;
    while !b[i].is_ascii_digit() {
        i += 1;
    }
    let mut first = true;
    while b[i].is_ascii_digit() {
        b[i] = if first { b'1' } else { b' ' };
        first = false;
        i += 1;
    }
    let p = tmp(name);
    let _ = std::fs::remove_file(&p);
    std::fs::write(&p, b).unwrap();
    p
}

#[test]
fn repaired_file_is_saved_in_full_and_opens_clean() {
    let _g = serial();
    let src = need_corpus("set.pdf");
    let broken = broken_copy(&src, "save4-broken.pdf");
    let (_f, pdf) = open_ro(&broken);
    assert_eq!(pdf.page_count().unwrap(), 2000, "the repaired file has all its pages");
    assert!(!pdf.can_be_saved_incrementally(), "a repaired file must not be saved incrementally (D6)");
    add_square(&pdf, 2, Rect { x0: 200.0, y0: 200.0, x1: 900.0, y1: 700.0 }, "gl-00000000000000c1");

    let out = empty_file("save4-full.pdf");
    let rss0 = mem::rss_mb();
    mem::reset_peak();
    let t = Instant::now();
    pdf.save_with_options(out.to_str().unwrap(), PdfWriteOptions::default()).expect("full save");
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    let peak = mem::peak_mb();

    let fresh = PdfDocument::open(out.to_str().unwrap()).expect("fresh open");
    assert!(fresh.can_be_saved_incrementally(), "the fully saved file must open without repair");
    assert_eq!(fresh.page_count().unwrap(), 2000);
    assert_eq!(names_on(&out, 2), vec!["gl-00000000000000c1".to_string()]);
    eprintln!(
        "TL0.4 full save of repaired set.pdf: {} B -> {} B in {ms:.0} ms, RSS before {rss0:.0} MB, peak {peak:.0} MB (rise {:.0} MB)",
        std::fs::metadata(&broken).unwrap().len(),
        std::fs::metadata(&out).unwrap().len(),
        peak - rss0
    );
}

/// Open, one rectangle on page 1, incremental save to an empty file: time and RSS rise. Prints and
/// returns the rise in MB.
fn save_numbers(label: &str, path: &Path) -> f64 {
    let ro = read_only_copy_or_self(path);
    let (_f, pdf) = open_ro(&ro);
    add_square(&pdf, 0, Rect { x0: 50.0, y0: 50.0, x1: 300.0, y1: 200.0 }, "gl-00000000000000d1");
    let out = empty_file(&format!("save5-{label}.pdf"));
    let rss0 = mem::rss_mb();
    mem::reset_peak();
    let t = Instant::now();
    save_incremental(&pdf, &out);
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    let rise = mem::peak_mb() - rss0;
    let len = std::fs::metadata(path).unwrap().len();
    let saved = std::fs::metadata(&out).unwrap().len();
    let objects = pdf.count_objects().unwrap_or(0);
    eprintln!(
        "TL0.5 {label}: {} MB, {objects} objects, save {ms:.0} ms, RSS before {rss0:.0} MB, rise {rise:.0} MB, tail {} B",
        len >> 20,
        saved - len
    );
    let _ = std::fs::remove_file(&out);
    // Pass mark (TL0-2): the rise during the save is at most 64 MB + 0.5 KB per object.
    let need = 64.0 + objects as f64 * 0.5 / 1024.0;
    assert!(rise <= need, "{label}: RSS rise during the save {rise:.0} MB is over 64 MB + 0.5 KB per object ({need:.0} MB)");
    rise
}

/// The real files are only read, never copied (they are large and private): the open is read-only anyway.
fn read_only_copy_or_self(path: &Path) -> PathBuf {
    path.to_path_buf()
}

#[test]
#[ignore = "numbers only (TL.0 test 5): big.pdf, 1.5 GB"]
fn save_numbers_big() {
    let _g = serial();
    save_numbers("big", &need_corpus("big.pdf"));
}

#[test]
#[ignore = "numbers only (TL.0 test 5): needs GL_REAL_DIR with f00.pdf and f01.pdf"]
fn save_numbers_real() {
    let _g = serial();
    let dir = std::env::var("GL_REAL_DIR").expect("GL_REAL_DIR must name the folder with f00.pdf and f01.pdf");
    save_numbers("f00", &Path::new(&dir).join("f00.pdf"));
    save_numbers("f01", &Path::new(&dir).join("f01.pdf"));
}

// ---------------------------------------------------------------------------------------------
// TL.4: the Save request (PLAN-TOOLS 2.3, 3.3 steps 2-3, TL0-2)

mod request {
    use super::*;
    use greenline_engine::api::{AnnotData, AnnotKind, EditOp, EditStep, ErrorCode, Event, Request};
    use greenline_engine::guard::{save_need_mb, GuardConfig};
    use greenline_engine::worker::Engine;
    use std::time::Duration;

    fn recv(e: &Engine) -> Event {
        loop {
            match e.events().recv_timeout(Duration::from_secs(120)).expect("event") {
                Event::Progress { .. } => continue,
                ev => return ev,
            }
        }
    }

    fn open(e: &Engine, path: &Path) {
        e.send(Request::Open { path: path.to_string_lossy().into_owned(), journal: None, password: None });
        assert!(matches!(recv(e), Event::Opened { .. }));
    }

    fn show(e: &Engine, page: i32) {
        e.send(Request::ShowPage { page, fit_width: 1600 });
        loop {
            match recv(e) {
                Event::Fit { .. } => return,
                Event::LowRes { .. } | Event::DirectMode { .. } | Event::MemoryReleased { .. } => {}
                ev => panic!("unexpected {ev:?}"),
            }
        }
    }

    fn square(page: i32, name: &str, x: f32) -> EditStep {
        let mut d = AnnotData::new(AnnotKind::Square);
        d.rect = [x, 100.0, x + 200.0, 300.0];
        d.color = [1.0, 0.0, 0.0];
        d.width = 4.0;
        EditStep { ops: vec![EditOp::Add { page, name: name.into(), data: d }] }
    }

    fn edit(e: &Engine, seq: u64, step: EditStep) {
        e.send(Request::Edit { seq, step });
        let ev = recv(e);
        assert!(matches!(ev, Event::Edited { .. }), "{ev:?}");
    }

    /// `SaveDone{ok}` (TL.4b: the app has finished, or given up on, the outside step), then a request
    /// that is answered, so the engine has handled it when this returns.
    pub(super) fn done(e: &Engine, ok: bool) {
        e.send(Request::SaveDone { ok });
        e.send(Request::Scales);
        assert!(matches!(recv(e), Event::Scales { .. }));
    }

    /// Send `Save{path}`; returns (the final event, the times of the SaveProgress events and of the end,
    /// counted from the send, the events seen before the end).
    fn save(e: &Engine, path: &Path) -> (Event, Vec<f64>, Vec<Event>) {
        let t = Instant::now();
        e.send(Request::Save { path: path.to_string_lossy().into_owned() });
        let mut ticks = Vec::new();
        let mut seen = Vec::new();
        loop {
            let ev = recv(e);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            match ev {
                Event::SaveProgress { .. } => ticks.push(ms),
                Event::Saved { .. } | Event::Error { .. } => {
                    ticks.push(ms);
                    return (ev, ticks, seen);
                }
                other => seen.push(other),
            }
        }
    }

    #[test]
    fn save_need_is_64_mb_plus_half_a_kb_per_object() {
        assert!((save_need_mb(38_540) - 82.82).abs() < 0.01, "#0: {}", save_need_mb(38_540));
        assert!((save_need_mb(1_410_722) - 752.83).abs() < 0.01, "#1: {}", save_need_mb(1_410_722));
        assert_eq!(save_need_mb(0), 64.0);
    }

    #[test]
    fn save_gives_saved_and_a_file_that_passes_the_checks() {
        let _g = serial();
        let orig_path = need_corpus("set.pdf");
        let orig = std::fs::read(&orig_path).unwrap();
        let e = Engine::start().unwrap();
        open(&e, &orig_path);
        edit(&e, 1, square(2, "gl-00000000000000e1", 200.0));
        edit(&e, 2, square(5, "gl-00000000000000e2", 600.0));
        let out = empty_file("save-req-1.pdf");
        let (end, _, _) = save(&e, &out);
        let len = std::fs::metadata(&out).unwrap().len();
        assert!(matches!(end, Event::Saved { bytes, incremental: true, .. } if bytes == len), "{end:?}");
        done(&e, true);
        // 3.3 step 3, checked here again from outside
        let saved = std::fs::read(&out).unwrap();
        check_tail(&orig, &saved, "Save");
        assert_eq!(page_count(&out), 2000);
        assert_eq!(names_on(&out, 2), vec!["gl-00000000000000e1".to_string()]);
        assert_eq!(names_on(&out, 5), vec!["gl-00000000000000e2".to_string()]);
        assert!(opens_clean(&out));
        // a second Save from the same document: the snapshot save, so it opens with no repair
        edit(&e, 3, square(2, "gl-00000000000000e3", 900.0));
        let out2 = empty_file("save-req-2.pdf");
        let (end, _, _) = save(&e, &out2);
        assert!(matches!(end, Event::Saved { incremental: true, .. }), "{end:?}");
        assert!(opens_clean(&out2), "a second save must open with no repair");
        assert_eq!(names_on(&out2, 2).len(), 2);
        check_tail(&orig, &std::fs::read(&out2).unwrap(), "Save 2");
    }

    #[test]
    fn a_save_into_a_missing_folder_fails_and_the_document_keeps_its_work() {
        let _g = serial();
        let pdf = common::pdf_with_pages("save-missing.pdf", &[(612, 792), (612, 792)]);
        let e = Engine::start().unwrap();
        open(&e, &pdf);
        edit(&e, 1, square(0, "gl-00000000000000f1", 100.0));
        let bad = tmp("no-such-folder").join("x.pdf");
        let _ = std::fs::remove_dir_all(tmp("no-such-folder"));
        let (end, _, _) = save(&e, &bad);
        assert_eq!(end, Event::Error { code: ErrorCode::SaveFailed, tile: None });
        assert!(!bad.exists() && !tmp("no-such-folder").exists(), "nothing is left behind");
        // still open, still draws
        show(&e, 0);
        // still dirty: the work is still there and a good save writes it
        let out = empty_file("save-missing-ok.pdf");
        let (end, _, _) = save(&e, &out);
        assert!(matches!(end, Event::Saved { .. }), "{end:?}");
        assert_eq!(names_on(&out, 0), vec!["gl-00000000000000f1".to_string()]);
    }

    /// RSS (MB) of this process after `f`, with the engine idle.
    fn rss_after(f: impl FnOnce()) -> f64 {
        f();
        std::thread::sleep(Duration::from_millis(100));
        mem::rss_mb()
    }

    #[test]
    fn near_the_soft_limit_the_list_goes_first_and_the_save_succeeds() {
        let _g = serial();
        let lines = need_corpus("lines.pdf");
        // Probe: RSS with the sheet's list, and without it.
        let (with, without, need) = {
            let e = Engine::start_with(GuardConfig { list_guard_mb: 0.0, soft_limit_mb: 0.0 }).unwrap();
            open(&e, &lines);
            let with = rss_after(|| show(&e, 0));
            let without = rss_after(|| {
                e.send(Request::DropList);
                assert!(matches!(recv(&e), Event::Dropped { had_list: true }));
            });
            let objects = PdfDocument::open(lines.to_str().unwrap()).unwrap().count_objects().unwrap();
            (with, without, save_need_mb(objects as u64))
        };
        // lines.pdf's list is about 9 MB on the host: enough margin either side of the midpoint below.
        assert!(with - without > 6.0, "the list must be big enough to matter: {with:.0} vs {without:.0} MB");
        // A soft limit above RSS with the list, but under RSS + save need: only room once the list goes.
        let soft = (with + without) / 2.0 + need;
        let e = Engine::start_with(GuardConfig { list_guard_mb: 0.0, soft_limit_mb: soft }).unwrap();
        open(&e, &lines);
        show(&e, 0);
        assert_eq!(e.stats().lists_built, 1);
        edit(&e, 1, square(0, "gl-00000000000000a9", 100.0));
        let out = empty_file("save-soft.pdf");
        let (end, _, seen) = save(&e, &out);
        assert!(matches!(end, Event::Saved { .. }), "{end:?}");
        assert!(
            seen.iter().any(|ev| matches!(ev, Event::MemoryReleased { reason: greenline_engine::api::MemReason::SoftLimit, had_list: true, .. })),
            "the list was released before the save: {seen:?} (with {with:.0}, without {without:.0}, need {need:.0}, soft {soft:.0})"
        );
        assert_eq!(names_on(&out, 0), vec!["gl-00000000000000a9".to_string()]);
    }

    #[test]
    fn with_no_room_even_after_the_release_the_save_does_not_start() {
        let _g = serial();
        let pdf = common::pdf_with_pages("save-toolarge.pdf", &[(612, 792)]);
        let e = Engine::start_with(GuardConfig { list_guard_mb: 0.0, soft_limit_mb: 1.0 }).unwrap();
        open(&e, &pdf);
        edit(&e, 1, square(0, "gl-00000000000000b9", 100.0));
        let out = tmp("save-toolarge-out.pdf");
        let _ = std::fs::remove_file(&out);
        let (end, _, _) = save(&e, &out);
        assert_eq!(end, Event::Error { code: ErrorCode::TooLarge, tile: None });
        assert!(!out.exists(), "no temp file");
        // still open with its work
        e.send(Request::Annots { page: 0 });
        let Event::Annots { items, .. } = recv(&e) else { panic!() };
        assert_eq!(items.len(), 1);
        e.send(Request::Undo);
        assert!(matches!(recv(&e), Event::Edited { .. }), "still has its undo history");
    }

    #[test]
    fn progress_comes_at_least_every_500_ms_on_big_pdf() {
        let _g = serial();
        let big = need_corpus("big.pdf");
        let e = Engine::start().unwrap();
        open(&e, &big);
        edit(&e, 1, square(0, "gl-00000000000000c9", 100.0));
        let out = empty_file("save-big.pdf");
        let (end, ticks, _) = save(&e, &out);
        assert!(matches!(end, Event::Saved { incremental: true, .. }), "{end:?}");
        let mut last = 0.0;
        let mut worst = 0.0f64;
        for t in &ticks {
            worst = worst.max(t - last);
            last = *t;
        }
        eprintln!("TL4 big.pdf save: {:.0} ms, {} progress events, longest gap {worst:.0} ms", last, ticks.len() - 1);
        assert!(worst <= 500.0, "a gap of {worst:.0} ms without progress");
        let _ = std::fs::remove_file(&out);
    }

    /// Numbers only (ignored): #1 through the engine: RSS before, peak, and kept after the save + trim.
    #[test]
    #[ignore = "numbers only (TL.4): needs GL_REAL_DIR with f01.pdf"]
    fn save_memory_on_real_1() {
        let _g = serial();
        let dir = std::env::var("GL_REAL_DIR").expect("GL_REAL_DIR");
        let f01 = Path::new(&dir).join("f01.pdf");
        let e = Engine::start_with(GuardConfig { list_guard_mb: 0.0, soft_limit_mb: 0.0 }).unwrap();
        open(&e, &f01);
        edit(&e, 1, square(0, "gl-00000000000000d9", 100.0));
        let before = rss_after(|| {});
        mem::reset_peak();
        let out = empty_file("save-real1.pdf");
        let (end, ticks, _) = save(&e, &out);
        let peak = mem::peak_mb();
        let after = rss_after(|| {});
        eprintln!(
            "TL4 #1 save: {end:?} in {:.0} ms; RSS before {before:.0} MB, peak {peak:.0} MB, after {after:.0} MB (kept {:.0} MB)",
            ticks.last().unwrap(),
            after - before
        );
        let _ = std::fs::remove_file(&out);
        assert!(matches!(end, Event::Saved { .. }));
        assert!(after - before <= 150.0, "kept {:.0} MB after the save (mark 150: back to the Engineer)", after - before);
    }

    /// Numbers only (ignored): the full write of a repaired file (set.pdf with its startxref damaged)
    /// through the engine: RSS kept after the save and trim (TL.4b: reported to the Engineer).
    #[test]
    #[ignore = "numbers only (TL.4b): full write of a repaired file"]
    fn save_memory_repaired_full_write() {
        let _g = serial();
        let broken = super::broken_copy(&need_corpus("set.pdf"), "save-repaired-mem.pdf");
        let e = Engine::start_with(GuardConfig { list_guard_mb: 0.0, soft_limit_mb: 0.0 }).unwrap();
        open(&e, &broken);
        edit(&e, 1, square(2, "gl-00000000000000d8", 100.0));
        let before = rss_after(|| {});
        mem::reset_peak();
        let out = empty_file("save-repaired-mem-out.pdf");
        let (end, ticks, _) = save(&e, &out);
        let peak = mem::peak_mb();
        let after = rss_after(|| {});
        eprintln!(
            "TL4b repaired full write: {end:?} in {:.0} ms; RSS before {before:.0} MB, peak {peak:.0} MB, after {after:.0} MB (kept {:.0} MB)",
            ticks.last().unwrap(),
            after - before
        );
        let _ = std::fs::remove_file(&out);
        assert!(matches!(end, Event::Saved { incremental: false, .. }), "{end:?}");
    }

    // -----------------------------------------------------------------------------------------
    // TL.4b: the session's markups survive the mark / clear around every save (PLAN-TOOLS TL.4b, D10)

    use greenline_engine::api::{AnnotId, AnnotItem, Measure};

    fn annots(e: &Engine, page: i32) -> Vec<AnnotItem> {
        e.send(Request::Annots { page });
        match recv(e) {
            Event::Annots { items, .. } => items,
            ev => panic!("Annots expected, got {ev:?}"),
        }
    }

    fn scales(e: &Engine) -> Option<String> {
        e.send(Request::Scales);
        match recv(e) {
            Event::Scales { json } => json,
            ev => panic!("Scales expected, got {ev:?}"),
        }
    }

    fn add(page: i32, data: AnnotData) -> EditStep {
        EditStep { ops: vec![EditOp::Add { page, name: String::new(), data }] }
    }

    /// A pen stroke, a text box, a note, a measurement and a scale change on page `page`.
    fn session(e: &Engine, page: i32) {
        let mut pen = AnnotData::new(AnnotKind::Ink);
        pen.ink = vec![(0..40).map(|i| [60.0 + i as f32 * 4.0, 300.0 + (i as f32 * 0.3).sin() * 20.0]).collect()];
        pen.color = [1.0, 0.0, 0.0];
        pen.width = 2.0;
        edit(e, 11, add(page, pen));
        let mut tb = AnnotData::new(AnnotKind::FreeText);
        tb.rect = [300.0, 100.0, 500.0, 140.0];
        tb.text = "Check the fixing here".into();
        tb.font_size = 12.0;
        edit(e, 12, add(page, tb));
        let mut note = AnnotData::new(AnnotKind::Text);
        note.rect = [520.0, 60.0, 540.0, 80.0];
        note.text = "Snag 4: crack at the corner".into();
        edit(e, 13, add(page, note));
        let mut m = AnnotData::new(AnnotKind::Line);
        m.points = vec![[100.0, 500.0], [400.0, 500.0]];
        m.arrow = true;
        m.arrow_start = true;
        m.width = 0.75;
        m.text = "10.583 m".into();
        m.measure = Some(Measure { kind: "measure-length".into(), fmt: "{}".into(), size: 12.0, auto_label: true, group: String::new(), subject: "Length".into() });
        edit(e, 14, add(page, m));
        edit(e, 15, EditStep { ops: vec![EditOp::SetScales { json: r#"{"*":{"k":0.00035277777777777776,"label":"1:100"}}"#.into() }] });
    }

    /// Data of every annotation of `page` in a freshly opened `path` (ids differ: there they are in the file).
    fn fresh_data(path: &Path, page: i32) -> Vec<AnnotData> {
        let e = Engine::start().unwrap();
        open(&e, path);
        annots(&e, page).into_iter().map(|i| i.data).collect()
    }

    fn data(items: &[AnnotItem]) -> Vec<AnnotData> {
        items.iter().map(|i| i.data.clone()).collect()
    }

    /// Plan TL.4b tests 1-3 on `src` (page `page`); `changed`: an annotation that was in the file,
    /// changed before each save.
    fn three_saves_keep_the_session(src: &Path, page: i32, label: &str, infile: Option<AnnotId>) {
        let e = Engine::start().unwrap();
        open(&e, src);
        session(&e, page);
        let recolour = |e: &Engine, seq: u64, c: [f32; 3]| {
            if let Some(id) = &infile {
                let mut d = annots(e, page).into_iter().find(|i| i.id == *id).expect("the file's markup").data;
                d.color = c;
                edit(e, seq, EditStep { ops: vec![EditOp::Change { page, id: id.clone(), data: d }] });
            }
        };
        recolour(&e, 16, [0.0, 0.0, 1.0]);
        let (before, sc) = (annots(&e, page), scales(&e));
        let out1 = empty_file(&format!("tl4b-{label}-1.pdf"));
        let (end, _, _) = save(&e, &out1);
        assert!(matches!(end, Event::Saved { .. }), "{label} save 1: {end:?}");
        done(&e, true);
        assert_eq!(annots(&e, page), before, "{label}: the listing is identical after the save");
        assert_eq!(scales(&e), sc, "{label}: the scale data is identical after the save");
        assert_eq!(fresh_data(&out1, page), data(&before), "{label}: file 1 holds the session");

        // change one, delete another, undo once (the delete comes back), save again
        let items = annots(&e, page);
        let pen = items.iter().find(|i| i.data.kind == AnnotKind::Ink).unwrap().clone();
        let tb = items.iter().find(|i| i.data.kind == AnnotKind::FreeText).unwrap().clone();
        let mut moved = pen.data.clone();
        moved.ink[0].iter_mut().for_each(|p| p[1] += 50.0);
        edit(&e, 21, EditStep { ops: vec![EditOp::Change { page, id: pen.id.clone(), data: moved }] });
        edit(&e, 22, EditStep { ops: vec![EditOp::Delete { page, id: tb.id.clone() }] });
        e.send(Request::Undo);
        assert!(matches!(recv(&e), Event::Edited { .. }));
        recolour(&e, 23, [0.0, 0.6, 0.0]);
        let want2 = data(&annots(&e, page));
        assert_eq!(want2.len(), before.len());
        let out2 = empty_file(&format!("tl4b-{label}-2.pdf"));
        assert!(matches!(save(&e, &out2).0, Event::Saved { .. }), "{label} save 2");
        done(&e, true);
        assert_eq!(fresh_data(&out2, page), want2, "{label}: file 2 has exactly the expected markups and text");

        // and a third time
        edit(&e, 31, EditStep { ops: vec![EditOp::Delete { page, id: pen.id.clone() }] });
        recolour(&e, 32, [1.0, 0.5, 0.0]);
        let want3 = data(&annots(&e, page));
        let out3 = empty_file(&format!("tl4b-{label}-3.pdf"));
        assert!(matches!(save(&e, &out3).0, Event::Saved { .. }), "{label} save 3");
        done(&e, true);
        assert_eq!(fresh_data(&out3, page), want3, "{label}: file 3 too");
        for f in [&out1, &out2, &out3] {
            assert!(opens_clean(f), "{label}: every file opens with no repair");
        }
    }

    #[test]
    fn the_session_survives_three_saves_classic_xref_table() {
        let _g = serial();
        three_saves_keep_the_session(&need_corpus("set.pdf"), 2, "set", None);
    }

    #[test]
    fn the_session_survives_three_saves_xref_stream() {
        let _g = serial();
        let src = common::write_tmp("tl4b-xrefstm.pdf", &common::build_pdf_xref_stream(&common::simple_pages(3)));
        three_saves_keep_the_session(&src, 1, "xrefstm", None);
    }

    /// One page with a Square already in the file (object 5), classic table or xref stream.
    fn with_markup(name: &str, stream_xref: bool) -> PathBuf {
        let objs = vec![
            common::obj("<< /Type /Catalog /Pages 2 0 R >>"),
            common::obj("<< /Type /Pages /Count 1 /Kids [3 0 R] >>"),
            common::obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [5 0 R] >>"),
            common::stream("<< >>", b"0 0 1 rg 100 100 200 100 re f\n".to_vec()),
            common::obj("<< /Type /Annot /Subtype /Square /Rect [300 300 400 380] /C [1 0 0] /BS << /W 2 >> /F 4 /P 3 0 R /NM (from-the-file) >>"),
        ];
        let bytes = if stream_xref { common::build_pdf_xref_stream(&objs) } else { common::build_pdf(&objs) };
        common::write_tmp(name, &bytes)
    }

    #[test]
    fn a_file_with_markups_one_changed_before_each_save() {
        let _g = serial();
        three_saves_keep_the_session(&with_markup("tl4b-had-classic.pdf", false), 0, "had-classic", Some(AnnotId::Obj(5)));
        three_saves_keep_the_session(&with_markup("tl4b-had-xrefstm.pdf", true), 0, "had-xrefstm", Some(AnnotId::Obj(5)));
    }

    #[test]
    fn a_failed_save_still_lets_go_and_the_next_save_is_good() {
        let _g = serial();
        let e = Engine::start().unwrap();
        let src = need_corpus("set.pdf");
        open(&e, &src);
        session(&e, 2);
        let before = annots(&e, 2);
        let bad = tmp("tl4b-no-folder").join("x.pdf");
        let _ = std::fs::remove_dir_all(tmp("tl4b-no-folder"));
        assert_eq!(save(&e, &bad).0, Event::Error { code: ErrorCode::SaveFailed, tile: None });
        assert_eq!(annots(&e, 2), before, "the session is intact");
        let out = empty_file("tl4b-after-fail.pdf");
        assert!(matches!(save(&e, &out).0, Event::Saved { .. }));
        assert_eq!(fresh_data(&out, 2), data(&before));
    }

    #[test]
    fn the_belt_catches_a_lost_object_fails_the_save_and_asks_for_a_reload() {
        let _g = serial();
        let dir = tmp("tl4b-belt-journal");
        let _ = std::fs::remove_dir_all(&dir);
        let src = common::write_tmp("tl4b-belt.pdf", &common::build_pdf(&common::simple_pages(2)));
        let e = Engine::start().unwrap();
        e.send(Request::Open { path: src.to_string_lossy().into_owned(), journal: Some(dir.to_string_lossy().into_owned()), password: None });
        assert!(matches!(recv(&e), Event::Opened { .. }));
        session(&e, 0);
        let journal_before: Vec<(PathBuf, Vec<u8>)> =
            std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).map(|p| (p.clone(), std::fs::read(&p).unwrap())).collect();
        greenline_engine::test_hooks::drop_one_after_clear(true);
        let out = empty_file("tl4b-belt-out.pdf");
        let (end, _, _) = save(&e, &out);
        greenline_engine::test_hooks::drop_one_after_clear(false);
        assert_eq!(end, Event::Error { code: ErrorCode::SaveFailed, tile: None });
        assert_eq!(recv(&e), Event::Reload, "the app is asked to open the file again");
        assert!(!out.exists(), "no temp file is left");
        let journal_after: Vec<(PathBuf, Vec<u8>)> =
            std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).map(|p| (p.clone(), std::fs::read(&p).unwrap())).collect();
        assert_eq!(journal_after, journal_before, "the journal is untouched");
        // what the app then does: open again; the journal brings the session back
        e.send(Request::Open { path: src.to_string_lossy().into_owned(), journal: Some(dir.to_string_lossy().into_owned()), password: None });
        assert!(matches!(recv(&e), Event::Opened { .. }));
        assert_eq!(recv(&e), Event::Restored { steps: 5 });
        assert_eq!(annots(&e, 0).len(), 4);
    }
}

// ---------------------------------------------------------------------------------------------
// TL.4b / TL4-2: SaveDone and the journal tokens

mod save_done {
    use super::request::done;
    use super::*;
    use greenline_engine::api::{AnnotData, AnnotKind, EditOp, EditStep, ErrorCode, Event, Request};
    use greenline_engine::journal::{journal_drop, sweep_empty, Fingerprint, Journal};
    use greenline_engine::worker::Engine;
    use std::time::Duration;

    fn recv(e: &Engine) -> Event {
        loop {
            match e.events().recv_timeout(Duration::from_secs(60)).expect("event") {
                Event::Progress { .. } | Event::SaveProgress { .. } => continue,
                ev => return ev,
            }
        }
    }

    fn line(y: f32) -> EditStep {
        let mut d = AnnotData::new(AnnotKind::Line);
        d.points = vec![[100.0, y], [300.0, y]];
        EditStep { ops: vec![EditOp::Add { page: 0, name: String::new(), data: d }] }
    }

    fn edit(e: &Engine, seq: u64, step: EditStep) -> Event {
        e.send(Request::Edit { seq, step });
        recv(e)
    }

    /// Open `src` with the journal folder, two edits, save: (engine, old token, new token, saved path).
    fn saved_session(label: &str) -> (Engine, PathBuf, PathBuf, String, String, PathBuf) {
        let src = common::write_tmp(&format!("done-{label}.pdf"), &common::build_pdf(&common::simple_pages(1)));
        let dir = tmp(&format!("done-{label}-journal"));
        let _ = std::fs::remove_dir_all(&dir);
        let e = Engine::start().unwrap();
        e.send(Request::Open { path: src.to_string_lossy().into_owned(), journal: Some(dir.to_string_lossy().into_owned()), password: None });
        assert!(matches!(recv(&e), Event::Opened { .. }));
        assert!(matches!(edit(&e, 1, line(100.0)), Event::Edited { .. }));
        assert!(matches!(edit(&e, 2, line(200.0)), Event::Edited { .. }));
        let out = empty_file(&format!("done-{label}-out.pdf"));
        e.send(Request::Save { path: out.to_string_lossy().into_owned() });
        let Event::Saved { old_journal, new_journal, .. } = recv(&e) else { panic!("Saved") };
        assert!(!old_journal.is_empty() && !new_journal.is_empty() && old_journal != new_journal);
        assert!(old_journal.chars().chain(new_journal.chars()).all(|c| c.is_ascii_hexdigit()), "tokens are numbers only");
        (e, src, dir, old_journal, new_journal, out)
    }

    fn journal_of(dir: &Path, path: &Path) -> PathBuf {
        Journal::path_for(dir, Fingerprint::of_path(path).unwrap())
    }

    #[test]
    fn save_done_ok_deletes_the_old_journal() {
        let _g = serial();
        let (e, src, dir, _, _, out) = saved_session("ok");
        assert!(journal_of(&dir, &src).exists() && journal_of(&dir, &out).exists());
        done(&e, true);
        assert!(!journal_of(&dir, &src).exists(), "the old journal is gone");
        assert!(journal_of(&dir, &out).exists(), "the saved bytes' journal stays");
        assert!(matches!(edit(&e, 3, line(300.0)), Event::Edited { .. }), "edits again after SaveDone");
    }

    #[test]
    fn save_done_not_ok_goes_back_to_the_old_journal() {
        let _g = serial();
        let (e, src, dir, _, _, out) = saved_session("notok");
        done(&e, false);
        assert!(!journal_of(&dir, &out).exists(), "the new (empty) journal is gone");
        assert!(matches!(edit(&e, 3, line(300.0)), Event::Edited { .. }));
        drop(e);
        // a reopen of the original replays everything: two steps before the save, one after
        let e = Engine::start().unwrap();
        e.send(Request::Open { path: src.to_string_lossy().into_owned(), journal: Some(dir.to_string_lossy().into_owned()), password: None });
        assert!(matches!(recv(&e), Event::Opened { .. }));
        assert_eq!(recv(&e), Event::Restored { steps: 3 });
    }

    #[test]
    fn an_edit_between_saved_and_save_done_is_refused() {
        let _g = serial();
        let (e, ..) = saved_session("window");
        assert_eq!(edit(&e, 3, line(300.0)), Event::Error { code: ErrorCode::InvalidRequest, tile: None });
        e.send(Request::Undo);
        assert_eq!(recv(&e), Event::Error { code: ErrorCode::InvalidRequest, tile: None });
        done(&e, true);
        assert!(matches!(edit(&e, 4, line(300.0)), Event::Edited { .. }));
    }

    #[test]
    fn journal_drop_works_with_either_token_and_no_document() {
        let _g = serial();
        let (e, src, dir, old, new, out) = saved_session("drop");
        drop(e); // as if the app died before SaveDone
        journal_drop(&dir, &old).unwrap();
        assert!(!journal_of(&dir, &src).exists());
        journal_drop(&dir, &new).unwrap();
        assert!(!journal_of(&dir, &out).exists());
        journal_drop(&dir, &new).unwrap(); // already gone: fine
        assert!(journal_drop(&dir, "../x").is_err(), "a token is never a path");
    }

    #[test]
    fn the_sweep_removes_only_empty_journals() {
        let _g = serial();
        let (e, src, dir, ..) = saved_session("sweep");
        drop(e);
        // the old journal has 2 steps, the new one none
        assert_eq!(sweep_empty(&dir).unwrap(), 1);
        assert!(journal_of(&dir, &src).exists(), "a journal with steps in it is never swept");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    // TL.19 (R1): a save that writes the same bytes as the last one must not lose the journal.

    fn save_to(e: &Engine, name: &str) -> (PathBuf, Event) {
        let out = empty_file(name);
        e.send(Request::Save { path: out.to_string_lossy().into_owned() });
        (out.clone(), recv(e))
    }

    fn same_bytes_twice_then_an_edit(label: &str, second_ok: bool) {
        let (e, _src, dir, _, _, out1) = saved_session(label);
        done(&e, true);
        assert!(journal_of(&dir, &out1).exists(), "after SaveDone 1 the current journal exists");
        // a second save with no edit since: the same bytes
        let (out2, ev) = save_to(&e, &format!("done-{label}-out2.pdf"));
        let Event::Saved { old_journal, new_journal, .. } = ev else { panic!("Saved: {ev:?}") };
        let same = std::fs::read(&out1).unwrap() == std::fs::read(&out2).unwrap();
        eprintln!("TL19 {label}: the two saved files are byte for byte the same: {same}");
        assert!(same, "a save with no edit since writes the same bytes");
        assert_eq!((old_journal.as_str(), new_journal.as_str()), ("", ""), "no re-key onto its own file: empty tokens");
        done(&e, second_ok);
        assert!(journal_of(&dir, &out2).exists(), "after SaveDone 2 the current journal exists");
        // one more edit, then the app is killed (no Close)
        assert!(matches!(edit(&e, 9, line(400.0)), Event::Edited { .. }));
        drop(e);
        let e = Engine::start().unwrap();
        e.send(Request::Open { path: out2.to_string_lossy().into_owned(), journal: Some(dir.to_string_lossy().into_owned()), password: None });
        assert!(matches!(recv(&e), Event::Opened { .. }));
        assert_eq!(recv(&e), Event::Restored { steps: 1 }, "the edit made after the second save comes back");
        e.send(Request::Annots { page: 0 });
        let Event::Annots { items, .. } = recv(&e) else { panic!("Annots") };
        assert_eq!(items.len(), 3, "two saved lines and the restored one");
    }

    #[test]
    fn a_same_bytes_save_keeps_the_journal_save_done_ok() {
        let _g = serial();
        same_bytes_twice_then_an_edit("same-ok", true);
    }

    #[test]
    fn a_same_bytes_save_keeps_the_journal_save_done_not_ok() {
        let _g = serial();
        same_bytes_twice_then_an_edit("same-notok", false);
    }
}
