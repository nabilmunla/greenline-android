//! TL.3: the journal of unsaved work (PLAN-TOOLS 3.5). Synthetic PDFs built in code; each test uses
//! its own journal folder under the test tmp dir.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{build_pdf, obj, serial, stream, write_tmp};
use greenline_engine::api::{AnnotData, AnnotItem, AnnotKind, EditOp, EditStep, Event, Request};
use greenline_engine::edit::Editor;
use greenline_engine::journal::{Fingerprint, Journal, Record};
use greenline_engine::worker::Engine;
use greenline_engine::Doc;

fn two_pages(name: &str, mark: u8) -> PathBuf {
    let content = format!("0 0 1 rg 100 100 200 100 re f % {}\n", mark as char).into_bytes();
    write_tmp(
        name,
        &build_pdf(&[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Count 2 /Kids [4 0 R 5 0 R] >>"),
            stream("<< >>", content),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 3 0 R >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 3 0 R >>"),
        ]),
    )
}

fn journal_dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn recv(engine: &Engine) -> Event {
    loop {
        match engine.events().recv_timeout(Duration::from_secs(60)).expect("event") {
            Event::Progress { .. } => continue,
            e => return e,
        }
    }
}

/// Open `path` with the journal folder `dir`: (steps restored, or None when no `Restored` came).
fn open(engine: &Engine, path: &Path, dir: &Path) -> Option<u32> {
    engine.send(Request::Open { path: path.to_string_lossy().into_owned(), journal: Some(dir.to_string_lossy().into_owned()), password: None });
    assert!(matches!(recv(engine), Event::Opened { .. }));
    engine.send(Request::Annots { page: 0 });
    match recv(engine) {
        Event::Restored { steps } => {
            assert!(matches!(recv(engine), Event::Annots { .. }));
            Some(steps)
        }
        Event::Annots { .. } => None,
        e => panic!("unexpected {e:?}"),
    }
}

fn annots(engine: &Engine, page: i32) -> Vec<AnnotItem> {
    engine.send(Request::Annots { page });
    match recv(engine) {
        Event::Annots { items, .. } => items,
        e => panic!("Annots expected, got {e:?}"),
    }
}

fn edit(engine: &Engine, seq: u64, step: EditStep) {
    engine.send(Request::Edit { seq, step });
    match recv(engine) {
        Event::Edited { seq: s, .. } => assert_eq!(s, seq),
        e => panic!("Edited expected, got {e:?}"),
    }
}

fn line(y: f32) -> AnnotData {
    let mut d = AnnotData::new(AnnotKind::Line);
    d.points = vec![[100.0, y], [300.0, y + 20.0]];
    d.color = [1.0, 0.0, 0.0];
    d.width = 2.0;
    d
}

fn note(text: &str) -> AnnotData {
    let mut d = AnnotData::new(AnnotKind::Text);
    d.rect = [400.0, 400.0, 420.0, 420.0];
    d.text = text.into();
    d
}

fn add(page: i32, data: AnnotData) -> EditStep {
    EditStep { ops: vec![EditOp::Add { page, name: String::new(), data }] }
}

/// Three steps: a line, a note on page 2, the line moved.
fn three_steps(engine: &Engine) -> Vec<AnnotItem> {
    edit(engine, 1, add(0, line(100.0)));
    edit(engine, 2, add(1, note("Snag 7: check the fixing")));
    let id = annots(engine, 0)[0].id.clone();
    edit(engine, 3, EditStep { ops: vec![EditOp::Change { page: 0, id, data: line(300.0) }] });
    annots(engine, 0)
}

#[test]
fn unsaved_work_comes_back_after_the_engine_is_dropped_and_undo_still_works() {
    let _g = serial();
    let pdf = two_pages("journal-back.pdf", b'a');
    let dir = journal_dir("journal-back");
    let e = Engine::start().unwrap();
    assert_eq!(open(&e, &pdf, &dir), None, "nothing to restore the first time");
    let before = three_steps(&e);
    let notes = annots(&e, 1);
    drop(e); // no save, no close: as if the app were killed

    let e = Engine::start().unwrap();
    assert_eq!(open(&e, &pdf, &dir), Some(3), "three steps restored");
    assert_eq!(annots(&e, 0), before, "page 1 as it was");
    assert_eq!(annots(&e, 1), notes, "the note and its text are back");
    e.send(Request::Undo);
    assert!(matches!(recv(&e), Event::Edited { .. }));
    let undone = annots(&e, 0);
    assert_eq!(undone.len(), 1);
    assert!((undone[0].data.points[0][1] - 100.0).abs() < 0.05, "undo puts the line back where it was first drawn");
    // and the undo itself is in the journal
    drop(e);
    let e = Engine::start().unwrap();
    assert_eq!(open(&e, &pdf, &dir), Some(4));
    assert!((annots(&e, 0)[0].data.points[0][1] - 100.0).abs() < 0.05);
}

#[test]
fn a_journal_cut_in_its_last_record_restores_all_earlier_steps() {
    let _g = serial();
    let pdf = two_pages("journal-cut.pdf", b'b');
    let dir = journal_dir("journal-cut");
    let e = Engine::start().unwrap();
    open(&e, &pdf, &dir);
    edit(&e, 1, add(0, line(100.0)));
    edit(&e, 2, add(1, note("first")));
    let after_two = (annots(&e, 0), annots(&e, 1));
    edit(&e, 3, add(0, line(500.0)));
    drop(e);

    let j = Journal::path_for(&dir, Fingerprint::of_path(&pdf).unwrap());
    let len = std::fs::metadata(&j).unwrap().len();
    std::fs::OpenOptions::new().write(true).open(&j).unwrap().set_len(len - 5).unwrap();

    let e = Engine::start().unwrap();
    assert_eq!(open(&e, &pdf, &dir), Some(2), "the cut record is ignored, the two before it restored");
    assert_eq!((annots(&e, 0), annots(&e, 1)), after_two);
    // new work goes on after the good records
    edit(&e, 4, add(0, line(600.0)));
    drop(e);
    let e = Engine::start().unwrap();
    assert_eq!(open(&e, &pdf, &dir), Some(3));
    assert_eq!(annots(&e, 0).len(), 2);
}

#[test]
fn a_different_file_of_the_same_size_is_not_given_the_journal() {
    let _g = serial();
    let a = two_pages("journal-same-a.pdf", b'a');
    let b = two_pages("journal-same-b.pdf", b'b');
    assert_eq!(std::fs::metadata(&a).unwrap().len(), std::fs::metadata(&b).unwrap().len());
    let dir = journal_dir("journal-same");
    let e = Engine::start().unwrap();
    open(&e, &a, &dir);
    edit(&e, 1, add(0, line(100.0)));
    drop(e);
    let e = Engine::start().unwrap();
    assert_eq!(open(&e, &b, &dir), None, "no journal for another file");
    assert!(annots(&e, 0).is_empty());
    assert_eq!(open(&e, &a, &dir), Some(1), "the first file still has it");
}

#[test]
fn after_a_save_the_journal_is_empty_and_keyed_to_the_saved_bytes() {
    let _g = serial();
    let pdf = two_pages("journal-save.pdf", b'c');
    let dir = journal_dir("journal-save");
    let fp = Fingerprint::of_path(&pdf).unwrap();
    let doc = Doc::open(&pdf).unwrap();
    let mut ed = Editor::new(&doc).unwrap();
    let (mut j, old) = Journal::open(&dir, fp).unwrap();
    assert!(old.is_empty());
    for s in [add(0, line(100.0)), add(1, note("saved"))] {
        ed.apply(&doc, s).unwrap();
        j.append(&Record::Step(ed.last_step().unwrap())).unwrap();
    }
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("journal-save-out.pdf");
    std::fs::write(&out, b"").unwrap();
    doc.save_incremental(&out).unwrap();
    let saved = Fingerprint::of_path(&out).unwrap();
    j.rekey(saved).unwrap();
    assert_eq!(j.fingerprint(), saved);

    let (_, recs) = Journal::open(&dir, saved).unwrap();
    assert!(recs.is_empty(), "the saved file's journal is empty");
    let (_, recs) = Journal::open(&dir, fp).unwrap();
    assert_eq!(recs.len(), 2, "the old journal stays until the save has fully finished");
    Journal::remove(&dir, fp).unwrap();
    assert!(!Journal::path_for(&dir, fp).exists());

    // the saved file opens with its markups from the file, nothing restored
    let e = Engine::start().unwrap();
    assert_eq!(open(&e, &out, &dir), None);
    assert_eq!(annots(&e, 0).len(), 1);
    assert_eq!(annots(&e, 1)[0].data.text, "saved");
}
