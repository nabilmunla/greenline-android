//! TL.7 "Save a copy" and Share (PLAN-TOOLS 3.3, 3.4, 3.5), the steps outside the engine. The page runs
//! them in order:
//! 1. `save_begin`: free space (twice the file plus 32 MB) and the save marker (Kotlin).
//! 2. `save_copy` (markup.rs): the engine writes and checks the private temp file; journal tokens back.
//! 3. `publish_copy {old_journal, new_journal}`: the temp file becomes a new item in Downloads/Greenline
//!    (hidden, filled with a SHA-256, read back, published; an older copy of this session is replaced).
//! 4. `save_done {ok}` (markup.rs): `ok` after 3 succeeded, else not.
//!
//! At start-up `save_recover` finishes or undoes a save the app was killed in and drops the journal the
//! marker's state names (engine `journal_drop`). `share_copy` shares the copy saved this session,
//! `share_original` the open file itself.
//! Errors are fixed codes only (no names, no URIs).

use std::sync::Arc;

use tauri::{AppHandle, State};
use tauri_plugin_glfile::GlFileExt;

use crate::host::Host;
use crate::wire::ErrJs;

/// Step 1. `{code}` "NO_SPACE" (the page says how much is needed: twice the file plus 32 MB), or
/// "NO_DOCUMENT", "E_SAVE_MARKER".
#[tauri::command]
pub async fn save_begin(app: AppHandle) -> Result<(), ErrJs> {
    app.glfile().save_begin().await.map(|_| ()).map_err(ErrJs::new)
}

/// Step 3. Answers the recent-file id of the published copy.
#[tauri::command]
pub async fn publish_copy(app: AppHandle, host: State<'_, Arc<Host>>, old_journal: String, new_journal: String) -> Result<Option<String>, ErrJs> {
    let temp = host.save_path().to_str().ok_or(ErrJs::new("E_SAVE_PUBLISH"))?.to_owned();
    let v = app.glfile().publish_copy(&temp, &old_journal, &new_journal).await.map_err(ErrJs::new)?;
    Ok(v.get("recent_id").and_then(|x| x.as_str()).map(String::from))
}

/// Start-up: finish or undo a save the app was killed in. Answers the fixed message code to show once
/// ("LAST_SAVE_DID_NOT_FINISH") or null.
#[tauri::command]
pub async fn save_recover(app: AppHandle, host: State<'_, Arc<Host>>) -> Result<Option<String>, ErrJs> {
    let v = app.glfile().save_recover().await.map_err(ErrJs::new)?;
    if let Some(token) = v.get("drop").and_then(|x| x.as_str()) {
        let _ = greenline_engine::journal::journal_drop(host.journal_dir(), token);
    }
    // A save that was cut short leaves the private temp file: it goes (never published).
    if v.get("message").and_then(|x| x.as_str()).is_some() {
        let _ = std::fs::remove_file(host.save_path());
    }
    Ok(v.get("message").and_then(|x| x.as_str()).map(String::from))
}

/// Share the copy saved in this session (`{code}` "NO_COPY" if there is none yet).
#[tauri::command]
pub async fn share_copy(app: AppHandle) -> Result<(), ErrJs> {
    app.glfile().share_copy().await.map(|_| ()).map_err(ErrJs::new)
}

/// SH.1: share the open file itself (`{code}` "NO_DOCUMENT", "E_SHARE").
#[tauri::command]
pub async fn share_original(app: AppHandle) -> Result<(), ErrJs> {
    app.glfile().share_original().await.map(|_| ()).map_err(ErrJs::new)
}
