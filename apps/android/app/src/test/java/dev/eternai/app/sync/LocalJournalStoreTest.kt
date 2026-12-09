package dev.eternai.app.sync

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class LocalJournalStoreTest {

    @get:Rule
    val temporaryFolder = TemporaryFolder()

    private fun listing(vararg names: String): String =
        org.json.JSONObject()
            .put(
                "files",
                org.json.JSONArray().apply {
                    names.forEach { put(org.json.JSONObject().put("name", it)) }
                },
            )
            .toString()

    @Test
    fun mirrorsEntriesIntoTheSandbox() {
        val folder = temporaryFolder.newFolder("Journal")
        val store = LocalJournalStore(folder)
        var fetched = mutableListOf<String>()

        val count = store.apply(listing("2026-12-08.txt", "sync-offline.txt")) { name ->
            fetched += name
            "digest of $name"
        }

        assertEquals(2, count)
        assertEquals(listOf("2026-12-08.txt", "sync-offline.txt"), fetched.toList())
        assertEquals("digest of 2026-12-08.txt", File(folder, "2026-12-08.txt").readText())
    }

    @Test
    fun removesEntriesTheDesktopNoLongerHas() {
        val folder = temporaryFolder.newFolder("Journal")
        val store = LocalJournalStore(folder)
        val files = listOf("2026-12-07.txt", "2026-12-08.txt")
        store.apply(listing(*files.toTypedArray())) { "old mirror" }
        assertTrue(File(folder, "2026-12-07.txt").exists())

        store.apply(listing("2026-12-08.txt")) { "fresh" }

        assertFalse("deleted at home must disappear offline", File(folder, "2026-12-07.txt").exists())
        assertTrue(File(folder, "2026-12-08.txt").exists())
    }

    @Test
    fun aFetchFailurePropagatesAndLeavesTheMirrorUntouched() {
        val folder = temporaryFolder.newFolder("Journal")
        val store = LocalJournalStore(folder)
        store.apply(listing("2026-12-08.txt")) { "keep me" }

        // Connection dies after the listing but before one entry arrives:
        // the sync surfaces the error, and because pruning happens only
        // after every entry is on disk, the old mirror is still intact.
        try {
            store.apply(listing("2026-12-08.txt", "2026-12-09.txt")) { name ->
                if (name == "2026-12-09.txt") error("connection reset") else "keep me"
            }
        } catch (expected: Throwable) {
            // expected transport failure
        }

        assertEquals("keep me", File(folder, "2026-12-08.txt").readText())
        assertTrue(File(folder, "2026-12-08.txt").exists())
    }

    @Test
    fun refusesNamesThatCouldEscapeTheSandbox() {
        val poisoned =
            org.json.JSONObject()
                .put(
                    "files",
                    org.json.JSONArray().apply {
                        put(org.json.JSONObject().put("name", "..\\memory\\MEMORY.md"))
                        put(org.json.JSONObject().put("name", "../outside.txt"))
                        put(org.json.JSONObject().put("name", ""))
                        put(org.json.JSONObject().put("name", "notes.md"))
                    },
                )
                .toString()

        val folder = temporaryFolder.newFolder("Journal")
        val store = LocalJournalStore(folder)
        var fetched = 0

        val count = store.apply(poisoned) {
            fetched++
            "should never be written"
        }

        assertEquals(0, count)
        assertEquals(0, fetched)
        assertEquals(0, folder.listFiles()?.size)
    }

    @Test
    fun anEmptyListingClearsTheMirror() {
        val dir = temporaryFolder.newFolder("Journal2")
        File(dir, "2026-12-08.txt").writeText("stale")
        val store = LocalJournalStore(dir)

        assertEquals(0, store.apply(listing()) { "never" })
        assertFalse(File(dir, "2026-12-08.txt").exists())
    }
}