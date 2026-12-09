package dev.eternai.app.sync

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class LocalMemoryStoreTest {

    @get:Rule
    val temporaryFolder = TemporaryFolder()

    @Test
    fun mergesDesktopAndPhoneFactsWithoutDuplicates() {
        val file = File(temporaryFolder.newFolder("memory"), "MEMORY.md")
        val memory = LocalMemoryStore(file)
        memory.merge("- phone fact\n- shared fact\n")

        val merged = memory.merge("- desktop fact\n- shared fact\n")

        assertEquals("- phone fact\n- shared fact\n- desktop fact\n", merged)
        assertEquals(merged, memory.merge("- phone fact\n- desktop fact\n"))
        assertEquals(merged, file.readText())
    }

    @Test
    fun refusesAnOverCapMergeWithoutChangingTheFile() {
        val file = File(temporaryFolder.newFolder("memory"), "MEMORY.md")
        val memory = LocalMemoryStore(file)
        memory.merge("- existing fact\n")
        val before = file.readText()

        val error = runCatching { memory.merge("- ${"x".repeat(9000)}\n") }.exceptionOrNull()

        assertTrue(error?.message.orEmpty().contains("exceeding the 2000 token cap"))
        assertEquals(before, file.readText())
    }

    @Test
    fun replaceIsAuthoritativeAndDropsOldLines() {
        val file = File(temporaryFolder.newFolder("memory"), "MEMORY.md")
        val memory = LocalMemoryStore(file)
        memory.merge("- old fact\n- edit me\n")

        memory.replace("- old fact\n- edited\n")

        assertEquals("- old fact\n- edited\n", file.readText())
        assertEquals("- old fact\n- edited\n", memory.read())
        // A later merge still appends; it no longer sees "edit me" anywhere.
        memory.merge("- new fact\n")
        assertEquals("- old fact\n- edited\n- new fact\n", memory.read())
    }

    @Test
    fun replaceCreatesTheParentDirectory() {
        val folder = temporaryFolder.newFolder("memory-parent")
        val file = File(folder, "nested/MEMORY.md")
        val memory = LocalMemoryStore(file)

        memory.replace("- fact\n")

        assertEquals("- fact\n", file.readText())
    }
}
