//! TL.17 "Save into the original" (PLAN-TOOLS 3.6): the app's commands. The page runs, after the engine
//! has written and checked the private temp file (`save_copy` in markup.rs, steps 1-2):
//! - `save_into {}` -> one code: "SAVED" (then `save_done {ok: true}` and `save_end {}`), a reason code
//!   of 3.6 ("FROM_OTHER_APP", "READ_GRANT_ONLY", "GRANT_GONE", "STORAGE", "CHANGED", "DAMAGED": nothing
//!   was written; the page publishes a copy from the same temp file and shows the sentence), "WAITING"
//!   (TL.21: a put-back waits for the next start, or start-up recovery runs: nothing was opened),
//!   "UNCHANGED" (the write failed and the original was put back and checked; a copy is saved instead),
//!   or "PUT_BACK_FAILED" (reported, never hidden; the marker stays for the next start).
//! - At start-up, before any file is opened: `save_into_recover {}` -> "NOTHING", "PUT_BACK" ("The
//!   last save did not finish. The original is unchanged. Your markups are still here."), "LEFT_ALONE"
//!   (a damaged marker, a file that does not match, a Recents entry removed or a write grant gone:
//!   nothing touched, said once, the marker retired), "RETRY" (the file could not be reached: the marker
//!   stays and is tried again at the next start; said the first time only), "RETRY_QUIET" (the same,
//!   already said). A file opened while it runs waits for it.
//! The original is only ever written through the engine crate's saveback.rs (it refuses anything below
//! the base length) on an fd the plugin opened in mode "rw".

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::Arc;

use greenline_engine::saveback::{self, FdFile};
use tauri::{AppHandle, State};
use tauri_plugin_glfile::GlFileExt;

use crate::host::Host;
use crate::saveinto_core::{may_save_into, recover_answer, recover_start, save_into as steps, unreachable_answer, IntoOutcome, RecoverStart};
use crate::wire::ErrJs;

fn marker_paths(host: &Host) -> (PathBuf, PathBuf) {
    let dir = host.save_path().parent().map(PathBuf::from).unwrap_or_default();
    (dir.join("into.marker"), dir.join("into.backup"))
}

#[tauri::command]
pub async fn save_into(app: AppHandle, host: State<'_, Arc<Host>>) -> Result<&'static str, ErrJs> {
    let (marker, backup) = marker_paths(&host);
    // R3: not while a put-back waits or recovery runs (before any file is opened)
    if let Err(code) = may_save_into(&marker, &host.into_gate()) {
        return Ok(code);
    }
    // R8: the engine wrote the temp file in full (a repaired file): not the original plus a tail
    if !host.last_incremental() {
        return Ok("DAMAGED");
    }
    let (wfd, token) = match app.glfile().open_for_write().await {
        Ok(v) => v,
        Err(code) => return Ok(code),
    };
    // SAFETY: a detached fd the plugin handed over: owned (and closed) here.
    let write = unsafe { OwnedFd::from_raw_fd(wfd) };
    let Some((read_fd, base)) = host.into_target() else { return Ok("STORAGE") };
    let temp = host.save_path().to_path_buf();
    // R6: the Recents entry stays in a full list while a put-back may need it
    let _ = app.glfile().hold_recent(&token).await;
    let incremental = host.last_incremental();
    let out = tauri::async_runtime::spawn_blocking(move || {
        let mut target = FdFile { fd: write.as_raw_fd() };
        let out = steps(read_fd, write.as_raw_fd(), &mut target, base, incremental, &temp, &token, &marker, &backup);
        drop(write);
        out
    })
    .await
    .map_err(|_| ErrJs::new("E_ENGINE"))?;
    // (a marker stays only after PUT_BACK_FAILED: then the entry stays held for the next start)
    if out != IntoOutcome::PutBackFailed {
        let _ = app.glfile().hold_recent("").await;
    }
    if let IntoOutcome::Saved(tail) = out {
        host.set_into_tail(tail);
    }
    Ok(out.code())
}

#[tauri::command]
pub async fn save_into_recover(app: AppHandle, host: State<'_, Arc<Host>>) -> Result<&'static str, ErrJs> {
    let gate = host.into_gate();
    if !gate.begin() {
        return Ok("NOTHING"); // (one is already running)
    }
    let code = recover(&app, &host).await;
    gate.end();
    code
}

async fn recover(app: &AppHandle, host: &Host) -> Result<&'static str, ErrJs> {
    let (marker, backup) = marker_paths(host);
    let id = match recover_start(&marker, &backup) {
        RecoverStart::Nothing => return Ok("NOTHING"),
        RecoverStart::LeftAlone => {
            let _ = app.glfile().hold_recent("").await;
            return Ok("LEFT_ALONE");
        }
        RecoverStart::Open(id) => id,
    };
    let wfd = match app.glfile().open_recent_for_write(&id).await {
        Ok((wfd, _)) => wfd,
        Err(code) => {
            let answer = unreachable_answer(code, &marker, &backup);
            if answer == "LEFT_ALONE" {
                let _ = app.glfile().hold_recent("").await;
            }
            return Ok(answer);
        }
    };
    // SAFETY: as in `save_into`.
    let write = unsafe { OwnedFd::from_raw_fd(wfd) };
    let (m2, b2) = (marker.clone(), backup.clone());
    let rec = tauri::async_runtime::spawn_blocking(move || {
        let r = saveback::recover(&mut FdFile { fd: write.as_raw_fd() }, &m2, &b2);
        drop(write);
        r
    })
    .await
    .map_err(|_| ErrJs::new("E_ENGINE"))?;
    let answer = recover_answer(rec, &marker, &backup);
    if matches!(answer, "PUT_BACK" | "LEFT_ALONE") {
        let _ = app.glfile().hold_recent("").await;
    }
    Ok(answer)
}
