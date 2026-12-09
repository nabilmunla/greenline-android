//! TL.0 proof 1: text set in a standard (non-embedded) font is drawn. Text boxes and measurement labels
//! use Helvetica / Helvetica-Bold without embedding them (desktop F7), and plain sheets do the same.

mod common;

use common::{build_pdf, dark_in, obj, serial, stream, write_tmp};
use greenline_engine::Doc;

/// One 612 x 792 page with `text` at 48 pt in the non-embedded Type1 font `base` (no /FontFile, no
/// /Widths), baseline at y = 600 (PDF space), starting at x = 72.
fn text_page(name: &str, base: &str, text: &str) -> std::path::PathBuf {
    let content = format!("BT /F1 48 Tf 72 600 Td ({text}) Tj ET\n");
    write_tmp(
        name,
        &build_pdf(&[
            obj("<< /Type /Catalog /Pages 2 0 R >>"),
            obj("<< /Type /Pages /Count 1 /Kids [3 0 R] >>"),
            obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>"),
            stream("<< >>", content.into_bytes()),
            obj(format!("<< /Type /Font /Subtype /Type1 /BaseFont /{base} >>")),
        ]),
    )
}

fn text_is_drawn(base: &str) {
    let _g = serial();
    let path = text_page(&format!("font-{base}.pdf"), base, "GREENLINE 0.2");
    let doc = Doc::open(&path).expect("open");
    // 612 pt -> 1224 px: 2 px per point. The glyphs sit between the baseline (792 - 600 = 192 pt from the
    // top) and the cap height (about 35 pt above it): pixel rows 300..400, columns 144..900.
    let img = doc.render_fit(0, 1224).expect("render").image;
    let dark = dark_in(&img, 144, 300, 900, 400);
    // "GREENLINE 0.2" at 48 pt fills thousands of pixels; nothing drawn is 0.
    assert!(dark > 5_000, "{base}: only {dark} dark pixels where the text is (font not drawn)");
    // Nothing dark far from the text.
    assert_eq!(dark_in(&img, 0, 600, 1224, 1584), 0, "{base}: dark pixels away from the text");
}

#[test]
fn helvetica_not_embedded_is_drawn() {
    text_is_drawn("Helvetica");
}

#[test]
fn helvetica_bold_not_embedded_is_drawn() {
    text_is_drawn("Helvetica-Bold");
}
