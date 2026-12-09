//! Measurement labels (TL.5, PLAN-TOOLS 4, AUDIT F5-F7): a port of the desktop app's
//! `labelAppearance` and `endOps` (desktop src/engine/mu.ts 2596-2743), so a measurement made on the
//! phone looks the same there and in other PDF programs.
//!
//! The annotation's own appearance (MuPDF's, `X0`) is wrapped in a new form that also draws, in the
//! page's own (unrotated) user space: for a measured length its two ends sized from the number, a
//! white box (85 % opaque) and the number in Helvetica-Bold (a standard font, not embedded), centred
//! at the middle of the line (0.33 x size above it) or at the centroid of an area. Widths come from
//! the standard Helvetica-Bold metrics (WinAnsi), as a table: no font file is read.
//!
//! Also the small JSON splice used for `Root /GCCData` (the engine is JSON-free otherwise): only the
//! top-level `scales` member is replaced; every other member is kept byte for byte.

use mupdf::pdf::{PdfDocument, PdfObject};

use crate::{Error, Result};

type Pt = [f32; 2];

/// Helvetica-Bold advance widths (1/1000 em) for WinAnsi codes 32..=126 (Adobe's standard metrics).
const HB_ASCII: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, // space .. /
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, // 0-9
    333, 333, 584, 584, 584, 611, 975, // : ; < = > ? @
    722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, // A-Z
    333, 278, 333, 584, 556, 333, // [ \ ] ^ _ `
    556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, // a-z
    389, 280, 389, 584, // { | } ~
];

/// A character as its WinAnsi byte (the label font's encoding), with its Helvetica-Bold width.
fn winansi(c: char) -> (u8, u16) {
    match c {
        ' '..='~' => (c as u8, HB_ASCII[c as usize - 32]),
        '\u{b0}' => (0xb0, 400), // degree
        '\u{b2}' => (0xb2, 333), // superscript two
        '\u{b3}' => (0xb3, 333), // superscript three
        '\u{b7}' => (0xb7, 278), // middle dot
        '\u{d7}' => (0xd7, 584), // multiplication sign
        '\u{2032}' | '\u{2019}' => (0x92, 278), // prime / right quote
        '\u{2033}' | '\u{201d}' => (0x94, 500), // double prime / right double quote
        _ => (b'?', 611),
    }
}

/// Width of `s` in Helvetica-Bold at `size` points.
pub fn text_width(s: &str, size: f32) -> f32 {
    s.chars().map(|c| winansi(c).1 as f32).sum::<f32>() * size / 1000.0
}

/// `s` as a PDF literal string in WinAnsi bytes.
fn pdf_string(s: &str) -> Vec<u8> {
    let mut out = vec![b'('];
    for c in s.chars() {
        let b = winansi(c).0;
        if matches!(b, b'(' | b')' | b'\\') {
            out.push(b'\\');
        }
        out.push(b);
    }
    out.push(b')');
    out
}

fn n(v: f32) -> String {
    let s = format!("{:.3}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() {
        "0".into()
    } else {
        s.into()
    }
}

/// Row-vector matrix product: first `a`, then `b`.
fn mul(a: [f32; 6], b: [f32; 6]) -> [f32; 6] {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

fn invert(m: [f32; 6]) -> [f32; 6] {
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-12 {
        return [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    }
    let (a, b, c, d) = (m[3] / det, -m[1] / det, -m[2] / det, m[0] / det);
    [a, b, c, d, -m[4] * a - m[5] * c, -m[4] * b - m[5] * d]
}

fn apply(m: [f32; 6], p: Pt) -> Pt {
    [m[0] * p[0] + m[2] * p[1] + m[4], m[1] * p[0] + m[3] * p[1] + m[5]]
}

/// A measured length's ends: points, ending names, line width, opacity (desktop `Ends`).
pub struct Ends {
    pub a: Pt,
    pub b: Pt,
    pub le: [String; 2],
    pub lw: f32,
    pub op: f32,
}

/// desktop `endOps`: the line endings sized from the number, in PDF operators (points through `to_u`),
/// and the points they reach.
fn end_ops(e: &Ends, size: f32, pen: f32, to_u: &dyn Fn(Pt) -> Pt) -> (Vec<String>, Vec<Pt>) {
    let (dx, dy) = (e.b[0] - e.a[0], e.b[1] - e.a[1]);
    let len = dx.hypot(dy);
    if len < 1e-6 {
        return (Vec::new(), Vec::new());
    }
    let (ux, uy) = (dx / len, dy / len);
    let (nx, ny) = (-uy, ux);
    let bw = e.lw.max(0.0);
    let l = (size * 0.9).max(bw * 4.0).min(len * 0.45);
    let h = l * 0.38;
    let t = (size * 0.6).max(bw * 2.5);
    let tick = format!("{} w", n(pen.max((pen * 1.8).min(size * 0.2)).max(size * 0.06)));
    let mut ops = Vec::new();
    let mut pts = Vec::new();
    let mut p = |q: Pt| {
        let u = to_u(q);
        pts.push(u);
        format!("{} {}", n(u[0]), n(u[1]))
    };
    for i in 0..2 {
        let tip = if i == 1 { e.b } else { e.a };
        let s = if i == 1 { -1.0 } else { 1.0 };
        let back = [tip[0] + ux * l * s, tip[1] + uy * l * s];
        let w1 = [back[0] + nx * h, back[1] + ny * h];
        let w2 = [back[0] - nx * h, back[1] - ny * h];
        match e.le[i].as_str() {
            "OpenArrow" => ops.push(format!("{} m {} l {} l S", p(w1), p(tip), p(w2))),
            "ClosedArrow" => ops.push(format!("{} m {} l {} l h b", p(w1), p(tip), p(w2))),
            "Circle" => {
                let r = (size * 0.22).max(bw * 1.2);
                let k = r * 0.5523;
                let c = |x: f32, y: f32| [tip[0] + x, tip[1] + y];
                ops.push(format!(
                    "{} m {} {} {} c {} {} {} c {} {} {} c {} {} {} c h f",
                    p(c(r, 0.0)),
                    p(c(r, k)),
                    p(c(k, r)),
                    p(c(0.0, r)),
                    p(c(-k, r)),
                    p(c(-r, k)),
                    p(c(-r, 0.0)),
                    p(c(-r, -k)),
                    p(c(-k, -r)),
                    p(c(0.0, -r)),
                    p(c(k, -r)),
                    p(c(r, -k)),
                    p(c(r, 0.0))
                ));
            }
            "Butt" => ops.push(format!("q {tick} {} m {} l S Q", p([tip[0] + nx * t, tip[1] + ny * t]), p([tip[0] - nx * t, tip[1] - ny * t]))),
            "Slash" => {
                let (tx, ty) = ((ux + nx) * std::f32::consts::FRAC_1_SQRT_2 * t, (uy + ny) * std::f32::consts::FRAC_1_SQRT_2 * t);
                ops.push(format!("q {tick} {} m {} l S Q", p([tip[0] - tx, tip[1] - ty]), p([tip[0] + tx, tip[1] + ty])));
            }
            _ => {}
        }
    }
    (ops, pts)
}

/// Where the desktop puts the number (page space): the centroid of an area or perimeter outline, else
/// the middle of the middle segment, 0.33 x size above it. None if there are not two points.
pub fn label_at(kind: &str, v: &[Pt], size: f32) -> Option<Pt> {
    if v.len() < 2 {
        return None;
    }
    if kind == "measure-area" || kind == "measure-perimeter" {
        let (mut a, mut cx, mut cy) = (0.0f32, 0.0f32, 0.0f32);
        for i in 0..v.len() {
            let (p0, p1) = (v[i], v[(i + 1) % v.len()]);
            let c = p0[0] * p1[1] - p1[0] * p0[1];
            a += c;
            cx += (p0[0] + p1[0]) * c;
            cy += (p0[1] + p1[1]) * c;
        }
        return Some(if a.abs() > 1e-6 {
            [cx / (3.0 * a), cy / (3.0 * a)]
        } else {
            let k = v.len() as f32;
            [v.iter().map(|p| p[0]).sum::<f32>() / k, v.iter().map(|p| p[1]).sum::<f32>() / k]
        });
    }
    let k = (v.len() - 1) / 2;
    Some([(v[k][0] + v[k + 1][0]) / 2.0, (v[k][1] + v[k + 1][1]) / 2.0 - size * 0.33])
}

fn rect_of(o: Option<PdfObject>, dflt: [f32; 4]) -> Result<[f32; 4]> {
    let Some(o) = o else { return Ok(dflt) };
    let mut r = dflt;
    for (i, v) in r.iter_mut().enumerate() {
        if let Some(x) = o.get_array(i as i32)? {
            *v = x.as_float()?;
        }
    }
    Ok(r)
}

fn mat_of(o: Option<PdfObject>) -> Result<[f32; 6]> {
    let Some(o) = o else { return Ok([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]) };
    let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for (i, v) in m.iter_mut().enumerate() {
        if let Some(x) = o.get_array(i as i32)? {
            *v = x.as_float()?;
        }
    }
    Ok(m)
}

extern "C" {
    /// csrc/annot.c: wrap /AP /N of the annotation object in a new form drawing `ops`; codes only.
    fn gl_pdf_label_ap(
        ctx: *mut mupdf_sys::fz_context,
        annot: *mut mupdf_sys::pdf_obj,
        ops: *const u8,
        len: usize,
        bbox: *const f32,
        opacity: f32,
    ) -> i32;
}

// `PdfObject` is `struct PdfObject { inner: *mut pdf_obj }` (mupdf 0.8.0, src/pdf/object.rs).
const _: () = assert!(std::mem::size_of::<PdfObject>() == std::mem::size_of::<*mut mupdf_sys::pdf_obj>());

/// desktop `labelAppearance`: wrap the annotation's appearance (`obj`'s /AP /N, made by MuPDF) in a new
/// form that adds `lines` at `at` (page space) in Helvetica-Bold `size` pt, colour `col`, with a white
/// box behind, and the ends of a measured length. `ctm` is the page's transform (PDF user space ->
/// page space). Sets /AP and /Rect, then marks the object clean (MuPDF would otherwise make its own
/// appearance again at its next update). Nothing happens if the annotation has no appearance.
#[allow(clippy::too_many_arguments)]
pub fn label_appearance(_pdf: &PdfDocument, obj: &PdfObject, ctm: [f32; 6], lines: &[&str], at: Pt, size: f32, col: [f32; 3], ends: Option<&Ends>) -> Result<()> {
    let Some(ap) = obj.get_dict("AP")?.and_then(|a| a.get_dict("N").ok().flatten()) else { return Ok(()) };
    if ap.get_dict("BBox")?.is_none() {
        return Ok(()); // not a form
    }
    let ci = invert(ctm);
    let to_u = |p: Pt| apply(ci, p);
    let r = rect_of(obj.get_dict("Rect")?, [0.0, 0.0, 1.0, 1.0])?;
    let bb = rect_of(ap.get_dict("BBox")?, [0.0, 0.0, 1.0, 1.0])?;
    let mx = mat_of(ap.get_dict("Matrix")?)?;
    let cs: Vec<Pt> = [[bb[0], bb[1]], [bb[2], bb[1]], [bb[2], bb[3]], [bb[0], bb[3]]].iter().map(|c| apply(mx, *c)).collect();
    let fold = |f: fn(f32, f32) -> f32, i: usize, init: f32| cs.iter().fold(init, |m, c| f(m, c[i]));
    let (tx0, tx1) = (fold(f32::min, 0, f32::MAX), fold(f32::max, 0, f32::MIN));
    let (ty0, ty1) = (fold(f32::min, 1, f32::MAX), fold(f32::max, 1, f32::MIN));
    let (rx0, ry0, rx1, ry1) = (r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3]));
    let sx = (rx1 - rx0) / (tx1 - tx0).max(1e-6);
    let sy = (ry1 - ry0) / (ty1 - ty0).max(1e-6);
    let a0 = [sx, 0.0, 0.0, sy, rx0 - tx0 * sx, ry0 - ty0 * sy];

    let lh = size * 1.15;
    let widths: Vec<f32> = lines.iter().map(|l| text_width(l, size)).collect();
    let tw = widths.iter().cloned().fold(0.0, f32::max);
    let bx0 = at[0] - tw / 2.0;
    let by0 = at[1] - lines.len() as f32 * lh / 2.0;
    let bh = lines.len() as f32 * lh;
    let ub: Vec<Pt> = [[bx0 - 2.0, by0 - 1.0], [bx0 + tw + 2.0, by0 - 1.0], [bx0 + tw + 2.0, by0 + bh + 1.0], [bx0 - 2.0, by0 + bh + 1.0]]
        .iter()
        .map(|p| to_u(*p))
        .collect();
    let mut ops: Vec<Vec<u8>> = vec![format!("q {} cm /X0 Do Q", a0.iter().map(|v| n(*v)).collect::<Vec<_>>().join(" ")).into_bytes()];
    let colour = col.iter().map(|v| n(*v)).collect::<Vec<_>>().join(" ");
    let mut end_pts: Vec<Pt> = Vec::new();
    if let Some(e) = ends {
        let lw = if e.lw > 0.0 { e.lw.max(0.05) } else { 0.05 };
        let (eo, ep) = end_ops(e, size, lw, &to_u);
        if !eo.is_empty() {
            let gs = if e.op < 1.0 { " /GSo gs" } else { "" };
            ops.push(format!("q{gs} {colour} RG {colour} rg {} w 1 J 1 j [] 0 d", n(lw)).into_bytes());
            ops.extend(eo.into_iter().map(String::into_bytes));
            ops.push(b"Q".to_vec());
            let pad = lw.max(size * 0.2);
            end_pts = ep.iter().flat_map(|p| [[p[0] - pad, p[1] - pad], [p[0] + pad, p[1] + pad]]).collect();
        }
    }
    let boxp = ub.iter().enumerate().map(|(i, p)| format!("{} {} {}", n(p[0]), n(p[1]), if i > 0 { "l" } else { "m" })).collect::<Vec<_>>().join(" ");
    ops.push(format!("q /GSb gs 1 1 1 rg {boxp} h f Q").into_bytes());
    ops.push(format!("BT {colour} rg /FL 1 Tf").into_bytes());
    for (i, l) in lines.iter().enumerate() {
        let x = at[0] - widths[i] / 2.0;
        let y = by0 + lh * i as f32 + size * 0.88;
        let tm = mul([size, 0.0, 0.0, -size, x, y], ci);
        let mut line = format!("{} Tm ", tm.iter().map(|v| n(*v)).collect::<Vec<_>>().join(" ")).into_bytes();
        line.extend(pdf_string(l));
        line.extend_from_slice(b" Tj");
        ops.push(line);
    }
    ops.push(b"ET".to_vec());
    let xs = [rx0, rx1].into_iter().chain(ub.iter().map(|p| p[0])).chain(end_pts.iter().map(|p| p[0]));
    let ys = [ry0, ry1].into_iter().chain(ub.iter().map(|p| p[1])).chain(end_pts.iter().map(|p| p[1]));
    let (xs, ys): (Vec<f32>, Vec<f32>) = (xs.collect(), ys.collect());
    let nb = [
        xs.iter().cloned().fold(f32::MAX, f32::min),
        ys.iter().cloned().fold(f32::MAX, f32::min),
        xs.iter().cloned().fold(f32::MIN, f32::max),
        ys.iter().cloned().fold(f32::MIN, f32::max),
    ];
    let op = match ends {
        Some(e) if e.op < 1.0 => e.op.max(0.0),
        _ => 1.0,
    };
    let mut body: Vec<u8> = Vec::new();
    for (i, o) in ops.iter().enumerate() {
        if i > 0 {
            body.push(b'\n');
        }
        body.extend_from_slice(o);
    }
    // SAFETY: the pointer is the object's own (size assert above), borrowed for the call; the C side
    // catches every MuPDF error.
    let raw: *mut mupdf_sys::pdf_obj = unsafe { std::mem::transmute_copy(obj) };
    let code = unsafe { gl_pdf_label_ap(crate::guard::ctx(), raw, body.as_ptr(), body.len(), nb.as_ptr(), op) };
    match code {
        0 | 1 => Ok(()),
        _ => Err(Error::Invalid("E_LABEL_FAILED")),
    }
}

// ---------------------------------------------------------------------------------------------
// /GCCData: replace the top-level "scales" member, keep the rest

/// The top-level members of a JSON object as (raw key text with quotes, raw value text). None if `s`
/// is not an object this scanner understands.
fn members(s: &str) -> Option<Vec<(String, String)>> {
    let b = s.as_bytes();
    let mut i = 0;
    let ws = |i: &mut usize| {
        while *i < b.len() && (b[*i] as char).is_ascii_whitespace() {
            *i += 1;
        }
    };
    let string_end = |mut i: usize| -> Option<usize> {
        // b[i] == '"'
        i += 1;
        while i < b.len() {
            match b[i] {
                b'\\' => i += 2,
                b'"' => return Some(i + 1),
                _ => i += 1,
            }
        }
        None
    };
    ws(&mut i);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        ws(&mut i);
        match b.get(i)? {
            b'}' => break,
            b'"' => {}
            _ => return None,
        }
        let ke = string_end(i)?;
        let key = s[i..ke].to_string();
        i = ke;
        ws(&mut i);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i += 1;
        ws(&mut i);
        let vs = i;
        let mut depth = 0i32;
        while i < b.len() {
            match b[i] {
                b'"' => {
                    i = string_end(i)?;
                    continue;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' if depth > 0 => depth -= 1,
                b',' | b'}' if depth == 0 => break,
                _ => {}
            }
            i += 1;
        }
        out.push((key, s[vs..i].trim_end().to_string()));
        ws(&mut i);
        match b.get(i)? {
            b',' => i += 1,
            b'}' => break,
            _ => return None,
        }
    }
    Some(out)
}

/// The "scales" member of `gcc` (its raw JSON text), if any.
pub fn scales_of(gcc: &str) -> Option<String> {
    members(gcc)?.into_iter().find(|(k, _)| k == "\"scales\"").map(|(_, v)| v)
}

/// `gcc` (None: no /GCCData yet) with its "scales" member set to `scales` (empty: removed), every
/// other member kept as it is. None when nothing is left.
pub fn with_scales(gcc: Option<&str>, scales: &str) -> Result<Option<String>> {
    let mut m = match gcc {
        Some(s) => members(s).ok_or(Error::Invalid("E_GCCDATA_UNREADABLE"))?,
        None => Vec::new(),
    };
    match m.iter().position(|(k, _)| k == "\"scales\"") {
        Some(i) if scales.is_empty() => {
            m.remove(i);
        }
        Some(i) => m[i].1 = scales.to_string(),
        None if scales.is_empty() => {}
        None => m.insert(0, ("\"scales\"".into(), scales.to_string())),
    }
    if m.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!("{{{}}}", m.iter().map(|(k, v)| format!("{k}:{v}")).collect::<Vec<_>>().join(","))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_are_replaced_and_everything_else_kept() {
        let g = r#"{ "scales" : {"0":{"k":1,"label":"a,b}"}} , "viewports":{"0":[{"rect":[1,2,3,4]}]},"x":"q\"}"}"#;
        assert_eq!(scales_of(g).as_deref(), Some(r#"{"0":{"k":1,"label":"a,b}"}}"#));
        let out = with_scales(Some(g), r#"{"*":{"k":2}}"#).unwrap().unwrap();
        assert_eq!(out, r#"{"scales":{"*":{"k":2}},"viewports":{"0":[{"rect":[1,2,3,4]}]},"x":"q\"}"}"#);
        assert_eq!(with_scales(None, r#"{"*":{"k":2}}"#).unwrap().unwrap(), r#"{"scales":{"*":{"k":2}}}"#);
        assert_eq!(with_scales(Some(r#"{"scales":{}}"#), "").unwrap(), None);
        assert!(with_scales(Some("not json"), "{}").is_err());
    }

    #[test]
    fn helvetica_bold_widths() {
        assert_eq!(text_width("0", 1000.0), 556.0);
        assert_eq!(text_width("m\u{b2}", 10.0), 8.89 + 3.33);
        assert_eq!(pdf_string("4 m\u{b2} (x)"), b"(4 m\xb2 \\(x\\))".to_vec());
    }
}
