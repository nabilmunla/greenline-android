// TL.7 (PLAN-TOOLS 3.3, 3.4, 3.5): the decisions of "Save a copy", as plain Kotlin with no Android types
// so they are tested on the JVM (src/test/SaveCoreTest.kt). GlFilePlugin.kt does the Android calls.
//
// - copyName: the marked copy's display name.
// - Marker: what the app keeps in app-private storage while a save is under way, so a kill at any point
//   is finished or undone at the next start. It holds the two journal tokens of the engine's `Saved`.
// - nextAction: what the next start does with a marker, and which journal token it drops (3.5).
//
// CONFIDENTIALITY: the marker holds a display name and MediaStore URIs: it stays in app-private storage
// (files/gl_save, excluded from cloud backup and from device-to-device transfer by data_extraction_rules.xml,
// TL.27) and is never logged, never in an error, never sent anywhere.
package com.greenline.glfile

import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.security.MessageDigest

object SaveCore {
    /** Where a save had got to (3.3 steps): the order is the order of the steps. */
    enum class State {
        /** The engine is writing the private temp file (step 2-3); nothing outside the app exists. */
        WRITING,

        /** A hidden (pending) item exists in Downloads/Greenline and is being filled and checked (step 4). */
        COPYING,

        /** The pending item is complete and checked; an older copy may be being deleted; publish next (step 5). */
        VERIFIED,
    }

    enum class Action { NOTHING, CLEAN_UP, PUBLISH }

    /** What the next start does: the action, the fixed message code to show (or null), the journal
     *  token to hand to the engine's `journal_drop` (or null). */
    data class Next(val kind: Action, val message: String?, val dropToken: String?)

    const val LAST_SAVE_DID_NOT_FINISH = "LAST_SAVE_DID_NOT_FINISH"

    /** The longest display name a copy gets (MediaStore allows more; long names only hurt the lists). */
    const val MAX_NAME = 120
    private const val SUFFIX = " (marked).pdf"

    /** "x.pdf" -> "x (marked).pdf"; a name that is already a marked copy keeps it; path separators and
     *  control characters go; at most [MAX_NAME] characters; nothing left -> "PDF (marked).pdf". */
    fun copyName(name: String): String {
        var stem = name.filter { it != '/' && it != '\\' && !it.isISOControl() }.trim()
        if (stem.endsWith(".pdf", ignoreCase = true)) stem = stem.dropLast(4).trimEnd()
        if (stem.endsWith(" (marked)")) stem = stem.dropLast(" (marked)".length).trimEnd()
        if (stem.isEmpty()) stem = "PDF"
        if (stem.length + SUFFIX.length > MAX_NAME) stem = stem.take(MAX_NAME - SUFFIX.length).trimEnd()
        return stem + SUFFIX
    }

    /** The save marker. Tokens are "" before the engine has answered `Saved`. */
    data class Marker(
        val state: State,
        val oldToken: String,
        val newToken: String,
        /** The hidden item being filled (from step 4 on). */
        val pendingUri: String?,
        /** The older copy of this session, replaced by the new one (deleted before the publish). */
        val olderCopyUri: String?,
        val name: String,
    ) {
        /** Text with a SHA-256 check line: a marker cut short or altered is not read back. */
        fun encode(): String {
            val body = listOf("GLSAVE 1", state.name, oldToken, newToken, pendingUri ?: "-", olderCopyUri ?: "-", name)
                .joinToString("\n") { it.replace("\n", " ") } + "\n"
            return body + "check " + sha(body) + "\n"
        }

        companion object {
            fun decode(text: String): Marker? {
                val at = text.lastIndexOf("check ")
                if (at < 0) return null
                val body = text.substring(0, at)
                if (text.substring(at + 6).trim() != sha(body)) return null
                val l = body.removeSuffix("\n").split("\n")
                if (l.size != 7 || l[0] != "GLSAVE 1") return null
                val state = State.values().firstOrNull { it.name == l[1] } ?: return null
                fun opt(s: String) = if (s == "-") null else s
                return Marker(state, l[2], l[3], opt(l[4]), opt(l[5]), l[6])
            }
        }
    }

    /** The next start's action for a marker (null: none found; `damaged`: one was found but unreadable). */
    fun nextAction(m: Marker?, damaged: Boolean = false): Next {
        if (m == null) return Next(Action.NOTHING, if (damaged) LAST_SAVE_DID_NOT_FINISH else null, null)
        val token = { t: String -> t.ifEmpty { null } }
        return when (m.state) {
            // Killed before the copy was complete: leftovers go, the markups come back from the journal
            // of the state before the save (the engine had re-keyed to the new one: that one is dropped).
            State.WRITING, State.COPYING -> Next(Action.CLEAN_UP, LAST_SAVE_DID_NOT_FINISH, token(m.newToken))
            // Killed after the complete copy was checked: it is published; it carries the work, so the
            // journal of the state before the save is dropped.
            State.VERIFIED -> Next(Action.PUBLISH, null, token(m.oldToken))
        }
    }

    /** The marker's file in app-private storage: written whole (temp file, sync, rename), read back with
     *  its check, cleared. (Plain java.io: tested on the JVM.) */
    class MarkerFiles(private val dir: File) {
        val file = File(dir, "marker")

        fun write(m: Marker) {
            val tmp = File(dir, "marker.tmp")
            FileOutputStream(tmp).use { out ->
                out.write(m.encode().toByteArray(Charsets.UTF_8))
                out.flush()
                out.fd.sync()
            }
            if (!tmp.renameTo(file)) throw IOException("marker")
        }

        /** The marker (null if none); `damaged` is set when one exists but cannot be read. */
        fun read(): Pair<Marker?, Boolean> {
            if (!file.isFile) return null to false
            val m = try { Marker.decode(file.readText()) } catch (e: Exception) { null }
            return m to (m == null)
        }

        fun clear() {
            file.delete()
        }
    }

    /** TL.21 (R2): the clean end of a save into the original (SAVED, then save_done{ok}): the marker
     *  save_begin wrote and the private temp file go, so the next start has nothing to say. */
    fun endInto(files: MarkerFiles, temp: File) {
        files.clear()
        temp.delete()
    }

    private fun sha(s: String): String =
        MessageDigest.getInstance("SHA-256").digest(s.toByteArray(Charsets.UTF_8)).joinToString("") { "%02x".format(it) }
}
