// TL.17 (PLAN-TOOLS 3.6): the decisions of "Save into the original", as plain Kotlin tested on the JVM
// (src/test/SaveIntoTest.kt). The checks on the file itself (mode "rw", regular file, same inode as the
// viewer's fd, unchanged length and fingerprint, an incremental save with a tail under 64 MB) run in the
// engine crate (saveback.rs) on the fd this plugin opens; their refusals come back here as names.
package com.greenline.glfile

object SaveInto {
    /** What the plugin knows about the open document. */
    data class Source(val incoming: Boolean, val recentCanWrite: Boolean, val writeGrantHeld: Boolean)

    /** The ONLY mode the original is ever opened with for writing ("w", "wt", "rwt" empty the file). */
    const val WRITE_MODE = "rw"

    fun isSafeMode(mode: String): Boolean = mode == WRITE_MODE

    /** The first row of 3.6 this file fails here (null: none; the engine's checks come next). */
    fun refuse(s: Source): String? = when {
        // sent by another app (mail, chat): no write grant that can be kept
        s.incoming -> "FROM_OTHER_APP"
        // a Recents entry from before 0.2.0 has a read grant only (A2)
        !s.recentCanWrite -> "READ_GRANT_ONLY"
        // the kept write grant is gone (revoked, file moved)
        !s.writeGrantHeld -> "GRANT_GONE"
        else -> null
    }

    /** The engine's saveback refusal name -> the reason code shown to the owner. */
    fun reasonOf(engineRefusal: String): String = when (engineRefusal) {
        "Changed" -> "CHANGED"
        "NotIncremental" -> "DAMAGED"
        else -> "STORAGE" // Storage, NotSameFile, Io
    }

    /** The sentences of 3.6, word for word. */
    fun sentence(code: String): String = when (code) {
        "FROM_OTHER_APP", "GRANT_GONE" -> "This file came from another app and cannot be saved into. Saved a marked copy instead."
        "READ_GRANT_ONLY" -> "Open this file once more with Open to allow saving into it. Saved a marked copy instead."
        "STORAGE" -> "This file's storage does not allow saving into it. Saved a marked copy instead."
        "CHANGED" -> "The original was changed by another app since you opened it. Saved a marked copy instead."
        "DAMAGED" -> "This file is damaged and cannot be saved into. Saved a marked copy instead."
        else -> "Could not save into the original. It is unchanged. Saved a marked copy instead."
    }

    /** TL.21 (R6): start-up, the file a "save into" marker names. NO_ENTRY: the user removed it from
     *  Recents; GRANT_GONE: its write grant is gone. Either way it can never be put back: the app says so
     *  once and retires the marker. null: open it. */
    fun recoverRefuse(entryListed: Boolean, writeGrantHeld: Boolean): String? = when {
        !entryListed -> "NO_ENTRY"
        !writeGrantHeld -> "GRANT_GONE"
        else -> null
    }

    /** Start-up order: a "save into" marker is put back before anything else, then a copy save's
     *  marker, then files may be opened. */
    fun startup(intoMarker: Boolean): List<String> =
        if (intoMarker) listOf("RECOVER_INTO", "RECOVER_COPY", "OPEN") else listOf("RECOVER_COPY", "OPEN")
}
