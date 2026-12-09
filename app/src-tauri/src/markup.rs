//! The page's markup commands (TL.6): list, edit, undo, redo, the document's `/GCCData`, saving a copy,
//! and the journal. Thin: each command sends one engine request through [`Host::call`], waits for the
//! worker's answer on a blocking-pool thread (off the async runtime, as `open.rs` does) and maps it to the
//! page's plain-data spelling (`wire.rs`).
//!
//! Commands (JS `invoke` names and argument keys):
//! - `annots {page}` -> `[{id, data}]`
//! - `annot_index {run}` -> bool; the comments list's rows follow as `gl-annot-index*` events (TL.11)
//! - `edit {step}` -> `{rev, page, relist}`; `undo {}` / `redo {}` -> `{rev, page, relist}`
//! - `doc_data {}` -> `{gcc}` (the `/GCCData` text unchanged, null if none)
//! - `page_info {page}` -> `{page, rotate}` (TL.22: the page's turn, 0 / 90 / 180 / 270)
//! - `save_copy {}` -> `{bytes, incremental, old_journal, new_journal}`; progress comes as `gl-save-progress`
//! - `save_done {ok}` -> bool (the outside step finished (`ok`) or failed; see `Request::SaveDone`)
//! - `save_end {}` -> bool (TL.21: after a save into the original ended well, the copy-save marker and
//!   the temp file go)
//! - `journal_drop {token}` -> bool (start-up recovery; needs no open document)
//! - `restored {}` -> number of journal steps brought back when the current document opened (once)
//!
//! A rejected command carries `{code}`: an engine error name ("EditFailed", "NotEditable",
//! "InvalidRequest", "NoDocument", "PageOutOfRange", "SaveFailed", "NoSpace", "TooLarge", ...), or
//! "E_ENGINE" when the engine has stopped. Never text from MuPDF, a comment, a file name or a Uri.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc};

use greenline_engine::api::{Event, Request};
use tauri::State;

use crate::host::{CallKind, CallResult, Host};
use crate::wire::{code_name, DocDataJs, EditedJs, ErrJs, JsItem, JsStep, PageInfoJs, SavedJs};

const E_ENGINE: &str = "E_ENGINE";

/// Correlation numbers for `Edit` (the worker echoes them; undo and redo answer with 0).
static EDIT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Wait for the worker's answer to a call, on a blocking-pool thread.
async fn answer(rx: mpsc::Receiver<CallResult>) -> Result<Event, ErrJs> {
    match tauri::async_runtime::spawn_blocking(move || rx.recv()).await {
        Ok(Ok(Ok(ev))) => Ok(ev),
        Ok(Ok(Err(code))) => Err(ErrJs::new(code_name(code))),
        // The waiter was dropped (the engine thread stopped) or the pool failed.
        _ => Err(ErrJs::new(E_ENGINE)),
    }
}

/// Queue a call and wait for its answer.
async fn ask(host: &Host, kind: CallKind, req: Request) -> Result<Event, ErrJs> {
    let rx = host.call(kind, req).map_err(ErrJs::new)?;
    answer(rx).await
}

fn edited(ev: Event) -> Result<EditedJs, ErrJs> {
    match ev {
        Event::Edited { page, rev, relist, .. } => Ok(EditedJs { rev, page, relist }),
        _ => Err(ErrJs::new(E_ENGINE)),
    }
}

/// The markups of `page` (0-based), in page order, in page space.
#[tauri::command]
pub async fn annots(host: State<'_, Arc<Host>>, page: i32) -> Result<Vec<JsItem>, ErrJs> {
    match ask(&host, CallKind::Annots, Request::Annots { page }).await? {
        Event::Annots { items, .. } => Ok(items.iter().map(JsItem::from).collect()),
        _ => Err(ErrJs::new(E_ENGINE)),
    }
}

/// TL.11, the comments list: start an index run of every markup of the document (`Request::AnnotIndex`).
/// The rows are not the answer: they stream to the page as `gl-annot-index` `{doc, run, page, items}`
/// (`items`: `[{id, kind, measure, text, rect}]`, only pages that have markups, ascending) and
/// `gl-annot-index-done` `{doc, run, pages, failed}`. A newer run, a cancel or an open stops the older
/// one (no done event for it). Returns false if the engine has stopped. With no document the engine's
/// error reaches the page as `gl-error`.
#[tauri::command]
pub fn annot_index(host: State<'_, Arc<Host>>, run: u64) -> bool {
    host.send(Request::AnnotIndex { run })
}

/// Apply one user action (any number of ops, undone as one).
#[tauri::command]
pub async fn edit(host: State<'_, Arc<Host>>, step: JsStep) -> Result<EditedJs, ErrJs> {
    let step = step.into_engine()?;
    let seq = EDIT_SEQ.fetch_add(1, Relaxed);
    edited(ask(&host, CallKind::Edit, Request::Edit { seq, step }).await?)
}

/// Undo the last step (`InvalidRequest` when there is nothing to undo).
#[tauri::command]
pub async fn undo(host: State<'_, Arc<Host>>) -> Result<EditedJs, ErrJs> {
    edited(ask(&host, CallKind::Edit, Request::Undo).await?)
}

/// Apply the last undone step again.
#[tauri::command]
pub async fn redo(host: State<'_, Arc<Host>>) -> Result<EditedJs, ErrJs> {
    edited(ask(&host, CallKind::Edit, Request::Redo).await?)
}

/// TL.22: the turn of `page` (0-based) for measuring: 0, 90, 180 or 270 (the page's `/Rotate`, inherited
/// from the page tree). The engine reads no page content for it.
#[tauri::command]
pub async fn page_info(host: State<'_, Arc<Host>>, page: i32) -> Result<PageInfoJs, ErrJs> {
    match ask(&host, CallKind::PageInfo, Request::PageInfo { page }).await? {
        Event::PageInfo { page, rotate } => Ok(PageInfoJs { page, rotate }),
        _ => Err(ErrJs::new(E_ENGINE)),
    }
}

/// The document's data the page needs: its `/GCCData` text (the desktop's scales and viewports). Each
/// page's turn comes from `page_info` (TL.22).
#[tauri::command]
pub async fn doc_data(host: State<'_, Arc<Host>>) -> Result<DocDataJs, ErrJs> {
    match ask(&host, CallKind::Scales, Request::Scales).await? {
        Event::Scales { json } => Ok(DocDataJs { gcc: json }),
        _ => Err(ErrJs::new(E_ENGINE)),
    }
}

/// Write the document with its changes to the app-private temp file (`Host::save_path`, never the
/// original, no user file name in the path) and answer with the engine's numbers. `gl-save-progress`
/// events go to the page meanwhile. The engine takes no edit until `save_done`.
///
/// TODO(TL.7, `share_copy`): the publish step goes after this: the page (or `share_copy`) hands
/// `Host::save_path()` to the glfile plugin (MediaStore pending insert, copy with SHA-256, read-back,
/// publish), then calls `save_done {ok: true}`; after any failure `save_done {ok: false}`. The two
/// journal tokens returned here go into the save marker for start-up recovery (`journal_drop`).
#[tauri::command]
pub async fn save_copy(host: State<'_, Arc<Host>>) -> Result<SavedJs, ErrJs> {
    let path = host.save_path();
    // A new or empty file is what the engine wants; whatever an earlier save left is not wanted.
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::remove_file(path);
    let path = path.to_str().ok_or_else(|| ErrJs::new("SaveFailed"))?.to_owned();
    host.set_last_incremental(false);
    let answer = match ask(&host, CallKind::Save, Request::Save { path }).await {
        Ok(Event::Saved { bytes, incremental, old_journal, new_journal }) => Ok(SavedJs { bytes, incremental, old_journal, new_journal }),
        Ok(_) => Err(ErrJs::new(E_ENGINE)),
        Err(e) => Err(e),
    };
    match &answer {
        // TL.21 (R8): save_into writes into the original only after an incremental save
        Ok(s) => host.set_last_incremental(s.incremental),
        // TL.21 (R9): a failed save_copy always sends SaveDone{ok: false} (the engine ignores it when no
        // save waits; after a stray error taken as this answer it would otherwise refuse every edit)
        Err(_) => {
            for req in crate::saveinto_core::after_failed_save_copy() {
                host.send(req);
            }
        }
    }
    answer
}

/// TL.21 (R2): after `save_into` answered SAVED and `save_done {ok: true}`: the copy-save marker that
/// `save_begin` wrote and the private temp file go, so the next start has nothing to say. True when done.
#[tauri::command]
pub async fn save_end(app: tauri::AppHandle, host: State<'_, Arc<Host>>) -> Result<bool, ErrJs> {
    use tauri_plugin_glfile::GlFileExt;
    let temp = host.save_path().to_string_lossy().into_owned();
    let ok = app.glfile().save_end(&temp).await.is_ok();
    // (off Android the plugin has no marker; the temp file still goes)
    let _ = std::fs::remove_file(host.save_path());
    Ok(ok)
}

/// After `save_copy`: `ok` when the outside step (publishing the copy) has fully finished, so the engine
/// deletes the old journal; not `ok` when it failed or the original was put back, so the engine deletes
/// the new one and goes on with the old. False if the engine has stopped.
#[tauri::command]
pub fn save_done(host: State<'_, Arc<Host>>, ok: bool) -> bool {
    host.send(Request::SaveDone { ok })
}

/// Start-up recovery: delete the journal a save marker's token names, with no document open. Fine if it
/// is already gone; `{code: "InvalidRequest"}` for anything that is not a token.
#[tauri::command]
pub fn journal_drop(host: State<'_, Arc<Host>>, token: String) -> Result<bool, ErrJs> {
    greenline_engine::journal::journal_drop(host.journal_dir(), &token)
        .map(|_| true)
        .map_err(|e| ErrJs::new(if e.kind() == std::io::ErrorKind::InvalidInput { "InvalidRequest" } else { "E_IO" }))
}

/// How many unsaved steps the journal brought back when the current document opened; 0 if none or if
/// already asked. (`gl-restored` carries the same number as an event.)
#[tauri::command]
pub fn restored(host: State<'_, Arc<Host>>) -> u32 {
    host.take_restored()
}
