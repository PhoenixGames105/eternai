package dev.eternai.app.data

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * Companion registry: the list of companions this device knows about and which
 * one is active.
 *
 * The registry is a small JSON file rather than part of the Rust store: it
 * holds phone-side state (which companion was selected, which were created
 * without the gateway's involvement) while each companion's actual data —
 * memory, journal, transcript — lives in its own directory under
 * `filesDir/companions/<id>/`. The gateway's `/etern/companions` API
 * (planned) becomes the shared source of truth; this file is the local cache
 * that works offline.
 *
 * The very first launch adopts the existing single-companion setup: data that
 * sits directly under `filesDir` (the old layout) is treated as the "default"
 * companion, so nothing is moved and nothing is lost.
 */
class CompanionRegistry(private val dir: File) {

    data class CompanionInfo(
        val id: String,
        var name: String,
        var personality: String,
        /**
         * True once the companion is known to the gateway (published from the
         * phone or seen in a gateway list). Only these are removed when a
         * gateway pull finds them gone — a companion created while offline
         * must not be mistaken for a remotely deleted one.
         */
        val registered: Boolean = false,
    )

    private val registryFile = File(dir, "companions.json")

    /** All known companions, default first. */
    fun list(): List<CompanionInfo> {
        val file = registryFile
        if (!file.exists()) return listOf(legacyDefault())
        return try {
            val arr = JSONArray(file.readText())
            (0 until arr.length()).map { i ->
                val o = arr.getJSONObject(i)
                CompanionInfo(
                    o.optString("id", "default"),
                    o.optString("name", "Default"),
                    o.optString("personality", ""),
                    o.optBoolean("registered", false),
                )
            }
        } catch (e: Exception) {
            listOf(legacyDefault())
        }
    }

    fun activeId(prefs: Prefs): String {
        val saved = prefs.activeCompanionId
        return if (list().any { it.id == saved }) saved else list().first().id
    }

    fun setActive(prefs: Prefs, id: String) {
        prefs.activeCompanionId = id
    }

    /**
     * Adds a companion. [copyFrom] optionally seeds the memory directory from
     * another companion's (full-copy duplication). Returns the new companion.
     */
    fun create(
        prefs: Prefs,
        id: String,
        name: String,
        personality: String = "",
        copyFrom: CompanionInfo? = null,
    ): CompanionInfo {
        require(id.matches(Regex("[a-z0-9_-]{1,64}"))) { "companion id must be lowercase letters, digits, dash or underscore" }
        require(list().none { it.id == id }) { "companion $id already exists" }
        val companion = CompanionInfo(id, name, personality)
        val current = list() + companion
        registryFile.writeText(current.toJson())

        val sourceDir = if (copyFrom != null) companionDir(copyFrom.id) else null
        val targetDir = companionDir(id)
        if (sourceDir != null && sourceDir.isDirectory) {
            // Deep-copy the memory and journal trees; the transcript cache and
            // outbox are deliberately NOT copied (context rebuilds via sync or
            // starts empty, matching the phone's offline model).
            copyTree(File(sourceDir, "memory"), File(targetDir, "memory"))
            copyTree(File(sourceDir, "Journal"), File(targetDir, "Journal"))
        }
        // Seed the personality straight into prefs if this becomes active later;
        // the personality the user edited is per-companion in prefs namespaced
        // by id (see Prefs.personalityFor).
        if (personality.isNotEmpty()) prefs.setPersonalityFor(id, personality)
        // If duplicating from a companion with personality prefs, seed it too.
        if (copyFrom != null) {
            val fromPersonality = prefs.personalityFor(copyFrom.id)
            if (fromPersonality.isNotEmpty()) prefs.setPersonalityFor(id, fromPersonality)
        }
        return companion
    }

    fun rename(companion: CompanionInfo, newName: String) {
        val mutable = list().map { if (it.id == companion.id) it.copy(name = newName) else it }
        registryFile.writeText(mutable.toJson())
    }

    /**
     * Reconciles with what the gateway reports. A local companion the desktop
     * has seen (registered) but that is missing from the gateway list was
     * remotely deleted: it goes away here too, files included. Gateway-only
     * companions are added so a desktop-created companion shows up on the
     * phone. Local companions never seen by the gateway — created while
     * offline — are kept untouched. Returns the ids removed remotely.
     */
    fun applyGatewayList(prefs: Prefs, remote: List<CompanionInfo>): Set<String> {
        val remoteIds = remote.map { it.id }.toSet()
        val local = list()
        val removedIds = local
            .filter { it.registered && it.id != DEFAULT_ID && it.id !in remoteIds }
            .map { it.id }
            .toSet()
        // Files are not the whole story: the cached personality in prefs
        // would otherwise resurface if the id is ever reused.
        removedIds.forEach {
            companionDir(it).deleteRecursively()
            prefs.clearCompanion(it)
        }
        val kept = local.filterNot { it.id in removedIds }
        // A kept companion the gateway now also knows flips to registered.
        val merged = kept.map { if (it.id in remoteIds) it.copy(registered = true) else it }
        val additions = remote.filter { r -> merged.none { it.id == r.id } }
        registryFile.writeText((merged + additions).toJson())
        return removedIds
    }

    /**
     * Marks a companion as known to the gateway after a successful publish or
     * a list pull that included it, so pull-driven removals only ever touch
     * companions the desktop has actually seen.
     */
    fun markRegistered(ids: Set<String>) {
        val mutable = list().map { if (it.id in ids && !it.registered) it.copy(registered = true) else it }
        registryFile.writeText(mutable.toJson())
    }

    /**
     * Removes a companion and its data directory. The default companion can
     * never be removed.
     */
    fun delete(prefs: Prefs, companion: CompanionInfo) {
        require(companion.id != DEFAULT_ID) { "the default companion cannot be deleted" }
        registryFile.writeText((list() - companion).toJson())
        companionDir(companion.id).deleteRecursively()
        prefs.clearCompanion(companion.id)
        // Fall back to default if the deleted one was active.
        if (activeId(prefs) == companion.id) prefs.activeCompanionId = DEFAULT_ID
    }

    /** Root directory for a companion's phone-side data. */
    fun companionDir(id: String): File = File(dir, "companions/$id")

    /**
     * The default companion's data directory: on a migrated install it is the
     * app's filesDir itself (the old single-companion layout), so existing
     * memory/journal files keep working untouched.
     */
    fun defaultDir(): File = dir

    /**
     * Resolves the data directory for a companion id. Returns [defaultDir] for
     * the default companion (legacy layout), otherwise the companion subdir.
     */
    fun dataDir(id: String): File = if (id == DEFAULT_ID) dir else companionDir(id)

    private fun legacyDefault() = CompanionInfo(DEFAULT_ID, "Default", "")

    private fun List<CompanionRegistry.CompanionInfo>.toJson(): String {
        val arr = JSONArray()
        forEach { c ->
            arr.put(JSONObject().apply {
                put("id", c.id); put("name", c.name); put("personality", c.personality)
                put("registered", c.registered)
            })
        }
        return arr.toString(2)
    }

    private fun copyTree(from: File, to: File) {
        if (!from.isDirectory) return
        to.mkdirs()
        from.listFiles()?.forEach { child ->
            val target = File(to, child.name)
            if (child.isDirectory) copyTree(child, target) else child.copyTo(target, overwrite = true)
        }
    }

    companion object {
        const val DEFAULT_ID = "default"

        fun file(context: Context): File = File(context.filesDir, "companions.json")
    }
}