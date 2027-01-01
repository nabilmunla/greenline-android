//! The app's handle on the engine worker (task 2b.6): the worker thread is the single owner of all
//! MuPDF state; this module holds only plain data, the client, and the fds the worker reads through.
//!
//! - [`start`] starts the engine (`Engine::start`) and a dispatcher thread (`gl-dispatch`) that owns
//!   the `Engine` and drains its unbounded event channel continuously. Tile answers go to the waiting
//!   `gl` protocol responders ([`TileRouter`]); everything else goes to the UI as Tauri events:
//!   `gl-progress`, `gl-image` (an id the page fetches over `gl://.../img`, never pixels over IPC, plus
//!   the page size in points), `gl-cancelled`, `gl-error`, `gl-dropped`, and the memory guard's
//!   `gl-direct` (a page went to direct mode) and `gl-memory` (list and store released). Every payload
//!   carries `doc`, the document serial, so the page can drop events of a document it has already left.
//! - Open: the worker opens `/proc/self/fd/N` (the engine's `Request::Open` takes a path), so the
//!   `OwnedFd` stays here until the worker is done with it: replaced on the next `Opened` / open
//!   failure (the worker drops the old document before opening), or, on Close, released by a fence: a
//!   tile request queued after `Close`, which the worker always answers, and only after the Close.
//!
//! - Markup calls (TL.6, `markup.rs`): `Annots`, `Edit`, `Undo`, `Redo`, `Scales` and `Save` are answered
//!   one by one by the worker, in the order sent, so each command queues a waiter ([`Host::call`]) and
//!   the dispatcher completes the oldest waiter of the answer's kind (an `Error` goes to the oldest waiter).
//!   The worker's `SaveProgress`, `Reload` and `Restored` events go to the page as `gl-save-progress`,
//!   `gl-reload` and `gl-restored` (also with `doc`). `AnnotIndex` (TL.11) is not a call: its page events
//!   go out as `gl-annot-index` and `gl-annot-index-done` (with `doc` and the request's `run`). The journal folder is `<app data dir>/journal`
//!   (empty journals are swept at start-up); the save's temp file is `<app data dir>/save/save.tmp`.
//!
//! Confidentiality: nothing here logs. The fd path is a number; events carry numbers and fixed codes.

use std::collections::VecDeque;
use std::os::fd::{AsRawFd, OwnedFd};

use crate::saveinto_core::{Gate, IntoBase};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};

use greenline_engine::api::{ErrorCode, Event, MemReason, Password, Request, Stage};
// Fixed names of the guard's reasons ("list_guard", "soft_limit", "trim"), the same as the results file.
use greenline_engine::results::reason_name;
use greenline_engine::worker::{Engine, EngineClient, Stats};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::protocol::{Backend, LayerParams, StoredImage, TileDone, TileParams, TileRouter};
use crate::wire::JsIndexItem;

/// Low-res / fit images kept for the page to fetch. Each is taken on fetch; this only bounds what an
/// unfetched backlog can hold (a 1600 px fit image of a tall page is ~15 MB).
const MAX_IMAGES: usize = 3;
/// Largest fit width the UI may ask for.
pub const MAX_FIT_WIDTH: u32 = 4096;

/// Result of an open, sent from the dispatcher to the waiting `open_picked`.
pub type OpenOutcome = Result<Opened, ErrorCode>;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Opened {
    pub pages: i32,
    pub open_ms: f64,
    /// Serial of this document; every later event for it carries the same `doc`.
    pub doc: u64,
    /// The file needed its password (PW.1).
    pub locked: bool,
    /// The file takes markups.
    pub editable: bool,
}

/// A locked file waiting for its password (PW.1): its fd and what the picker said about it.
pub type Locked = (OwnedFd, tauri_plugin_glfile::Picked);

#[derive(Default)]
struct DocSlot {
    /// The fd the worker's current document reads through.
    current: Option<OwnedFd>,
    /// The fd of an `Open` the worker has not answered yet.
    opening: Option<OwnedFd>,
    open_wait: Option<mpsc::Sender<OpenOutcome>>,
    /// TL.17: the current document's base for "Save into the original" (length and fingerprint at
    /// open, and this session's own tail).
    into_base: Option<IntoBase>,
}

#[derive(Default)]
struct Images {
    next_id: u64,
    items: VecDeque<(u64, StoredImage)>,
}

/// Which answer a markup call waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallKind {
    /// `Annots` -> `Event::Annots`.
    Annots,
    /// `Edit`, `Undo` or `Redo` -> `Event::Edited`.
    Edit,
    /// `Scales` -> `Event::Scales`.
    Scales,
    /// `PageInfo` -> `Event::PageInfo` (TL.22).
    PageInfo,
    /// `Save` -> `Event::Saved`.
    Save,
}

/// What a markup call is answered with: the engine's event, or its error code.
pub type CallResult = Result<Event, ErrorCode>;

struct Call {
    kind: CallKind,
    tx: mpsc::Sender<CallResult>,
}

/// Errors the worker answers a markup call with (as opposed to a page read or an open, which go to the
/// page as `gl-error`). Only taken as a call's answer while a call is waiting.
fn is_call_error(c: ErrorCode) -> bool {
    !c.is_open_error() && !matches!(c, ErrorCode::ReadFailed | ErrorCode::RenderFailed)
}

pub struct Host {
    client: EngineClient,
    tiles: TileRouter,
    images: Mutex<Images>,
    doc: Mutex<DocSlot>,
    /// Document serial, bumped only by the dispatcher on `Opened` or an open failure, so events are
    /// tagged in exactly the order the worker produced them. (After `close_doc` the page drops all
    /// events until its next open, so Close needs no bump.)
    doc_seq: AtomicU64,
    /// The page the worker last put in direct mode (for the measurement screen).
    direct: Mutex<Option<DirectState>>,
    /// Markup calls waiting for the worker's answer, oldest first (the worker answers them in order).
    calls: Mutex<VecDeque<Call>>,
    /// `<app data dir>/journal`: the journals of unsaved work (the engine keeps one per document).
    journal_dir: PathBuf,
    /// `<app data dir>/save/save.tmp`: where `Save` writes (app-private, no user file name in the path).
    save_path: PathBuf,
    /// `(doc, steps)` of the last `Restored` event, for a page that asks after the event went by.
    restored: Mutex<Option<(u64, u32)>>,
    /// TL.21 (R3): start-up recovery of a "save into" marker is running (no save into, opens wait).
    into_gate: Arc<Gate>,
    /// TL.21 (R8): the last `Saved` was incremental (the original's bytes plus a tail).
    last_incremental: AtomicBool,
    /// PW.1: the locked file the page is asking the password for.
    locked: Mutex<Option<Locked>>,
}

#[derive(Clone, Copy)]
struct DirectState {
    doc: u64,
    page: i32,
    reason: MemReason,
}

/// 64 random bits from the standard library's per-process random hash keys (no extra crate).
fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0));
    h.finish()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Backend for Host {
    fn tile(&self, t: TileParams, done: TileDone) {
        self.tiles.queue(&self.client, t, done);
    }

    fn layer(&self, p: LayerParams, done: TileDone) {
        self.tiles.queue_layer(&self.client, p, done);
    }

    fn take_image(&self, id: u64) -> Option<StoredImage> {
        let mut g = lock(&self.images);
        let i = g.items.iter().position(|(k, _)| *k == id)?;
        g.items.remove(i).map(|(_, img)| img)
    }
}

impl Host {
    /// Queue opening `fd` (already probed seekable by the caller). Cancels whatever the worker is
    /// doing first, so a heavy page of the old document does not delay the open. Returns the receiver
    /// the dispatcher answers on; `Err` if an open is already in flight or the engine is gone.
    pub fn open(&self, fd: OwnedFd, password: Option<Password>) -> Result<mpsc::Receiver<OpenOutcome>, &'static str> {
        let mut slot = lock(&self.doc);
        if slot.open_wait.is_some() {
            return Err("E_BUSY");
        }
        let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
        let (tx, rx) = mpsc::channel();
        slot.opening = Some(fd);
        slot.open_wait = Some(tx);
        self.client.cancel();
        let journal = Some(self.journal_dir.to_string_lossy().into_owned());
        if !self.client.send(Request::Open { path, journal, password }) {
            slot.opening = None;
            slot.open_wait = None;
            return Err("E_ENGINE");
        }
        Ok(rx)
    }

    /// Cancel, close the document, and release its fd once the worker has processed the Close.
    /// False if no document was open.
    pub fn close(&self) -> bool {
        let fd = {
            let mut slot = lock(&self.doc);
            match slot.current.take() {
                Some(fd) => fd,
                None => return false,
            }
        };
        lock(&self.images).items.clear();
        *lock(&self.direct) = None;
        self.client.cancel();
        self.client.send(Request::Close);
        // Fence: any tile is answered exactly once (here: NoDocument or skipped), and only after the
        // Close before it has run, so the fd is closed only once MuPDF no longer reads it.
        let fence = TileParams { page: 0, zoom: 1.0, x0: 0, y0: 0, gen: 0, w: 1024, h: 1024 };
        self.tiles.queue(&self.client, fence, Box::new(move |_| drop(fd)));
        true
    }

    pub fn show_page(&self, page: i32, fit_width: u32) -> bool {
        // The worker ends direct mode when another page is shown (it sends no event for that).
        {
            let mut d = lock(&self.direct);
            let other_page = matches!(*d, Some(s) if s.page != page);
            if other_page {
                *d = None;
            }
        }
        // The engine client cancels the old page's work when another page is asked for (DS.2).
        self.client.send(Request::ShowPage { page, fit_width: fit_width.clamp(1, MAX_FIT_WIDTH) })
    }

    pub fn cancel(&self) -> bool {
        self.client.cancel()
    }

    /// The viewer dropped its sharp-view request `gen` without sending a newer one: stop drawing it
    /// (and anything older) so the engine is free for the next request (DS.1).
    pub fn drop_regions(&self, gen: u64) {
        self.client.supersede_regions(gen.saturating_add(1));
    }

    /// Queue a markup call: register a waiter for the answer of `kind`, then send `req`. Both happen under
    /// the waiters' lock, so the waiters' order is the order the worker receives the requests (it answers
    /// them in that order). `Err("E_ENGINE")` if the engine has stopped. The receiver gets the engine's
    /// event, or its error code; it is dropped (so `recv` fails) if the engine stops first.
    pub fn call(&self, kind: CallKind, req: Request) -> Result<mpsc::Receiver<CallResult>, &'static str> {
        let (tx, rx) = mpsc::channel();
        let mut q = lock(&self.calls);
        q.push_back(Call { kind, tx });
        if !self.client.send(req) {
            q.pop_back();
            return Err("E_ENGINE");
        }
        Ok(rx)
    }

    /// Send a request that is not answered (`SaveDone`). False if the engine has stopped.
    pub fn send(&self, req: Request) -> bool {
        self.client.send(req)
    }

    /// `<app data dir>/journal`.
    /// TL.17: the fd the viewer reads the current document through, and its "save into" base.
    pub fn into_target(&self) -> Option<(i32, IntoBase)> {
        let slot = lock(&self.doc);
        Some((slot.current.as_ref()?.as_raw_fd(), slot.into_base?))
    }

    /// TL.17: after a good save into the original, this session's tail has this length.
    pub fn set_into_tail(&self, tail: u64) {
        if let Some(b) = lock(&self.doc).into_base.as_mut() {
            b.tail = tail;
        }
    }

    /// TL.24: a second fd on the current document (for `reopen`: the same file again, no Recents id or
    /// Uri needed). None when no document is open.
    pub fn dup_current(&self) -> Option<OwnedFd> {
        lock(&self.doc).current.as_ref()?.try_clone().ok()
    }

    /// PW.1: keep a locked file until the page has its password (None: let it go).
    pub fn set_locked(&self, l: Option<Locked>) {
        *lock(&self.locked) = l;
    }

    pub fn take_locked(&self) -> Option<Locked> {
        lock(&self.locked).take()
    }

    /// TL.21 (R3): start-up recovery of a "save into" marker.
    pub fn into_gate(&self) -> Arc<Gate> {
        self.into_gate.clone()
    }

    /// TL.21 (R8): what the last `save_copy`'s `Saved` said (false before any, and after a failed one).
    pub fn set_last_incremental(&self, v: bool) {
        self.last_incremental.store(v, Relaxed);
    }

    pub fn last_incremental(&self) -> bool {
        self.last_incremental.load(Relaxed)
    }

    pub fn journal_dir(&self) -> &Path {
        &self.journal_dir
    }

    /// `<app data dir>/save/save.tmp`: where `save_copy` writes. TL.7's publish step reads it from here.
    pub fn save_path(&self) -> &Path {
        &self.save_path
    }

    /// How many unsaved steps the journal brought back when the current document opened (0: none, or
    /// already taken). For a page that was not yet listening when `gl-restored` went by.
    pub fn take_restored(&self) -> u32 {
        let doc = self.doc();
        let mut r = lock(&self.restored);
        match r.take() {
            Some((d, steps)) if d == doc => steps,
            _ => 0,
        }
    }

    /// Give a markup answer to the waiter it belongs to. Returns the event when it is not one (the
    /// caller routes it elsewhere).
    fn answer_call(&self, ev: Event) -> Option<Event> {
        // What the event answers: a kind of call, or (an error) the oldest waiting call of any kind.
        let answers: Result<CallKind, ErrorCode> = match &ev {
            Event::Annots { .. } => Ok(CallKind::Annots),
            Event::Edited { .. } => Ok(CallKind::Edit),
            Event::Scales { .. } => Ok(CallKind::Scales),
            Event::PageInfo { .. } => Ok(CallKind::PageInfo),
            Event::Saved { .. } => Ok(CallKind::Save),
            Event::Error { code, tile: None } if is_call_error(*code) => Err(*code),
            _ => return Some(ev),
        };
        let call = {
            let mut q = lock(&self.calls);
            match answers {
                Ok(kind) => q.iter().position(|c| c.kind == kind).and_then(|i| q.remove(i)),
                Err(_) => q.pop_front(),
            }
        };
        match (call, answers) {
            (Some(c), Ok(_)) => {
                let _ = c.tx.send(Ok(ev));
                None
            }
            (Some(c), Err(code)) => {
                let _ = c.tx.send(Err(code));
                None
            }
            // An answer nobody waits for: a success is dropped, an error still reaches the page.
            (None, Ok(_)) => None,
            (None, Err(_)) => Some(ev),
        }
    }

    fn doc(&self) -> u64 {
        self.doc_seq.load(Relaxed)
    }

    fn store_image(&self, img: StoredImage) -> u64 {
        let mut g = lock(&self.images);
        g.next_id += 1;
        // BUG-21: not guessable from the counter alone; unique (counter in the high bits) and below
        // 2^53, so it survives JavaScript numbers.
        let id = ((g.next_id & 0x7FFF_FFFF) << 21) | (random_u64() & 0x1F_FFFF);
        if g.items.len() >= MAX_IMAGES {
            g.items.pop_front();
        }
        g.items.push_back((id, img));
        id
    }

    /// Answer the waiting open (if any) and move the fds along. The worker has dropped the previous
    /// document by now (it does so before every open), so the previous fd can close.
    fn finish_open(&self, outcome: Result<(i32, f64, bool, bool), ErrorCode>) -> bool {
        let (wait, released) = {
            let mut slot = lock(&self.doc);
            let Some(wait) = slot.open_wait.take() else { return false };
            let opened = slot.opening.take();
            let released = match outcome {
                // The new fd becomes current; the previous document's fd is released.
                Ok(_) => {
                    // TL.17: the base of "Save into the original" is the file as opened now.
                    slot.into_base = opened.as_ref().and_then(|fd| IntoBase::of_fd(fd.as_raw_fd()));
                    std::mem::replace(&mut slot.current, opened)
                }
                // Failed: the worker has no document now; release both fds.
                Err(_) => {
                    slot.into_base = None;
                    drop(slot.current.take());
                    opened
                }
            };
            (wait, released)
        };
        drop(released);
        lock(&self.images).items.clear();
        *lock(&self.direct) = None;
        *lock(&self.restored) = None;
        let doc = self.doc_seq.fetch_add(1, Relaxed) + 1;
        let _ = wait.send(outcome.map(|(pages, open_ms, locked, editable)| Opened { pages, open_ms, doc, locked, editable }));
        true
    }

    /// Route one engine event (dispatcher thread).
    fn dispatch(&self, app: &AppHandle, ev: Event) {
        let Some(ev) = self.tiles.route(ev) else { return };
        let Some(ev) = self.answer_call(ev) else { return };
        let doc = self.doc();
        match ev {
            Event::Opened { pages, open_ms, locked, editable } => {
                self.finish_open(Ok((pages, open_ms, locked, editable)));
            }
            Event::Error { code, tile: None } if code.is_open_error() && self.finish_open(Err(code)) => {}
            Event::Error { code, .. } => emit(app, "gl-error", ErrorMsg { doc, code: code.code() }),
            Event::Progress { page, stage, ops, elapsed_ms } => {
                emit(app, "gl-progress", ProgressMsg { doc, page, stage: stage_name(stage), ops, elapsed_ms })
            }
            Event::LowRes { page, rgba, w, h, ms, list_ms, total_ms, pt_w, pt_h } => {
                let id = self.store_image(StoredImage { rgba, w, h, ms });
                emit(app, "gl-image", ImageMsg { doc, page, kind: "lowres", id, w, h, ms, list_ms, total_ms, pt_w, pt_h })
            }
            Event::Fit { page, rgba, w, h, ms, list_ms, total_ms, pt_w, pt_h } => {
                let id = self.store_image(StoredImage { rgba, w, h, ms });
                emit(app, "gl-image", ImageMsg { doc, page, kind: "fit", id, w, h, ms, list_ms, total_ms, pt_w, pt_h })
            }
            Event::Cancelled => emit(app, "gl-cancelled", DocMsg { doc }),
            Event::Dropped { had_list } => emit(app, "gl-dropped", DroppedMsg { doc, had_list }),
            Event::DirectMode { page, reason, rss_mb } => {
                *lock(&self.direct) = Some(DirectState { doc, page, reason });
                emit(app, "gl-direct", DirectMsg { doc, page, reason: reason_name(reason), rss_mb })
            }
            Event::MemoryReleased { reason, had_list, rss_mb } => {
                emit(app, "gl-memory", MemoryMsg { doc, reason: reason_name(reason), had_list, rss_mb })
            }
            // A `Save` is writing (the answer, `Saved`, went to its waiter).
            Event::SaveProgress { bytes, elapsed_ms } => emit(app, "gl-save-progress", SaveProgressMsg { doc, bytes, elapsed_ms }),
            // The worker lost a markup of this session after a save: the page opens the file again at the
            // same page (the journal brings the markups back).
            Event::Reload => emit(app, "gl-reload", DocMsg { doc }),
            // Right after `Opened`: unsaved work from the journal was applied again.
            Event::Restored { steps } => {
                *lock(&self.restored) = Some((doc, steps));
                emit(app, "gl-restored", RestoredMsg { doc, steps })
            }
            // The comments list (TL.11): the index streams page by page, with the request's `run`.
            Event::AnnotIndexPage { run, page, items } => {
                emit(app, "gl-annot-index", IndexPageMsg { doc, run, page, items: items.iter().map(JsIndexItem::from).collect() })
            }
            Event::AnnotIndexDone { run, pages, failed } => emit(app, "gl-annot-index-done", IndexDoneMsg { doc, run, pages, failed }),
            // Tile, layer and markup answers were consumed above; anything added later is ignored here.
            _ => {}
        }
    }

    /// Whether `page` of the current document is in direct mode (the last `DirectMode` event was for it
    /// and no other page has been shown since), and why.
    pub fn direct_mode(&self, page: i32) -> Option<MemReason> {
        let doc = self.doc();
        let state: Option<DirectState> = *lock(&self.direct);
        state.filter(|d| d.doc == doc && d.page == page).map(|d| d.reason)
    }

    /// The engine's counters (direct renders, memory releases, ...).
    pub fn stats(&self) -> Stats {
        self.client.stats()
    }

    /// The engine thread has gone: fail every waiter.
    fn engine_gone(&self) {
        self.tiles.fail_all();
        // Dropping the waiters' senders fails every markup call's `recv`.
        lock(&self.calls).clear();
        *lock(&self.restored) = None;
        let mut slot = lock(&self.doc);
        if let Some(w) = slot.open_wait.take() {
            let _ = w.send(Err(ErrorCode::OpenFailed));
        }
        slot.opening = None;
        // BUG-23: the worker is gone, so nothing reads the open document any more: release its fd.
        drop(slot.current.take());
        drop(slot);
        lock(&self.images).items.clear();
        *lock(&self.direct) = None;
    }
}

fn emit<S: Serialize + Clone>(app: &AppHandle, name: &str, payload: S) {
    let _ = app.emit(name, payload);
}

fn stage_name(s: Stage) -> &'static str {
    match s {
        Stage::Read => "read",
        Stage::LowRes => "lowres",
        Stage::Fit => "fit",
    }
}

#[derive(Clone, Serialize)]
struct DocMsg {
    doc: u64,
}

#[derive(Clone, Serialize)]
struct ErrorMsg {
    doc: u64,
    code: u16,
}

/// `gl-error` when the engine thread has gone: the fixed code instead of an `ErrorCode` number.
#[derive(Clone, Serialize)]
struct EngineGoneMsg {
    doc: u64,
    code: &'static str,
}

#[derive(Clone, Serialize)]
struct DroppedMsg {
    doc: u64,
    had_list: bool,
}

#[derive(Clone, Serialize)]
struct ProgressMsg {
    doc: u64,
    page: i32,
    stage: &'static str,
    ops: u64,
    elapsed_ms: f64,
}

#[derive(Clone, Serialize)]
struct ImageMsg {
    doc: u64,
    page: i32,
    kind: &'static str,
    /// Fetch as `gl://.../img?id=<id>` (once).
    id: u64,
    w: u32,
    h: u32,
    ms: f64,
    list_ms: f64,
    total_ms: f64,
    /// Page size in points (the engine's page bounds): the viewer's 400 % tile grid is built on it.
    pt_w: f32,
    pt_h: f32,
}

/// `gl-direct`: the memory guard put `page` in direct mode (drawn without a display list until another
/// page is shown). `reason` is "list_guard", "soft_limit" or "trim"; `rss_mb` the main-process RSS after.
#[derive(Clone, Serialize)]
struct DirectMsg {
    doc: u64,
    page: i32,
    reason: &'static str,
    rss_mb: f64,
}

/// `gl-memory`: the engine released its display list and MuPDF's store on its own (trim or soft limit).
#[derive(Clone, Serialize)]
struct MemoryMsg {
    doc: u64,
    reason: &'static str,
    had_list: bool,
    rss_mb: f64,
}

/// `gl-save-progress`: a save is writing; `bytes` written so far.
#[derive(Clone, Serialize)]
struct SaveProgressMsg {
    doc: u64,
    bytes: u64,
    elapsed_ms: f64,
}

/// `gl-restored`: `steps` records of unsaved work from the journal were applied when the document opened.
#[derive(Clone, Serialize)]
struct RestoredMsg {
    doc: u64,
    steps: u32,
}

/// `gl-annot-index`: the comments list's rows of one page (only pages that have markups are sent).
#[derive(Clone, Serialize)]
struct IndexPageMsg {
    doc: u64,
    run: u64,
    page: i32,
    items: Vec<JsIndexItem>,
}

/// `gl-annot-index-done`: the run went through every page (`failed` of `pages` could not be read).
#[derive(Clone, Serialize)]
struct IndexDoneMsg {
    doc: u64,
    run: u64,
    pages: i32,
    failed: i32,
}

/// Start the engine and the dispatcher. The returned host goes into Tauri state.
pub fn start(app: AppHandle) -> std::io::Result<Arc<Host>> {
    // App-private folders (TL.6): the journals of unsaved work and the save's temp file. Empty journals
    // (a header and no step) are removed now; a journal with steps is never removed by age.
    let data = app.path().app_data_dir().map_err(|_| std::io::Error::other("no app data folder"))?;
    let (journal_dir, save_dir) = (data.join("journal"), data.join("save"));
    let _ = std::fs::create_dir_all(&journal_dir);
    let _ = std::fs::create_dir_all(&save_dir);
    let _ = greenline_engine::journal::sweep_empty(&journal_dir);
    // Memory limits by the phone's RAM (task 2c.2b): 1,500 / 2,300 MB on the 16 GB test phone.
    let engine = Engine::start_with(greenline_engine::guard::GuardConfig::for_device())?;
    let host = Arc::new(Host {
        client: engine.client(),
        tiles: TileRouter::default(),
        images: Mutex::new(Images::default()),
        doc: Mutex::new(DocSlot::default()),
        doc_seq: AtomicU64::new(0),
        direct: Mutex::new(None),
        calls: Mutex::new(VecDeque::new()),
        journal_dir,
        save_path: save_dir.join("save.tmp"),
        restored: Mutex::new(None),
        into_gate: Arc::new(Gate::default()),
        last_incremental: AtomicBool::new(false),
            locked: Mutex::new(None),
    });
    let h = host.clone();
    std::thread::Builder::new().name("gl-dispatch".into()).spawn(move || {
        // Owns the engine: the receiver is drained here for the life of the app.
        for ev in engine.events().iter() {
            h.dispatch(&app, ev);
        }
        h.engine_gone();
        emit(&app, "gl-error", EngineGoneMsg { doc: h.doc(), code: "E_ENGINE" });
    })?;
    Ok(host)
}
