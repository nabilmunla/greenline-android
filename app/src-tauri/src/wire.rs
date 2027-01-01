//! The page's plain-data spelling of the engine's markup API (TL.6): serde structs for what crosses the
//! Tauri IPC, and their conversion to and from `greenline_engine::api` types. The engine crate itself
//! stays serde-free; the mapping lives here.
//!
//! The spelling is the one the page's tools use (`app/ui/tools.js`, `tests/fakes.js`):
//! - an id is `{name: "gl-..."}` (made in this session) or `{obj: N}` (was in the file);
//! - data is `{kind, rect, points, ink, color, fill, width, opacity, arrow, arrow_start, cloud, text,
//!   font_size, measure}` with `kind` one of "Ink", "Line", "Square", "Polygon", "PolyLine", "FreeText",
//!   "Text", "Other" and `measure` null or `{kind, fmt, size, auto_label, group, subject}`;
//! - an op is `{op: "add", page, name, data}`, `{op: "change", page, id, data}`, `{op: "delete", page, id}`
//!   or `{op: "set_scales", json}`; a step is `{ops: [op, ...]}`.
//!
//! This file has no Tauri in it (`app_lib` includes it; the unit tests below also run from a scratch
//! crate that includes it with `#[path]`). Confidentiality: errors are fixed code names; comment text
//! (`text`) and ids are never put in an error.

use greenline_engine::api::{AnnotData, AnnotId, AnnotIndexItem, AnnotItem, AnnotKind, EditOp, EditStep, ErrorCode, Measure};
use serde::{Deserialize, Serialize};

/// The most operations one step may carry (a step is one user action; the page sends a handful).
const MAX_OPS: usize = 10_000;

/// A request the page sent that does not map onto the engine's types (unknown kind or op, no id, no
/// data, a number that is not finite, no operations). Reported as `InvalidRequest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireError;

fn d_width() -> f32 {
    1.0
}
fn d_opacity() -> f32 {
    1.0
}
fn d_font() -> f32 {
    12.0
}

/// The desktop's measure keys on an annotation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsMeasure {
    pub kind: String,
    #[serde(default)]
    pub fmt: String,
    #[serde(default)]
    pub size: f32,
    #[serde(default)]
    pub auto_label: bool,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub subject: String,
}

/// One annotation's data.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsData {
    pub kind: String,
    #[serde(default)]
    pub rect: [f32; 4],
    #[serde(default)]
    pub points: Vec<[f32; 2]>,
    #[serde(default)]
    pub ink: Vec<Vec<[f32; 2]>>,
    #[serde(default)]
    pub color: [f32; 3],
    #[serde(default)]
    pub fill: Option<[f32; 3]>,
    #[serde(default = "d_width")]
    pub width: f32,
    #[serde(default = "d_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub arrow: bool,
    #[serde(default)]
    pub arrow_start: bool,
    #[serde(default)]
    pub cloud: bool,
    #[serde(default)]
    pub text: String,
    #[serde(default = "d_font")]
    pub font_size: f32,
    #[serde(default)]
    pub measure: Option<JsMeasure>,
}

/// How a markup is addressed: `{name}` or `{obj}` (`name` wins if both are given).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsId {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obj: Option<i32>,
}

/// One operation of a step.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct JsOp {
    pub op: String,
    #[serde(default)]
    pub page: i32,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub id: Option<JsId>,
    #[serde(default)]
    pub data: Option<JsData>,
    /// `set_scales`: the `scales` object as JSON text ("" takes it out).
    #[serde(default)]
    pub json: Option<String>,
}

/// One user action.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct JsStep {
    pub ops: Vec<JsOp>,
}

/// One entry of `annots`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JsItem {
    pub id: JsId,
    pub data: JsData,
}

/// One row of the comments list (TL.11): `{id, kind, measure, text, rect}`. `measure` is the desktop's
/// `/GCCKind` or null; `rect` is `[x0, y0, x1, y1]` in page space (what centres the markup).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JsIndexItem {
    pub id: JsId,
    pub kind: &'static str,
    pub measure: Option<String>,
    pub text: String,
    pub rect: [f32; 4],
}

/// Answer of `edit`, `undo` and `redo`. `relist`: a markup that was in the file left the page list (it is
/// drawn in the layer now), so the shown page's tiles must be fetched again.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EditedJs {
    pub rev: u64,
    pub page: i32,
    pub relist: bool,
}

/// Answer of `save_copy`: the numbers of the engine's `Saved`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SavedJs {
    pub bytes: u64,
    pub incremental: bool,
    pub old_journal: String,
    pub new_journal: String,
}

/// Answer of `doc_data`. `gcc` is the document's `/GCCData` text unchanged (null: none). The pages' own
/// turn comes from `page_info` ([`PageInfoJs`]).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DocDataJs {
    pub gcc: Option<String>,
}

/// Answer of `page_info` (TL.22): `rotate` is 0, 90, 180 or 270.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PageInfoJs {
    pub page: i32,
    pub rotate: i32,
}

/// The rejection every markup command returns: `{code}`, a fixed name (never text from MuPDF or the page).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ErrJs {
    pub code: &'static str,
}

impl ErrJs {
    pub fn new(code: &'static str) -> ErrJs {
        ErrJs { code }
    }
}

impl From<WireError> for ErrJs {
    fn from(_: WireError) -> ErrJs {
        ErrJs::new("InvalidRequest")
    }
}

/// The fixed name of an engine error code (the page reads `{code: "EditFailed"}` and the like).
pub fn code_name(c: ErrorCode) -> &'static str {
    match c {
        ErrorCode::NoDocument => "NoDocument",
        ErrorCode::OpenFailed => "OpenFailed",
        ErrorCode::NeedsPassword => "NeedsPassword",
        ErrorCode::WrongPassword => "WrongPassword",
        ErrorCode::PageOutOfRange => "PageOutOfRange",
        ErrorCode::InvalidRequest => "InvalidRequest",
        ErrorCode::ReadFailed => "ReadFailed",
        ErrorCode::RenderFailed => "RenderFailed",
        ErrorCode::EditFailed => "EditFailed",
        ErrorCode::NotEditable => "NotEditable",
        ErrorCode::SaveFailed => "SaveFailed",
        ErrorCode::NoSpace => "NoSpace",
        ErrorCode::TooLarge => "TooLarge",
    }
}

fn kind_of(name: &str) -> Result<AnnotKind, WireError> {
    Ok(match name {
        "Ink" => AnnotKind::Ink,
        "Line" => AnnotKind::Line,
        "Square" => AnnotKind::Square,
        "Polygon" => AnnotKind::Polygon,
        "PolyLine" => AnnotKind::PolyLine,
        "FreeText" => AnnotKind::FreeText,
        "Text" => AnnotKind::Text,
        "Other" => AnnotKind::Other,
        _ => return Err(WireError),
    })
}

fn kind_name(k: AnnotKind) -> &'static str {
    match k {
        AnnotKind::Ink => "Ink",
        AnnotKind::Line => "Line",
        AnnotKind::Square => "Square",
        AnnotKind::Polygon => "Polygon",
        AnnotKind::PolyLine => "PolyLine",
        AnnotKind::FreeText => "FreeText",
        AnnotKind::Text => "Text",
        AnnotKind::Other => "Other",
    }
}

fn all_finite(v: &[f32]) -> bool {
    v.iter().all(|x| x.is_finite())
}

impl JsData {
    /// The engine's data; `WireError` for an unknown kind or a number that is not finite.
    pub fn into_engine(self) -> Result<AnnotData, WireError> {
        let kind = kind_of(&self.kind)?;
        let ok = all_finite(&self.rect)
            && all_finite(&self.color)
            && self.fill.map_or(true, |f| all_finite(&f))
            && all_finite(&[self.width, self.opacity, self.font_size])
            && self.points.iter().all(|p| all_finite(p))
            && self.ink.iter().all(|s| s.iter().all(|p| all_finite(p)))
            && self.measure.as_ref().map_or(true, |m| m.size.is_finite());
        if !ok {
            return Err(WireError);
        }
        Ok(AnnotData {
            kind,
            rect: self.rect,
            points: self.points,
            ink: self.ink,
            color: self.color,
            fill: self.fill,
            width: self.width,
            opacity: self.opacity,
            arrow: self.arrow,
            arrow_start: self.arrow_start,
            cloud: self.cloud,
            text: self.text,
            font_size: self.font_size,
            measure: self.measure.map(|m| Measure {
                kind: m.kind,
                fmt: m.fmt,
                size: m.size,
                auto_label: m.auto_label,
                group: m.group,
                subject: m.subject,
            }),
        })
    }
}

impl From<&AnnotData> for JsData {
    fn from(d: &AnnotData) -> JsData {
        JsData {
            kind: kind_name(d.kind).to_string(),
            rect: d.rect,
            points: d.points.clone(),
            ink: d.ink.clone(),
            color: d.color,
            fill: d.fill,
            width: d.width,
            opacity: d.opacity,
            arrow: d.arrow,
            arrow_start: d.arrow_start,
            cloud: d.cloud,
            text: d.text.clone(),
            font_size: d.font_size,
            measure: d.measure.as_ref().map(|m| JsMeasure {
                kind: m.kind.clone(),
                fmt: m.fmt.clone(),
                size: m.size,
                auto_label: m.auto_label,
                group: m.group.clone(),
                subject: m.subject.clone(),
            }),
        }
    }
}

impl JsId {
    pub fn into_engine(self) -> Result<AnnotId, WireError> {
        match (self.name, self.obj) {
            (Some(n), _) if !n.is_empty() => Ok(AnnotId::Name(n)),
            (_, Some(o)) => Ok(AnnotId::Obj(o)),
            _ => Err(WireError),
        }
    }
}

impl From<&AnnotId> for JsId {
    fn from(id: &AnnotId) -> JsId {
        match id {
            AnnotId::Name(n) => JsId { name: Some(n.clone()), obj: None },
            AnnotId::Obj(o) => JsId { name: None, obj: Some(*o) },
        }
    }
}

impl From<&AnnotItem> for JsItem {
    fn from(i: &AnnotItem) -> JsItem {
        JsItem { id: JsId::from(&i.id), data: JsData::from(&i.data) }
    }
}

impl From<&AnnotIndexItem> for JsIndexItem {
    fn from(i: &AnnotIndexItem) -> JsIndexItem {
        JsIndexItem { id: JsId::from(&i.id), kind: kind_name(i.kind), measure: i.measure.clone(), text: i.text.clone(), rect: i.rect }
    }
}

impl JsOp {
    fn into_engine(self) -> Result<EditOp, WireError> {
        let page = self.page;
        Ok(match self.op.as_str() {
            "add" => EditOp::Add { page, name: self.name.unwrap_or_default(), data: self.data.ok_or(WireError)?.into_engine()? },
            "change" => EditOp::Change { page, id: self.id.ok_or(WireError)?.into_engine()?, data: self.data.ok_or(WireError)?.into_engine()? },
            "delete" => EditOp::Delete { page, id: self.id.ok_or(WireError)?.into_engine()? },
            "set_scales" => EditOp::SetScales { json: self.json.ok_or(WireError)? },
            _ => return Err(WireError),
        })
    }
}

impl JsStep {
    /// The engine's step; `WireError` for no operations, too many, or any operation that does not map.
    pub fn into_engine(self) -> Result<EditStep, WireError> {
        if self.ops.is_empty() || self.ops.len() > MAX_OPS {
            return Err(WireError);
        }
        Ok(EditStep { ops: self.ops.into_iter().map(JsOp::into_engine).collect::<Result<Vec<_>, _>>()? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line_json() -> serde_json::Value {
        json!({
            "kind": "Line", "rect": [10.0, 20.0, 110.0, 70.0], "points": [[10.0, 20.0], [110.0, 70.0]], "ink": [],
            "color": [1.0, 0.0, 0.5], "fill": null, "width": 2.5, "opacity": 0.5, "arrow": true, "arrow_start": true,
            "cloud": false, "text": "12.40 m", "font_size": 12.0,
            "measure": { "kind": "measure-length", "fmt": "{\"u\":\"m\"}", "size": 10.0, "auto_label": true, "group": "", "subject": "Length" }
        })
    }

    #[test]
    fn data_round_trips_through_the_engine_type() {
        let js: JsData = serde_json::from_value(line_json()).unwrap();
        let eng = js.clone().into_engine().unwrap();
        assert_eq!(eng.kind, AnnotKind::Line);
        assert_eq!(eng.points, vec![[10.0, 20.0], [110.0, 70.0]]);
        assert!(eng.arrow && eng.arrow_start && !eng.cloud);
        assert_eq!(eng.fill, None);
        let m = eng.measure.as_ref().unwrap();
        assert_eq!((m.kind.as_str(), m.auto_label, m.subject.as_str()), ("measure-length", true, "Length"));
        assert_eq!(JsData::from(&eng), js);
        assert_eq!(serde_json::to_value(JsData::from(&eng)).unwrap(), line_json());
    }

    #[test]
    fn missing_keys_take_the_blank_defaults() {
        let js: JsData = serde_json::from_value(json!({ "kind": "Square", "rect": [0, 0, 5, 5], "color": [0, 0, 0], "fill": [1, 1, 1] })).unwrap();
        let d = js.into_engine().unwrap();
        assert_eq!((d.width, d.opacity, d.font_size), (1.0, 1.0, 12.0));
        assert_eq!(d.fill, Some([1.0, 1.0, 1.0]));
        assert!(d.measure.is_none() && d.text.is_empty() && d.points.is_empty());
    }

    #[test]
    fn ids_both_ways() {
        let n: JsId = serde_json::from_value(json!({ "name": "gl-0123456789abcdef" })).unwrap();
        assert_eq!(n.into_engine(), Ok(AnnotId::Name("gl-0123456789abcdef".into())));
        let o: JsId = serde_json::from_value(json!({ "obj": 5 })).unwrap();
        assert_eq!(o.into_engine(), Ok(AnnotId::Obj(5)));
        let none: JsId = serde_json::from_value(json!({})).unwrap();
        assert_eq!(none.into_engine(), Err(WireError));
        let empty: JsId = serde_json::from_value(json!({ "name": "" })).unwrap();
        assert_eq!(empty.into_engine(), Err(WireError));
        assert_eq!(serde_json::to_value(JsId::from(&AnnotId::Obj(7))).unwrap(), json!({ "obj": 7 }));
        assert_eq!(serde_json::to_value(JsId::from(&AnnotId::Name("gl-x".into()))).unwrap(), json!({ "name": "gl-x" }));
    }

    #[test]
    fn a_step_of_every_op_maps() {
        let step: JsStep = serde_json::from_value(json!({ "ops": [
            { "op": "add", "page": 2, "name": "", "data": line_json() },
            { "op": "change", "page": 2, "id": { "obj": 9 }, "data": line_json() },
            { "op": "delete", "page": 2, "id": { "name": "gl-1" } },
            { "op": "set_scales", "json": "{\"*\":{}}" }
        ] })).unwrap();
        let s = step.into_engine().unwrap();
        assert_eq!(s.ops.len(), 4);
        assert!(matches!(&s.ops[0], EditOp::Add { page: 2, name, .. } if name.is_empty()));
        assert!(matches!(&s.ops[1], EditOp::Change { page: 2, id: AnnotId::Obj(9), .. }));
        assert!(matches!(&s.ops[2], EditOp::Delete { page: 2, id: AnnotId::Name(n) } if n == "gl-1"));
        assert!(matches!(&s.ops[3], EditOp::SetScales { json } if json == "{\"*\":{}}"));
    }

    #[test]
    fn bad_steps_are_refused() {
        let bad = |v: serde_json::Value| serde_json::from_value::<JsStep>(v).map(|s| s.into_engine()).unwrap_or(Err(WireError));
        assert_eq!(bad(json!({ "ops": [] })), Err(WireError));
        assert_eq!(bad(json!({ "ops": [{ "op": "nope" }] })), Err(WireError));
        assert_eq!(bad(json!({ "ops": [{ "op": "add", "page": 0 }] })), Err(WireError), "no data");
        assert_eq!(bad(json!({ "ops": [{ "op": "delete", "page": 0 }] })), Err(WireError), "no id");
        assert_eq!(bad(json!({ "ops": [{ "op": "set_scales" }] })), Err(WireError), "no json");
        let mut d = line_json();
        d["kind"] = json!("Stamp");
        assert_eq!(bad(json!({ "ops": [{ "op": "add", "page": 0, "data": d }] })), Err(WireError), "unknown kind");
        let mut d = line_json();
        d["points"] = json!([[1e60, 0.0], [0.0, 0.0]]);
        assert_eq!(bad(json!({ "ops": [{ "op": "add", "page": 0, "data": d }] })), Err(WireError), "not finite as f32");
        assert!(serde_json::from_value::<JsStep>(json!({ "ops": [{ "op": "add", "page": "x" }] })).is_err());
    }

    #[test]
    fn index_rows_carry_only_what_the_list_shows() {
        let it = AnnotIndexItem { id: AnnotId::Name("gl-1".into()), kind: AnnotKind::FreeText, measure: None, text: "Check".into(), rect: [1.0, 2.0, 3.0, 4.0] };
        assert_eq!(
            serde_json::to_value(JsIndexItem::from(&it)).unwrap(),
            json!({ "id": { "name": "gl-1" }, "kind": "FreeText", "measure": null, "text": "Check", "rect": [1.0, 2.0, 3.0, 4.0] })
        );
        let m = AnnotIndexItem { id: AnnotId::Obj(4), kind: AnnotKind::Line, measure: Some("measure-length".into()), text: "12 m".into(), rect: [0.0; 4] };
        let v = serde_json::to_value(JsIndexItem::from(&m)).unwrap();
        assert_eq!((v["id"].clone(), v["measure"].clone()), (json!({ "obj": 4 }), json!("measure-length")));
    }

    #[test]
    fn items_and_error_names() {
        let item = AnnotItem { id: AnnotId::Obj(5), data: AnnotData::new(AnnotKind::Text) };
        let v = serde_json::to_value(JsItem::from(&item)).unwrap();
        assert_eq!(v["id"], json!({ "obj": 5 }));
        assert_eq!(v["data"]["kind"], json!("Text"));
        assert_eq!(v["data"]["fill"], json!(null));
        assert_eq!(v["data"]["measure"], json!(null));
        assert_eq!(serde_json::to_value(ErrJs::from(WireError)).unwrap(), json!({ "code": "InvalidRequest" }));
        assert_eq!(code_name(ErrorCode::EditFailed), "EditFailed");
        assert_eq!(code_name(ErrorCode::TooLarge), "TooLarge");
        assert_eq!(serde_json::to_value(EditedJs { rev: 3, page: -1, relist: true }).unwrap(), json!({ "rev": 3, "page": -1, "relist": true }));
    }
}
