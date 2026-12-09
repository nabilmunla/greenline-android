//! 0.1.14 fix: a draw stopped (cookie abort) while a clip was open ended the whole app.
//!
//! Phone crash, 0.1.13 diagnostic build: a region draw from the display list was aborted part way
//! (a newer region request superseded it). MuPDF's draw device then still had the clip on its stack,
//! so closing the device threw "items left on stack in draw device". The `mupdf` crate closes the
//! device in `Drop` with no try around it, so the error was uncaught and MuPDF called exit(1).
//! The app just closed (Android: EXIT_SELF, status 1); the GLDIAG stack was
//! exit <- throw <- fz_rethrow <- fz_close_device <- Device::drop <- DisplayList::render_region_cookie.
//!
//! Each case runs in a child process, because before the fix the child exits with code 1.
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;

use greenline_engine::api::{AnnotId, EditOp, EditStep};
use greenline_engine::edit::Editor;
use greenline_engine::{guard, Cookie, Doc};

/// Fill operators inside the clip: enough that the draw takes far longer than the abort takes to land.
const FILLS: usize = 40_000;

/// A one-page PDF: `q <clip> W n`, FILLS small filled squares, `Q`.
fn clip_pdf() -> Vec<u8> {
    let mut content = String::from("q 10 10 580 580 re W n\n");
    for i in 0..FILLS {
        let (x, y) = ((i * 7) % 560 + 15, (i * 13) % 560 + 15);
        content.push_str(&format!("{} 0 0 rg {x} {y} 6 6 re f\n", (i % 10) as f32 / 10.0));
    }
    content.push_str("Q\n");
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /Contents 4 0 R /Resources << >> >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// TL.2: the same clip and fills as the appearance stream of a Square annotation that is in the file
/// (the page itself is empty). Deleting it and undoing the delete makes it live with that appearance.
fn clip_annot_pdf() -> Vec<u8> {
    let mut content = String::from("q 10 10 580 580 re W n\n");
    for i in 0..FILLS {
        let (x, y) = ((i * 7) % 560 + 15, (i * 13) % 560 + 15);
        content.push_str(&format!("{} 0 0 rg {x} {y} 6 6 re f\n", (i % 10) as f32 / 10.0));
    }
    content.push_str("Q\n");
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /Contents 4 0 R /Resources << >> /Annots [5 0 R] >>".to_string(),
        "<< /Length 0 >>\nstream\nendstream".to_string(),
        "<< /Type /Annot /Subtype /Square /Rect [0 0 600 600] /F 4 /P 3 0 R /AP << /N 6 0 R >> >>".to_string(),
        format!("<< /Type /XObject /Subtype /Form /BBox [0 0 600 600] /Length {} >>\nstream\n{content}endstream", content.len()),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// Runs `draw` with a cookie that another thread aborts once the draw is well inside the clip.
/// Returns (the draw's result was Ok, nodes done when the abort was set).
fn draw_with_abort(draw: impl FnOnce(&Cookie) -> bool) -> (bool, usize) {
    let cookie = Cookie::new().unwrap();
    // SAFETY (test only): `Cookie`'s only field is the `fz_cookie` pointer (asserted in worker.rs);
    // the watcher reads `progress` and writes `abort`, the two int fields MuPDF polls without locks,
    // and is joined before the cookie is dropped.
    let raw: *mut mupdf_sys::fz_cookie = unsafe { std::mem::transmute_copy(&cookie) };
    let addr = raw as usize;
    let done = Arc::new(AtomicBool::new(false));
    let at = Arc::new(AtomicUsize::new(0));
    let watcher = {
        let (done, at) = (done.clone(), at.clone());
        std::thread::spawn(move || {
            let c = addr as *mut mupdf_sys::fz_cookie;
            while !done.load(SeqCst) {
                let p = unsafe { std::ptr::read_volatile(&(*c).progress) };
                if p > 200 {
                    unsafe { std::ptr::write_volatile(&mut (*c).abort, 1) };
                    at.store(p as usize, SeqCst);
                    return;
                }
                std::hint::spin_loop();
            }
        })
    };
    let ok = draw(&cookie);
    done.store(true, SeqCst);
    watcher.join().unwrap();
    (ok, at.load(SeqCst))
}

fn child(case: &str) {
    let dir = std::env::temp_dir().join(format!("gl-abort-clip-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("clip.pdf");
    std::fs::write(&path, if case == "layer" { clip_annot_pdf() } else { clip_pdf() }).unwrap();
    let doc = Doc::open(&path).unwrap();
    let (ok, at) = match case {
        // TL.2: a layer draw (only the live annotations) aborted inside the appearance's clip.
        "layer" => {
            let mut ed = Editor::new(&doc).unwrap();
            ed.apply(&doc, EditStep { ops: vec![EditOp::Delete { page: 0, id: AnnotId::Obj(5) }] }).unwrap();
            ed.undo(&doc).unwrap();
            assert_eq!(doc.live(0), vec![5], "the annotation is live");
            draw_with_abort(|c| doc.render_layer(0, 4.0, 0, 0, 2400, 2400, Some(c)).is_ok())
        }
        "list" => {
            let built = doc.build_display_list(0).unwrap();
            draw_with_abort(|c| built.list.render_region_cookie(4.0, 0, 0, 2400, 2400, Some(c)).is_ok())
        }
        "fit" => {
            let built = doc.build_display_list(0).unwrap();
            draw_with_abort(|c| built.list.render_fit_cookie(2400, Some(c)).is_ok())
        }
        "direct" => draw_with_abort(|c| guard::direct_region(&doc, 0, 4.0, 0, 0, 2400, 2400, c).is_ok()),
        // DS3.2 (S2): the page read itself aborted inside the clip. The list device is closed in
        // mupdf's `Device::drop` with no try, as the draw device was before 0.1.14.
        "build" => {
            let full = Cookie::new().unwrap();
            doc.build_display_list_with_cookie(0, &full).unwrap();
            let mut fin = 0;
            let r = draw_with_abort(|c| {
                let ok = doc.build_display_list_with_cookie(0, c).is_ok();
                fin = c.progress();
                ok
            });
            println!("CHILD-BUILD final={fin} full={}", full.progress());
            r
        }
        _ => unreachable!(),
    };
    let _ = std::fs::remove_dir_all(&dir);
    // Nodes in the list: the clip, FILLS fills (some carry a colour change), the pop.
    println!("CHILD-RETURNED case={case} ok={ok} abort_at={at}");
}

fn run_case(name: &str, case: &str) {
    if std::env::var("GL_ABORT_CHILD").as_deref() == Ok(case) {
        child(case);
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture", "--test-threads=1"])
        .env("GL_ABORT_CHILD", case)
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    let se = String::from_utf8_lossy(&out.stderr);
    eprintln!("{so}{se}");
    assert_eq!(out.status.code(), Some(0), "the process must survive an abort inside a clip");
    let line = so.lines().find(|l| l.contains("CHILD-RETURNED")).expect("the draw returned");
    let at: usize = line.rsplit("abort_at=").next().unwrap().parse().unwrap();
    assert!(at > 0 && at < FILLS, "the abort landed inside the clip (at {at} of {FILLS})");
    if case == "build" {
        // The PDF interpreter pops the clip itself (as in the direct draw), so the build returns Ok
        // with a partial list. The abort is reported by the cookie, which the worker checks
        // (run_stopped) before it keeps a list; here: the read stopped well short of the full one.
        let b = so.lines().find(|l| l.contains("CHILD-BUILD")).expect("the build case reported its progress");
        let num = |k: &str| -> i64 { b.split(k).nth(1).unwrap().split(' ').next().unwrap().parse().unwrap() };
        let (fin, full) = (num("final="), num("full="));
        assert!(fin > 0 && fin < full / 2, "the aborted build stopped early: {fin} of {full}");
    } else if case != "direct" && case != "layer" {
        // Replaying a list stops with the clip still open, so closing the device must fail (and be
        // returned as an error). The direct draw stays Ok: MuPDF's PDF interpreter pops the clip itself.
        assert!(line.contains("ok=false"), "the aborted list draw returned an error: {line}");
    }
}

#[test]
fn list_region_aborted_inside_a_clip_does_not_end_the_process() {
    run_case("list_region_aborted_inside_a_clip_does_not_end_the_process", "list");
}

#[test]
fn list_fit_aborted_inside_a_clip_does_not_end_the_process() {
    run_case("list_fit_aborted_inside_a_clip_does_not_end_the_process", "fit");
}

#[test]
fn direct_region_aborted_inside_a_clip_does_not_end_the_process() {
    run_case("direct_region_aborted_inside_a_clip_does_not_end_the_process", "direct");
}

#[test]
fn layer_aborted_inside_a_clip_does_not_end_the_process() {
    run_case("layer_aborted_inside_a_clip_does_not_end_the_process", "layer");
}

#[test]
fn list_build_aborted_inside_a_clip_does_not_end_the_process() {
    run_case("list_build_aborted_inside_a_clip_does_not_end_the_process", "build");
}
