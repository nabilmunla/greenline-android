// TL.17 acceptance on the JVM: the decision table of PLAN-TOOLS 3.6 (one case per row, each with its own
// reason code), the only write mode, a Recents entry from before 0.2.0, and the start-up order.
package com.greenline.glfile

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SaveIntoTest {
    private fun src(incoming: Boolean = false, canWrite: Boolean = true, grantHeld: Boolean = true) =
        SaveInto.Source(incoming = incoming, recentCanWrite = canWrite, writeGrantHeld = grantHeld)

    @Test
    fun theDecisionTableOfThreeSix() {
        // all good: the engine-side checks come next (null = no reason to refuse here)
        assertNull(SaveInto.refuse(src()))
        assertEquals("FROM_OTHER_APP", SaveInto.refuse(src(incoming = true)))
        assertEquals("READ_GRANT_ONLY", SaveInto.refuse(src(canWrite = false)))
        assertEquals("GRANT_GONE", SaveInto.refuse(src(grantHeld = false)))
        // the engine-side refusals map to their own codes
        assertEquals("STORAGE", SaveInto.reasonOf("Storage"))
        assertEquals("STORAGE", SaveInto.reasonOf("NotSameFile"))
        assertEquals("CHANGED", SaveInto.reasonOf("Changed"))
        assertEquals("DAMAGED", SaveInto.reasonOf("NotIncremental"))
        assertEquals("STORAGE", SaveInto.reasonOf("Io"))
        // every reason has its own sentence, word for word from 3.6, all ending in the copy
        val codes = listOf("FROM_OTHER_APP", "READ_GRANT_ONLY", "STORAGE", "CHANGED", "DAMAGED", "GRANT_GONE")
        assertEquals(codes.size, codes.map { SaveInto.sentence(it) }.filter { it.endsWith("Saved a marked copy instead.") }.size)
        assertEquals("This file came from another app and cannot be saved into. Saved a marked copy instead.", SaveInto.sentence("FROM_OTHER_APP"))
        assertEquals("Open this file once more with Open to allow saving into it. Saved a marked copy instead.", SaveInto.sentence("READ_GRANT_ONLY"))
        assertEquals("This file's storage does not allow saving into it. Saved a marked copy instead.", SaveInto.sentence("STORAGE"))
        assertEquals("The original was changed by another app since you opened it. Saved a marked copy instead.", SaveInto.sentence("CHANGED"))
        assertEquals("This file is damaged and cannot be saved into. Saved a marked copy instead.", SaveInto.sentence("DAMAGED"))
        assertEquals(SaveInto.sentence("FROM_OTHER_APP"), SaveInto.sentence("GRANT_GONE"))
    }

    @Test
    fun theOnlyWriteModeIsRw() {
        assertEquals("rw", SaveInto.WRITE_MODE)
        for (bad in listOf("w", "wt", "rwt", "wa")) assertFalse(SaveInto.isSafeMode(bad))
        assertTrue(SaveInto.isSafeMode("rw"))
    }

    @Test
    fun aRecentsEntryFromBeforeTwoZeroReadsAsReadOnly() {
        var n = 0
        val c = RecentsCore(20) { "id" + (n++) }
        val (old, _) = c.add("content://p/old", "old.pdf", 1)
        assertFalse("an entry made before 0.2.0 (no write grant recorded) cannot be saved into", old.canWrite)
        val (fresh, _) = c.add("content://p/new", "new.pdf", 2, canWrite = true)
        assertTrue(fresh.canWrite)
    }

    // TL.21 (R6): at start-up the file a marker names: its Recents entry removed by the user (NO_ENTRY: the
    // marker is retired after one LEFT_ALONE), its write grant gone (GRANT_GONE: the same), or reachable (null).
    @Test
    fun theFileAMarkerNamesAtStartUp() {
        assertEquals("NO_ENTRY", SaveInto.recoverRefuse(entryListed = false, writeGrantHeld = false))
        assertEquals("NO_ENTRY", SaveInto.recoverRefuse(entryListed = false, writeGrantHeld = true))
        assertEquals("GRANT_GONE", SaveInto.recoverRefuse(entryListed = true, writeGrantHeld = false))
        assertNull(SaveInto.recoverRefuse(entryListed = true, writeGrantHeld = true))
    }

    @Test
    fun withAMarkerAtStartTheNextActionIsRecoverBeforeAnyOpen() {
        assertEquals(listOf("RECOVER_INTO", "RECOVER_COPY", "OPEN"), SaveInto.startup(intoMarker = true))
        assertEquals(listOf("RECOVER_COPY", "OPEN"), SaveInto.startup(intoMarker = false))
    }
}
