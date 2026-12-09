// TL.7 acceptance on the JVM: the copy's name, the save marker, the next action at start-up for every
// marker state of PLAN-TOOLS 3.4, the journal token each state drops, and a Recents entry for the app's
// own copy. Synthetic names and URIs only.
package com.greenline.glfile

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SaveCoreTest {
    @Test
    fun theCopysName() {
        assertEquals("x (marked).pdf", SaveCore.copyName("x.pdf"))
        assertEquals("x (marked).pdf", SaveCore.copyName("x.PDF"))
        assertEquals("a marked copy keeps its name", "x (marked).pdf", SaveCore.copyName("x (marked).pdf"))
        assertEquals("Level 2 plan (marked).pdf", SaveCore.copyName("Level 2 plan"))
        assertEquals("path separators and control characters removed", "abcd (marked).pdf", SaveCore.copyName("a/b\\c\u0001d\n.pdf"))
        val n = SaveCore.copyName("L".repeat(300) + ".pdf")
        assertTrue("cut to 120 characters: " + n.length, n.length <= 120)
        assertTrue(n.endsWith(" (marked).pdf"))
        assertEquals("nothing left: a plain name", "PDF (marked).pdf", SaveCore.copyName("/\\"))
    }

    private fun marker(state: SaveCore.State) =
        SaveCore.Marker(state, "0123456789abcdef0123456789abcdef", "fedcba9876543210fedcba9876543210", "content://media/x/9", "content://media/x/4", "x (marked).pdf")

    @Test
    fun theMarkerRoundTripsAndATornOneIsNotRead() {
        for (s in SaveCore.State.values()) {
            val m = marker(s)
            assertEquals(m, SaveCore.Marker.decode(m.encode()))
        }
        val early = SaveCore.Marker(SaveCore.State.WRITING, "", "", null, null, "x (marked).pdf")
        assertEquals(early, SaveCore.Marker.decode(early.encode()))
        val text = marker(SaveCore.State.COPYING).encode()
        assertNull(SaveCore.Marker.decode(text.substring(0, text.length / 2)))
        assertNull("an altered marker is not trusted", SaveCore.Marker.decode(text.replace("COPYING", "VERIFIED")))
        assertNull(SaveCore.Marker.decode(""))
    }

    @Test
    fun theNextActionForEveryMarkerState() {
        // no marker: nothing to do
        assertEquals(SaveCore.Action.NOTHING, SaveCore.nextAction(null).kind)
        // killed while the engine wrote or the copy was made (3.4 row 4): delete leftovers, restore
        for (s in listOf(SaveCore.State.WRITING, SaveCore.State.COPYING)) {
            val a = SaveCore.nextAction(marker(s))
            assertEquals(SaveCore.Action.CLEAN_UP, a.kind)
            assertEquals("LAST_SAVE_DID_NOT_FINISH", a.message)
        }
        // killed between "delete old copy" and "publish new" (3.4 row 5): the complete new file is published
        val v = SaveCore.nextAction(marker(SaveCore.State.VERIFIED))
        assertEquals(SaveCore.Action.PUBLISH, v.kind)
        assertNull(v.message)
        // a damaged marker: nothing is touched, but the start says the last save did not finish
        assertEquals(SaveCore.Action.NOTHING, SaveCore.nextAction(null, damaged = true).kind)
        assertEquals("LAST_SAVE_DID_NOT_FINISH", SaveCore.nextAction(null, damaged = true).message)
    }

    @Test
    fun theJournalTokenEachStateDrops() {
        // rolled back: the engine had re-keyed to the new journal; the old one has the work
        assertEquals("fedcba9876543210fedcba9876543210", SaveCore.nextAction(marker(SaveCore.State.WRITING)).dropToken)
        assertEquals("fedcba9876543210fedcba9876543210", SaveCore.nextAction(marker(SaveCore.State.COPYING)).dropToken)
        // completed: the copy carries the work; the old journal goes
        assertEquals("0123456789abcdef0123456789abcdef", SaveCore.nextAction(marker(SaveCore.State.VERIFIED)).dropToken)
        assertNull(SaveCore.nextAction(null).dropToken)
        // a marker written before the engine answered has no tokens yet: nothing to drop
        val early = SaveCore.Marker(SaveCore.State.WRITING, "", "", null, null, "x (marked).pdf")
        assertNull(SaveCore.nextAction(early).dropToken)
    }

    // TL.21 (R2): after "Save into the original" answered SAVED and save_done{ok}, the copy-save marker that
    // save_begin wrote and the private temp file are gone, and the next start's recovery has nothing to say.
    @Test
    fun aSaveIntoTheOriginalEndsWithNoMarkerNoTempFileAndNoMessage() {
        val dir = java.nio.file.Files.createTempDirectory("glsave").toFile()
        val files = SaveCore.MarkerFiles(dir)
        files.write(SaveCore.Marker(SaveCore.State.WRITING, "", "", null, null, "x (marked).pdf"))
        val temp = java.io.File(dir, "save.tmp").apply { writeText("%PDF-1.7 synthetic") }
        assertEquals("a WRITING marker is read back", SaveCore.State.WRITING, files.read().first?.state)
        SaveCore.endInto(files, temp)
        assertFalse("marker gone", files.file.exists())
        assertFalse("temp file gone", temp.exists())
        val (m, damaged) = files.read()
        val next = SaveCore.nextAction(m, damaged)
        assertEquals(SaveCore.Action.NOTHING, next.kind)
        assertNull("no message at the next start", next.message)
        assertNull(next.dropToken)
        dir.deleteRecursively()
    }

    @Test
    fun aRecentsEntryForTheAppsOwnCopyOpensWithoutAPersistedGrant() {
        var n = 0
        val c = RecentsCore(20) { "id" + (n++) }
        val (own, _) = c.add("content://media/external/downloads/9", "x (marked).pdf", 1, own = true)
        val (other, _) = c.add("content://p/a", "a.pdf", 2)
        assertTrue(own.own)
        assertFalse(other.own)
        assertTrue(RecentsCore.canOpen(own, heldGrant = false))
        assertFalse(RecentsCore.canOpen(other, heldGrant = false))
        assertTrue(RecentsCore.canOpen(other, heldGrant = true))
    }
}
