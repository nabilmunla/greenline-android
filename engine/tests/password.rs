//! Password-protected PDFs (PW.1). The locked files are made here with MuPDF from the tiny test PDF.
//! Run: cargo test -p greenline-engine --test password

mod common;

use std::path::{Path, PathBuf};

use common::*;
use greenline_engine::{save_incremental, Doc};
use mupdf::pdf::{Encryption, PdfDocument, PdfWriteOptions};
use mupdf::Document;

const PASS: &str = "Gr33n-test";

fn locked(name: &str, enc: Encryption, user: &str, owner: &str) -> PathBuf {
    let out = write_tmp(name, b"");
    let pdf = PdfDocument::open(tiny_pdf().to_str().unwrap()).unwrap();
    let mut o = PdfWriteOptions::default();
    o.set_encryption(enc).set_user_password(user).set_owner_password(owner);
    pdf.save_with_options(out.to_str().unwrap(), o).unwrap();
    out
}

fn kinds() -> [(&'static str, Encryption); 4] {
    [("aes256", Encryption::Aes256), ("aes128", Encryption::Aes128), ("rc4_128", Encryption::Rc4_128), ("rc4_40", Encryption::Rc4_40)]
}

/// The owner's report: a locked file must never open as an ordinary document.
#[test]
fn a_locked_file_does_not_open_without_its_password() {
    let _g = serial();
    let mut bad = vec![];
    for (n, e) in kinds() {
        let p = locked(&format!("pw-{n}.pdf"), e, PASS, "owner-pw");
        if let Ok(d) = Doc::open(&p) {
            let ink = d.render_fit(0, 400).map(|r| non_white(&r.image) as i64).unwrap_or(-1);
            bad.push(format!("{n}: opened, {} pages, dark pixels on page 1: {ink}", d.page_count()));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

fn open_with(p: &Path, pw: &str) -> Document {
    let mut d = Document::open(p.to_str().unwrap()).unwrap();
    assert!(d.needs_password().unwrap(), "still asks for a password");
    assert!(!d.authenticate("wrong").unwrap(), "a wrong password is refused");
    assert!(d.authenticate(pw).unwrap(), "the right one is taken");
    d
}

/// The engine's own incremental save of an unlocked document: the original's bytes come first, the
/// result is still locked with the same password, and its pages still draw.
#[test]
fn a_save_keeps_the_file_locked() {
    let _g = serial();
    for (n, e) in kinds() {
        let p = locked(&format!("pws-{n}.pdf"), e, PASS, "owner-pw");
        let d = open_with(&p, PASS);
        let pdf = PdfDocument::try_from(d).unwrap();
        let mut page = mupdf::pdf::PdfPage::try_from(pdf.load_page(0).unwrap()).unwrap();
        let mut a = page.create_annotation(mupdf::pdf::PdfAnnotationType::Text).unwrap();
        a.set_author("PLAINTEXTMARK").unwrap();
        page.update().unwrap();
        let out = write_tmp(&format!("pws-{n}-out.pdf"), b"");
        save_incremental(&pdf, &out).unwrap();
        let (was, now) = (std::fs::read(&p).unwrap(), std::fs::read(&out).unwrap());
        assert!(now.starts_with(&was) && now.len() > was.len(), "{n}: original bytes, then a tail");
        assert!(!now.windows(13).any(|w| w == b"PLAINTEXTMARK"), "{n}: the new text is not readable in the file");
        let again = open_with(&out, PASS);
        assert_eq!(again.page_count().unwrap(), 3, "{n}");
        let pg = mupdf::pdf::PdfPage::try_from(again.load_page(0).unwrap()).unwrap();
        let got: Vec<String> = pg.annotations().filter_map(|a| a.author().ok().flatten().map(|s| s.to_string())).collect();
        assert_eq!(got, ["PLAINTEXTMARK"], "{n}: the markup reads back");
    }
}
// ------------------------------------------------------------------------------------------------
// Through the engine, as the app uses it

mod engine {
    use super::*;
    use greenline_engine::api::{AnnotData, AnnotKind, EditOp, EditStep, ErrorCode, Event, Password, Request};
    use greenline_engine::worker::Engine;
    use mupdf::pdf::Permission;
    use std::time::Duration;

    fn recv(e: &Engine) -> Event {
        loop {
            match e.events().recv_timeout(Duration::from_secs(60)).expect("event") {
                Event::Progress { .. } | Event::SaveProgress { .. } => continue,
                ev => return ev,
            }
        }
    }

    fn open(e: &Engine, p: &Path, pw: Option<&str>, journal: Option<&Path>) -> Event {
        e.send(Request::Open { path: p.to_string_lossy().into_owned(), journal: journal.map(|j| j.to_string_lossy().into_owned()), password: pw.map(Password::new) });
        recv(e)
    }

    fn code(c: ErrorCode) -> Event {
        Event::Error { code: c, tile: None }
    }

    /// Dark pixels of page 1 as the viewer gets it.
    fn ink(e: &Engine) -> usize {
        e.send(Request::ShowPage { page: 0, fit_width: 400 });
        loop {
            match recv(e) {
                Event::Fit { rgba, .. } => return rgba.chunks_exact(4).filter(|p| p[0] < 250 || p[1] < 250 || p[2] < 250).count(),
                Event::Error { code, .. } => panic!("{code:?}"),
                _ => {}
            }
        }
    }

    fn square(e: &Engine, seq: u64, x: f32) -> Event {
        let mut d = AnnotData::new(AnnotKind::Square);
        d.rect = [x, 50.0, x + 60.0, 110.0];
        d.color = [1.0, 0.0, 0.0];
        d.width = 4.0;
        d.text = "PLAINTEXTMARK".into();
        e.send(Request::Edit { seq, step: EditStep { ops: vec![EditOp::Add { page: 0, name: String::new(), data: d }] } });
        recv(e)
    }

    fn annots(e: &Engine) -> usize {
        e.send(Request::Annots { page: 0 });
        match recv(e) {
            Event::Annots { items, .. } => items.len(),
            ev => panic!("{ev:?}"),
        }
    }

    fn save(e: &Engine, out: &Path) -> bool {
        e.send(Request::Save { path: out.to_string_lossy().into_owned() });
        let inc = match recv(e) {
            Event::Saved { incremental, .. } => incremental,
            ev => panic!("{ev:?}"),
        };
        e.send(Request::SaveDone { ok: true });
        inc
    }

    fn holds(p: &Path, what: &[u8]) -> bool {
        std::fs::read(p).unwrap().windows(what.len()).any(|w| w == what)
    }

    #[test]
    fn it_asks_refuses_a_wrong_password_and_opens_with_the_right_one() {
        let _g = serial();
        let plain = Engine::start().unwrap();
        assert!(matches!(open(&plain, &tiny_pdf(), None, None), Event::Opened { pages: 3, locked: false, editable: true, .. }));
        let want = ink(&plain);
        drop(plain);
        for (n, k) in kinds() {
            let p = locked(&format!("pwe-{n}.pdf"), k, PASS, "owner-pw");
            let e = Engine::start().unwrap();
            assert_eq!(open(&e, &p, None, None), code(ErrorCode::NeedsPassword), "{n}");
            assert_eq!(open(&e, &p, Some(""), None), code(ErrorCode::WrongPassword), "{n}");
            assert_eq!(open(&e, &p, Some("gr33n-test"), None), code(ErrorCode::WrongPassword), "{n}");
            assert_eq!(open(&e, &p, Some("a\0b"), None), code(ErrorCode::WrongPassword), "{n}");
            e.send(Request::ShowPage { page: 0, fit_width: 400 });
            assert!(matches!(recv(&e), Event::Error { code: ErrorCode::NoDocument, .. }), "{n}: nothing is open");
            assert!(matches!(open(&e, &p, Some(PASS), None), Event::Opened { pages: 3, locked: true, editable: true, .. }), "{n}");
            assert_eq!(ink(&e), want, "{n}: the page draws as the unlocked one");
            assert!(matches!(open(&e, &p, Some("owner-pw"), None), Event::Opened { locked: true, .. }), "{n}: the owner's password too");
        }
    }

    #[test]
    fn marks_are_saved_twice_still_locked_and_unsaved_ones_come_back() {
        let _g = serial();
        for (n, k) in kinds() {
            let p = locked(&format!("pwm-{n}.pdf"), k, PASS, "owner-pw");
            let dir = std::env::temp_dir().join(format!("gl-pw-j-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let e = Engine::start().unwrap();
            assert!(matches!(open(&e, &p, Some(PASS), Some(&dir)), Event::Opened { .. }));
            let clean = ink(&e);
            assert!(matches!(square(&e, 1, 20.0), Event::Edited { .. }), "{n}");
            drop(e);
            // killed before a save: the lock is asked again, then the mark is back
            let e = Engine::start().unwrap();
            assert_eq!(open(&e, &p, None, Some(&dir)), code(ErrorCode::NeedsPassword));
            assert!(matches!(open(&e, &p, Some(PASS), Some(&dir)), Event::Opened { .. }));
            assert!(matches!(recv(&e), Event::Restored { steps: 1 }), "{n}");
            for (i, marks) in [(1, 1usize), (2, 2)] {
                if i == 2 {
                    assert!(matches!(square(&e, 2, 100.0), Event::Edited { .. }), "{n}");
                }
                let out = write_tmp(&format!("pwm-{n}-out{i}.pdf"), b"");
                assert!(save(&e, &out), "{n}: incremental");
                assert!(std::fs::read(&out).unwrap().starts_with(&std::fs::read(&p).unwrap()), "{n}: the original's bytes first");
                assert!(!holds(&out, b"PLAINTEXTMARK"), "{n}: the mark's text is not readable in the file");
                let f = Engine::start().unwrap();
                assert_eq!(open(&f, &out, None, None), code(ErrorCode::NeedsPassword), "{n}: save {i} is still locked");
                assert!(matches!(open(&f, &out, Some(PASS), None), Event::Opened { pages: 3, .. }));
                assert_eq!(annots(&f), marks, "{n}");
                assert!(ink(&f) > clean + 200, "{n}: the marks draw");
            }
            drop(e);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A damaged file is written in full, not appended to: that save must be locked too.
    #[test]
    fn a_repaired_file_is_saved_still_locked() {
        let _g = serial();
        for (n, k) in kinds() {
            let p = locked(&format!("pwr-{n}.pdf"), k, PASS, "owner-pw");
            let mut b = std::fs::read(&p).unwrap();
            let at = b.windows(9).rposition(|w| w == b"startxref").unwrap() + 10;
            b[at] = b'9';
            b.insert(at, b'9');
            let p = write_tmp(&format!("pwr-{n}-bad.pdf"), &b);
            let e = Engine::start().unwrap();
            assert_eq!(open(&e, &p, None, None), code(ErrorCode::NeedsPassword), "{n}");
            assert!(matches!(open(&e, &p, Some(PASS), None), Event::Opened { pages: 3, .. }), "{n}");
            assert!(ink(&e) > 100, "{n}");
            assert!(matches!(square(&e, 1, 20.0), Event::Edited { .. }), "{n}");
            let out = write_tmp(&format!("pwr-{n}-out.pdf"), b"");
            assert!(!save(&e, &out), "{n}: written in full");
            assert!(!holds(&out, b"PLAINTEXTMARK"), "{n}");
            let f = Engine::start().unwrap();
            assert_eq!(open(&f, &out, None, None), code(ErrorCode::NeedsPassword), "{n}: still locked");
            assert!(matches!(open(&f, &out, Some(PASS), None), Event::Opened { .. }));
            assert_eq!(annots(&f), 1, "{n}");
        }
    }

    /// Only an owner password: it opens without asking; markups only when the file allows them.
    #[test]
    fn an_owner_password_alone_does_not_ask_and_its_limits_hold() {
        let _g = serial();
        for (allow, name) in [(true, "pwo-yes.pdf"), (false, "pwo-no.pdf")] {
            let out = write_tmp(name, b"");
            let pdf = PdfDocument::open(tiny_pdf().to_str().unwrap()).unwrap();
            let mut o = PdfWriteOptions::default();
            let perms = if allow { Permission::all() } else { Permission::PRINT };
            o.set_encryption(Encryption::Aes256).set_owner_password("owner-pw").set_permissions(perms);
            pdf.save_with_options(out.to_str().unwrap(), o).unwrap();
            let e = Engine::start().unwrap();
            match open(&e, &out, None, None) {
                Event::Opened { pages: 3, locked: false, editable, .. } => assert_eq!(editable, allow, "{name}"),
                ev => panic!("{name}: {ev:?}"),
            }
            assert!(ink(&e) > 100);
            let r = square(&e, 1, 20.0);
            if allow {
                assert!(matches!(r, Event::Edited { .. }), "{r:?}");
                let saved = write_tmp("pwo-saved.pdf", b"");
                save(&e, &saved);
                let f = Engine::start().unwrap();
                assert!(matches!(open(&f, &saved, None, None), Event::Opened { locked: false, .. }));
                assert_eq!(annots(&f), 1);
            } else {
                assert_eq!(r, code(ErrorCode::NotEditable));
            }
        }
    }

    #[test]
    fn an_arabic_password_opens_an_aes256_file() {
        let _g = serial();
        let pw = "\u{0645}\u{0641}\u{062a}\u{0627}\u{062d} 2027";
        let p = locked("pw-ar.pdf", Encryption::Aes256, pw, "owner-pw");
        let e = Engine::start().unwrap();
        assert_eq!(open(&e, &p, Some("2027"), None), code(ErrorCode::WrongPassword));
        assert!(matches!(open(&e, &p, Some(pw), None), Event::Opened { .. }));
    }

    #[test]
    fn a_password_never_shows_in_debug_text() {
        let r = Request::Open { path: "x".into(), journal: None, password: Some(Password::new(PASS)) };
        assert!(!format!("{r:?}").contains(PASS), "{r:?}");
    }
}
/// Most current programs pack a locked file's objects into compressed object streams: then even the page
/// count cannot be read without the password.
#[test]
fn a_locked_file_with_object_streams_asks_and_opens() {
    use greenline_engine::api::Password;
    let _g = serial();
    for (n, e) in [("aes256", Encryption::Aes256), ("aes128", Encryption::Aes128)] {
        let out = write_tmp(&format!("pwz-{n}.pdf"), b"");
        let pdf = PdfDocument::open(tiny_pdf().to_str().unwrap()).unwrap();
        let mut o = PdfWriteOptions::default();
        o.set_encryption(e).set_user_password(PASS).set_owner_password("owner-pw");
        // SAFETY: `PdfWriteOptions` is exactly its `pdf_write_options` (checked); the crate has no setter.
        assert_eq!(std::mem::size_of::<PdfWriteOptions>(), std::mem::size_of::<mupdf_sys::pdf_write_options>());
        unsafe { (*(&mut o as *mut PdfWriteOptions).cast::<mupdf_sys::pdf_write_options>()).do_use_objstms = 1 };
        pdf.save_with_options(out.to_str().unwrap(), o).unwrap();
        assert!(std::fs::read(&out).unwrap().windows(7).any(|w| w == b"/ObjStm"), "{n}: has object streams");
        assert!(matches!(Doc::open(&out), Err(greenline_engine::Error::Invalid("E_NEEDS_PASSWORD"))), "{n}");
        let d = Doc::open_with(&out, Some(&Password::new(PASS))).unwrap();
        assert_eq!(d.page_count(), 3);
        assert!(non_white(&d.render_fit(0, 400).unwrap().image) > 100, "{n}");
        let saved = write_tmp(&format!("pwz-{n}-out.pdf"), b"");
        d.save_incremental(&saved).unwrap();
        d.check_saved(&saved, true).unwrap();
    }
}
/// Up to 0.2.1 a locked file opened blank, took markups, and "Save into the original" appended them with the
/// wrong key. The drawing must still open and draw with its password.
#[test]
fn the_original_survives_a_markup_saved_from_the_blank_sheet() {
    use greenline_engine::api::Password;
    let _g = serial();
    for (n, e) in kinds() {
        let p = locked(&format!("pwb-{n}.pdf"), e, PASS, "owner-pw");
        let pw = Password::new(PASS);
        let want: Vec<usize> = { let d = Doc::open_with(&p, Some(&pw)).unwrap(); (0..3).map(|i| non_white(&d.render_fit(i, 400).unwrap().image)).collect() };
        let blank = PdfDocument::open(p.to_str().unwrap()).unwrap(); // as 0.2.1: no password asked or given
        let mut page = mupdf::pdf::PdfPage::try_from(blank.load_page(0).unwrap()).unwrap();
        let mut a = page.create_annotation(mupdf::pdf::PdfAnnotationType::Square).unwrap();
        a.set_author("PLAINTEXTMARK").unwrap();
        page.update().unwrap();
        let out = write_tmp(&format!("pwb-{n}-out.pdf"), b"");
        save_incremental(&blank, &out).unwrap();
        let d = Doc::open_with(&out, Some(&pw)).expect(n);
        assert_eq!(d.page_count(), 3, "{n}");
        for i in 0..3 {
            let got = non_white(&d.render_fit(i, 400).unwrap().image);
            eprintln!("PWB {n} page {}: dark pixels {} -> {got}", i + 1, want[i as usize]);
            assert!(got >= want[i as usize], "{n}: page {} still draws", i + 1);
        }
    }
}
