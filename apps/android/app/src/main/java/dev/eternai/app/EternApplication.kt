package dev.eternai.app

import android.app.Application
import android.util.Log
import dev.eternai.app.data.CompanionRegistry
import dev.eternai.app.data.Prefs
import dev.eternai.app.engine.GatewayEngine
import dev.eternai.app.engine.LlamaEdgeEngine
import dev.eternai.app.engine.ServerEdgeEngine
import dev.eternai.app.net.GatewayClient
import dev.eternai.app.net.HealthProbe
import dev.eternai.app.outreach.OutreachWorker
import dev.eternai.app.sync.LocalContext
import dev.eternai.app.sync.OutboxSync
import dev.eternai.app.sync.PendingDeletes
import dev.eternai.app.sync.TranscriptCache
import dev.eternai.app.tools.GatewayToolRunner
import dev.eternai.core.Outbox
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.io.File

/**
 * Process-wide singletons.
 *
 * The outbox is opened eagerly because its path is fixed and opening it is how the
 * directory gets created; everything else is lazy so a cold start never blocks on disk
 * or network. A UniFFI `Outbox` is a handle to a Rust object, so it lives here rather
 * than in a Compose ViewModel that Android may recreate.
 */
class EternApplication : Application() {

    lateinit var prefs: Prefs
        private set
    lateinit var companions: CompanionRegistry
        private set
    lateinit var gateway: GatewayClient
        private set
    lateinit var probe: HealthProbe
        private set

    /** Per-companion state, rebuilt wholesale on a companion switch. */
    @Volatile
    internal lateinit var outbox: Outbox
        private set
    @Volatile
    lateinit var context: LocalContext
        private set
    @Volatile
    internal lateinit var pendingDeletes: PendingDeletes
        private set
    private lateinit var transcriptCache: TranscriptCache
    lateinit var sync: OutboxSync
        private set

    /** Embedded llama.cpp server reached over loopback; the default edge engine. */
    lateinit var serverEngine: ServerEdgeEngine
        private set

    /** Hand-written JNI engine, kept as a diagnostic fallback only. */
    lateinit var legacyEdgeEngine: LlamaEdgeEngine
        private set

    /** Survives activities; cancelled only if the process dies. */
    val appScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    /**
     * Bumped each time [context] is replaced by a companion switch, so the
     * chat UI can re-collect the new context's turns flow.
     */
    private val _contextChange = kotlinx.coroutines.flow.MutableStateFlow(0)
    val contextChange: kotlinx.coroutines.flow.StateFlow<Int> = _contextChange
    private val syncMutex = Mutex()
    private var periodicSyncJob: Job? = null
    private var lastSyncWarning: String? = null
    @Volatile
    private var turnInProgress = false

    override fun onCreate() {
        super.onCreate()

        prefs = Prefs(this)
        companions = CompanionRegistry(filesDir)
        gateway = GatewayClient(prefs)
        probe = HealthProbe(gateway)
        loadCompanionFiles(companions.activeId(prefs))
        sync = OutboxSync(this)
        // Constructing the engines is cheap; the GGUF itself is only mapped into
        // memory the first time a prompt actually needs it.
        serverEngine = ServerEdgeEngine(this, prefs)
        legacyEdgeEngine = LlamaEdgeEngine(this, prefs)

        if (prefs.paired) startServices()
    }

    /**
     * The chat path's gateway tool runner, shared so outreach greetings run
     * tools the exact same way a normal turn does.
     */
    val gatewayToolRunner: GatewayToolRunner = GatewayToolRunner(this)

    /**
     * The high-power engine for outreach: greetings reach for tools the same
     * way a chat turn does, so the loop runs through the same engine too.
     */
    internal val outreachEngine: GatewayEngine by lazy { GatewayEngine(this) }

    /**
     * Builds the outbox, transcript cache, local context, and delete queue
     * rooted at the [id] companion's data directory, and restores that
     * companion's cached transcript and pending turns into the fresh context.
     *
     * The default companion keeps the legacy filesDir-rooted layout, so a
     * migrated install reads exactly the files it always did.
     */
    private fun loadCompanionFiles(id: String) {
        val dir = companions.dataDir(id)
        val outbox = Outbox(File(dir, OUTBOX_FILE).absolutePath)
        val transcriptCache = TranscriptCache(File(dir, TRANSCRIPT_CACHE_FILE))
        val context = LocalContext(
            persist = outbox::appendSyncTurn,
            persistHistory = transcriptCache::write,
            activeId = id,
        )
        try {
            context.restoreHistory(transcriptCache.read())
        } catch (e: Exception) {
            Log.e(TAG, "cached transcript could not be restored for $id", e)
        }
        try {
            val pending = outbox.readAll()
            if (pending.skipped > 0) {
                Log.w(TAG, "outbox had ${pending.skipped} torn line(s) for $id during load")
            }
            context.restoreLocal(pending.turns)
        } catch (e: Exception) {
            Log.e(TAG, "pending turns could not be restored from outbox for $id", e)
        }
        this.transcriptCache = transcriptCache
        this.outbox = outbox
        this.context = context
        this.pendingDeletes = PendingDeletes(File(dir, PENDING_DELETES_FILE))
    }

    /**
     * Switches the active companion and reloads its context.
     *
     * Runs under the same mutex that serialises sync against turns, so no
     * flush can read the old outbox while the fields swap. Sync itself reads
     * `context.activeId` and the registry's per-companion directories fresh
     * each round, so switching also re-points future syncs; nothing here
     * needs to restart the process.
     */
    suspend fun switchCompanion(id: String) {
        syncMutex.withLock {
            if (id == context.activeId) return
            prefs.activeCompanionId = id
            loadCompanionFiles(id)
            Log.i(TAG, "switched companion to $id")
        }
        _contextChange.value += 1
    }

    /** Called on a successful pair and on cold start when already paired. */
    fun startServices() {
        gateway.invalidate()
        OutreachWorker.schedule(this)
        appScope.launch { syncNow() }
        probe.start(appScope, prefs)
        if (periodicSyncJob?.isActive != true) {
            periodicSyncJob = appScope.launch(Dispatchers.IO) {
                while (prefs.paired) {
                    if (probe.state.value.decision.target == "high_power") {
                        try {
                            val outcome = syncIfIdle()
                            if (outcome != null) {
                                val warning = when {
                                    !outcome.flush.ok -> outcome.flush.error ?: "outbox flush failed"
                                    outcome.memory?.error != null ->
                                        "memory sync failed: ${outcome.memory.error}"
                                    outcome.personality?.error != null ->
                                        "personality sync failed: ${outcome.personality.error}"
                                    outcome.transcript is OutboxSync.TranscriptPull.Error ->
                                        outcome.transcript.message
                                    outcome.window is OutboxSync.WindowPull.Error ->
                                        outcome.window.message
                                    else -> null
                                }
                                if (warning != lastSyncWarning) {
                                    if (warning != null) Log.w(TAG, "background sync failed: $warning")
                                    lastSyncWarning = warning
                                }
                            }
                        } catch (e: Exception) {
                            val warning = e.message ?: e.javaClass.simpleName
                            if (warning != lastSyncWarning) {
                                Log.w(TAG, "background sync failed: $warning", e)
                                lastSyncWarning = warning
                            }
                        }
                    }
                    delay(SYNC_INTERVAL_MS)
                }
            }
        }
    }

    /**
     * Hands the outbox to the desktop, then pulls its window back. The local half of the
     * context is only dropped once the desktop has both taken the turns and offered a
     * window that contains them.
     */
    suspend fun syncNow(): OutboxSync.SyncOutcome {
        return syncMutex.withLock { syncLocked() }
    }

    /**
     * Marks a turn in flight and holds the device awake for it.
     *
     * The wake lock covers local generation as well as remote: dozing suspends
     * the CPU too, so a screen-off prompt to the edge model would stall in the
     * same way a gateway stream does.
     */
    suspend fun beginTurn() {
        syncMutex.withLock { turnInProgress = true }
        // User-initiated turn: resets the proactive-outreach idle timer.
        prefs.lastUserActivityMs = System.currentTimeMillis()
        StreamingService.start(this)
    }

    suspend fun endTurn() {
        syncMutex.withLock { turnInProgress = false }
        StreamingService.stop(this)
    }

    suspend fun appendTurn(turn: dev.eternai.core.SyncTurnDto) {
        syncMutex.withLock { context.append(turn) }
    }

    /**
     * Deletes one exchange everywhere: the phone's context, the outbox, and the
     * desktop's copy — or a tombstone if the desktop is out of reach.
     *
     * Taking the turn out of the outbox matters as much as taking it out of the
     * context. An offline turn that was never pushed would otherwise be flushed
     * to the desktop on the next reconnect, and `onCreate` restores the visible
     * transcript from that same file, so a deleted message would come back after
     * a restart. The outbox has no delete method (it is an append-only insert
     * log acked as one batch), so it is rewritten from what survives.
     *
     * Serialised on [syncMutex] so a periodic flush cannot read the outbox
     * mid-rewrite.
     */
    suspend fun deleteTurn(turnId: String): OutboxSync.DeleteOutcome = syncMutex.withLock {
        dropOutboxTurn(turnId)
        sync.deleteTurn(turnId)
    }

    private fun dropOutboxTurn(turnId: String) {
        val pending = runCatching { outbox.readAll() }.getOrNull() ?: return
        if (pending.turns.none { it.turnId == turnId }) return
        val kept = pending.turns.filter { it.turnId != turnId }
        try {
            outbox.clear()
            kept.forEach { outbox.appendSyncTurn(it) }
            Log.i(TAG, "removed $turnId from the outbox")
        } catch (e: Exception) {
            Log.e(TAG, "outbox could not be rewritten after a delete", e)
        }
    }

    suspend fun clearConversation(): Result<Long> = syncMutex.withLock {
        val paired = prefs.paired
        if (paired) sync.flush()
        val remote = if (paired) sync.clearRemoteHistory() else Result.failure(
            IllegalStateException("not paired"),
        )
        runCatching { outbox.clear() }
        // The whole transcript is gone; tombstones for individual turns have
        // nothing left to protect against.
        runCatching { pendingDeletes.replaceAll(emptyList()) }
        context.clearAll()
        transcriptCache.write(emptyList())
        remote
    }

    private suspend fun syncIfIdle(): OutboxSync.SyncOutcome? = syncMutex.withLock {
        if (turnInProgress) null else syncLocked()
    }

    private suspend fun syncLocked(): OutboxSync.SyncOutcome {
        val outcome = sync.syncNow()
        if (outcome.window is OutboxSync.WindowPull.Installed &&
            outcome.transcript is OutboxSync.TranscriptPull.Installed
        ) {
            context.clearLocal()
        }
        return outcome
    }

    private companion object {
        const val TAG = "EternApplication"
        const val SYNC_INTERVAL_MS = 5_000L
    }
}

private const val OUTBOX_FILE = "outbox.jsonl"
private const val PENDING_DELETES_FILE = "pending-deletes.jsonl"
private const val TRANSCRIPT_CACHE_FILE = "transcript.json"
