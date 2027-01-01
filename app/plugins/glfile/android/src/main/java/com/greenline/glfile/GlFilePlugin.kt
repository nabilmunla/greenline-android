// Greenline task 2b.5: pick a PDF through the Storage Access Framework and hand Rust a detached fd.
// Task 2b.7: saveText, "save as" for the numbers-only measurement export.
//
// Tasks 2bf.10-12: one open path for the picker, files sent by other apps and recent files.
//
// CONFIDENTIALITY: the document's display name, its full URI and any path must never be logged (no
// Log.*, no println) or put into an error message. Downloads URIs contain the file name. Opening hands
// Rust only the fd number, a timing, the URI authority (the provider), a random recent-file id and the
// incoming flag. The one place names leave this class is listRecents, for display on the start screen
// (the app passes that answer through without reading it); they never reach exports or measurement
// records. Every rejection is a fixed code with a fixed message.
package com.greenline.glfile

import android.app.Activity
import android.content.ContentValues
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Environment
import android.os.StatFs
import android.os.SystemClock
import android.provider.MediaStore
import android.provider.OpenableColumns
import java.io.File
import java.io.FileOutputStream
import java.security.MessageDigest
import android.webkit.WebView
import androidx.activity.result.ActivityResult
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

// Task 2b.7: arguments of saveText. `text` is the numbers-only measurement export; `name` is the
// suggested file name (greenline-results-YYYYMMDD-HHMM.jsonl). Neither is logged.
@InvokeArg
class SaveTextArgs {
    var name: String = "greenline-results.jsonl"
    var mime: String = "application/octet-stream"
    var text: String = ""
}

@TauriPlugin
class GlFilePlugin(private val activity: Activity) : Plugin(activity) {

    // Task 2b.7: "save as" through the Storage Access Framework (ACTION_CREATE_DOCUMENT), so the user
    // can save the export into any provider (for example a Drive folder). Only a byte count goes
    // back to Rust; the chosen URI and display name never leave this class.
    @Command
    fun saveText(invoke: Invoke) {
        val args = try {
            invoke.parseArgs(SaveTextArgs::class.java)
        } catch (e: Exception) {
            invoke.reject("bad arguments", "BAD_ARGS")
            return
        }
        val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = args.mime
            putExtra(Intent.EXTRA_TITLE, args.name)
        }
        startActivityForResult(invoke, intent, "onSaveTarget")
    }

    @ActivityCallback
    fun onSaveTarget(invoke: Invoke, result: ActivityResult) {
        if (result.resultCode != Activity.RESULT_OK) {
            invoke.reject("save cancelled", "CANCELLED")
            return
        }
        val uri = result.data?.data
        if (uri == null) {
            invoke.reject("no document created", "NO_URI")
            return
        }
        val args = try {
            invoke.parseArgs(SaveTextArgs::class.java)
        } catch (e: Exception) {
            invoke.reject("bad arguments", "BAD_ARGS")
            return
        }
        // Cloud providers may block while writing: keep it off the UI thread.
        Thread({
            val bytes = args.text.toByteArray(Charsets.UTF_8)
            val ok = writeAll(uri, "wt", bytes) || writeAll(uri, "w", bytes)
            if (ok) {
                val ret = JSObject()
                ret.put("bytes", bytes.size)
                invoke.resolve(ret)
            } else {
                invoke.reject("could not write the document", "WRITE_FAILED")
            }
        }, "gl-saf-save").start()
    }

    // Some providers refuse mode "wt" (truncate); the document is new, so "w" is the fallback.
    private fun writeAll(uri: android.net.Uri, mode: String, bytes: ByteArray): Boolean = try {
        activity.contentResolver.openOutputStream(uri, mode)?.use { out ->
            out.write(bytes)
            out.flush()
            true
        } ?: false
    } catch (e: Exception) {
        // e.message can contain the URI: drop it.
        false
    }

    @Command
    fun pickPdf(invoke: Invoke) {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "application/pdf"
            // TL.17: ask for a write grant the app can keep (for "Save into the original"); the file is
            // still only ever opened "r" to read, and "rw" only for a save into it after the 3.6 checks.
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
        }
        startActivityForResult(invoke, intent, "onPdfPicked")
    }

    @ActivityCallback
    fun onPdfPicked(invoke: Invoke, result: ActivityResult) {
        if (result.resultCode != Activity.RESULT_OK) {
            invoke.reject("picker cancelled", "CANCELLED")
            return
        }
        val uri = result.data?.data
        if (uri == null) {
            invoke.reject("picker returned no document", "NO_URI")
            return
        }
        openUri(invoke, uri, incoming = false, recentId = null)
    }

    // ---------------------------------------------------------------------------------------------
    // Task 2bf.11: PDFs sent by other apps (VIEW and SEND intent filters on MainActivity). The newest
    // waiting Uri is kept here; the page pulls it with takeIncoming (on load and whenever it becomes
    // visible), so a cold start never races the WebView. The intent is cleared once its Uri is taken
    // in, so recreating the activity does not open the file again.

    private val pending = PendingSlot<Uri>()
    private val recents by lazy { RecentsStore(activity) }

    override fun load(webView: WebView) {
        super.load(webView)
        catchIntent(activity.intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        catchIntent(intent)
    }

    private fun catchIntent(intent: Intent?) {
        if (intent == null) return
        val uri: Uri? = when (intent.action) {
            Intent.ACTION_VIEW -> intent.data
            Intent.ACTION_SEND -> if (android.os.Build.VERSION.SDK_INT >= 33) {
                intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
            } else {
                @Suppress("DEPRECATION")
                intent.getParcelableExtra<android.os.Parcelable>(Intent.EXTRA_STREAM) as? Uri
            }
            else -> null
        }
        // content: only (2bf review finding 8): file: URIs are blocked between apps, and an explicit
        // intent could hand anything else.
        if (uri == null || uri.scheme != "content") return
        pending.set(uri)
        activity.intent = Intent(Intent.ACTION_MAIN)
        trigger("incoming", JSObject())
    }

    @Command
    fun takeIncoming(invoke: Invoke) {
        val uri = pending.take()
        if (uri == null) {
            invoke.reject("nothing waiting", "NONE")
            return
        }
        openUri(invoke, uri, incoming = true, recentId = null)
    }

    // ---------------------------------------------------------------------------------------------
    // Task 2bf.12: recent files. Only files whose read permission could be made persistable are listed
    // (the picker always grants one; other apps usually do not), so every listed file reopens.

    @Command
    fun openRecent(invoke: Invoke) {
        val args = parse(invoke, IdArgs::class.java) ?: return
        val uri = recents.uri(args.id)
        if (uri == null) {
            invoke.reject("no such recent file", "NONE")
            return
        }
        val held = activity.contentResolver.persistedUriPermissions.any { it.uri == uri && it.isReadPermission }
        // TL.7: the app's own marked copy (a MediaStore item it created) needs no kept grant.
        if (!recents.canOpen(args.id, held)) {
            invoke.reject("permission gone", "NO_PERMISSION")
            return
        }
        recents.touch(args.id)
        openUri(invoke, uri, incoming = false, recentId = args.id)
    }

    @Command
    fun listRecents(invoke: Invoke) {
        val ret = JSObject()
        ret.put("items", recents.list())
        invoke.resolve(ret)
    }

    @Command
    fun removeRecent(invoke: Invoke) {
        val args = parse(invoke, IdArgs::class.java) ?: return
        recents.remove(args.id)
        invoke.resolve(JSObject())
    }

    @Command
    fun setLastPage(invoke: Invoke) {
        val args = parse(invoke, PageArgs::class.java) ?: return
        recents.setPages(args.id, args.page, args.pages)
        invoke.resolve(JSObject())
    }

    @Command
    fun saveThumb(invoke: Invoke) {
        val args = parse(invoke, ThumbArgs::class.java) ?: return
        val ret = JSObject()
        ret.put("saved", recents.saveThumb(args.id, args.data))
        invoke.resolve(ret)
    }

    // Task 2bf.11: Android lets only the user make an app the default ("Always"); this only reports it.
    @Command
    fun isDefaultPdfApp(invoke: Invoke) {
        val probe = Intent(Intent.ACTION_VIEW).setDataAndType(Uri.parse("content://greenline.probe/x.pdf"), "application/pdf")
        val pkg = try {
            activity.packageManager.resolveActivity(probe, PackageManager.MATCH_DEFAULT_ONLY)?.activityInfo?.packageName
        } catch (e: Exception) {
            null
        }
        val ret = JSObject()
        ret.put("is_default", pkg == activity.packageName)
        invoke.resolve(ret)
    }

    // ---------------------------------------------------------------------------------------------
    // Task 2b.9: in-app updater (GlUpdater / UpdateCore). Network and file work runs off the UI thread;
    // every rejection is a fixed E_UPDATE_* code.

    private val updater by lazy { GlUpdater(activity) }

    private fun updateJob(invoke: Invoke, job: () -> JSObject) {
        Thread {
            try {
                invoke.resolve(job())
            } catch (e: UpdateCore.Rejected) {
                invoke.reject("update failed", e.code)
            } catch (e: Exception) {
                invoke.reject("update failed", "E_UPDATE_FAILED")
            }
        }.start()
    }

    @Command
    fun checkUpdate(invoke: Invoke) = updateJob(invoke) {
        val o = updater.check()
        val ret = JSObject()
        ret.put("available", o != null)
        if (o != null) {
            ret.put("version", o.version)
            ret.put("size_mb", Math.round(o.size / 104857.6) / 10.0)
        }
        ret
    }

    @Command
    fun downloadUpdate(invoke: Invoke) = updateJob(invoke) {
        updater.download()
        JSObject()
    }

    @Command
    fun updateProgress(invoke: Invoke) {
        val ret = JSObject()
        ret.put("done", updater.done)
        ret.put("total", updater.total)
        invoke.resolve(ret)
    }

    @Command
    fun installUpdate(invoke: Invoke) = updateJob(invoke) {
        val ret = JSObject()
        ret.put("opened", updater.install())
        ret
    }

    // Back from a file another app sent: return the user to that app.
    @Command
    fun moveToBack(invoke: Invoke) {
        activity.runOnUiThread { activity.moveTaskToBack(true) }
        invoke.resolve(JSObject())
    }

    // ---------------------------------------------------------------------------------------------

    // ---------------------------------------------------------------------------------------------
    // TL.7 (PLAN-TOOLS 3.3, 3.4): "Save a copy". The engine has written and checked the private temp
    // file; here it becomes a new item in Downloads/Greenline through MediaStore: inserted hidden
    // (pending), filled in 1 MB pieces with a running SHA-256, synced, read back and compared, then
    // published. A marker in app-private storage (SaveCore.Marker) says how far it got, so a kill at any
    // point is finished or undone at the next start (saveRecover). The source document is never opened
    // for writing here; only the new item is. Names and URIs never leave this class (codes only).

    private data class OpenDoc(val name: String, var copy: Uri?, val size: Long, val uri: Uri, val recentId: String?, val incoming: Boolean)

    // ---------------------------------------------------------------------------------------------
    // TL.17 (PLAN-TOOLS 3.6): "Save into the original". This plugin only decides whether the app may
    // try (the first rows of 3.6, SaveInto.refuse) and hands Rust a detached fd opened in mode "rw" -
    // the only write mode ever used on a user's file. The checks on that fd, the tail write and the
    // put-back are in the engine crate (saveback.rs), driven by the app (saveinto.rs).

    private fun writeGrantHeld(uri: Uri): Boolean =
        activity.contentResolver.persistedUriPermissions.any { it.uri == uri && it.isWritePermission }

    /** The open document as an "rw" fd, or a reason code of 3.6 (FROM_OTHER_APP, READ_GRANT_ONLY,
     *  GRANT_GONE, STORAGE). `{ "fd": n, "recent_id": id }`. */
    @Command
    fun openForWrite(invoke: Invoke) {
        val doc = current
        if (doc == null) {
            invoke.reject("no document", "NO_DOCUMENT")
            return
        }
        val canWrite = doc.recentId?.let { recents.canWrite(it) } ?: false
        val reason = SaveInto.refuse(SaveInto.Source(doc.incoming || doc.recentId == null, canWrite, writeGrantHeld(doc.uri)))
        if (reason != null) {
            invoke.reject("cannot save into", reason)
            return
        }
        openRw(invoke, doc.uri, doc.recentId!!)
    }

    /** Start-up recovery: the file a "save into" marker names, as an "rw" fd (no other check: the engine
     *  checks the file against the marker before it puts anything back). */
    @Command
    fun openRecentForWrite(invoke: Invoke) {
        val args = parse(invoke, IdArgs::class.java) ?: return
        val uri = recents.uri(args.id)
        // NO_ENTRY (the user removed it) or GRANT_GONE: it can never be put back (TL.21: retired after one report)
        val reason = SaveInto.recoverRefuse(uri != null, uri != null && writeGrantHeld(uri))
        if (reason != null || uri == null) {
            invoke.reject("cannot reach", reason ?: "NO_ENTRY")
            return
        }
        openRw(invoke, uri, args.id)
    }

    /** TL.21 (R6): the Recents entry a waiting put-back names is kept in a full list ("" releases it). */
    @Command
    fun holdRecent(invoke: Invoke) {
        val args = parse(invoke, IdArgs::class.java) ?: return
        recents.setHeld(args.id)
        invoke.resolve(JSObject())
    }

    /** TL.21 (R2): the clean end of a save into the original (after SAVED and save_done{ok}): the
     *  marker save_begin wrote and the private temp file go; the next start has nothing to say. */
    @Command
    fun saveEnd(invoke: Invoke) {
        val args = parse(invoke, TempArgs::class.java) ?: return
        try {
            SaveCore.endInto(markers, File(args.temp))
        } catch (e: Exception) {
            // left for the next start's recovery
        }
        invoke.resolve(JSObject())
    }

    private fun openRw(invoke: Invoke, uri: Uri, recentId: String) {
        Thread({
            val fd = try {
                activity.contentResolver.openFileDescriptor(uri, SaveInto.WRITE_MODE)?.detachFd()
            } catch (e: Exception) {
                null // e.message can contain the URI: dropped
            }
            if (fd == null || fd < 0) {
                invoke.reject("storage refuses", "STORAGE")
            } else {
                val ret = JSObject()
                ret.put("fd", fd)
                ret.put("recent_id", recentId)
                invoke.resolve(ret)
            }
        }, "gl-save-into").start()
    }

    @Volatile
    private var current: OpenDoc? = null
    private val saveDir by lazy { File(activity.filesDir, "gl_save").apply { mkdirs() } }
    private val markers by lazy { SaveCore.MarkerFiles(saveDir) }
    private val markerFile get() = markers.file

    private class SaveFailed(val code: String) : Exception()

    private fun writeMarker(m: SaveCore.Marker) {
        try {
            markers.write(m)
        } catch (e: Exception) {
            throw SaveFailed("E_SAVE_MARKER")
        }
    }

    /** The marker (null if none); `damaged` is set when one exists but cannot be read. */
    private fun readMarker(): Pair<SaveCore.Marker?, Boolean> = markers.read()

    /** Step 1: enough free space (twice the file plus 32 MB), then the marker "writing". */
    @Command
    fun saveBegin(invoke: Invoke) {
        val doc = current
        if (doc == null) {
            invoke.reject("no document", "NO_DOCUMENT")
            return
        }
        val need = 2 * doc.size + (32L shl 20)
        val free = try {
            minOf(StatFs(activity.filesDir.path).availableBytes, StatFs(Environment.getExternalStorageDirectory().path).availableBytes)
        } catch (e: Exception) {
            0L
        }
        if (free < need) {
            invoke.reject("not enough space", "NO_SPACE")
            return
        }
        try {
            writeMarker(SaveCore.Marker(SaveCore.State.WRITING, "", "", null, doc.copy?.toString(), SaveCore.copyName(doc.name)))
        } catch (e: Exception) {
            invoke.reject("could not save", "E_SAVE_MARKER")
            return
        }
        invoke.resolve(JSObject())
    }

    /** Steps 4-6 after the engine's `Saved`: the copy, checked and published; its recent-file id back. */
    @Command
    fun publishCopy(invoke: Invoke) {
        val args = parse(invoke, PublishArgs::class.java) ?: return
        val doc = current
        if (doc == null) {
            invoke.reject("no document", "NO_DOCUMENT")
            return
        }
        Thread({
            val resolver = activity.contentResolver
            var pending: Uri? = null
            try {
                val name = SaveCore.copyName(doc.name)
                val values = ContentValues().apply {
                    put(MediaStore.MediaColumns.DISPLAY_NAME, name)
                    put(MediaStore.MediaColumns.MIME_TYPE, "application/pdf")
                    put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/Greenline")
                    put(MediaStore.MediaColumns.IS_PENDING, 1)
                }
                pending = resolver.insert(MediaStore.Downloads.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY), values)
                    ?: throw SaveFailed("E_SAVE_PUBLISH")
                writeMarker(SaveCore.Marker(SaveCore.State.COPYING, args.oldToken, args.newToken, pending.toString(), doc.copy?.toString(), name))
                val written = MessageDigest.getInstance("SHA-256")
                val temp = File(args.temp)
                (resolver.openFileDescriptor(pending, "w") ?: throw SaveFailed("E_SAVE_PUBLISH")).use { pfd ->
                    FileOutputStream(pfd.fileDescriptor).use { out ->
                        temp.inputStream().use { input ->
                            val buf = ByteArray(1 shl 20)
                            while (true) {
                                val n = input.read(buf)
                                if (n < 0) break
                                written.update(buf, 0, n)
                                out.write(buf, 0, n)
                            }
                        }
                        out.flush()
                        pfd.fileDescriptor.sync()
                    }
                }
                val read = MessageDigest.getInstance("SHA-256")
                (resolver.openInputStream(pending) ?: throw SaveFailed("E_SAVE_VERIFY")).use { input ->
                    val buf = ByteArray(1 shl 20)
                    while (true) {
                        val n = input.read(buf)
                        if (n < 0) break
                        read.update(buf, 0, n)
                    }
                }
                if (!MessageDigest.isEqual(written.digest(), read.digest())) throw SaveFailed("E_SAVE_VERIFY")
                val m = SaveCore.Marker(SaveCore.State.VERIFIED, args.oldToken, args.newToken, pending.toString(), doc.copy?.toString(), name)
                writeMarker(m)
                val id = finishPublish(m)
                temp.delete()
                val ret = JSObject()
                ret.put("recent_id", id)
                invoke.resolve(ret)
            } catch (e: Exception) {
                // the hidden item goes; the temp file stays for "Try again"; the original is untouched
                pending?.let { try { resolver.delete(it, null, null) } catch (x: Exception) { } }
                markerFile.delete()
                invoke.reject("could not save", (e as? SaveFailed)?.code ?: "E_SAVE_PUBLISH")
            }
        }, "gl-save-copy").start()
    }

    /** Step 5 and after: the older copy of this session goes, the new item takes the name and is shown
     *  to other apps, it goes into Recents, the marker is cleared. Returns the recent-file id. */
    private fun finishPublish(m: SaveCore.Marker): String? {
        val resolver = activity.contentResolver
        val pending = Uri.parse(m.pendingUri ?: return null)
        m.olderCopyUri?.let { old ->
            val oldUri = Uri.parse(old)
            recents.idOf(oldUri)?.let { recents.remove(it) }
            try { resolver.delete(oldUri, null, null) } catch (e: Exception) { }
        }
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.IS_PENDING, 0)
            put(MediaStore.MediaColumns.DISPLAY_NAME, m.name)
        }
        resolver.update(pending, values, null, null)
        val id = recents.add(pending, m.name, own = true)
        current?.copy = pending
        markerFile.delete()
        return id
    }

    /** Start-up (3.4): finish or undo a save the app was killed in. Answers the fixed message code to
     *  show (or none) and the journal token the app hands to the engine's `journal_drop` (or none). */
    @Command
    fun saveRecover(invoke: Invoke) {
        Thread({
            val (m, damaged) = readMarker()
            val next = SaveCore.nextAction(m, damaged)
            val resolver = activity.contentResolver
            try {
                when (next.kind) {
                    SaveCore.Action.CLEAN_UP -> {
                        m?.pendingUri?.let { try { resolver.delete(Uri.parse(it), null, null) } catch (e: Exception) { } }
                        markerFile.delete()
                    }
                    SaveCore.Action.PUBLISH -> if (m != null) finishPublish(m)
                    SaveCore.Action.NOTHING -> {}
                }
            } catch (e: Exception) {
                // the marker stays: tried again at the next start
            }
            val ret = JSObject()
            ret.put("message", next.message ?: org.json.JSONObject.NULL)
            ret.put("drop", next.dropToken ?: org.json.JSONObject.NULL)
            invoke.resolve(ret)
        }, "gl-save-recover").start()
    }

    /** Share the copy saved this session (ACTION_SEND with its own Uri and a read grant). */
    @Command
    fun shareCopy(invoke: Invoke) {
        val copy = current?.copy
        if (copy == null) {
            invoke.reject("nothing saved", "NO_COPY")
            return
        }
        sendPdf(invoke, copy)
    }

    /** SH.1: share the open document itself: its own Uri, with the read grant this app holds passed on.
     *  Nothing is copied. A provider that does not let the grant be passed on ends as E_SHARE. */
    @Command
    fun shareOriginal(invoke: Invoke) {
        val doc = current
        if (doc == null) {
            invoke.reject("no document", "NO_DOCUMENT")
            return
        }
        sendPdf(invoke, doc.uri)
    }

    /** The share sheet for one PDF. The file is opened once first, off the UI thread (a cloud file may have to
     *  be fetched): a file that is gone, or whose grant is gone, ends as E_SHARE here; some Android versions
     *  would report it only after the sheet is up. Greenline itself is left out of the sheet: the file would come
     *  back as one sent by another app, and its Recents entry would lose the write grant. */
    private fun sendPdf(invoke: Invoke, uri: Uri) {
        Thread({
            try {
                (activity.contentResolver.openFileDescriptor(uri, "r") ?: throw java.io.FileNotFoundException()).close()
                val send = Intent(Intent.ACTION_SEND).apply {
                    type = "application/pdf"
                    putExtra(Intent.EXTRA_STREAM, uri)
                    clipData = android.content.ClipData.newRawUri(null, uri) // what the read grant is given for
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
                activity.startActivity(Intent.createChooser(send, null).apply {
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, arrayOf(activity.componentName))
                })
                invoke.resolve(JSObject())
            } catch (e: Exception) {
                // e.message can contain the URI: drop it.
                invoke.reject("could not share", "E_SHARE")
            }
        }, "gl-share").start()
    }

    private fun <T> parse(invoke: Invoke, cls: Class<T>): T? = try {
        invoke.parseArgs(cls)
    } catch (e: Exception) {
        invoke.reject("bad arguments", "BAD_ARGS")
        null
    }

    // One open path for every source (task 2bf.10): make the read permission persistable when the
    // provider allows it (then the file goes into the recent list), and hand Rust a detached fd.
    // openFileDescriptor can block while a cloud provider downloads the file: keep it off the UI
    // thread. Invoke.resolve/reject may be called from any thread.
    private fun openUri(invoke: Invoke, uri: Uri, incoming: Boolean, recentId: String?) {
        val authority = uri.authority ?: ""
        Thread({
            var id = recentId
            var isNew = false
            if (id == null) {
                // TL.17: keep read AND write when the provider offers both (picker files), else read only.
                val writable = !incoming && try {
                    activity.contentResolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
                    true
                } catch (e: Exception) {
                    false
                }
                val persisted = writable || try {
                    activity.contentResolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    true
                } catch (e: Exception) {
                    false
                }
                if (persisted) {
                    isNew = !recents.has(uri)
                    id = recents.add(uri, displayName(uri), canWrite = writable)
                }
            }
            val t0 = SystemClock.elapsedRealtimeNanos()
            var noPermission = false
            var size = 0L
            var seekable = false
            val fd = try {
                activity.contentResolver.openFileDescriptor(uri, "r")?.also {
                    size = it.statSize
                    seekable = try {
                        android.system.Os.lseek(it.fileDescriptor, 0, android.system.OsConstants.SEEK_SET)
                        true
                    } catch (e: android.system.ErrnoException) {
                        false
                    }
                }?.detachFd()
            } catch (e: SecurityException) {
                noPermission = true
                null
            } catch (e: Exception) {
                // e.message can contain the URI: drop it.
                null
            }
            val ms = (SystemClock.elapsedRealtimeNanos() - t0) / 1.0e6
            if (fd == null || fd < 0) {
                // A file that never opened is not offered again (2bf review finding 3).
                if (isNew && id != null) recents.remove(id)
                if (noPermission) invoke.reject("permission gone", "NO_PERMISSION")
                else invoke.reject("could not open the document", "OPEN_FAILED")
            } else {
                // TL.7: what a marked copy of this document is called, and the copy saved so far this
                // session (replaced by the next save). Kept here: names never leave this class.
                val ownCopy = recents.idOf(uri)?.let { recents.canOpen(it, false) } == true
                // SH.1: a file that cannot be read in pieces is refused by Rust (E_NOT_SEEKABLE) and the page keeps
                // the file it has, so that one stays current here too (Share and Save must not use the refused file).
                if (seekable) current = OpenDoc(displayName(uri), if (ownCopy) uri else null, size, uri, id, incoming)
                val ret = JSObject()
                ret.put("fd", fd)
                ret.put("pick_to_fd_ms", ms)
                ret.put("authority", authority)
                ret.put("incoming", incoming)
                if (id != null) ret.put("recent_id", id)
                ret.put("recent_new", isNew)
                invoke.resolve(ret)
            }
        }, "gl-saf-open").start()
    }

    private fun displayName(uri: Uri): String = try {
        activity.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) c.getString(0) else null
        } ?: "PDF"
    } catch (e: Exception) {
        "PDF"
    }
}

@InvokeArg
class PublishArgs {
    /** The engine's private temp file (app-private path, no user file name in it). */
    var temp: String = ""
    var oldToken: String = ""
    var newToken: String = ""
}

@InvokeArg
class IdArgs {
    var id: String = ""
}

@InvokeArg
class TempArgs {
    /** The engine's private temp file (app-private path, no user file name in it). */
    var temp: String = ""
}

@InvokeArg
class PageArgs {
    var id: String = ""
    var page: Int = -1
    var pages: Int = -1
}

@InvokeArg
class ThumbArgs {
    var id: String = ""
    var data: String = ""
}
