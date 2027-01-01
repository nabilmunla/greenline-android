//! The engine's message API: what the UI side sends ([`Request`]) and what comes back ([`Event`]).
//!
//! Plain data only (integers, floats, byte vectors, one `String` path), no MuPDF types, no references,
//! no channels: so a later split into a separate engine process only has to serialise these two enums.
//! Error events carry a fixed [`ErrorCode`], never free text (MuPDF's messages can contain file paths).
//!
//! Ordering rules the worker guarantees (see `worker.rs`):
//! - `ShowPage` emits `Progress`* (the first within 1 s, then at least every 250 ms while a step runs),
//!   then `LowRes`, then `Fit`. `LowRes` always comes before `Fit`.
//! - `Cancel` is answered by exactly one `Cancelled`. Everything requested before the `Cancel` has
//!   finished or been stopped by then; no event for an older `ShowPage` follows the `Cancelled`.
//!   Tiles stopped by a cancel are answered with `TileSkipped`.
//! - `AnnotIndex` (TL.11) streams `AnnotIndexPage`* in ascending page order, then `AnnotIndexDone`; a
//!   `Cancel`, a newer `AnnotIndex`, or an `Open`/`Close` queued behind it stops it before the next page,
//!   with no `Done`. All its events carry the request's `run`.
//! - Every `Tile` request is answered by exactly one of `Tile`, `TileSkipped` or `Error{tile: Some(id)}`.
//! - Memory guard (`guard.rs`): `DirectMode` comes before the first directly drawn image of its page;
//!   `MemoryReleased` can arrive at any time (also while idle, after an Android trim).

/// A PDF's password (PW.1). Kept in memory only: its `Debug` never shows it, and nothing writes it anywhere.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(String);

impl Password {
    pub fn new(p: impl Into<String>) -> Password {
        Password(p.into())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(..)")
    }
}

/// Requests to the engine thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Open a document (a filesystem path or `/proc/self/fd/N`). Closes the current one first.
    /// Answered by `Opened` or `Error{code: OpenFailed | NeedsPassword | WrongPassword}` (then there is no
    /// document). `password`: for a locked file. `journal`: the app-private folder of the
    /// journals of unsaved work (TL.3); when it holds this document's journal its steps are applied
    /// again and `Restored` follows `Opened`. None: no journal (nothing is kept if the app dies).
    Open { path: String, journal: Option<String>, password: Option<Password> },
    /// Drop the document and its display list. No answer.
    Close,
    /// The annotations of `page` (0-based), in page space. Answered by `Annots` or `Error`.
    Annots { page: i32 },
    /// TL.11, the comments list: every annotation of the document, page by page (widgets, popups and
    /// links left out), as `AnnotIndexPage` events in page order (pages without any are skipped),
    /// then one `AnnotIndexDone`. `run` is the caller's correlation id, echoed in every event of this
    /// run. It reads only each page's `/Annots` (no page content, no display list: `lists_built` does
    /// not move) and polls for a stop before every page. A `Cancel`, or a newer `AnnotIndex` or an
    /// `Open`/`Close` queued behind it, stops it within a page's read: no more events of the stopped run follow, and no
    /// `AnnotIndexDone` (a `Cancel` is answered by its `Cancelled` as always). Served before queued
    /// tiles and regions. `Error{NoDocument | NotEditable}` when there is nothing to list.
    AnnotIndex { run: u64 },
    /// Apply one user action (`step`, any number of operations, undone as one). `seq` is the caller's
    /// correlation id. Answered by `Edited` or `Error{EditFailed | NotEditable | InvalidRequest | ...}`;
    /// on any error the document is as it was before the step.
    Edit { seq: u64, step: EditStep },
    /// Undo the last step. Answered by `Edited{seq: 0, ..}`, or `Error{InvalidRequest}` when there is
    /// nothing to undo.
    Undo,
    /// Apply the last undone step again. Answered like `Undo`.
    Redo,
    /// The document's `Root /GCCData` string (the desktop's scales and viewports, F2-F3), exactly as
    /// stored. Answered by `Scales`.
    Scales,
    /// TL.22: the turn of `page` (0-based) for measuring: answered by `PageInfo{page, rotate}`, or
    /// `Error{PageOutOfRange | NoDocument | InvalidRequest}` (the last: a page object that cannot be read). Reads the page object and its page-tree parents only (never
    /// the page's drawing; no display list).
    PageInfo { page: i32 },
    /// The live annotations of `page` (made or changed in this session) drawn alone into a see-through
    /// `w` x `h` image at `zoom`, top-left pixel (`x0`, `y0`), like a `Region` (each side 1..=4096).
    /// `rev` is the edit revision the caller has seen (echoed back). Answered by `Layer`, or
    /// `LayerSkipped` when nothing on the page is live or a newer `gen` was sent; edits and layers are
    /// served before queued tiles and regions (never before a page read in flight).
    Layer { id: u64, page: i32, zoom: f32, x0: i32, y0: i32, w: u32, h: u32, gen: u64, rev: u64 },
    /// Write the document with all its changes to `path` (TL.4, PLAN-TOOLS 3.3 steps 2-3): a new or
    /// empty file in app-private storage, never the original. Incremental (MuPDF's snapshot save: the
    /// original's bytes, then one tail) unless the file was repaired on open (then written in full).
    /// The engine then opens the written file fresh and checks it. Answered by `SaveProgress`* then
    /// `Saved`, or `Error{TooLarge | NoSpace | SaveFailed}` with no file left behind; the document
    /// stays open, with its changes, either way.
    Save { path: String },
    /// After `Saved` (TL4-2): `ok` when the app's outside step has fully finished (copy published, or
    /// the marker of 3.6 cleared): the engine deletes the journal it re-keyed from. Not `ok` when that
    /// step failed or the original was put back: the engine deletes the new (empty) journal, appends to
    /// the old one again and puts its "saved up to" mark back. No answer. Edits are refused between
    /// `Saved` and this.
    SaveDone { ok: bool },
    /// Read `page` (0-based) into the display list (dropping any list of another page), then answer
    /// with `LowRes` (about [`LOWRES_WIDTH`] px wide) and `Fit` (`fit_width` px wide).
    ShowPage { page: i32, fit_width: u32 },
    /// One `TILE_SIZE` x `TILE_SIZE` tile at `zoom` with its top-left pixel at (`x0`, `y0`).
    /// `id` is the caller's correlation id (echoed back). `gen` is the view generation: once any tile with
    /// a higher `gen` has been received, queued tiles with a lower `gen` are answered with `TileSkipped`
    /// without being rendered.
    Tile { id: u64, page: i32, zoom: f32, x0: i32, y0: i32, gen: u64 },
    /// Like `Tile`, but a `w` x `h` region (each side 1..=`MAX_REGION`): the viewer asks for the whole
    /// visible area in one render (task 2c.2). Answered by `Tile` (with `w`, `h`) or `TileSkipped`.
    Region { id: u64, page: i32, zoom: f32, x0: i32, y0: i32, w: u32, h: u32, gen: u64 },
    /// Stop everything requested so far (the in-flight read or render is aborted through the shared
    /// cookie, not through the queue). Answered by `Cancelled`.
    Cancel,
    /// Drop the display list and give the freed memory back (memory pressure). Answered by `Dropped`.
    DropList,
    /// Stop the engine thread. No answer; the event channel closes when the thread has exited.
    Shutdown,
}

/// Which step of a `ShowPage` a `Progress` event is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Reading the page into the display list.
    Read,
    /// Rendering the low-res fit image from the list.
    LowRes,
    /// Rendering the full fit image from the list.
    Fit,
}

/// Events from the engine thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The document is open. `locked`: it needed its password. `editable`: it takes markups.
    Opened { pages: i32, open_ms: f64, locked: bool, editable: bool },
    /// A `ShowPage` step is still running. `ops` is MuPDF's cookie progress counter for that step
    /// (operators or list nodes done; there is no known total). `elapsed_ms` counts from the moment the
    /// engine started the `ShowPage`.
    Progress { page: i32, stage: Stage, ops: u64, elapsed_ms: f64 },
    /// Low-res fit image. `list_ms` is the read into the display list, `ms` the render (plus RGBA
    /// conversion), `total_ms` from the engine starting the `ShowPage` to this image being ready.
    /// `pt_w` x `pt_h` is the page size in points (`Doc::page_bounds`), so the UI can place tiles at any
    /// zoom (a tile at zoom z covers 1024 / z points); the same in direct mode.
    LowRes { page: i32, rgba: Vec<u8>, w: u32, h: u32, ms: f64, list_ms: f64, total_ms: f64, pt_w: f32, pt_h: f32 },
    /// Full-width fit image, same fields as `LowRes`.
    Fit { page: i32, rgba: Vec<u8>, w: u32, h: u32, ms: f64, list_ms: f64, total_ms: f64, pt_w: f32, pt_h: f32 },
    /// A rendered tile (always `TILE_SIZE` x `TILE_SIZE` RGBA).
    Tile { id: u64, gen: u64, page: i32, rgba: Vec<u8>, w: u32, h: u32, render_ms: f64 },
    /// A tile request answered without rendering: superseded by a newer `gen`, or stopped by a cancel.
    TileSkipped { id: u64, gen: u64 },
    /// Answer to `Cancel`.
    Cancelled,
    /// Answer to `DropList`. `had_list` is false if there was no list to drop.
    Dropped { had_list: bool },
    /// A request failed. `tile` is the id of the Tile, Region or Layer request that failed (TL2-1: the
    /// app gives all three ids from one counter), None for any other request.
    Error { code: ErrorCode, tile: Option<u64> },
    /// The memory guard abandoned the display-list read of `page` (partial list dropped, MuPDF's store
    /// emptied, heap trimmed; `rss_mb` is the main-process RSS after that). From now on `page` is in
    /// direct mode: its `LowRes`, `Fit` and tiles are drawn straight from the page content (slower per
    /// image, far less memory) until another page is shown. Sent once, before the first direct image;
    /// a `ShowPage` whose read was abandoned still delivers `LowRes` and `Fit` after it.
    DirectMode { page: i32, reason: MemReason, rss_mb: f64 },
    /// The engine dropped its display list (`had_list`) and emptied MuPDF's store on its own, not in
    /// answer to `DropList`: Android's trim hooks (`Trim`) or the main-process soft limit (`SoftLimit`).
    /// Only sent when something was held. `rss_mb` is the RSS afterwards.
    MemoryReleased { reason: MemReason, had_list: bool, rss_mb: f64 },
    /// Answer to `Annots`: every annotation of `page` in page order (widgets and popups left out).
    Annots { page: i32, items: Vec<AnnotItem> },
    /// TL.11: the annotations of `page` (0-based) for the comments list, in page order; only pages that
    /// hold at least one are sent, in ascending page order. `run` as in `AnnotIndex`.
    AnnotIndexPage { run: u64, page: i32, items: Vec<AnnotIndexItem> },
    /// TL.11: the index run `run` went through every page. `pages` pages were looked at, `failed` of
    /// them could not be read (skipped). Not sent for a run that was stopped.
    AnnotIndexDone { run: u64, pages: i32, failed: i32 },
    /// A step was applied (`Edit`), undone or redone (`Undo`/`Redo`, `seq` 0). `page` is the page it
    /// touched (-1 if it touched several), `rev` the document's edit revision afterwards (counts every
    /// applied step, undo and redo). `relist`: an annotation that was in the file left the page list
    /// (it is live now, drawn in the layer): the tiles of the shown page must be fetched again, and the
    /// engine reads that page once more at the next tile.
    Edited { seq: u64, page: i32, rev: u64, relist: bool },
    /// Answer to `Layer`: straight-alpha RGBA, `w` x `h`.
    Layer { id: u64, gen: u64, page: i32, rev: u64, rgba: Vec<u8>, w: u32, h: u32, render_ms: f64 },
    /// A `Layer` answered without drawing: nothing live on the page, superseded, or cancelled.
    LayerSkipped { id: u64, gen: u64 },
    /// Answer to `Scales`: the `/GCCData` JSON text unchanged, None when the document has none.
    Scales { json: Option<String> },
    /// Answer to `PageInfo` (TL.22): `rotate` is 0, 90, 180 or 270 (inherited from the page tree,
    /// brought into that range).
    PageInfo { page: i32, rotate: i32 },
    /// A `Save` is writing: `bytes` written so far (sent at least every 500 ms).
    SaveProgress { bytes: u64, elapsed_ms: f64 },
    /// A `Save` is done: the file holds `bytes` bytes and passed the engine's checks. `incremental`:
    /// the original's bytes then a tail (false: written in full, a repaired file).
    /// `old_journal` / `new_journal` (TL4-2): numbers-only tokens (hex digits) of the journal the engine
    /// re-keyed from and the one it re-keyed to ("" without a journal); the app keeps them in its save
    /// marker for `journal_drop` at start-up. No edit is taken until `SaveDone`.
    Saved { bytes: u64, incremental: bool, old_journal: String, new_journal: String },
    /// The engine found, after a save, that a markup of this session was no longer in the open document
    /// (TL.4b belt). The save was answered `SaveFailed`; the app opens the file again at the same page
    /// and the journal brings the markups back.
    Reload,
    /// Right after `Opened`: `steps` records of unsaved work (steps, undos, redos) from the document's
    /// journal were applied again ("Unsaved markups restored"). Not sent when there was nothing.
    Restored { steps: u32 },
}

// ---------------------------------------------------------------------------------------------
// annotations and edits (TL.1): plain data, page space (origin top-left, PDF points, after /Rotate and
// the CropBox, as MuPDF reports pages: desktop F1)

/// How an annotation is addressed. One made in this session (and its journal) has its `/NM` name
/// (`gl-` + 16 hex); one that was already in the file has its object number.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AnnotId {
    Name(String),
    Obj(i32),
}

/// The kinds the tools make and edit. Anything else in a file is `Other` (it can be listed and deleted,
/// not changed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotKind {
    /// Pen strokes (`ink`).
    Ink,
    /// Two `points`; `arrow` puts an open arrow at the second.
    Line,
    /// `rect`; `cloud` for a cloudy border.
    Square,
    /// Closed shape through `points`; `cloud` for a cloud.
    Polygon,
    /// Open path through `points`; `arrow` at the last point.
    PolyLine,
    /// Text box: `rect`, `text`, `font_size`, text colour `color` (Helvetica).
    FreeText,
    /// Note pin: `rect` (the icon), `text`.
    Text,
    Other,
}

/// One annotation as plain data. For Ink, Line, Polygon and PolyLine `rect` is computed by the engine
/// (reported, ignored on input).
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotData {
    pub kind: AnnotKind,
    pub rect: [f32; 4],
    pub points: Vec<[f32; 2]>,
    pub ink: Vec<Vec<[f32; 2]>>,
    /// Stroke (or text) colour, RGB 0..1.
    pub color: [f32; 3],
    /// Fill colour (Square, Polygon), if any.
    pub fill: Option<[f32; 3]>,
    /// Line width in points.
    pub width: f32,
    /// 0..1 (`/CA`).
    pub opacity: f32,
    pub arrow: bool,
    /// Line, PolyLine: an open arrow at the first point too (the desktop's measured lengths have both).
    pub arrow_start: bool,
    pub cloud: bool,
    /// `/Contents`. Comment text: never logged.
    pub text: String,
    /// FreeText only.
    pub font_size: f32,
    /// The desktop app's own keys (`/GCCKind` and the rest, AUDIT F6), when the annotation has a
    /// `/GCCKind`. For a measurement (`measure-...`) the engine also draws `text` as its label.
    pub measure: Option<Measure>,
}

/// The desktop's keys on an annotation (F5-F7): the engine stores and draws them, it does not compute.
#[derive(Clone, Debug, PartialEq)]
pub struct Measure {
    /// `/GCCKind`, e.g. `measure-length`, `measure-polylength`, `measure-area`, `measure-perimeter`.
    pub kind: String,
    /// `/GCCFmt`: the number format as the desktop's JSON text, passed through unchanged ("" = none).
    pub fmt: String,
    /// `/GCCSize`: the label's text size in points (0 = none: the desktop's default, 10).
    pub size: f32,
    /// `/GCCLabel /auto`: the label is the app's own number (worked out again on a scale change).
    pub auto_label: bool,
    /// `/GCCGroup` ("" = none).
    pub group: String,
    /// `/Subj` ("" = none).
    pub subject: String,
}

impl AnnotData {
    /// A blank annotation of `kind`: black, 1 pt, opaque, no points.
    pub fn new(kind: AnnotKind) -> AnnotData {
        AnnotData {
            kind,
            rect: [0.0; 4],
            points: Vec::new(),
            ink: Vec::new(),
            color: [0.0; 3],
            fill: None,
            width: 1.0,
            opacity: 1.0,
            arrow: false,
            arrow_start: false,
            cloud: false,
            text: String::new(),
            font_size: 12.0,
            measure: None,
        }
    }
}

/// One entry of `Annots`.
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotItem {
    pub id: AnnotId,
    pub data: AnnotData,
}

/// One row of the comments list (`AnnotIndexPage`): just what the list shows and what centres the
/// markup. `text` is `/Contents` (a measurement's label); never logged. `rect` is in page space.
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotIndexItem {
    pub id: AnnotId,
    pub kind: AnnotKind,
    /// The desktop's `/GCCKind` (`measure-length`, ...) when the annotation has one.
    pub measure: Option<String>,
    pub text: String,
    pub rect: [f32; 4],
}

/// One operation of an edit step.
#[derive(Clone, Debug, PartialEq)]
pub enum EditOp {
    /// A new annotation on `page`. `name` empty: the engine names it (`gl-` + 16 hex).
    Add { page: i32, name: String, data: AnnotData },
    /// Replace the annotation's data (same kind).
    Change { page: i32, id: AnnotId, data: AnnotData },
    /// Remove the annotation.
    Delete { page: i32, id: AnnotId },
    /// Put a removed annotation that was in the file back into the page's list at `index` (the reverse
    /// of `Delete` for `AnnotId::Obj`; the object itself was never deleted).
    Reinsert { page: i32, obj: i32, index: i32 },
    /// Set the `scales` member of the document's `Root /GCCData` JSON to `json` (the desktop's scales
    /// object, F3), keeping every other member (viewports, keys the engine does not know) as it is.
    /// `json` empty: take `scales` out (and `/GCCData` with it when nothing else is left). Page -1.
    SetScales { json: String },
    /// Set the whole `Root /GCCData` string (None: remove it). The reverse of `SetScales`, so an undo
    /// gives back exactly the string that was there. Page -1.
    SetGccData { data: Option<String> },
}

impl EditOp {
    /// The page the op touches; -1 for document-wide ops (`SetScales`).
    pub fn page(&self) -> i32 {
        match self {
            EditOp::Add { page, .. } | EditOp::Change { page, .. } | EditOp::Delete { page, .. } | EditOp::Reinsert { page, .. } => *page,
            EditOp::SetScales { .. } | EditOp::SetGccData { .. } => -1,
        }
    }
}

/// One user action: undone and redone as one.
#[derive(Clone, Debug, PartialEq)]
pub struct EditStep {
    pub ops: Vec<EditOp>,
}

/// Why the memory guard stepped in. Fixed codes (numbers only, for the measurement screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MemReason {
    /// A display-list read grew RSS by more than the list guard (`GL_LIST_GUARD_MB`, default 700).
    ListGuard = 1,
    /// The main process passed the soft limit (`GL_SOFT_LIMIT_MB`, default 1100).
    SoftLimit = 2,
    /// Android asked the app to release memory (onTrimMemory, onLowMemory, onStop).
    Trim = 3,
}

impl MemReason {
    pub fn code(self) -> u8 {
        self as u8
    }

    pub(crate) fn from_code(c: u8) -> Option<MemReason> {
        match c {
            1 => Some(MemReason::ListGuard),
            2 => Some(MemReason::SoftLimit),
            3 => Some(MemReason::Trim),
            _ => None,
        }
    }
}

/// Fixed error codes. No text, no paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum ErrorCode {
    /// The request needs an open document and there is none.
    NoDocument = 1,
    /// MuPDF could not open the file (missing, unreadable, not a PDF, ...).
    OpenFailed = 2,
    /// Page index outside 0..pages.
    PageOutOfRange = 3,
    /// Invalid parameters (zero width, bad zoom, degenerate page, ...).
    InvalidRequest = 4,
    /// MuPDF failed while reading the page into the display list.
    ReadFailed = 5,
    /// MuPDF failed while rendering.
    RenderFailed = 6,
    /// MuPDF failed while applying an edit; the document is as it was before the step.
    EditFailed = 7,
    /// The document cannot take markups (not a PDF, commenting not permitted), or the annotation's kind
    /// cannot be changed.
    NotEditable = 8,
    /// A save could not be written or did not pass its checks; nothing is left at the path.
    SaveFailed = 9,
    /// Not enough free space where the save was to be written; nothing was started.
    NoSpace = 10,
    /// Not enough memory for the save, even after the page list and the store were released; nothing
    /// was started ("This file is too large to save on this phone. Your markups are kept on the phone.").
    TooLarge = 11,
    /// The file is locked and no password was given; it is not open.
    NeedsPassword = 12,
    /// The file is locked and this is not its password; it is not open.
    WrongPassword = 13,
}

impl ErrorCode {
    pub fn code(self) -> u16 {
        self as u16
    }

    /// How an `Open` can end without a document.
    pub fn is_open_error(self) -> bool {
        matches!(self, ErrorCode::OpenFailed | ErrorCode::NeedsPassword | ErrorCode::WrongPassword)
    }
}

/// Width of the low-res fit image, in pixels (never wider than the requested fit width).
pub const LOWRES_WIDTH: u32 = 600;

/// While a step runs, a `Progress` event is sent every this many milliseconds (the first one this long
/// after the step starts); every read also ends with one final `Progress`.
pub const PROGRESS_EVERY_MS: u64 = 200;
