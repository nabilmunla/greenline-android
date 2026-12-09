//! TL.17 "Save into the original" (PLAN-TOOLS 3.6), the part with no Tauri in it, so it is tested on
//! the host (engine/tests/app_protocol.rs compiles this file directly). The app's `save_into` command
//! (saveinto.rs) calls [`save_into`] with the fds and the open session's base.
//!
//! Order: the engine has already written and checked the private temp file (3.6 step 2); then
//! `saveback::check` on the "rw" fd (step 3) - a refusal returns its reason code and NOTHING is written
//! (`apply` is never reached); then `saveback::apply` (steps 4-7), which puts the file back itself on a
//! failure: "unchanged" is only answered once that put-back has been checked.

use std::path::Path;

use greenline_engine::saveback::{self, ApplyError, FdFile, Refusal, TailFile};

/// The open session's base (3.6: the file's length when it was opened this session and the
/// fingerprint of that base), and the length of this session's own tail after earlier saves into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntoBase {
    pub len: u64,
    pub fp: u64,
    pub tail: u64,
}

impl IntoBase {
    /// The base of the file the viewer reads through `read_fd`, taken when it is opened.
    pub fn of_fd(read_fd: i32) -> Option<IntoBase> {
        let f = FdFile { fd: read_fd };
        let len = f.len().ok()?;
        let fp = saveback::base_fingerprint(&f, len).ok()?;
        Some(IntoBase { len, fp, tail: 0 })
    }
}

/// How a save into the original ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntoOutcome {
    /// The tail is in the original and read back: "Saved into the original." New tail length inside.
    Saved(u64),
    /// A check of 3.6 failed before anything was written: the reason code ("STORAGE", "CHANGED",
    /// "DAMAGED"); the app saves a copy instead and says why.
    Refused(&'static str),
    /// The write failed and the original was put back and checked: "Could not save into the original.
    /// It is unchanged. Saved a marked copy instead."
    Unchanged,
    /// The write failed and so did the put-back: the marker stays for the next start (reported, never
    /// hidden).
    PutBackFailed,
}

impl IntoOutcome {
    pub fn code(self) -> &'static str {
        match self {
            IntoOutcome::Saved(_) => "SAVED",
            IntoOutcome::Refused(r) => r,
            IntoOutcome::Unchanged => "UNCHANGED",
            IntoOutcome::PutBackFailed => "PUT_BACK_FAILED",
        }
    }
}

fn reason(r: Refusal) -> &'static str {
    match r {
        Refusal::Changed => "CHANGED",
        Refusal::NotIncremental => "DAMAGED",
        Refusal::Storage | Refusal::NotSameFile | Refusal::Io => "STORAGE",
    }
}

/// 3.6 steps 3-7 on `write_fd` (the original opened "rw"), reading back through `read_fd` (the viewer's
/// fd). `target` is the writer used for the tail (normally `FdFile { fd: write_fd }`; tests wrap it).
/// `incremental`: the engine's `Saved` said the temp file is the original's bytes plus a tail.
#[allow(clippy::too_many_arguments)]
pub fn save_into<T: TailFile>(
    read_fd: i32,
    write_fd: i32,
    target: &mut T,
    base: IntoBase,
    incremental: bool,
    temp: &Path,
    file_token: &str,
    marker: &Path,
    backup: &Path,
) -> IntoOutcome {
    // R8: a file the engine wrote in full (repaired on open) is not the original plus a tail
    if !incremental {
        return IntoOutcome::Refused("DAMAGED");
    }
    let plan = match saveback::check(read_fd, write_fd, base.len, base.fp, base.len + base.tail, temp) {
        Ok(p) => p,
        Err(r) => return IntoOutcome::Refused(reason(r)),
    };
    let reader = FdFile { fd: read_fd };
    match saveback::apply(target, &reader, &plan, file_token, marker, backup) {
        Ok(()) => IntoOutcome::Saved(plan.tail.len() as u64),
        Err(ApplyError::NotStarted) => IntoOutcome::Refused("STORAGE"),
        Err(ApplyError::Unchanged) => IntoOutcome::Unchanged,
        Err(ApplyError::PutBackFailed) => IntoOutcome::PutBackFailed,
    }
}

// ---------------------------------------------------------------------------------------------
// TL.21: the guards and the clean ends (R3, R6, R9).

/// R3: the one code a save into an original is refused with while a put-back waits for the next start
/// or start-up recovery runs (the page saves a copy and says "Could not save into the original. Saved
/// a marked copy instead.").
pub const WAITING: &str = "WAITING";

/// R3: start-up recovery of a "save into" marker is running. A save into an original is refused while
/// it runs, and a file opened meanwhile waits for it to end.
#[derive(Default)]
pub struct Gate {
    busy: std::sync::Mutex<bool>,
    cv: std::sync::Condvar,
}

impl Gate {
    fn lock(&self) -> std::sync::MutexGuard<'_, bool> {
        self.busy.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Recovery starts; false if one is already running (the caller then does not run a second).
    pub fn begin(&self) -> bool {
        let mut b = self.lock();
        if *b {
            return false;
        }
        *b = true;
        true
    }
    pub fn end(&self) {
        *self.lock() = false;
        self.cv.notify_all();
    }
    pub fn busy(&self) -> bool {
        *self.lock()
    }
    /// Wait (at most `limit`) for a running recovery to end. True when none runs (any more).
    pub fn wait(&self, limit: std::time::Duration) -> bool {
        let g = self.lock();
        let (g, _) = self.cv.wait_timeout_while(g, limit, |busy| *busy).unwrap_or_else(|e| e.into_inner());
        !*g
    }
}

/// R3: whether a save into an original may start: not while a "save into" marker exists (a put-back
/// waits for the next start: a new save would write over its backup) and not while recovery runs.
/// Looks at the marker's name only: nothing is opened or written.
pub fn may_save_into(marker: &Path, gate: &Gate) -> Result<(), &'static str> {
    if gate.busy() || marker.exists() {
        return Err(WAITING);
    }
    Ok(())
}

/// What start-up finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoverStart {
    /// No marker: nothing to say.
    Nothing,
    /// The marker is torn or altered: retired (marker and backup deleted); said once ("LEFT_ALONE").
    LeftAlone,
    /// A marker for the Recents entry with this token: open that file and put it back.
    Open(String),
}

/// R6: the file that says "RETRY" was already said once for the waiting marker.
pub fn retry_flag(marker: &Path) -> std::path::PathBuf {
    marker.with_extension("retry")
}

/// R6: a marker that can never be used goes, with its backup and its retry flag (the folder synced).
fn retire(marker: &Path, backup: &Path) {
    let _ = std::fs::remove_file(marker);
    let _ = std::fs::remove_file(backup);
    let _ = std::fs::remove_file(retry_flag(marker));
    if let Some(d) = marker.parent() {
        if let Ok(d) = std::fs::File::open(d) {
            let _ = d.sync_all();
        }
    }
}

/// R6: "RETRY" the first time a waiting marker cannot be put back, "RETRY_QUIET" (nothing shown) after.
fn retry(marker: &Path) -> &'static str {
    let flag = retry_flag(marker);
    if flag.exists() {
        return "RETRY_QUIET";
    }
    let _ = std::fs::write(&flag, b"");
    "RETRY"
}

pub fn recover_start(marker: &Path, backup: &Path) -> RecoverStart {
    match saveback::Marker::read(marker) {
        Ok(m) => RecoverStart::Open(m.file),
        Err(saveback::MarkerError::None) => RecoverStart::Nothing,
        Err(saveback::MarkerError::Damaged) => {
            retire(marker, backup);
            RecoverStart::LeftAlone
        }
    }
}

/// The code for what `saveback::recover` did. LEFT_ALONE retires the marker (said once); RETRY keeps it.
pub fn recover_answer(rec: saveback::Recovery, marker: &Path, backup: &Path) -> &'static str {
    match rec {
        saveback::Recovery::Nothing => "NOTHING",
        // (recover deleted marker and backup itself; the retry flag goes too)
        saveback::Recovery::PutBack => {
            let _ = std::fs::remove_file(retry_flag(marker));
            "PUT_BACK"
        }
        saveback::Recovery::MarkerDamaged | saveback::Recovery::NotTheFile => {
            retire(marker, backup);
            "LEFT_ALONE"
        }
        saveback::Recovery::Failed => retry(marker),
    }
}

/// The plugin could not open the file the marker names: NO_ENTRY (the user removed the Recents entry)
/// or GRANT_GONE can never be put back (LEFT_ALONE once, retired); anything else is tried again.
pub fn unreachable_answer(code: &str, marker: &Path, backup: &Path) -> &'static str {
    match code {
        "NO_ENTRY" | "GRANT_GONE" => {
            retire(marker, backup);
            "LEFT_ALONE"
        }
        _ => retry(marker),
    }
}

/// R9: what the app sends after a failed save_copy, always: `SaveDone{ok: false}`. When the failure was
/// a stray error taken as the save's answer the engine's `Saved` still comes, and without this it would
/// refuse every edit; when the engine did fail the save it has no save waiting and ignores it.
pub fn after_failed_save_copy() -> Vec<greenline_engine::api::Request> {
    vec![greenline_engine::api::Request::SaveDone { ok: false }]
}