//! TL.5: measurement data and appearance (PLAN-TOOLS 4; AUDIT F2-F7). The test PDF is built in code
//! with the dictionaries the desktop app writes (desktop src/engine/mu.ts setSpec 2431-2464, the
//! measure tools in src/ui/Viewer.tsx 1132-1162, Root /GCCData 6354-6365): one of each measure kind and
//! a /GCCData with a page scale, an all-pages scale, a viewport and a key the engine does not know.

mod common;

use std::path::PathBuf;
use std::time::Duration;

use common::{build_pdf, obj, serial, write_tmp};
use greenline_engine::api::{AnnotData, AnnotId, AnnotKind, EditOp, EditStep, Event, Measure, Request};
use greenline_engine::edit::Editor;
use greenline_engine::worker::Engine;
use greenline_engine::Doc;
use mupdf::pdf::PdfDocument;

const GCC_DATA: &str = r#"{"scales":{"0":{"k":0.00035277777777777776,"label":"1:100"},"*":{"k":0.00017638888888888888,"label":"1:50","imperial":false}},"viewports":{"0":[{"rect":[400,500,560,700],"scale":{"k":0.000017638888888888888,"label":"1:5"},"name":"Detail A"}]},"zz":{"keep":[1,2,"x"]}}"#;

/// The desktop's measurement dictionaries (no appearance streams: MuPDF makes its own on open).
fn desktop_pdf(name: &str) -> PathBuf {
    let common = "/Type /Annot /F 4 /P 3 0 R /C [0 0 0] /CA 1 /BS << /W 0.75 >>";
    write_tmp(
        name,
        &build_pdf(&[
            obj(format!("<< /Type /Catalog /Pages 2 0 R /GCCData ({GCC_DATA}) >>")),
            obj("<< /Type /Pages /Count 1 /Kids [3 0 R] >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] /Annots [4 0 R 5 0 R 6 0 R 7 0 R] >>"),
            obj(format!(
                "<< /Subtype /Line {common} /Rect [90 490 410 510] /L [100 500 400 500] /LE [/OpenArrow /OpenArrow] /NM (desk-length) \
                 /Contents (10.583 m) /Subj (Length) /GCCKind /measure-length /GCCLabel /auto /GCCFmt ({{\"unit\":\"auto\"}}) /GCCSize 12 >>"
            )),
            obj(format!(
                "<< /Subtype /PolyLine {common} /Rect [90 290 410 410] /Vertices [100 300 250 400 400 300] /NM (desk-poly) \
                 /Contents (12.731 m) /Subj (Polylength) /GCCKind /measure-polylength /GCCLabel /auto /GCCFmt ({{\"unit\":\"m\",\"dm\":2}}) /GCCSize 10 >>"
            )),
            obj(format!(
                "<< /Subtype /Polygon {common} /IC [1 1 0] /Rect [490 90 710 310] /Vertices [500 100 700 100 700 300 500 300] /NM (desk-area) \
                 /Contents (4.978 m\\262 \\267 P 9.878 m) /Subj (Area) /GCCKind /measure-area /GCCLabel /auto /GCCFmt ({{}}) /GCCSize 14 /GCCGroup (Level 2) >>"
            )),
            obj(format!(
                "<< /Subtype /Polygon {common} /Rect [90 90 310 210] /Vertices [100 100 300 100 300 200] /NM (desk-perim) \
                 /Contents (Wall W1) /Subj (Perimeter) /GCCKind /measure-perimeter /GCCFmt ({{}}) /GCCSize 12 >>"
            )),
        ]),
    )
}

fn recv(e: &Engine) -> Event {
    loop {
        match e.events().recv_timeout(Duration::from_secs(60)).expect("event") {
            Event::Progress { .. } => continue,
            ev => return ev,
        }
    }
}

#[test]
fn annots_report_the_desktop_measurement_data() {
    let _g = serial();
    let doc = Doc::open(desktop_pdf("measure-read.pdf")).unwrap();
    let ed = Editor::new(&doc).unwrap();
    let items = ed.annots(&doc, 0).unwrap();
    let m = |i: usize| items[i].data.measure.clone().unwrap_or_else(|| panic!("item {i} has no measurement data"));
    assert_eq!(items.len(), 4);
    assert_eq!((items[0].data.kind, m(0).kind.as_str()), (AnnotKind::Line, "measure-length"));
    assert_eq!((items[1].data.kind, m(1).kind.as_str()), (AnnotKind::PolyLine, "measure-polylength"));
    assert_eq!((items[2].data.kind, m(2).kind.as_str()), (AnnotKind::Polygon, "measure-area"));
    assert_eq!((items[3].data.kind, m(3).kind.as_str()), (AnnotKind::Polygon, "measure-perimeter"));
    assert_eq!(items[0].data.text, "10.583 m");
    assert_eq!(items[2].data.text, "4.978 m\u{b2} \u{b7} P 9.878 m", "PDFDocEncoding text, superscript two and middle dot");
    assert_eq!(m(0).fmt, r#"{"unit":"auto"}"#);
    assert_eq!(m(1).fmt, r#"{"unit":"m","dm":2}"#);
    assert!(m(0).auto_label && m(1).auto_label && m(2).auto_label);
    assert!(!m(3).auto_label, "a label typed by hand has no /GCCLabel /auto");
    assert_eq!((m(0).size, m(1).size, m(2).size), (12.0, 10.0, 14.0));
    assert_eq!((m(0).subject.as_str(), m(2).group.as_str()), ("Length", "Level 2"));
}

#[test]
fn the_scale_string_comes_back_unchanged_and_unknown_keys_survive_an_engine_write() {
    let _g = serial();
    let path = desktop_pdf("measure-scales.pdf");
    let e = Engine::start().unwrap();
    e.send(Request::Open { path: path.to_string_lossy().into_owned(), journal: None, password: None });
    assert!(matches!(recv(&e), Event::Opened { .. }));
    e.send(Request::Scales);
    assert_eq!(recv(&e), Event::Scales { json: Some(GCC_DATA.to_string()) }, "exactly the stored string");

    // The engine sets the page scales (one undo step); viewports and the unknown key stay as they were.
    let scales = r#"{"0":{"k":0.0007055555555555556,"label":"1:200"}}"#;
    e.send(Request::Edit { seq: 1, step: EditStep { ops: vec![EditOp::SetScales { json: scales.into() }] } });
    assert!(matches!(recv(&e), Event::Edited { seq: 1, page: -1, .. }));
    e.send(Request::Scales);
    let Event::Scales { json: Some(now) } = recv(&e) else { panic!("Scales") };
    assert!(now.contains(&format!(r#""scales":{scales}"#)), "new scales written: {now}");
    assert!(now.contains(r#""viewports":{"0":[{"rect":[400,500,560,700],"scale":{"k":0.000017638888888888888,"label":"1:5"},"name":"Detail A"}]}"#), "viewports kept: {now}");
    assert!(now.contains(r#""zz":{"keep":[1,2,"x"]}"#), "unknown key kept: {now}");
    assert!(!now.contains("1:100"), "old scales replaced");
    // undo puts the very same string back
    e.send(Request::Undo);
    assert!(matches!(recv(&e), Event::Edited { .. }));
    e.send(Request::Scales);
    assert_eq!(recv(&e), Event::Scales { json: Some(GCC_DATA.to_string()) });
    e.shutdown();
}

fn measured_line() -> AnnotData {
    let mut d = AnnotData::new(AnnotKind::Line);
    d.points = vec![[100.0, 200.0], [500.0, 200.0]];
    d.color = [0.0, 0.0, 0.0];
    d.width = 0.75;
    d.arrow = true;
    d.text = "14.111 m".into();
    d.measure = Some(Measure {
        kind: "measure-length".into(),
        fmt: r#"{"unit":"auto"}"#.into(),
        size: 24.0,
        auto_label: true,
        group: String::new(),
        subject: "Length".into(),
    });
    d
}

/// The annotation object `name` on page 0 of `pdf`.
fn annot_obj(pdf: &PdfDocument, name: &str) -> mupdf::pdf::PdfObject {
    let p = pdf.load_pdf_page(0).unwrap();
    for a in p.annotations() {
        let o = a.object();
        if o.get_dict("NM").unwrap().map(|n| n.as_string().unwrap()) == Some(name.to_string()) {
            return o.resolve().unwrap().unwrap();
        }
    }
    panic!("no annotation {name}");
}

#[test]
fn an_engine_measurement_has_the_desktop_keys_and_a_helvetica_bold_label() {
    let _g = serial();
    let src = desktop_pdf("measure-make.pdf");
    let doc = Doc::open(&src).unwrap();
    let mut ed = Editor::new(&doc).unwrap();
    ed.apply(&doc, EditStep { ops: vec![EditOp::Add { page: 0, name: "gl-00000000000000aa".into(), data: measured_line() }] }).unwrap();
    // read back as data
    let mine = ed.annots(&doc, 0).unwrap().into_iter().find(|i| i.id == AnnotId::Name("gl-00000000000000aa".into())).unwrap();
    assert_eq!(mine.data.measure, measured_line().measure);
    assert_eq!(mine.data.text, "14.111 m");

    let out = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("measure-make-saved.pdf");
    std::fs::write(&out, b"").unwrap();
    doc.save_incremental(&out).unwrap();
    let saved = PdfDocument::open(out.to_str().unwrap()).unwrap();
    let theirs = annot_obj(&saved, "desk-length");
    let ours = annot_obj(&saved, "gl-00000000000000aa");
    // the same GCC keys and Subj, with the same value types (F6)
    for key in ["GCCKind", "GCCLabel", "GCCFmt", "GCCSize", "Subj", "Contents"] {
        let (a, b) = (theirs.get_dict(key).unwrap().unwrap(), ours.get_dict(key).unwrap().unwrap());
        let ty = |o: &mupdf::pdf::PdfObject| (o.is_name().unwrap(), o.is_string().unwrap(), o.is_number().unwrap());
        assert_eq!(ty(&a), ty(&b), "/{key}: desktop and engine value types differ");
    }
    assert_eq!(ours.get_dict("GCCKind").unwrap().unwrap().as_name().unwrap(), b"measure-length");
    assert_eq!(ours.get_dict("GCCLabel").unwrap().unwrap().as_name().unwrap(), b"auto");
    assert_eq!(ours.get_dict("GCCFmt").unwrap().unwrap().as_string().unwrap(), r#"{"unit":"auto"}"#);
    assert_eq!(ours.get_dict("GCCSize").unwrap().unwrap().as_float().unwrap(), 24.0);

    // its appearance draws the label in Helvetica-Bold, not embedded
    let n = ours.get_dict("AP").unwrap().unwrap().get_dict("N").unwrap().unwrap();
    let font = n.get_dict("Resources").unwrap().unwrap().get_dict("Font").unwrap().unwrap().get_dict("FL").unwrap().unwrap();
    assert_eq!(font.get_dict("BaseFont").unwrap().unwrap().as_name().unwrap(), b"Helvetica-Bold");
    assert!(font.get_dict("FontDescriptor").unwrap().is_none(), "a standard font: nothing embedded");

    // dark pixels where the label goes: centred on the line's middle (300, 200), 0.33 x size above it
    let fresh = Doc::open(&out).unwrap();
    let img = fresh.build_display_list(0).unwrap().list.render_region_cookie(2.0, 0, 0, 1684, 1190, None).unwrap().image;
    let dark = common::dark_in(&img, 2 * 250, 2 * 175, 2 * 350, 2 * 200);
    assert!(dark > 300, "the label's text is drawn (dark pixels {dark})");
    // and the white box behind it hides the line under the text
    let under_line_left = common::dark_in(&img, 2 * 150, 2 * 199, 2 * 200, 2 * 201);
    assert!(under_line_left > 20, "the line itself is drawn away from the label");
}
