package dev.eternai.app.sync

import android.util.Log
import java.io.File

/**
 * A read-only mirror of the desktop's Journal folder inside the phone sandbox.
 *
 * The edge model browses it with the same `list_dir`/`read_file`/`grep` tools
 * it uses for anything else: files land in `filesDir/Journal/`, one `<name>.txt`
 * per desktop digest, so an offline question about "what did we discuss" can be
 * answered from disk instead of a round trip that is by definition impossible.
 *
 * The local store never writes; every sync re-mirrors the desktop's listing, so
 * an entry renamed or deleted at home disappears here too.
 */
internal class LocalJournalStore(private val dir: File) {

    /** Ensures the folder exists even when offline, so `list_dir` reports an empty dir. */
    init {
        if (!dir.isDirectory) dir.mkdirs()
    }


    /**
     * Mirrors one desktop listing into [dir]: fetched entries are written,
     * local-only `*.txt` files are removed. Returns how many files were kept.
     *
     * Throws on transport failures; the caller reports that as a sync error and
     * leaves the previous mirror untouched. A torn fetch never partially
     * prunes: removals happen only after every listed file has been written.
     */
    @Synchronized
    fun apply(listing: String, fetch: (String) -> String): Int {
        val wanted = parseListing(listing)
        var fetched = 0
        for (name in wanted) {
            val content = fetch(name)
            File(dir, name).writeText(content, Charsets.UTF_8)
            fetched++
        }

        // Only prune once every listed entry is safely on disk.
        val keep = wanted.toHashSet()
        dir.listFiles()?.forEach { file ->
            if (file.isFile && file.name.endsWith(".txt") && file.name !in keep) {
                if (!file.delete()) {
                    Log.w(TAG, "could not remove stale journal mirror: ${file.name}")
                }
            }
        }
        return fetched
    }

    companion object {
        private const val TAG = "EternJournal"

        /**
         * Names from the gateway's `/etern/journal` listing, newest-first.
         * Only simple `.txt` names are accepted — the gateway also refuses
         * anything else, but a malicious or broken response must never make the
         * phone write outside its own directory.
         */
        internal fun parseListing(listing: String): List<String> {
            val files = org.json.JSONObject(listing).optJSONArray("files") ?: return emptyList()
            val names = mutableListOf<String>()
            for (i in 0 until files.length()) {
                val name = files.optJSONObject(i)?.optString("name").orEmpty()
                if (name.isNotEmpty() && name.endsWith(".txt") && name.none { it in "/\\:" }) {
                    names += name
                }
            }
            return names
        }
    }
}