//! The edit model (TL.1, PLAN-TOOLS 2.1): annotations as plain data, edit steps that store their own
//! reverse, undo and redo.
//!
//! - One [`EditStep`] = one user action, any number of [`EditOp`]s, undone and redone as one.
//! - Applying an op returns the ops that reverse it, worked out from the document at that moment. The
//!   undo stack keeps (forward, reverse) pairs, capped at [`UNDO_CAP`] steps; a new step clears redo.
//! - MuPDF's own undo is not used (D2). A step that fails part-way (a MuPDF throw) is taken back by
//!   applying the reverses of the ops already done, so the document is as it was; the error is returned.
//! - New annotations are named `/NM gl-` + 16 hex and addressed by that name. An annotation that was in
//!   the file when it was opened (object number below the xref length at open) is addressed by its
//!   object number: it is changed in place, and a delete only takes its reference out of the page's
//!   `/Annots` (the object stays), so undo puts the very same object back.
//! - Only the engine thread calls this (it holds the `Doc`). Nothing here reads page content or touches
//!   the display list: an edit costs the same on a 1,000,000-line sheet as on an empty page.
//! - Comment text (`/Contents`) passes through as data and is never logged or put in an error.

use std::collections::VecDeque;
use std::hash::{BuildHasher, Hasher};

use mupdf::color::AnnotationColor;
use mupdf::pdf::{AnnotationBorderEffect, LineEndingStyle, PdfAnnotation, PdfAnnotationType, PdfDocument, PdfObject, PdfPage};
use mupdf::{Point, Rect};

use crate::api::{AnnotData, AnnotId, AnnotIndexItem, AnnotItem, AnnotKind, EditOp, EditStep, Measure};
use crate::mappear;
use crate::journal::Record;
use crate::{Doc, Error, Result};

/// Most steps kept for undo.
pub const UNDO_CAP: usize = 200;

/// Most points in one pen annotation (PLAN-TOOLS 2.3; the UI thins strokes to 0.5 screen px first).
pub const MAX_INK_POINTS: usize = 5000;

fn not_editable() -> Error {
    Error::Invalid("E_NOT_EDITABLE")
}

/// What `apply`, `undo` and `redo` report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The page the step touched, -1 if it touched several.
    pub page: i32,
    /// The edit revision afterwards.
    pub rev: u64,
    /// Pages on which an annotation that was in the file became live with this step (TL.2): it must
    /// leave those pages' lists and tiles (read again, once), and is drawn in the layer from now on.
    pub relist: Vec<i32>,
}

struct Applied {
    forward: Vec<EditOp>,
    /// Applied in this order, it undoes `forward`.
    reverse: Vec<EditOp>,
    page: i32,
    /// The step is in the current journal (false once a save re-keyed the journal): its undo and redo
    /// can be journaled as plain Undo / Redo; otherwise as the ops themselves.
    journaled: bool,
}

/// The edit log of one open document.
pub struct Editor {
    undo: VecDeque<Applied>,
    redo: Vec<Applied>,
    rev: u64,
    saved_rev: u64,
    /// The saved mark and journal flags before the last `mark_saved` (for `unmark_saved`).
    before_save: Option<(u64, Vec<bool>)>,
    /// What the journal should record for the last applied step, undo or redo.
    record: Option<Record>,
    /// Objects numbered below this were in the file when it was opened.
    base: i32,
    pages: i32,
    names: u64,
}

impl Editor {
    /// The edit log for `doc`. `E_NOT_EDITABLE` if it is not a PDF or forbids markups.
    pub fn new(doc: &Doc) -> Result<Editor> {
        let pdf = doc.pdf().ok_or_else(not_editable)?;
        if !doc.can_annotate() {
            return Err(not_editable());
        }
        let base = pdf.xref_len()? as i32;
        Ok(Editor {
            undo: VecDeque::new(),
            redo: Vec::new(),
            rev: 0,
            saved_rev: 0,
            before_save: None,
            record: None,
            base,
            pages: doc.page_count(),
            names: 0,
        })
    }

    /// Counts every applied step, undo and redo.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// True if anything changed since the document was opened or last saved.
    pub fn dirty(&self) -> bool {
        self.rev != self.saved_rev
    }

    /// A save has written everything up to now (TL.4). The journal is re-keyed at the same moment, so
    /// the steps already done are no longer in it: undoing one is journaled as its ops.
    pub fn mark_saved(&mut self) {
        let flags = self.undo.iter().chain(self.redo.iter()).map(|a| a.journaled).collect();
        self.before_save = Some((self.saved_rev, flags));
        self.saved_rev = self.rev;
        for a in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            a.journaled = false;
        }
    }

    /// The save was not finished outside the engine (TL4-2 `SaveDone{ok: false}`): the "saved up to"
    /// mark goes back to where it was and the steps are in the old journal again. Nothing has changed
    /// in between (edits are refused until `SaveDone`).
    pub fn unmark_saved(&mut self) {
        if let Some((rev, flags)) = self.before_save.take() {
            self.saved_rev = rev;
            for (a, f) in self.undo.iter_mut().chain(self.redo.iter_mut()).zip(flags) {
                a.journaled = f;
            }
        }
    }

    /// The journal record for the last applied step, undo or redo (taken: given once).
    pub fn take_record(&mut self) -> Option<Record> {
        self.record.take()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// The last applied step as it was applied (names filled in): what the journal records.
    pub fn last_step(&self) -> Option<EditStep> {
        self.undo.back().map(|a| EditStep { ops: a.forward.clone() })
    }

    /// Every annotation of `page` (popups and widgets left out), in page order.
    pub fn annots(&self, doc: &Doc, page: i32) -> Result<Vec<AnnotItem>> {
        let pdf = self.pdf(doc, page)?;
        let p = pdf.load_pdf_page(page)?;
        let mut out = Vec::new();
        for a in p.annotations() {
            let t = a.r#type()?;
            if !is_listed(t) {
                continue;
            }
            out.push(AnnotItem { id: self.id_of(&a)?, data: read_data(&a, kind_of(t))? });
        }
        Ok(out)
    }

    /// TL.11: the rows of the comments list for `page`: what `annots` lists, but only id, kind, text
    /// (`/Contents`), `/GCCKind` and rect. Reads the page's `/Annots` only, never its content, and
    /// builds no display list.
    pub fn index_page(&self, doc: &Doc, page: i32) -> Result<Vec<AnnotIndexItem>> {
        let pdf = self.pdf(doc, page)?;
        let p = pdf.load_pdf_page(page)?;
        let mut out = Vec::new();
        for a in p.annotations() {
            let t = a.r#type()?;
            if !is_listed(t) {
                continue;
            }
            let r = a.rect()?;
            out.push(AnnotIndexItem {
                id: self.id_of(&a)?,
                kind: kind_of(t),
                measure: name_key(&a.object(), "GCCKind")?,
                text: a.contents()?.unwrap_or("").to_string(),
                rect: [r.x0, r.y0, r.x1, r.y1],
            });
        }
        Ok(out)
    }

    /// Apply one user action. On error nothing has changed (the ops already done are taken back).
    pub fn apply(&mut self, doc: &Doc, step: EditStep) -> Result<Outcome> {
        if step.ops.is_empty() {
            return Err(Error::Invalid("empty edit step"));
        }
        for op in &step.ops {
            if op.page() != -1 || !matches!(op, EditOp::SetScales { .. } | EditOp::SetGccData { .. }) {
                self.check_page(op.page())?;
            }
        }
        let page = step_page(&step.ops);
        let (forward, reverse, relist) = self.apply_ops(doc, step.ops)?;
        self.redo.clear();
        self.record = Some(Record::Step(EditStep { ops: forward.clone() }));
        self.undo.push_back(Applied { forward, reverse, page, journaled: true });
        while self.undo.len() > UNDO_CAP {
            self.undo.pop_front();
        }
        self.rev += 1;
        Ok(Outcome { page, rev: self.rev, relist })
    }

    /// Undo the last step. `Invalid("nothing to undo")` if there is none.
    pub fn undo(&mut self, doc: &Doc) -> Result<Outcome> {
        let a = self.undo.pop_back().ok_or(Error::Invalid("nothing to undo"))?;
        let relist = match self.apply_ops(doc, a.reverse.clone()) {
            Ok((_, _, r)) => r,
            Err(e) => {
                self.undo.push_back(a);
                return Err(e);
            }
        };
        let page = a.page;
        self.record = Some(if a.journaled { Record::Undo } else { Record::Step(EditStep { ops: a.reverse.clone() }) });
        self.redo.push(a);
        self.rev += 1;
        Ok(Outcome { page, rev: self.rev, relist })
    }

    /// Apply the last undone step again. `Invalid("nothing to redo")` if there is none.
    pub fn redo(&mut self, doc: &Doc) -> Result<Outcome> {
        let a = self.redo.pop().ok_or(Error::Invalid("nothing to redo"))?;
        let relist = match self.apply_ops(doc, a.forward.clone()) {
            Ok((_, _, r)) => r,
            Err(e) => {
                self.redo.push(a);
                return Err(e);
            }
        };
        let page = a.page;
        self.record = Some(if a.journaled { Record::Redo } else { Record::Step(EditStep { ops: a.forward.clone() }) });
        self.undo.push_back(a);
        self.rev += 1;
        Ok(Outcome { page, rev: self.rev, relist })
    }

    fn check_page(&self, page: i32) -> Result<()> {
        if page < 0 || page >= self.pages {
            return Err(Error::PageOutOfRange { page, count: self.pages });
        }
        Ok(())
    }

    fn pdf<'d>(&self, doc: &'d Doc, page: i32) -> Result<&'d PdfDocument> {
        self.check_page(page)?;
        doc.pdf().ok_or_else(not_editable)
    }

    fn id_of(&self, a: &PdfAnnotation) -> Result<AnnotId> {
        let num = a.xref()?;
        if num > 0 && num < self.base {
            return Ok(AnnotId::Obj(num));
        }
        match a.object().get_dict("NM")?.and_then(|o| o.as_string().ok()) {
            Some(n) if !n.is_empty() => Ok(AnnotId::Name(n)),
            _ => Ok(AnnotId::Obj(num)),
        }
    }

    fn new_name(&mut self) -> String {
        self.names += 1;
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(self.names);
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        h.write_u128(t);
        format!("gl-{:016x}", h.finish())
    }

    /// Apply `ops` in order; returns (the ops as applied, with names filled in; the reverse, in the order
    /// that undoes them; the pages to read again). On error the ops already done are reversed and the
    /// error returned. Every annotation the ops touch becomes live (TL.2).
    fn apply_ops(&mut self, doc: &Doc, ops: Vec<EditOp>) -> Result<(Vec<EditOp>, Vec<EditOp>, Vec<i32>)> {
        let pdf = doc.pdf().ok_or_else(not_editable)?;
        let mut done: Vec<EditOp> = Vec::with_capacity(ops.len());
        let mut reverse: Vec<EditOp> = Vec::new();
        let mut touched: Vec<(i32, i32)> = Vec::new();
        for op in ops {
            let page = op.page();
            match self.apply_one(pdf, op) {
                Ok((f, r, num)) => {
                    done.push(f);
                    reverse.extend(r);
                    touched.extend(num.map(|n| (page, n)));
                }
                Err(e) => {
                    for r in reverse.into_iter().rev() {
                        let _ = self.apply_one(pdf, r);
                    }
                    return Err(e);
                }
            }
        }
        reverse.reverse();
        let mut relist: Vec<i32> = Vec::new();
        for (page, num) in touched {
            if doc.mark_live(page, num) && num < self.base && !relist.contains(&page) {
                relist.push(page);
            }
        }
        Ok((done, reverse, relist))
    }

    /// One op, all or nothing. Returns (the op as applied, the ops that reverse it in apply order, the
    /// object number of the annotation it touched, if one still exists).
    fn apply_one(&mut self, pdf: &PdfDocument, op: EditOp) -> Result<(EditOp, Vec<EditOp>, Option<i32>)> {
        match op {
            EditOp::SetScales { json } => {
                let before = gcc_data(pdf)?;
                let now = mappear::with_scales(before.as_deref(), &json)?;
                let mut root = pdf.catalog()?;
                match now {
                    Some(s) => root.dict_put("GCCData", pdf.new_string(&s)?)?,
                    None => root.dict_delete("GCCData")?,
                }
                // (the reverse puts the old string back exactly, not a re-spliced copy of it)
                Ok((EditOp::SetScales { json }, vec![EditOp::SetGccData { data: before }], None))
            }
            EditOp::SetGccData { data } => {
                let before = gcc_data(pdf)?;
                let mut root = pdf.catalog()?;
                match &data {
                    Some(s) => root.dict_put("GCCData", pdf.new_string(s)?)?,
                    None => root.dict_delete("GCCData")?,
                }
                Ok((EditOp::SetGccData { data }, vec![EditOp::SetGccData { data: before }], None))
            }
            EditOp::Add { page, name, data } => {
                if data.kind == AnnotKind::Other {
                    return Err(not_editable());
                }
                let name = if name.is_empty() { self.new_name() } else { name };
                let mut p = pdf.load_pdf_page(page)?;
                let mut a = p.create_annotation(type_of(data.kind))?;
                let res = (|| -> Result<()> {
                    let mut o = a.object();
                    o.dict_put("NM", pdf.new_string(&name)?)?;
                    write_data(pdf, &p, &mut a, &data)
                })();
                if let Err(e) = res {
                    let _ = p.delete_annotation(a);
                    return Err(e);
                }
                let num = a.xref()?;
                let rev = EditOp::Delete { page, id: AnnotId::Name(name.clone()) };
                Ok((EditOp::Add { page, name, data }, vec![rev], Some(num)))
            }
            EditOp::Change { page, id, data } => {
                let p = pdf.load_pdf_page(page)?;
                let mut a = self.find(&p, &id)?;
                let kind = kind_of(a.r#type()?);
                if kind == AnnotKind::Other || data.kind != kind {
                    return Err(not_editable());
                }
                let before = read_data(&a, kind)?;
                if let Err(e) = write_data(pdf, &p, &mut a, &data) {
                    let _ = write_data(pdf, &p, &mut a, &before);
                    return Err(e);
                }
                let num = a.xref()?;
                let rev = EditOp::Change { page, id: id.clone(), data: before };
                Ok((EditOp::Change { page, id, data }, vec![rev], Some(num)))
            }
            EditOp::Delete { page, id: AnnotId::Name(name) } => {
                let mut p = pdf.load_pdf_page(page)?;
                let a = self.find(&p, &AnnotId::Name(name.clone()))?;
                let before = read_data(&a, kind_of(a.r#type()?))?;
                p.delete_annotation(a)?;
                let rev = EditOp::Add { page, name: name.clone(), data: before };
                Ok((EditOp::Delete { page, id: AnnotId::Name(name) }, vec![rev], None))
            }
            EditOp::Delete { page, id: AnnotId::Obj(num) } => {
                let page_obj = pdf.find_page(page)?;
                let mut arr = page_obj.get_dict("Annots")?.ok_or(Error::Invalid("E_NO_SUCH_ANNOT"))?;
                let index = ref_index(&arr, num)?.ok_or(Error::Invalid("E_NO_SUCH_ANNOT"))?;
                // Its popup (if any) leaves the list with it.
                let popup = pdf
                    .new_indirect(num, 0)?
                    .get_dict("Popup")?
                    .and_then(|o| o.as_indirect().ok())
                    .filter(|n| *n > 0);
                arr.array_delete(index as i32)?;
                let mut rev = vec![EditOp::Reinsert { page, obj: num, index: index as i32 }];
                if let Some(pn) = popup {
                    if let Some(pi) = ref_index(&arr, pn)? {
                        arr.array_delete(pi as i32)?;
                        rev.push(EditOp::Reinsert { page, obj: pn, index: pi as i32 });
                    }
                }
                Ok((EditOp::Delete { page, id: AnnotId::Obj(num) }, rev, Some(num)))
            }
            EditOp::Reinsert { page, obj, index } => {
                let page_obj = pdf.find_page(page)?;
                let mut arr = match page_obj.get_dict("Annots")? {
                    Some(a) => a,
                    None => {
                        let mut po = page_obj;
                        po.dict_put("Annots", pdf.new_array()?)?;
                        po.get_dict("Annots")?.ok_or(Error::Invalid("E_NO_ANNOTS"))?
                    }
                };
                let n = arr.len()? as i32;
                let at = index.clamp(0, n);
                arr.array_push(pdf.new_indirect(obj, 0)?)?;
                let mut i = n;
                while i > at {
                    let prev = arr.get_array(i - 1)?.ok_or(Error::Invalid("E_NO_ANNOTS"))?;
                    arr.array_put(i, prev)?;
                    i -= 1;
                }
                arr.array_put(at, pdf.new_indirect(obj, 0)?)?;
                Ok((EditOp::Reinsert { page, obj, index }, vec![EditOp::Delete { page, id: AnnotId::Obj(obj) }], Some(obj)))
            }
        }
    }

    /// The annotation `id` on `p`: by object number, or by `/NM` name wherever it lies (a journal step
    /// that names an annotation still finds it once a save has put it in the file).
    fn find(&self, p: &PdfPage, id: &AnnotId) -> Result<PdfAnnotation> {
        for a in p.annotations() {
            let hit = match id {
                AnnotId::Obj(n) => a.xref()? == *n,
                AnnotId::Name(n) => a.object().get_dict("NM")?.and_then(|o| o.as_string().ok()).as_deref() == Some(n.as_str()),
            };
            if hit {
                return Ok(a);
            }
        }
        Err(Error::Invalid("E_NO_SUCH_ANNOT"))
    }
}

fn step_page(ops: &[EditOp]) -> i32 {
    let first = ops[0].page();
    if ops.iter().all(|o| o.page() == first) {
        first
    } else {
        -1
    }
}

/// Index in `arr` of the reference to object `num`.
fn ref_index(arr: &mupdf::pdf::PdfObject, num: i32) -> Result<Option<usize>> {
    for i in 0..arr.len()? {
        if let Some(o) = arr.get_array(i as i32)? {
            if o.is_indirect()? && o.as_indirect()? == num {
                return Ok(Some(i));
            }
        }
    }
    Ok(None)
}

/// Widgets, popups and links are not markups: `annots` and the comments list leave them out.
fn is_listed(t: PdfAnnotationType) -> bool {
    !matches!(t, PdfAnnotationType::Popup | PdfAnnotationType::Widget | PdfAnnotationType::Link)
}

fn kind_of(t: PdfAnnotationType) -> AnnotKind {
    match t {
        PdfAnnotationType::Ink => AnnotKind::Ink,
        PdfAnnotationType::Line => AnnotKind::Line,
        PdfAnnotationType::Square => AnnotKind::Square,
        PdfAnnotationType::Polygon => AnnotKind::Polygon,
        PdfAnnotationType::PolyLine => AnnotKind::PolyLine,
        PdfAnnotationType::FreeText => AnnotKind::FreeText,
        PdfAnnotationType::Text => AnnotKind::Text,
        _ => AnnotKind::Other,
    }
}

fn type_of(k: AnnotKind) -> PdfAnnotationType {
    match k {
        AnnotKind::Ink => PdfAnnotationType::Ink,
        AnnotKind::Line => PdfAnnotationType::Line,
        AnnotKind::Square => PdfAnnotationType::Square,
        AnnotKind::Polygon => PdfAnnotationType::Polygon,
        AnnotKind::PolyLine => PdfAnnotationType::PolyLine,
        AnnotKind::FreeText => PdfAnnotationType::FreeText,
        AnnotKind::Text => PdfAnnotationType::Text,
        AnnotKind::Other => PdfAnnotationType::Unknown,
    }
}

fn has_border(k: AnnotKind) -> bool {
    matches!(k, AnnotKind::Ink | AnnotKind::Line | AnnotKind::Square | AnnotKind::Polygon | AnnotKind::PolyLine)
}

fn has_fill(k: AnnotKind) -> bool {
    matches!(k, AnnotKind::Square | AnnotKind::Polygon)
}

fn rgb(c: Option<AnnotationColor>) -> Option<[f32; 3]> {
    match c? {
        AnnotationColor::Gray(g) => Some([g, g, g]),
        AnnotationColor::Rgb { red, green, blue } => Some([red, green, blue]),
        AnnotationColor::Cmyk { cyan, magenta, yellow, key } => {
            Some([(1.0 - cyan) * (1.0 - key), (1.0 - magenta) * (1.0 - key), (1.0 - yellow) * (1.0 - key)])
        }
    }
}

fn color(c: [f32; 3]) -> AnnotationColor {
    AnnotationColor::Rgb { red: c[0], green: c[1], blue: c[2] }
}

fn pts(v: Vec<Point>) -> Vec<[f32; 2]> {
    v.into_iter().map(|p| [p.x, p.y]).collect()
}

fn point(p: [f32; 2]) -> Point {
    Point { x: p[0], y: p[1] }
}

/// The annotation as plain data (page space).
pub(crate) fn read_data(a: &PdfAnnotation, kind: AnnotKind) -> Result<AnnotData> {
    let mut d = AnnotData::new(kind);
    let r = a.rect()?;
    d.rect = [r.x0, r.y0, r.x1, r.y1];
    d.color = rgb(a.color()?).unwrap_or([0.0; 3]);
    d.opacity = a.opacity()?;
    d.text = a.contents()?.unwrap_or("").to_string();
    match kind {
        AnnotKind::Ink => d.ink = a.ink_list()?.into_iter().map(pts).collect(),
        AnnotKind::Line => {
            let (s, e) = a.line()?;
            d.points = vec![[s.x, s.y], [e.x, e.y]];
            d.arrow = a.line_ending_styles()?.1 != LineEndingStyle::None;
        }
        AnnotKind::Polygon | AnnotKind::PolyLine => {
            d.points = pts(a.vertices()?);
            if kind == AnnotKind::PolyLine {
                d.arrow = a.line_ending_styles()?.1 != LineEndingStyle::None;
            }
        }
        AnnotKind::FreeText => {
            if let Some(da) = a.default_appearance()? {
                d.font_size = da.size;
                if let Some(c) = rgb(da.color) {
                    d.color = c;
                }
            }
        }
        _ => {}
    }
    if has_fill(kind) {
        d.fill = rgb(a.interior_color()?);
        d.cloud = a.border_effect()? == AnnotationBorderEffect::Cloudy;
    }
    if has_border(kind) {
        d.width = a.border_width()?;
    }
    if matches!(kind, AnnotKind::Line | AnnotKind::PolyLine) {
        d.arrow_start = a.line_ending_styles()?.0 != LineEndingStyle::None;
    }
    d.measure = read_gcc(&a.object())?;
    Ok(d)
}

fn str_key(o: &PdfObject, key: &str) -> Result<String> {
    Ok(o.get_dict(key)?.filter(|v| v.is_string().unwrap_or(false)).and_then(|v| v.as_string().ok()).unwrap_or_default())
}

fn name_key(o: &PdfObject, key: &str) -> Result<Option<String>> {
    Ok(o.get_dict(key)?.filter(|v| v.is_name().unwrap_or(false)).and_then(|v| v.as_name().ok()).map(|b| String::from_utf8_lossy(&b).into_owned()))
}

/// The desktop's keys (F6) when the annotation has a `/GCCKind`.
fn read_gcc(o: &PdfObject) -> Result<Option<Measure>> {
    let Some(kind) = name_key(o, "GCCKind")? else { return Ok(None) };
    let size = match o.get_dict("GCCSize")? {
        Some(v) if v.is_number()? => v.as_float()?,
        _ => 0.0,
    };
    Ok(Some(Measure {
        kind,
        fmt: str_key(o, "GCCFmt")?,
        size,
        auto_label: name_key(o, "GCCLabel")?.as_deref() == Some("auto"),
        group: str_key(o, "GCCGroup")?,
        subject: str_key(o, "Subj")?,
    }))
}

/// Write the desktop's keys exactly as the desktop does (mu.ts 2431-2464): /GCCKind a name, /GCCFmt
/// a JSON string, /GCCSize a number, /GCCLabel /auto, /GCCGroup a string, /Subj a string. None: they
/// are taken out.
fn write_gcc(pdf: &PdfDocument, o: &mut PdfObject, m: Option<&Measure>) -> Result<()> {
    let Some(m) = m else {
        for k in ["GCCKind", "GCCFmt", "GCCSize", "GCCLabel", "GCCGroup"] {
            o.dict_delete(k)?;
        }
        return Ok(());
    };
    o.dict_put("GCCKind", pdf.new_name(&m.kind)?)?;
    if m.fmt.is_empty() {
        o.dict_delete("GCCFmt")?;
    } else {
        o.dict_put("GCCFmt", pdf.new_string(&m.fmt)?)?;
    }
    if m.size > 0.0 {
        o.dict_put("GCCSize", pdf.new_real(m.size)?)?;
    } else {
        o.dict_delete("GCCSize")?;
    }
    if m.auto_label {
        o.dict_put("GCCLabel", pdf.new_name("auto")?)?;
    } else {
        o.dict_delete("GCCLabel")?;
    }
    if m.group.is_empty() {
        o.dict_delete("GCCGroup")?;
    } else {
        o.dict_put("GCCGroup", pdf.new_string(&m.group)?)?;
    }
    if m.subject.is_empty() {
        o.dict_delete("Subj")?;
    } else {
        o.dict_put("Subj", pdf.new_string(&m.subject)?)?;
    }
    Ok(())
}

/// The document's `Root /GCCData` string, exactly as stored.
pub(crate) fn gcc_data(pdf: &PdfDocument) -> Result<Option<String>> {
    Ok(pdf.catalog()?.get_dict("GCCData")?.filter(|v| v.is_string().unwrap_or(false)).and_then(|v| v.as_string().ok()))
}

/// TL.22: the page's turn, 0, 90, 180 or 270: its `/Rotate`, else the nearest page-tree parent's (the key
/// is inheritable). Brought into 0..360; a value that is not a multiple of 90 counts as 0 (as MuPDF
/// draws it). Reads the page object and its parents only, never the page's content.
pub(crate) fn page_rotate(pdf: &PdfDocument, page: i32) -> Result<i32> {
    let mut node = Some(pdf.find_page(page)?);
    // (a bounded walk: a looping /Parent chain in a broken file must not hang the engine)
    for _ in 0..64 {
        let Some(n) = node else { break };
        if let Some(r) = n.get_dict("Rotate")? {
            if r.is_number()? {
                let v = r.as_float()?.round() as i64;
                return Ok(if v % 90 != 0 { 0 } else { v.rem_euclid(360) as i32 });
            }
        }
        node = n.get_dict("Parent")?;
    }
    Ok(0)
}

/// A measurement's label, drawn into its appearance as the desktop draws it (F7, mappear.rs).
fn measure_label(pdf: &PdfDocument, p: &PdfPage, a: &PdfAnnotation, d: &AnnotData) -> Result<()> {
    let Some(m) = &d.measure else { return Ok(()) };
    if !m.kind.starts_with("measure-") || m.kind == "measure-count" || d.text.is_empty() {
        return Ok(());
    }
    let size = if m.size > 0.0 { m.size } else { 10.0 }.clamp(2.0, 72.0);
    let Some(at) = mappear::label_at(&m.kind, &d.points, size) else { return Ok(()) };
    let ends = (m.kind == "measure-length" && d.kind == AnnotKind::Line && d.points.len() == 2).then(|| mappear::Ends {
        a: d.points[0],
        b: d.points[1],
        le: [
            if d.arrow_start { "OpenArrow" } else { "None" }.to_string(),
            if d.arrow { "OpenArrow" } else { "None" }.to_string(),
        ],
        lw: d.width,
        op: d.opacity,
    });
    let c = p.ctm()?;
    let ctm = [c.a, c.b, c.c, c.d, c.e, c.f];
    let lines: Vec<&str> = d.text.split('\n').collect();
    mappear::label_appearance(pdf, &a.object(), ctm, &lines, at, size, d.color, ends.as_ref())
}

/// Write `d` into the annotation and rebuild its appearance (with a measurement's label).
fn write_data(pdf: &PdfDocument, p: &PdfPage, a: &mut PdfAnnotation, d: &AnnotData) -> Result<()> {
    let rect = Rect { x0: d.rect[0], y0: d.rect[1], x1: d.rect[2], y1: d.rect[3] };
    let ending = if d.arrow { LineEndingStyle::OpenArrow } else { LineEndingStyle::None };
    let start = if d.arrow_start { LineEndingStyle::OpenArrow } else { LineEndingStyle::None };
    match d.kind {
        AnnotKind::Square | AnnotKind::FreeText | AnnotKind::Text => a.set_rect(rect)?,
        AnnotKind::Line => {
            let (s, e) = match d.points.as_slice() {
                [s, e] => (*s, *e),
                _ => return Err(Error::Invalid("a line needs two points")),
            };
            a.set_line(point(s), point(e))?;
            a.set_line_ending_styles(start, ending)?;
        }
        AnnotKind::Polygon | AnnotKind::PolyLine => {
            if d.points.len() < 2 {
                return Err(Error::Invalid("a shape needs points"));
            }
            a.set_vertices(d.points.iter().map(|p| point(*p)))?;
            if d.kind == AnnotKind::PolyLine {
                a.set_line_ending_styles(start, ending)?;
            }
        }
        AnnotKind::Ink => {
            if d.ink.is_empty() || d.ink.iter().any(|s| s.is_empty()) {
                return Err(Error::Invalid("ink needs points"));
            }
            if d.ink.iter().map(Vec::len).sum::<usize>() > MAX_INK_POINTS {
                return Err(Error::Invalid("too many ink points"));
            }
            a.set_ink_list(d.ink.iter().map(|s| s.iter().map(|p| point(*p)).collect::<Vec<_>>()))?;
        }
        AnnotKind::Other => return Err(not_editable()),
    }
    if d.kind == AnnotKind::FreeText {
        a.set_default_appearance("Helv", d.font_size, Some(color(d.color)))?;
    } else {
        a.set_color(color(d.color))?;
    }
    if has_fill(d.kind) {
        match d.fill {
            Some(c) => a.set_interior_color(color(c))?,
            None => {
                let mut o = a.object();
                o.dict_delete("IC")?
            }
        }
        a.set_border_effect(if d.cloud { AnnotationBorderEffect::Cloudy } else { AnnotationBorderEffect::None })?;
        if d.cloud {
            a.set_border_effect_intensity(1.0)?;
        }
    }
    if has_border(d.kind) {
        a.set_border_width(d.width)?;
    }
    if d.kind == AnnotKind::Text {
        a.set_icon_name("Comment")?;
    }
    a.set_opacity(d.opacity)?;
    a.set_contents(&d.text)?;
    write_gcc(pdf, &mut a.object(), d.measure.as_ref())?;
    a.update()?;
    measure_label(pdf, p, a, d)
}
