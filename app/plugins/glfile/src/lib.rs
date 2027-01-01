//! Greenline's local Tauri 2 mobile plugin (task 2b.5): pick a PDF through Android's Storage Access
//! Framework and get back a detached file descriptor.
//!
//! Kotlin side: `android/src/main/java/com/greenline/glfile/GlFilePlugin.kt`. `ACTION_OPEN_DOCUMENT`
//! (`application/pdf`) -> `ContentResolver.openFileDescriptor(uri, "r")` -> `detachFd()`.
//! Also `saveText` (task 2b.7): `ACTION_CREATE_DOCUMENT` -> write the given text to the new document
//! (the measurement export); only a byte count comes back.
//!
//! The plugin registers no JS commands: the app's own commands call [`GlFile::pick_pdf`] from Rust.
//!
//! Confidentiality: only the fd number, a timing and the URI *authority* (the provider, e.g.
//! `com.android.providers.downloads.documents`) cross to Rust. The display name, the full URI and
//! any path never leave Kotlin, and nothing on either side logs. Errors are fixed codes.

use std::marker::PhantomData;

use serde::Deserialize;
use tauri::{
    plugin::{Builder, TauriPlugin},
    Manager, Runtime,
};

/// What the Kotlin side hands back after a successful pick.
#[derive(Debug, Deserialize)]
pub struct Picked {
    /// Detached fd: the caller owns it and must close it.
    pub fd: i32,
    /// From the picker returning a URI to `openFileDescriptor` returning (excludes the user's time in
    /// the picker; includes any download the provider does before it hands over an fd).
    pub pick_to_fd_ms: f64,
    /// The URI authority only (the document provider), never the full URI.
    pub authority: String,
    /// Random id of the file's recent-list entry (task 2bf.12), when its permission could be kept.
    #[serde(default)]
    pub recent_id: Option<String>,
    /// The entry was created by this open (not an existing one): remove it if the open fails.
    #[serde(default)]
    pub recent_new: bool,
    /// The file was sent by another app (task 2bf.11).
    #[serde(default)]
    pub incoming: bool,
}

/// Why a pick produced no fd. Every variant maps to a fixed code string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickError {
    /// The user backed out of the picker.
    Cancelled,
    /// The picker returned no URI.
    NoUri,
    /// `openFileDescriptor` failed or returned null.
    OpenFailed,
    /// The plugin call itself failed (JNI, bad response, unknown rejection).
    PluginFailed,
    /// Not on Android.
    Unsupported,
    /// Nothing waiting (no incoming file) or no such recent entry (task 2bf.10).
    Nothing,
    /// The read permission for a recent file is gone (task 2bf.10).
    NoPermission,
}

impl PickError {
    pub fn code(self) -> &'static str {
        match self {
            PickError::Cancelled => "E_PICK_CANCELLED",
            PickError::NoUri => "E_PICK_NO_URI",
            PickError::OpenFailed => "E_PICK_OPEN_FAILED",
            PickError::PluginFailed => "E_PICK_PLUGIN_FAILED",
            PickError::Unsupported => "E_PICK_UNSUPPORTED",
            PickError::Nothing => "E_NONE",
            PickError::NoPermission => "E_NO_PERMISSION",
        }
    }

    /// The Kotlin side's fixed rejection code -> error (anything else is a plugin failure).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn from_kotlin(code: Option<&str>) -> PickError {
        match code {
            Some("CANCELLED") => PickError::Cancelled,
            Some("NO_URI") => PickError::NoUri,
            Some("OPEN_FAILED") => PickError::OpenFailed,
            Some("NONE") => PickError::Nothing,
            Some("NO_PERMISSION") => PickError::NoPermission,
            _ => PickError::PluginFailed,
        }
    }
}

/// What the Kotlin side hands back after `saveText` wrote the document.
#[derive(Debug, Deserialize)]
pub struct Saved {
    /// Bytes written (UTF-8).
    pub bytes: u64,
}

/// Why `saveText` wrote nothing. Every variant maps to a fixed code string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveError {
    /// The user backed out of the "save as" screen.
    Cancelled,
    /// The provider could not be written to.
    WriteFailed,
    PluginFailed,
    Unsupported,
}

impl SaveError {
    pub fn code(self) -> &'static str {
        match self {
            SaveError::Cancelled => "E_SAVE_CANCELLED",
            SaveError::WriteFailed => "E_SAVE_WRITE_FAILED",
            SaveError::PluginFailed => "E_SAVE_PLUGIN_FAILED",
            SaveError::Unsupported => "E_SAVE_UNSUPPORTED",
        }
    }
}

/// The in-app updater's fixed error codes (task 2b.9).
/// TL.7: the fixed codes "Save a copy" can end with (Kotlin GlFilePlugin rejections).
pub const SAVE_CODES: &[&str] = &[
    "NO_DOCUMENT",
    "NO_SPACE",
    "NO_COPY",
    "E_SAVE_MARKER",
    "E_SAVE_PUBLISH",
    "E_SAVE_VERIFY",
    "E_SHARE",
    "BAD_ARGS",
    // TL.17: why a file cannot be saved into (PLAN-TOOLS 3.6)
    "FROM_OTHER_APP",
    "READ_GRANT_ONLY",
    "GRANT_GONE",
    "STORAGE",
    // TL.21: the Recents entry a "save into" marker names was removed
    "NO_ENTRY",
];

pub const UPDATE_CODES: &[&str] = &[
    "E_UPDATE_NETWORK",
    "E_UPDATE_BAD_RELEASE",
    "E_UPDATE_SIZE",
    "E_UPDATE_SIGNATURE",
    "E_UPDATE_NO_DOWNLOAD",
    "E_UPDATE_BUSY",
    "E_UPDATE_FAILED",
];

/// Access to the plugin, kept in Tauri state; get it with [`GlFileExt::glfile`].
pub struct GlFile<R: Runtime> {
    #[cfg(target_os = "android")]
    handle: tauri::plugin::PluginHandle<R>,
    _r: PhantomData<fn() -> R>,
}

impl<R: Runtime> GlFile<R> {
    /// Show the system picker for a PDF and return the detached fd. Resolves when the user picks or
    /// cancels; `openFileDescriptor` runs off the UI thread on the Kotlin side.
    pub async fn pick_pdf(&self) -> Result<Picked, PickError> {
        self.call("pickPdf", serde_json::json!({})).await
    }

    /// Take the file another app sent (task 2bf.11), if one is waiting: [`PickError::Nothing`] if not.
    pub async fn take_incoming(&self) -> Result<Picked, PickError> {
        self.call("takeIncoming", serde_json::json!({})).await
    }

    /// Reopen a recent file by its random id (task 2bf.12).
    pub async fn open_recent(&self, id: &str) -> Result<Picked, PickError> {
        self.call("openRecent", serde_json::json!({ "id": id })).await
    }

    /// The recent list for the start screen, passed through unread: `{ "items": [...] }`. It holds
    /// display names, so the caller hands it to the page and nowhere else (no logs, no exports).
    pub async fn list_recents(&self) -> Result<serde_json::Value, PickError> {
        self.call("listRecents", serde_json::json!({})).await
    }

    pub async fn remove_recent(&self, id: &str) -> Result<serde_json::Value, PickError> {
        self.call("removeRecent", serde_json::json!({ "id": id })).await
    }

    pub async fn set_last_page(&self, id: &str, page: i32, pages: i32) -> Result<serde_json::Value, PickError> {
        self.call("setLastPage", serde_json::json!({ "id": id, "page": page, "pages": pages })).await
    }

    /// `data`: a small `data:image/…` URL made by the page from the fit image.
    pub async fn save_thumb(&self, id: &str, data: &str) -> Result<serde_json::Value, PickError> {
        self.call("saveThumb", serde_json::json!({ "id": id, "data": data })).await
    }

    /// `{ "is_default": bool }`: whether Greenline is the phone's default PDF app.
    pub async fn is_default_pdf_app(&self) -> Result<serde_json::Value, PickError> {
        self.call("isDefaultPdfApp", serde_json::json!({})).await
    }

    /// Task 2b.9 in-app updater: run `checkUpdate`, `downloadUpdate`, `updateProgress` or `installUpdate`.
    /// Errors are only the fixed codes in [`UPDATE_CODES`] (anything else becomes `E_UPDATE_FAILED`).
    pub async fn update(&self, cmd: &str) -> Result<serde_json::Value, &'static str> {
        #[cfg(target_os = "android")]
        {
            use tauri::plugin::mobile::PluginInvokeError;
            self.handle.run_mobile_plugin_async::<serde_json::Value>(cmd, serde_json::json!({})).await.map_err(|e| match e {
                PluginInvokeError::InvokeRejected(r) => {
                    let code = r.code.as_deref().unwrap_or("");
                    UPDATE_CODES.iter().copied().find(|c| *c == code).unwrap_or("E_UPDATE_FAILED")
                }
                _ => "E_UPDATE_FAILED",
            })
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = cmd;
            Err("E_UPDATE_UNSUPPORTED")
        }
    }

    /// Send the app to the background (Back after a file another app sent).
    pub async fn move_to_back(&self) -> Result<serde_json::Value, PickError> {
        self.call("moveToBack", serde_json::json!({})).await
    }

    // TL.7 "Save a copy" (Kotlin: GlFilePlugin saveBegin / publishCopy / saveRecover / shareCopy, the
    // decisions in SaveCore.kt). Errors are only the fixed codes in [`SAVE_CODES`].

    /// Step 1: free space for the open document (twice its size plus 32 MB) and the save marker.
    pub async fn save_begin(&self) -> Result<serde_json::Value, &'static str> {
        self.save_call("saveBegin", serde_json::json!({})).await
    }

    /// Steps 4-6: the engine's temp file `temp` into a new item of Downloads/Greenline, checked and
    /// published. `{ "recent_id": id }`.
    pub async fn publish_copy(&self, temp: &str, old_token: &str, new_token: &str) -> Result<serde_json::Value, &'static str> {
        self.save_call("publishCopy", serde_json::json!({ "temp": temp, "oldToken": old_token, "newToken": new_token })).await
    }

    /// Start-up (3.4): `{ "message": code|null, "drop": token|null }`.
    pub async fn save_recover(&self) -> Result<serde_json::Value, &'static str> {
        self.save_call("saveRecover", serde_json::json!({})).await
    }

    /// TL.17: the open document as a detached fd opened "rw" (the caller owns and closes it), and its
    /// recent-file id; or a reason code of 3.6.
    pub async fn open_for_write(&self) -> Result<(i32, String), &'static str> {
        let v = self.save_call("openForWrite", serde_json::json!({})).await?;
        Self::fd_and_id(&v)
    }

    /// TL.21 (R2): after a save into the original ended well (SAVED, then the engine's `SaveDone{ok}`):
    /// clear the copy-save marker `save_begin` wrote and delete the private temp file `temp`.
    pub async fn save_end(&self, temp: &str) -> Result<serde_json::Value, &'static str> {
        self.save_call("saveEnd", serde_json::json!({ "temp": temp })).await
    }

    /// TL.21 (R6): keep recent entry `id` in a full list while a put-back may need it ("" releases it).
    pub async fn hold_recent(&self, id: &str) -> Result<serde_json::Value, &'static str> {
        self.save_call("holdRecent", serde_json::json!({ "id": id })).await
    }

    /// TL.17 start-up recovery: the file of recent entry `id` as an "rw" fd ("NO_ENTRY" when the entry
    /// was removed, "GRANT_GONE" when its write grant is gone, "STORAGE" when it cannot be opened).
    pub async fn open_recent_for_write(&self, id: &str) -> Result<(i32, String), &'static str> {
        let v = self.save_call("openRecentForWrite", serde_json::json!({ "id": id })).await?;
        Self::fd_and_id(&v)
    }

    fn fd_and_id(v: &serde_json::Value) -> Result<(i32, String), &'static str> {
        let fd = v.get("fd").and_then(|x| x.as_i64()).ok_or("STORAGE")? as i32;
        let id = v.get("recent_id").and_then(|x| x.as_str()).unwrap_or("").to_owned();
        Ok((fd, id))
    }

    /// Share the copy saved in this session.
    pub async fn share_copy(&self) -> Result<serde_json::Value, &'static str> {
        self.save_call("shareCopy", serde_json::json!({})).await
    }

    /// SH.1: share the open document itself, as it is on the phone.
    pub async fn share_original(&self) -> Result<serde_json::Value, &'static str> {
        self.save_call("shareOriginal", serde_json::json!({})).await
    }

    async fn save_call(&self, cmd: &str, args: serde_json::Value) -> Result<serde_json::Value, &'static str> {
        #[cfg(target_os = "android")]
        {
            use tauri::plugin::mobile::PluginInvokeError;
            self.handle.run_mobile_plugin_async::<serde_json::Value>(cmd, args).await.map_err(|e| match e {
                PluginInvokeError::InvokeRejected(r) => {
                    let code = r.code.as_deref().unwrap_or("");
                    SAVE_CODES.iter().copied().find(|c| *c == code).unwrap_or("E_SAVE_PUBLISH")
                }
                _ => "E_SAVE_PUBLISH",
            })
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (cmd, args);
            Err("E_SAVE_UNSUPPORTED")
        }
    }

    async fn call<T: serde::de::DeserializeOwned>(&self, cmd: &str, args: serde_json::Value) -> Result<T, PickError> {
        #[cfg(target_os = "android")]
        {
            use tauri::plugin::mobile::PluginInvokeError;
            self.handle.run_mobile_plugin_async::<T>(cmd, args).await.map_err(|e| match e {
                // Map only our own fixed codes; never pass the message through.
                PluginInvokeError::InvokeRejected(r) => PickError::from_kotlin(r.code.as_deref()),
                _ => PickError::PluginFailed,
            })
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (cmd, args);
            Err(PickError::Unsupported)
        }
    }

    /// Show Android's "save as" screen (`ACTION_CREATE_DOCUMENT`) with `name` suggested, and write `text`
    /// (UTF-8) to the document the user creates. Nothing about the chosen place (URI, name) comes back.
    /// The caller passes only numbers-only text (the measurement export).
    pub async fn save_text(&self, name: &str, mime: &str, text: &str) -> Result<Saved, SaveError> {
        #[cfg(target_os = "android")]
        {
            use tauri::plugin::mobile::PluginInvokeError;
            self.handle
                .run_mobile_plugin_async::<Saved>("saveText", serde_json::json!({ "name": name, "mime": mime, "text": text }))
                .await
                .map_err(|e| match e {
                    PluginInvokeError::InvokeRejected(r) => match r.code.as_deref() {
                        Some("CANCELLED") => SaveError::Cancelled,
                        Some("WRITE_FAILED") | Some("NO_URI") => SaveError::WriteFailed,
                        _ => SaveError::PluginFailed,
                    },
                    _ => SaveError::PluginFailed,
                })
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (name, mime, text);
            Err(SaveError::Unsupported)
        }
    }
}

pub trait GlFileExt<R: Runtime> {
    fn glfile(&self) -> &GlFile<R>;
}

impl<R: Runtime, T: Manager<R>> GlFileExt<R> for T {
    fn glfile(&self) -> &GlFile<R> {
        self.state::<GlFile<R>>().inner()
    }
}

/// Initializes the plugin (registers `com.greenline.glfile.GlFilePlugin` on Android).
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("glfile")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            let glfile = GlFile::<R> {
                handle: api.register_android_plugin("com.greenline.glfile", "GlFilePlugin")?,
                _r: PhantomData,
            };
            #[cfg(not(target_os = "android"))]
            let glfile = {
                let _ = api;
                GlFile::<R> { _r: PhantomData }
            };
            app.manage(glfile);
            Ok(())
        })
        .build()
}
