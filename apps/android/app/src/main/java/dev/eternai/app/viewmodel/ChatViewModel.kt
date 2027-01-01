package dev.eternai.app.viewmodel

import android.app.Application
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import android.net.Uri
import android.provider.OpenableColumns
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import dev.eternai.app.EternApplication
import dev.eternai.app.data.EdgeBackend
import dev.eternai.app.data.CompanionRegistry
import dev.eternai.app.data.ImageGenerationSettings
import dev.eternai.app.data.Prefs
import dev.eternai.app.data.RemoteThinking
import dev.eternai.app.engine.Engine
import dev.eternai.app.engine.Finish
import dev.eternai.app.engine.GatewayEngine
import dev.eternai.app.engine.ImageDiskCache
import dev.eternai.app.engine.ImageRefs
import dev.eternai.app.engine.ImportResult
import dev.eternai.app.engine.LlamaEdgeEngine
import dev.eternai.app.engine.PersonalityPrompt
import dev.eternai.app.engine.Reply
import dev.eternai.app.engine.ServerEdgeEngine
import dev.eternai.app.engine.ToolLoop
import dev.eternai.app.net.HealthProbe
import dev.eternai.app.outreach.OutreachWorker
import dev.eternai.app.pair.PairingClient
import dev.eternai.app.sync.OutboxSync
import dev.eternai.app.sync.ConversationTurn
import dev.eternai.app.tools.EdgeToolRunner
import dev.eternai.app.tools.GatewayToolRunner
import dev.eternai.app.tools.ToolRunner
import dev.eternai.app.voice.VoiceInput
import dev.eternai.app.voice.VoiceOutput
import dev.eternai.core.EternException
import dev.eternai.core.MessageDto
import dev.eternai.core.PairTarget
import dev.eternai.core.SyncTurnDto
import dev.eternai.core.disposeWindow
import dev.eternai.core.mintTurnId
import dev.eternai.core.newChatTurn
import dev.eternai.core.route
import dev.eternai.core.syncTurnFromTurn
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.io.File

/**
 * Drives one conversation.
 *
 * The routing decision is taken per prompt from the shared Rust matrix rather than from a
 * cached "am I online" boolean, because the answer can change between typing and sending.
 * A turn is written to the durable outbox as soon as it exists, before the reply has even
 * finished streaming, so a process death mid-answer still leaves the question on disk.
 *
 * It must extend `AndroidViewModel`, not plain `ViewModel`: the default factory only hands
 * an `Application` to `AndroidViewModel` subclasses, and otherwise looks for a no-argument
 * constructor and dies when it finds none.
 */
class ChatViewModel(app: Application) : AndroidViewModel(app) {

    private val eternApp = app as EternApplication
    private val prefs = eternApp.prefs
    private val imageDiskCache = ImageDiskCache(File(app.filesDir, "image-cache"))

    /**
     * The active companion's context, re-read per use: a companion switch
     * installs a fresh [LocalContext] on the application, and this ViewModel
     * outlives it, so caching the reference here would leave the chat pinned
     * to the old companion's data.
     */
    private val localContext: dev.eternai.app.sync.LocalContext get() = eternApp.context

    /** Paths whose decode is in flight, so a re-run never cancels them. */
    private val imageLoads = mutableSetOf<String>()

    private val gatewayEngine: Engine = GatewayEngine(eternApp)
    private val llamaEngine: LlamaEdgeEngine = eternApp.legacyEdgeEngine
    private val serverEngine: ServerEdgeEngine = eternApp.serverEngine
    private val gatewayRunner: ToolRunner = GatewayToolRunner(eternApp)
    private val edgeRunner: ToolRunner = EdgeToolRunner(eternApp)

    /**
     * Set while a turn is in flight so [stop] can interrupt the right thing.
     * Written from the IO thread between generations and read from the main
     * thread, hence volatile.
     */
    @Volatile
    private var activeEngine: Engine? = null

    /** Latched by [stop]; the tool loop ends at its next safe point. */
    @Volatile
    private var stopping = false

    /**
     * Voice I/O lives here rather than in the activity so a rotation does not
     * cut off a reply mid-sentence. The recogniser is main-thread only, hence
     * its own main dispatcher scope instead of `viewModelScope`.
     */
    private val voiceInput = VoiceInput(eternApp)
    private val voiceOutput = VoiceOutput(eternApp)
    private val voiceScope = MainScope()

    private val _ui = MutableStateFlow(
        UiState(
            paired = prefs.paired,
            speakReplies = prefs.speakReplies,
            personality = prefs.personalityFor(prefs.activeCompanionId),
            personalitySyncStatus = null,
            edgeMaxTokens = prefs.edgeMaxTokens,
            outreachIdleHours = prefs.outreachIdleHours,
            outreachMinGapHours = prefs.outreachMinGapHours,
            outreachQuietStartHour = prefs.outreachQuietStartHour,
            outreachQuietEndHour = prefs.outreachQuietEndHour,
            outreachEnabled = prefs.outreachEnabled,
            outreachTestMode = prefs.outreachTestMode,
            companionName = getApplication<EternApplication>().companions.activeId(prefs).let { id ->
                getApplication<EternApplication>().companions.list().firstOrNull { it.id == id }?.name ?: ""
            },
            edgeThinking = prefs.edgeThinking,
            remoteThinking = prefs.remoteThinking,
            remoteReasoningEffort = prefs.remoteReasoningEffort,
            highPowerCtxCap = prefs.highPowerContextCap,
            engineIsServer = prefs.edgeUseServer,
            edgeBackend = prefs.edgeBackend,
            voiceAvailable = voiceInput.available,
        ),
    )
    val ui: StateFlow<UiState> = _ui.asStateFlow()

    val pairing = PairingClient(eternApp)

    init {
        // A GPU choice can outlive the build that supported it - each native
        // build carries only one GPU backend. Drop such a stale choice so the
        // picker shows what will actually run.
        val stored = prefs.edgeBackend
        if (stored.isGpu && stored !in serverEngine.availableBackends) {
            prefs.edgeBackend = EdgeBackend.Cpu
            _ui.update { it.copy(edgeBackend = EdgeBackend.Cpu) }
        }
        // Mirror the probe into the UI so the model chip updates without polling.
        viewModelScope.launch {
            eternApp.probe.state.collect { state ->
                val paired = prefs.paired
                _ui.update {
                    it.copy(
                        paired = paired,
                        target = state.decision.target,
                        reason = state.decision.reason,
                        engineState = state.health?.engineState ?: "offline",
                        model = state.health?.model.orEmpty(),
                        failures = state.consecutiveFailures,
                        // Only offer attachments while a model that can see them
                        // is the one being prompted.
                        vision = state.health?.supportsVision == true &&
                            state.decision.target == "high_power",
                    )
                }
            }
        }
        // Re-collect whenever the companion's context is replaced by a switch:
        // the old context's flow would otherwise leave the UI showing turns
        // that belong to a different companion.
        viewModelScope.launch {
            eternApp.contextChange.collectLatest {
                eternApp.context.turns.collect { turns ->
                    _ui.update { state ->
                        if (state.busy) state else state.copy(bubbles = contextBubbles(turns))
                    }
                }
            }
        }
    }

    /**
     * Switches the active companion and reloads the whole per-companion state
     * (context, transcript cache, outbox, delete queue) from its directory.
     * Sync is serialised against this, so no flush can straddle the switch.
     *
     * If generation is in flight the switch is refused: swapping the context
     * mid-turn would record the reply into the wrong companion's outbox.
     */
    fun switchCompanion(id: String) {
        if (_ui.value.busy) {
            _ui.update { it.copy(notice = "wait for the current reply before switching companions") }
            return
        }
        val same = id == localContext.activeId
        viewModelScope.launch(Dispatchers.IO) {
            eternApp.switchCompanion(id)
            val switched = !same
            // A fresh context starts with the previous companion's bubbles
            // still on screen; show its cached transcript (usually empty) and
            // let the background sync pull the full window when reachable.
            // Re-selecting the active companion only refreshes its name.
            _ui.update {
                it.copy(
                    bubbles = if (switched) emptyList() else it.bubbles,
                    companionName = companionNameFor(id),
                    personality = prefs.personalityFor(localContext.activeId),
                )
            }
            if (switched) eternApp.syncNow()
        }
    }

    private fun companionNameFor(id: String): String =
        eternApp.companions.list().firstOrNull { it.id == id }?.name ?: ""

    fun publishCompanion(id: String, name: String, personality: String) {
        viewModelScope.launch(Dispatchers.IO) {
            try {
                eternApp.gateway.upsertCompanion(id, name, personality)
                eternApp.companions.markRegistered(setOf(id))
            } catch (e: Exception) {
                // Offline is normal here; the companion also surfaces on the
                // desktop once its first turn syncs, so this is only a notice.
                _ui.update {
                    it.copy(notice = "companion saved on this phone; the desktop will pick it up when it is reachable")
                }
            }
        }
    }

    /**
     * Registers a duplicated companion on the gateway and asks it to copy the
     * source's personality, transcript, and (opt-in) memory — the same
     * duplication the desktop performs server-side, so a phone duplicate
     * carries its history instead of starting blank. The local registry edit
     * already happened in the manager sheet; this half only reaches the
     * gateway. Best-effort: offline duplication stays local.
     */
    fun duplicateCompanion(sourceId: String, newId: String, newName: String, copyMemory: Boolean) {
        if (!prefs.paired) return
        viewModelScope.launch(Dispatchers.IO) {
            try {
                eternApp.gateway.duplicateCompanion(
                    sourceId = sourceId,
                    newId = newId,
                    newName = newName,
                    copyMemory = copyMemory,
                    copyChat = true,
                )
                eternApp.companions.markRegistered(setOf(newId))
                _ui.update {
                    it.copy(notice = listOfNotNull(
                        "Companion duplicated on the desktop",
                        if (copyMemory) null else " (memory not copied)",
                    ).joinToString("") + ".")
                }
            } catch (e: Exception) {
                _ui.update {
                    it.copy(notice = "companion saved on this phone; the desktop will pick it up when it is reachable")
                }
            }
        }
    }

    /**
     * Removes a companion from the gateway and, if it was active, rebuilds
     * the context on the default. The local registry removal is the caller's
     * (the manager sheet does it synchronously so its list repaints at once);
     * this half only reaches the network and the live context. Best-effort
     * against the gateway — an unreachable desktop must not block anything.
     */
    fun deleteCompanion(id: String) {
        val wasActive = localContext.activeId == id
        if (!prefs.paired) return
        viewModelScope.launch(Dispatchers.IO) {
            try {
                eternApp.gateway.deleteCompanion(id)
            } catch (e: Exception) {
                // Offline: the desktop reconciles its own rows when it reloads.
            }
            if (wasActive) {
                eternApp.switchCompanion(CompanionRegistry.DEFAULT_ID)
                _ui.update {
                    it.copy(
                        companionName = companionNameFor(localContext.activeId),
                        personality = prefs.personalityFor(localContext.activeId),
                    )
                }
            }
        }
    }

    /**
     * Pulls the gateway's companion list and reconciles the local registry:
     * remotely deleted companions go away with their local data, desktop-created
     * companions appear here. Silent no-op while unpaired or offline.
     */
    fun syncCompanionsFromGateway() {
        if (!prefs.paired) return
        viewModelScope.launch(Dispatchers.IO) {
            try {
                val arr = org.json.JSONArray(eternApp.gateway.listCompanions())
                val remote = (0 until arr.length()).map { i ->
                    val o = arr.getJSONObject(i)
                    CompanionRegistry.CompanionInfo(
                        o.optString("id", "default"),
                        o.optString("name", "Default"),
                        o.optString("personality", ""),
                        registered = true,
                    )
                }
                val removed = eternApp.companions.applyGatewayList(prefs, remote)
                if (removed.isNotEmpty()) {
                    // A remotely deleted companion must not stay pointed at by
                    // prefs once its directory is gone.
                    if (removed.contains(prefs.activeCompanionId)) {
                        prefs.activeCompanionId = CompanionRegistry.DEFAULT_ID
                    }
                    if (removed.contains(localContext.activeId)) {
                        eternApp.switchCompanion(CompanionRegistry.DEFAULT_ID)
                        _ui.update {
                            it.copy(
                                companionName = companionNameFor(localContext.activeId),
                                notice = "A companion was deleted on the desktop.",
                            )
                        }
                    }
                }
            } catch (e: Exception) {
                // Offline or unpaired; the local registry stays as-is.
            }
        }
    }

    /**
     * Pulls the shared high-power settings (context cap, thinking, effort)
     * from the gateway and applies them to the local prefs, so a change on
     * the desktop lands here. Silent no-op while unpaired or offline; the
     * local prefs keep the last known values either way.
     */
    fun refreshSharedSettings() {
        if (!prefs.paired) return
        viewModelScope.launch(Dispatchers.IO) {
            try {
                val obj = org.json.JSONObject(eternApp.gateway.getSharedSettings())
                prefs.highPowerContextCap = obj.optInt("context_cap", 0)
                prefs.remoteThinking = obj.optString("thinking", "")
                prefs.remoteReasoningEffort = obj.optString("effort", "")
                _ui.update {
                    it.copy(
                        highPowerCtxCap = prefs.highPowerContextCap,
                        remoteThinking = prefs.remoteThinking,
                        remoteReasoningEffort = prefs.remoteReasoningEffort,
                    )
                }
            } catch (e: Exception) {
                // Offline; the local copy stays in effect.
            }
        }
    }

    /**
     * Pushes the local copies of the shared settings to the gateway, used
     * whenever a control here changes them. Best-effort: an unreachable
     * desktop keeps the local value and a later desktop push pulls it back.
     */
    fun pushSharedSettings() {
        if (!prefs.paired) return
        viewModelScope.launch(Dispatchers.IO) {
            runCatching {
                eternApp.gateway.putSharedSettings(
                    prefs.highPowerContextCap,
                    prefs.remoteThinking,
                    prefs.remoteReasoningEffort,
                )
            }
        }
    }

    data class Bubble(
        val id: String,
        val role: String,
        val text: String,
        val streaming: Boolean = false,
        val failed: Boolean = false,
        /** Tool calls behind a [TOOL_GROUP] bubble, in the order they ran. */
        val steps: List<ToolStep> = emptyList(),
        /** The model's reasoning, shown dimmed above the reply. Never stored. */
        val thinking: String = "",
    )

    /**
     * One picture waiting in the composer.
     *
     * It is uploaded the moment it is picked, so [path] is known before the user
     * hits send and a picture the desktop refuses never becomes a message that
     * silently loses its attachment.
     */
    data class Attachment(
        val id: String,
        val name: String,
        val preview: android.graphics.Bitmap?,
        val path: String? = null,
        val uploading: Boolean = true,
    )

    /**
     * One tool call as the collapsed group shows it: a human label, and enough
     * of the payload to be worth expanding for.
     */
    data class ToolStep(
        val name: String,
        val label: String,
        val detail: String,
        val failed: Boolean,
        val imagePath: String? = null,
    )

    /** One GGUF the user has copied into the app's model directory. */
    data class ModelOption(val path: String, val name: String, val sizeMb: Long)

    /** Progress of an in-flight import; null while nothing is copying. */
    data class ImportProgress(val name: String, val copiedMb: Long, val totalMb: Long)

    data class UiState(
        val paired: Boolean = false,
        val target: String = "edge",
        val reason: String = "not paired",
        val engineState: String = "offline",
        val model: String = "",
        val failures: Long = 0,
        val bubbles: List<Bubble> = emptyList(),
        val busy: Boolean = false,
        val notice: String? = null,
        val pairTarget: PairTarget? = null,
        val showModels: Boolean = false,
        val listening: Boolean = false,
        val speakReplies: Boolean = false,
        val personality: String = "",
        val personalitySyncStatus: String? = null,
        /** Requested edge reply cap; the active context window may lower it. */
        val edgeMaxTokens: Int = 1024,
        /** Hours of inactivity before a proactive check-in may fire; 0 = any time. */
        val outreachIdleHours: Int = Prefs.DEFAULT_OUTREACH_IDLE_HOURS,
        /** Minimum gap between greetings; the actual wait is randomized up to twice it. */
        val outreachMinGapHours: Int = Prefs.DEFAULT_OUTREACH_MIN_GAP_HOURS,
        /** Device-local hour greetings are suppressed from. */
        val outreachQuietStartHour: Int = Prefs.DEFAULT_QUIET_START_HOUR,
        /** Device-local hour greetings resume. */
        val outreachQuietEndHour: Int = Prefs.DEFAULT_QUIET_END_HOUR,
        /** Master switch for proactive check-ins; off by default. */
        val outreachEnabled: Boolean = false,
        /** True while testing: every wake checks in, gates ignored. */
        val outreachTestMode: Boolean = false,
        /** Display name of the currently active companion. */
        val companionName: String = "",
        /** False when the device ships no recogniser; a dead mic button is worse than none. */
        val voiceAvailable: Boolean = true,
        val importing: ImportProgress? = null,
        /** Bumped whenever the model directory changes so the sheet re-reads it. */
        val modelsVersion: Int = 0,
        /** Whether the edge model may write inside its reasoning block. */
        val edgeThinking: Boolean = false,
        /** Desktop-model reasoning switch: "" (engine default), "on" or "off". */
        val remoteThinking: String = "",
        /** Desktop-model `reasoning_effort` label; "" uses the template default. */
        val remoteReasoningEffort: String = "",
        /**
         * Cap on the high-power prompt window, mirroring the desktop app's
         * context-size setting; 0 follows the engine's advertised `n_ctx`.
         */
        val highPowerCtxCap: Int = 0,
        val imageSettings: ImageGenerationSettings = ImageGenerationSettings(),
        val imageSettingsStatus: String? = null,
        /** True when edge prompts go to the embedded llama.cpp server. */
        val engineIsServer: Boolean = true,
        /** Which compute backend the edge server should use. */
        val edgeBackend: EdgeBackend = EdgeBackend.Cpu,
        /** Opens the embedded server's log viewer. */
        val showServerLog: Boolean = false,
        /** Opens the gateway-backed journal browser. */
        val showJournal: Boolean = false,
        /** Journal entries newest-first, or null while the first load runs. */
        val journalFiles: List<JournalFile>? = null,
        val journalLoading: Boolean = false,
        /** Name of the entry currently open in the reader, if any. */
        val journalOpen: String? = null,
        /** Journal category filter: "" (all), "daily", or "sync". */
        val journalKindFilter: String = "",
        val journalContent: String? = null,
        val memoryLoading: Boolean = false,
        val memorySaving: Boolean = false,
        /** Approximate token count of the memory file, per the gateway. */
        val memoryTokens: Int = 0,
        /** Pictures waiting in the composer, oldest first. */
        val attachments: List<Attachment> = emptyList(),
        /** The desktop model can see pictures, so attaching one is offered. */
        val vision: Boolean = false,
        /**
         * Decoded pictures by `images/…` path. A key mapped to null means the
         * bytes could not be had — offline, or deleted — and the bubble shows the
         * reference as text instead.
         */
        val images: Map<String, android.graphics.Bitmap?> = emptyMap(),
    ) {
        val online: Boolean get() = target == "high_power"
    }

    fun consumeNotice() = _ui.update { it.copy(notice = null) }

    // -------------------------------------------------------------------- images

    /**
     * Queues a picked picture and uploads it right away.
     *
     * Uploading on pick rather than on send means a picture the desktop refuses
     * (too big, not an image) is reported while the user is still composing, and
     * a picture they attached offline never pretends to be there.
     */
    fun attach(uri: Uri) {
        val state = _ui.value
        if (state.busy || !state.online) return
        if (state.attachments.size >= MAX_ATTACHMENTS) {
            _ui.update { it.copy(notice = "Only $MAX_ATTACHMENTS pictures per message.") }
            return
        }
        val id = "att-" + System.nanoTime()
        val name = attachmentName(uri)
        _ui.update {
            it.copy(attachments = it.attachments + Attachment(id, name, preview = null))
        }
        viewModelScope.launch(Dispatchers.IO) {
            val bytes = runCatching {
                eternApp.contentResolver.openInputStream(uri)?.use { it.readBytes() }
            }.getOrNull()
            if (bytes == null || bytes.size > ImageRefs.MAX_INLINE_IMAGE_BYTES) {
                dropAttachment(id)
                _ui.update {
                    it.copy(notice = "That picture could not be read or is larger than 8 MB.")
                }
                return@launch
            }
            val encoded = android.util.Base64.encodeToString(bytes, android.util.Base64.NO_WRAP)
            val device = prefs.device
            if (device == null) {
                dropAttachment(id)
                _ui.update { it.copy(notice = "Not paired: cannot store a picture.") }
                return@launch
            }
            try {
                val reply = org.json.JSONObject(eternApp.gateway.uploadImage(device, encoded, name))
                val path = reply.optString("path").takeIf { it.isNotEmpty() }
                    ?: error("gateway returned no path")
                _ui.update {
                    it.copy(
                        attachments = it.attachments.map { a ->
                            if (a.id == id) {
                                a.copy(path = path, uploading = false, preview = decodePreview(bytes))
                            } else {
                                a
                            }
                        },
                        images = it.images + (path to decodeBitmap(bytes)),
                    )
                }
                cacheImage(path, bytes)
            } catch (e: Exception) {
                dropAttachment(id)
                _ui.update { it.copy(notice = "Upload failed: ${e.message}") }
            }
        }
    }

    fun removeAttachment(id: String) = dropAttachment(id)

    private fun dropAttachment(id: String) {
        _ui.update { it.copy(attachments = it.attachments.filterNot { a -> a.id == id }) }
    }

    /**
     * Decodes the pictures a message references, for display.
     *
     * Already-known paths are skipped, including the ones known to be missing: a
     * transcript scrolled past dozens of times must not re-request a deleted file
     * every pass.
     */
    fun loadImages(paths: List<String>) {
        val wanted = paths
            .filter(ImageRefs::isReference)
            .distinct()
            // Paths already being decoded are skipped too: a re-run while a
            // decode is in flight would cancel it and the image would blink.
            .filterNot { it in imageLoads || _ui.value.images.containsKey(it) }
        if (wanted.isEmpty()) return
        imageLoads += wanted
        viewModelScope.launch(Dispatchers.IO) {
            try {
                for (path in wanted) {
                    loadOneImage(path)
                }
            } finally {
                imageLoads -= wanted
            }
        }
    }

    private suspend fun loadOneImage(path: String) {
        val diskBytes = try {
            imageDiskCache.read(path)
        } catch (e: Exception) {
            android.util.Log.w("ChatViewModel", "could not read cached image $path", e)
            null
        }
        var bitmap = diskBytes?.let(::decodeBitmap)
        if (bitmap == null && _ui.value.online) {
            val device = prefs.device
            val url = device?.let { eternApp.gateway.fetchImage(it, path) }
            val bytes = url?.let(::dataUrlBytes)
            if (bytes != null) {
                cacheImage(path, bytes)
                bitmap = decodeBitmap(bytes)
            } else {
                rememberImage(path, null)
            }
        }
        if (bitmap != null) rememberImage(path, bitmap)
    }

    /**
     * Saves a stored picture to the MediaStore gallery.
     *
     * The bytes come from the same disk cache the transcript reads, falling
     * back to the gateway when the cache missed, so an image only ever saves
     * if the app can still see it somewhere. The uncompressed bytes go in,
     * not the downsampled display bitmap: the gallery copy should be the
     * original quality.
     */
    fun saveImageToGallery(path: String) {
        if (!ImageRefs.isReference(path)) return
        viewModelScope.launch(Dispatchers.IO) {
            var bytes = runCatching { imageDiskCache.read(path) }.getOrNull()
            if (bytes == null && _ui.value.online) {
                val device = prefs.device
                val url = device?.let { eternApp.gateway.fetchImage(it, path) }
                bytes = url?.let(::dataUrlBytes)
            }
            if (bytes == null) {
                _ui.update { it.copy(notice = "Could not load $path to save it.") }
                return@launch
            }
            val name = path.substringAfterLast('/')
            val saved = runCatching {
                val values = android.content.ContentValues().apply {
                    put(android.provider.MediaStore.Images.Media.DISPLAY_NAME, name)
                    put(
                        android.provider.MediaStore.Images.Media.MIME_TYPE,
                        if (name.endsWith(".png")) "image/png" else "image/jpeg",
                    )
                    put(android.provider.MediaStore.Images.Media.RELATIVE_PATH, "Pictures/eternAI")
                    put(android.provider.MediaStore.Images.Media.IS_PENDING, 1)
                }
                val resolver = eternApp.contentResolver
                val uri = resolver.insert(
                    android.provider.MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
                    values,
                ) ?: error("the gallery refused the insert")
                resolver.openOutputStream(uri)?.use { it.write(bytes) } ?: error("no output stream")
                values.clear()
                values.put(android.provider.MediaStore.Images.Media.IS_PENDING, 0)
                resolver.update(uri, values, null, null)
                uri
            }
            saved.fold(
                onSuccess = { uri ->
                    _ui.update {
                        it.copy(notice = "Saved to Pictures/eternAI: " + uri.lastPathSegment)
                    }
                },
                onFailure = { e ->
                    _ui.update { it.copy(notice = "Could not save the picture: ${e.message}") }
                },
            )
        }
    }

    private fun cacheImage(path: String, bytes: ByteArray) {
        try {
            if (!imageDiskCache.write(path, bytes)) {
                android.util.Log.w("ChatViewModel", "image was not eligible for disk cache: $path")
            }
        } catch (e: Exception) {
            android.util.Log.w("ChatViewModel", "could not persist cached image $path", e)
        }
    }

    private fun rememberImage(path: String, bitmap: android.graphics.Bitmap?) {
        _ui.update { state ->
            // Bounded: a long transcript of pictures must not accumulate
            // bitmaps until the process is killed. Oldest entries go first.
            val kept = state.images.toMutableMap()
            if (kept.size >= IMAGE_CACHE_MAX) {
                val drop = kept.keys.take(kept.size - IMAGE_CACHE_MAX + 1).toList()
                drop.forEach(kept::remove)
            }
            state.copy(images = kept + (path to bitmap))
        }
    }

    private fun attachmentName(uri: Uri): String {
        val cursor = runCatching {
            eternApp.contentResolver.query(uri, null, null, null, null)
        }.getOrNull() ?: return uri.lastPathSegment ?: "photo.jpg"
        cursor.use {
            val index = it.getColumnIndex(android.provider.OpenableColumns.DISPLAY_NAME)
            if (index >= 0 && it.moveToFirst()) return it.getString(index)
        }
        return uri.lastPathSegment ?: "photo.jpg"
    }

    private fun dataUrlBytes(url: String): ByteArray? {
        val comma = url.indexOf(',')
        if (comma < 0) return null
        return runCatching {
            android.util.Base64.decode(url.substring(comma + 1), android.util.Base64.NO_WRAP)
        }.getOrNull() ?: return null
    }

    /**
     * Decodes a picture no longer than [maxEdge] on its longest side.
     *
     * A phone photo is easily 4000x3000, which is 48 MB decoded — several of those
     * in a transcript is enough to end the process. `inJustDecodeBounds` costs one
     * header pass, so the sample factor is chosen before any pixels are allocated.
     */
    private fun decodeBitmap(bytes: ByteArray, maxEdge: Int = DISPLAY_PX): android.graphics.Bitmap? =
        runCatching {
            val bounds = android.graphics.BitmapFactory.Options().apply { inJustDecodeBounds = true }
            android.graphics.BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return@runCatching null
            val options = android.graphics.BitmapFactory.Options().apply {
                inSampleSize = sampleSize(bounds.outWidth, bounds.outHeight, maxEdge)
            }
            android.graphics.BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options)
        }.getOrNull()

    /** Previews are smaller again; they sit in a 56dp strip. */
    private fun decodePreview(bytes: ByteArray): android.graphics.Bitmap? =
        decodeBitmap(bytes, PREVIEW_PX)

    // ------------------------------------------------------------------- voice

    /**
     * Starts or stops dictation. The transcript lands in the caller's prompt
     * field through [onTranscript] rather than being sent directly, so a mishearing
     * can be corrected before it costs a generation.
     */
    fun toggleMic(onTranscript: (String) -> Unit) {
        if (_ui.value.listening) {
            voiceInput.stop()
            return
        }
        if (_ui.value.busy || !_ui.value.voiceAvailable) return
        voiceOutput.stop()
        _ui.update { it.copy(listening = true, notice = null) }
        voiceScope.launch {
            voiceInput.start(
                onPartial = { },
                onResult = { text ->
                    _ui.update { it.copy(listening = false) }
                    onTranscript(text)
                },
                onError = { message ->
                    _ui.update { it.copy(listening = false, notice = message) }
                },
            )
        }
    }

    /** Cancels dictation without using a partial transcript (sheet dismissed, screen left). */
    fun cancelListening() {
        voiceInput.cancel()
        _ui.update { it.copy(listening = false) }
    }

    /** Turns spoken replies on or off, stopping any reply already in progress. */
    fun toggleSpeakReplies() {
        val enabled = !_ui.value.speakReplies
        prefs.speakReplies = enabled
        _ui.update { it.copy(speakReplies = enabled) }
        if (!enabled) voiceOutput.stop()
    }

    fun showModelPicker() {
        _ui.update { it.copy(showModels = true, notice = null) }
        // The settings sheet shows the shared knobs; pick up any desktop-side
        // change while it is open.
        refreshSharedSettings()
    }

    fun hideModelPicker() = _ui.update { it.copy(showModels = false) }

    fun refreshPersonality() {
        val activeId = localContext.activeId
        _ui.update { it.copy(personality = prefs.personalityFor(activeId)) }
        if (!prefs.paired) return
        viewModelScope.launch(Dispatchers.IO) {
            val report = eternApp.sync.syncPersonality()
            _ui.update {
                it.copy(
                    personality = prefs.personalityFor(activeId),
                    personalitySyncStatus = report.error?.let { error ->
                        "Saved locally; sync failed: $error"
                    } ?: "Personality synced.",
                )
            }
        }
    }

    fun refreshImageSettings() {
        val device = prefs.device ?: return
        viewModelScope.launch(Dispatchers.IO) {
            runCatching {
                ImageGenerationSettings.fromJson(
                    org.json.JSONObject(eternApp.gateway.getImageSettings(device)),
                )
            }.onSuccess { settings ->
                _ui.update {
                    it.copy(imageSettings = settings, imageSettingsStatus = "Settings loaded from gateway.")
                }
            }.onFailure { error ->
                _ui.update {
                    it.copy(imageSettingsStatus = "Could not load image settings: ${error.message}")
                }
            }
        }
    }

    fun saveImageSettings(settings: ImageGenerationSettings) {
        val device = prefs.device
        if (device == null) {
            _ui.update { it.copy(imageSettingsStatus = "Pair with the desktop gateway to save these settings.") }
            return
        }
        val clean = settings.copy(
            steps = settings.steps.coerceIn(1, 150),
            cfgScale = settings.cfgScale.coerceIn(0f, 30f),
            appendedText = settings.appendedText.take(2000),
        )
        _ui.update { it.copy(imageSettings = clean, imageSettingsStatus = "Saving…") }
        viewModelScope.launch(Dispatchers.IO) {
            runCatching {
                ImageGenerationSettings.fromJson(
                    org.json.JSONObject(eternApp.gateway.putImageSettings(device, clean.toJson().toString())),
                )
            }.onSuccess { saved ->
                _ui.update {
                    it.copy(imageSettings = saved, imageSettingsStatus = "Image settings saved to gateway.")
                }
            }.onFailure { error ->
                _ui.update {
                    it.copy(imageSettingsStatus = "Could not save image settings: ${error.message}")
                }
            }
        }
    }

    fun savePersonality(rawValue: String) {
        val value = rawValue.trim()
        if (value.codePointCount(0, value.length) > PersonalityPrompt.MAX_CHARS) {
            _ui.update {
                it.copy(personalitySyncStatus = "Personality must be ${PersonalityPrompt.MAX_CHARS} characters or fewer.")
            }
            return
        }
        val activeId = localContext.activeId
        val updatedAt = maxOf(
            System.currentTimeMillis(),
            prefs.personalityUpdatedAtFor(activeId) + 1,
        )
        try {
            prefs.savePersonalityFor(activeId, value, updatedAt)
        } catch (e: IllegalArgumentException) {
            _ui.update { it.copy(personalitySyncStatus = e.message ?: "personality could not be saved") }
            return
        }
        _ui.update {
            it.copy(
                personality = value,
                personalitySyncStatus = if (prefs.paired) "Saved locally; syncing…" else "Saved locally; sync when paired.",
            )
        }
        if (!prefs.paired) return
        viewModelScope.launch(Dispatchers.IO) {
            val report = eternApp.sync.syncPersonality()
            _ui.update {
                it.copy(
                    personality = prefs.personalityFor(activeId),
                    personalitySyncStatus = report.error?.let { error ->
                        "Saved locally; sync failed: $error"
                    } ?: "Personality saved and synced.",
                )
            }
        }
    }

    fun beginPairing() = _ui.update { it.copy(pairTarget = null, notice = null) }

    fun cancelPairing() = _ui.update { it.copy(pairTarget = null) }

    fun onQrScanned(text: String) {
        when (val result = pairing.parse(text)) {
            is PairingClient.Result.Ready -> _ui.update { it.copy(pairTarget = result.target, notice = null) }
            is PairingClient.Result.Failure -> _ui.update { it.copy(notice = result.message) }
            is PairingClient.Result.Success -> Unit
        }
    }

    fun confirmPairing(deviceName: String) {
        val target = _ui.value.pairTarget ?: return
        viewModelScope.launch(Dispatchers.IO) {
            _ui.update { it.copy(busy = true, notice = null) }
            when (val result = pairing.redeem(target, deviceName)) {
                is PairingClient.Result.Success -> _ui.update {
                    it.copy(
                        busy = false,
                        paired = true,
                        pairTarget = null,
                        notice = "paired as " + result.name + " with " + result.host,
                    )
                }

                is PairingClient.Result.Failure -> _ui.update {
                    it.copy(busy = false, pairTarget = null, notice = result.message)
                }

                is PairingClient.Result.Ready -> Unit
            }
        }
    }

    /**
     * Sends a prompt, optionally with pictures already uploaded by [attach].
     *
     * Attachments become `[[images/…]]` lines on their own after the text, which
     * is the shape the desktop composes too; the reference is what is stored, and
     * only a vision request expands it into a picture.
     */
    fun send(prompt: String, attachments: List<Attachment> = emptyList()) {
        val ready = attachments.mapNotNull { it.path }
        var text = prompt.trim()
        if (ready.isNotEmpty()) {
            text = (listOf(text) + ready.map { "[[$it]]" }).filter { it.isNotEmpty() }.joinToString("\n")
        }
        if (text.isEmpty() || _ui.value.busy) return

        val turnId = mintTurnId()
        stopping = false
        activeEngine = null
        _ui.update {
            // The tool group is seeded up front, directly under the reply it belongs
            // to: adding it mid-turn would change the bubble count and make the list
            // jump while the user is reading the answer stream by.
            it.copy(
                busy = true,
                attachments = emptyList(),
                bubbles = it.bubbles +
                    Bubble(turnId, "user", text) +
                    Bubble(turnId, "assistant", "", streaming = true) +
                    Bubble(toolGroupId(turnId), ROLE_TOOLS, ""),
            )
        }

        viewModelScope.launch(Dispatchers.IO) {
            eternApp.beginTurn()
            try {
                val probe = eternApp.probe.state.value
                val decision = route(
                    probe.consecutiveFailures < HealthProbe.FAILURES_BEFORE_OFFLINE,
                    probe.health?.engineServing ?: false,
                )
                // The embedded llama.cpp server is the default edge engine; the legacy
                // JNI engine stays reachable from the model sheet for A/B comparison.
                val edge = if (prefs.edgeUseServer) serverEngine else llamaEngine
                val engine = if (decision.target == "high_power") gatewayEngine else edge
                // Tools run wherever the model is: an online phone asks the desktop's
                // runtime, an offline one uses its own jail.
                val runner = if (engine === gatewayEngine) gatewayRunner else edgeRunner
                runner.turnId = turnId

                if (engine === gatewayEngine) {
                    val profile = eternApp.sync.syncPersonality()
                    _ui.update {
                        it.copy(
                            personality = prefs.personalityFor(localContext.activeId),
                            personalitySyncStatus = profile.error?.let { error ->
                                "Saved locally; sync failed: $error"
                            } ?: "Personality synced.",
                        )
                    }
                }

                val activePersonality = prefs.personalityFor(localContext.activeId)
                val personalityOverhead = PersonalityPrompt.estimatedTokens(activePersonality)
                val promptMessages: List<MessageDto> = if (engine === gatewayEngine) {
                    // The desktop model has the whole context window, so it gets the
                    // whole transcript the phone holds — not the 8k slice kept for the
                    // edge model. Prompting it with the edge window is what made the
                    // 200k model forget the conversation almost immediately. The edge
                    // window itself is left untouched: a failover mid-conversation
                    // still has to land on a budget the phone can actually serve.
                    disposeWindow(
                        localContext.turnsForEdgeWindow(),
                        cappedHighPowerContext(probe.health?.nCtx ?: 0, prefs.highPowerContextCap),
                        HIGH_POWER_RESPONSE_RESERVE,
                        OutboxSync.DEFAULT_EDGE_OVERHEAD + personalityOverhead,
                        null,
                    ).turns.flatMap { it.messages }
                } else {
                    val edgeWindow = disposeWindow(
                        localContext.turnsForEdgeWindow(),
                        OutboxSync.DEFAULT_EDGE_CTX,
                        OutboxSync.DEFAULT_RESPONSE_RESERVE,
                        OutboxSync.DEFAULT_EDGE_OVERHEAD + personalityOverhead,
                        null,
                    )
                    localContext.setWindow(edgeWindow.turns)
                    localContext.messages()
                }

                val messages = buildList {
                    PersonalityPrompt.message(activePersonality)?.let(::add)
                    addAll(promptMessages)
                    add(MessageDto("user", text, null, null, null, null))
                }
                // StateFlow.update is atomic, so the stream callback can stay on the IO thread.
                val outcome = ToolLoop(engine, runner, turnId).run(
                    messages,
                    onTool = { result -> appendToolStep(turnId, result) },
                    onChunk = { delta -> appendDelta(turnId, delta) },
                    onThinking = { delta -> appendThinking(turnId, delta) },
                    onGenerate = { activeEngine = it },
                    stopRequested = { stopping },
                )
                activeEngine = null

                finalize(turnId, text, outcome)
            } catch (e: Exception) {
                _ui.update { it.copy(notice = describeError("chat failed", e)) }
            } finally {
                activeEngine = null
                eternApp.endTurn()
                val turns = localContext.turns.value
                val bubbles = contextBubbles(turns)
                val visible = if (turns.any { it.turnId == turnId }) {
                    bubbles
                } else {
                    val pending = _ui.value.bubbles
                        .filter { it.id == turnId || it.role == ROLE_TOOLS && it.id.startsWith(turnId) }
                        .map { if (it.role == "assistant") it.copy(streaming = false) else it }
                        .filterNot { it.role == ROLE_TOOLS && it.steps.isEmpty() }
                    bubbles + pending
                }
                _ui.update {
                    it.copy(busy = false, bubbles = visible)
                }
            }
        }
    }

    /**
     * Halts the turn in flight.
     *
     * Two things have to happen. The engine is interrupted first, because the
     * turn is actually parked inside a native decode or a socket read that
     * coroutine cancellation alone would not notice until it returned. Then the
     * job is left to unwind normally so the partial reply is still recorded to
     * the context, the outbox and eventually the journal — a stopped turn is
     * history the user really had, not a turn that never happened.
     */
    fun stop() {
        if (!_ui.value.busy) return
        stopping = true
        activeEngine?.cancel()
        _ui.update { it.copy(notice = "stopping...") }
    }

    /**
     * Wipes the conversation: the phone's context, its outbox, and (when the
     * desktop is reachable) this device's turns in the desktop store.
     *
     * Order matters. Anything still unsynced is pushed first so genuine history
     * reaches the journal before it is deleted, then the desktop copy goes, then
     * the local state. Clearing the phone alone would be undone by the next
     * window pull, which is built from the desktop's database.
     *
     * The embedded server is restarted afterwards: it holds its own conversation
     * state only through the messages we send, but the KV cache is rebuilt per
     * request, so a drop is enough to keep stale tokens out of the next prompt.
     */
    fun clearContext() {
        if (_ui.value.busy) return
        viewModelScope.launch(Dispatchers.IO) {
            _ui.update { it.copy(notice = "clearing context...") }
            val paired = prefs.paired
            val remote = eternApp.clearConversation()
            // The window watermark has to go with the window, or the next pull
            // would look "already up to date" and reinstall the turns we just
            // deleted.
            prefs.lastSeenWindowSeq = 0
            _ui.update {
                it.copy(
                    bubbles = emptyList(),
                    notice = when {
                        remote.isSuccess -> "context cleared (" + remote.getOrDefault(0) + " desktop turn(s) removed)"
                        paired -> "context cleared locally; desktop still holds its copy (" +
                            (remote.exceptionOrNull()?.message ?: "unreachable") + ")"
                        else -> "context cleared locally; not paired, so nothing was removed from the desktop"
                    },
                )
            }
        }
    }

    /**
     * Deletes the exchange a bubble belongs to.
     *
     * Bubbles are per message (`"turnId:index"`) but the store, the outbox and the
     * sync protocol are all per turn, so the whole exchange goes: prompt, reply and
     * any tool steps together. Removing one message row would leave tool calls
     * answered by nothing, which the chat template rejects.
     *
     * Refused mid-generation: the in-flight turn is rendered from transient bubbles
     * and would be overwritten by [finalize] a moment later.
     */
    fun deleteBubble(bubbleId: String) {
        if (_ui.value.busy) {
            _ui.update { it.copy(notice = "stop the current reply before deleting a message") }
            return
        }
        val turnId = bubbleId.substringBefore(':')
        if (turnId.isEmpty()) {
            _ui.update { it.copy(notice = "that message has no id, so it cannot be deleted") }
            return
        }
        viewModelScope.launch(Dispatchers.IO) {
            when (val outcome = eternApp.deleteTurn(turnId)) {
                is OutboxSync.DeleteOutcome.Removed -> _ui.update {
                    it.copy(
                        notice = if (outcome.deleted > 0) {
                            "deleted the message and its reply"
                        } else {
                            "deleted; the desktop no longer had it either"
                        },
                    )
                }

                is OutboxSync.DeleteOutcome.Queued -> _ui.update {
                    it.copy(
                        notice = if (outcome.removedLocally) {
                            "deleted here; the desktop will be told when you reconnect"
                        } else {
                            "not deleted: " + outcome.reason
                        },
                    )
                }

                is OutboxSync.DeleteOutcome.Failed -> _ui.update {
                    it.copy(notice = "delete failed: " + outcome.message)
                }
            }
        }
    }

    /** Manual "sync now" for the settings sheet. */
    fun syncNow() {
        viewModelScope.launch(Dispatchers.IO) {
            _ui.update { it.copy(notice = "syncing...") }
            val outcome = eternApp.syncNow()
            _ui.update {
                it.copy(
                    notice = describe(outcome),
                    personality = prefs.personalityFor(localContext.activeId),
                    personalitySyncStatus = outcome.personality?.error?.let { error ->
                        "Saved locally; sync failed: $error"
                    } ?: if (outcome.personality != null) "Personality synced." else it.personalitySyncStatus,
                )
            }
        }
    }

    /** Where the user is expected to place GGUFs; shown in the picker. */
    val modelsDirectory: String get() = llamaEngine.modelsDirectory

    /**
     * GGUFs sitting in the app's model directory.
     *
     * Files are copied in over adb or a file manager rather than downloaded: a
     * multi-gigabyte model over a phone browser has no resume, and the desktop
     * already holds the file.
     */
    fun availableModels(): List<ModelOption> =
        llamaEngine.installedModels().map {
            ModelOption(it.absolutePath, it.name, it.length() / (1024 * 1024))
        }

    val selectedModelPath: String? get() = prefs.edgeModelPath

    /** Switches the edge model, dropping the resident one so the new file loads. */
    fun selectModel(path: String) {
        prefs.edgeModelPath = path
        viewModelScope.launch(Dispatchers.IO) {
            llamaEngine.unload()
            serverEngine.unload()
            _ui.update { it.copy(notice = "edge model set to " + File(path).name) }
        }
    }

    /**
     * Allows or suppresses the edge model's chain-of-thought.
     *
     * The flag is handed to the native engine at load time, so changing it drops
     * the resident model; the next prompt pays one reload to honour it.
     */
    fun toggleEdgeThinking() {
        val enabled = !_ui.value.edgeThinking
        prefs.edgeThinking = enabled
        _ui.update { it.copy(edgeThinking = enabled) }
        viewModelScope.launch(Dispatchers.IO) {
            llamaEngine.unload()
            serverEngine.unload()
        }
    }

    /**
     * Chooses the desktop model's reasoning mode: "" (engine default), "on" or
     * "off".
     *
     * No reload is involved - this is a per-request template variable, so it takes
     * effect on the next prompt even mid-conversation.
     */
    fun setRemoteThinking(mode: String) {
        val v = if (mode in RemoteThinking.MODES) mode else RemoteThinking.DEFAULT_MODE
        prefs.remoteThinking = v
        _ui.update { it.copy(remoteThinking = v) }
        pushSharedSettings()
    }

    /** Chooses the desktop model's `reasoning_effort`; "" keeps the template default. */
    fun setRemoteReasoningEffort(effort: String) {
        val v = if (effort in RemoteThinking.EFFORTS) effort else RemoteThinking.DEFAULT_EFFORT
        prefs.remoteReasoningEffort = v
        _ui.update { it.copy(remoteReasoningEffort = v) }
        pushSharedSettings()
    }

    /** Caps the high-power prompt window; 0 follows the engine's `n_ctx`. */
    fun setHighPowerCtxCap(tokens: Int) {
        prefs.highPowerContextCap = tokens
        _ui.update { it.copy(highPowerCtxCap = prefs.highPowerContextCap) }
        pushSharedSettings()
    }

    /**
     * Backends the installed APK actually carries a library for, so the picker
     * never offers a GPU that was not built in.
     */
    val availableBackends: List<EdgeBackend>
        get() = serverEngine.availableBackends

    /**
     * Chooses the compute backend for the edge server.
     *
     * The device list is fixed at server start, so changing it restarts the
     * server on the next prompt. Selecting a backend also clears that backend's
     * remembered start failure, so an explicit retry is always honoured.
     */
    fun setEdgeBackend(backend: EdgeBackend) {
        if (backend == _ui.value.edgeBackend) return
        prefs.edgeBackend = backend
        if (backend.isGpu) prefs.edgeGpuFailedBackend = null
        _ui.update { it.copy(edgeBackend = backend) }
        viewModelScope.launch(Dispatchers.IO) {
            llamaEngine.unload()
            serverEngine.unload()
        }
    }

    /** Saves the edge reply cap; the server applies it per request. */
    fun setEdgeMaxTokens(tokens: Int) {
        val value = tokens.coerceIn(
            dev.eternai.app.data.MIN_EDGE_MAX_TOKENS,
            dev.eternai.app.data.MAX_EDGE_MAX_TOKENS,
        )
        prefs.edgeMaxTokens = value
        _ui.update { it.copy(edgeMaxTokens = value) }
        if (!prefs.edgeUseServer) {
            viewModelScope.launch(Dispatchers.IO) { llamaEngine.unload() }
        }
    }

    /** Hours of inactivity a greeting needs; 0 removes the idle gate. */
    fun setOutreachIdleHours(hours: Int) {
        val value = hours.coerceIn(0, Prefs.MAX_OUTREACH_IDLE_HOURS)
        prefs.outreachIdleHours = value
        _ui.update { it.copy(outreachIdleHours = value) }
    }

    /** Re-arms the greeting timer so a new cadence takes effect immediately. */
    fun setOutreachMinGapHours(hours: Int) {
        val value = hours.coerceIn(1, Prefs.MAX_OUTREACH_GAP_HOURS)
        prefs.outreachMinGapHours = value
        prefs.outreachDeadlineMs = OutreachWorker.rollDeadline(System.currentTimeMillis(), value)
        _ui.update { it.copy(outreachMinGapHours = value) }
    }

    fun setOutreachQuietStartHour(hour: Int) {
        val value = hour.coerceIn(0, 23)
        prefs.outreachQuietStartHour = value
        _ui.update { it.copy(outreachQuietStartHour = value) }
    }

    /** Enable/disable proactive outreach. */
    fun setOutreachEnabled(enabled: Boolean) {
        prefs.outreachEnabled = enabled
        _ui.update { it.copy(outreachEnabled = enabled) }
    }

    /** Refresh the displayed companion name after the manager closes. */
    fun refreshCompanionName() {
        val app = getApplication<EternApplication>()
        val name = app.companions.list().firstOrNull { it.id == prefs.activeCompanionId }?.name ?: ""
        _ui.update { it.copy(companionName = name) }
    }

    /** Test mode: fires a check-in on every wake (~30 min), gates ignored. */
    fun setOutreachTestMode(enabled: Boolean) {
        prefs.outreachTestMode = enabled
        _ui.update { it.copy(outreachTestMode = enabled) }
        if (enabled) {
            // Kick an immediate check-in so the tester sees it without waiting
            // for the next scheduled wake.
            OutreachWorker.runNow(getApplication())
        } else {
            // Re-arm a normal deadline so turning test mode off starts a fresh
            // cadence rather than firing right away.
            prefs.outreachDeadlineMs = OutreachWorker.rollDeadline(
                System.currentTimeMillis(),
                prefs.outreachMinGapHours,
            )
        }
    }

    /** Forces one check-in now, skipping the timer and gate (Settings test button). */
    fun triggerOutreach() {
        OutreachWorker.runNow(getApplication())
        _ui.update { it.copy(notice = "Check-in test queued — the greeting should arrive within a minute if the desktop is reachable.") }
    }

    fun setOutreachQuietEndHour(hour: Int) {
        val value = hour.coerceIn(0, 23)
        prefs.outreachQuietEndHour = value
        _ui.update { it.copy(outreachQuietEndHour = value) }
    }

    /**
     * Flips between the embedded llama.cpp server and the legacy JNI engine.
     *
     * Diagnostic switch: if one engine produces nonsense and the other does not,
     * the fault lies in the engine rather than in the model.
     */
    fun toggleEdgeEngine() {
        val useServer = !prefs.edgeUseServer
        prefs.edgeUseServer = useServer
        _ui.update { it.copy(engineIsServer = useServer) }
        viewModelScope.launch(Dispatchers.IO) {
            llamaEngine.unload()
            serverEngine.unload()
            val name = if (useServer) "llama-server (embedded)" else "legacy JNI engine"
            _ui.update { it.copy(notice = "edge engine set to $name") }
        }
    }

    // ---- journal browsing (gateway-backed) ----------------------------------

    /** One entry in the desktop's Journal folder. */
    data class JournalFile(val name: String, val kind: String, val sizeBytes: Long)

    /** Entry point from the settings menu; refreshes and opens the browser. */
    fun showJournal() {
        _ui.update { it.copy(showJournal = true, notice = null) }
        refreshJournal()
    }

    fun hideJournal() = _ui.update { it.copy(showJournal = false, journalOpen = null) }

    fun refreshJournal() {
        val device = prefs.device ?: return
        _ui.update { it.copy(journalLoading = true) }
        viewModelScope.launch(Dispatchers.IO) {
            runCatching { eternApp.gateway.getJournal(device) }
                .onSuccess { raw ->
                    val list = mutableListOf<JournalFile>()
                    val files = org.json.JSONObject(raw).optJSONArray("files")
                    if (files != null) {
                        for (i in 0 until files.length()) {
                            val f = files.getJSONObject(i)
                            list += JournalFile(
                                name = f.optString("name"),
                                kind = f.optString("kind"),
                                sizeBytes = f.optLong("size_bytes"),
                            )
                        }
                    }
                    _ui.update { it.copy(journalLoading = false, journalFiles = list) }
                }
                .onFailure { e ->
                    _ui.update {
                        it.copy(
                            journalLoading = false,
                            notice = "Could not load the journal: ${e.message}",
                        )
                    }
                }
        }
    }

    /** Opens one journal entry for reading; null content means the read failed. */
    fun openJournalEntry(name: String) {
        val device = prefs.device ?: return
        _ui.update { it.copy(journalOpen = name, journalContent = "…") }
        viewModelScope.launch(Dispatchers.IO) {
            runCatching { eternApp.gateway.getJournalEntry(device, name) }
                .onSuccess {
                    val content = org.json.JSONObject(it).optString("content")
                    _ui.update { state ->
                        if (state.journalOpen == name) state.copy(journalContent = content) else state
                    }
                }
                .onFailure { e ->
                    _ui.update { state ->
                        if (state.journalOpen == name) {
                            state.copy(journalContent = "Could not read: ${e.message}")
                        } else {
                            state
                        }
                    }
                }
        }
    }

    fun deleteJournalEntry(name: String) {
        val device = prefs.device ?: return
        viewModelScope.launch(Dispatchers.IO) {
            runCatching { eternApp.gateway.deleteJournalEntry(device, name) }
                .onSuccess {
                    _ui.update {
                        it.copy(
                            journalFiles = it.journalFiles?.filterNot { f -> f.name == name },
                            journalOpen = if (it.journalOpen == name) null else it.journalOpen,
                            journalContent = if (it.journalOpen == name) null else it.journalContent,
                            notice = "Deleted $name.",
                        )
                    }
                }
                .onFailure { e ->
                    _ui.update { it.copy(notice = "Could not delete $name: ${e.message}") }
                }
        }
    }

    // ---- memory editor (shared MEMORY.md) ------------------------------------

    fun refreshMemory() {
        val device = prefs.device ?: return
        _ui.update { it.copy(memoryLoading = true) }
        viewModelScope.launch(Dispatchers.IO) {
            runCatching { eternApp.gateway.getMemory(device, localContext.activeId) }
                .onSuccess {
                    val obj = org.json.JSONObject(it)
                    memoryDraft = obj.optString("content")
                    _ui.update {
                        it.copy(memoryLoading = false, memoryTokens = obj.optInt("tokens"))
                    }
                }
                .onFailure { e ->
                    _ui.update {
                        state ->
                        state.copy(
                            memoryLoading = false,
                            notice = "Could not load memory: ${e.message}",
                        )
                    }
                }
        }
    }

    fun saveMemory(content: String) {
        val device = prefs.device ?: return
        _ui.update { it.copy(memorySaving = true) }
        viewModelScope.launch(Dispatchers.IO) {
            runCatching { eternApp.gateway.putMemory(device, content, localContext.activeId) }
                .onSuccess {
                    val obj = org.json.JSONObject(it)
                    val saved = obj.optString("content")
                    memoryDraft = saved
                    // The local mirror feeds the next sync back to the
                    // gateway; keeping it at the saved text stops the
                    // append-only merge from resurrecting edited-out lines.
                    eternApp.sync.saveMemory(saved)
                    _ui.update {
                        it.copy(
                            memorySaving = false,
                            memoryTokens = obj.optInt("tokens"),
                            notice = "Memory saved. The previous version is backed up.",
                        )
                    }
                }
                .onFailure { e ->
                    _ui.update {
                        state ->
                        state.copy(
                            memorySaving = false,
                            notice = "Could not save memory: ${e.message}",
                        )
                    }
                }
        }
    }

    /**
     * User's working copy of MEMORY.md, separate from the loaded value so
     * typing never races a slow read. Seeded by [refreshMemory].
     */
    var memoryDraft by mutableStateOf("")
        internal set

    /** Saves the working copy; a no-op when nothing has been loaded yet. */
    fun commitMemory() {
        if (_ui.value.memoryLoading) return
        saveMemory(memoryDraft)
    }

    /** Taps of an entry toggle its inline reader; another entry replaces it. */
    fun toggleJournalEntry(name: String) {
        if (_ui.value.journalOpen == name) {
            _ui.update { it.copy(journalOpen = null, journalContent = null) }
        } else {
            openJournalEntry(name)
        }
    }

    /**
     * The journal category chip currently selected: "" (all), "daily"
     * (the desktop's day summaries), or "sync" (edge-session digests written
     * when the phone was away). Filtering is view state only; nothing on the
     * gateway changes.
     */
    fun setJournalKindFilter(kind: String) {
        _ui.update { it.copy(journalKindFilter = kind, journalOpen = null, journalContent = null) }
    }

    fun showServerLog() = _ui.update { it.copy(showServerLog = true, notice = null) }

    fun hideServerLog() = _ui.update { it.copy(showServerLog = false) }

    /** Path of the embedded server's log file, for the debug viewer. */
    val serverLogPath: String get() = serverEngine.logFile.absolutePath

    /** Tail of the server log for the debug viewer; empty if nothing was written yet. */
    fun readServerLog(): String = serverEngine.readLogTail()

    /**
     * Copies the whole embedded-server log to a user-picked document.
     *
     * The file lives in app-private storage, so without this the only way to see
     * a long log is `adb run-as`.
     */
    fun exportLog(uri: Uri) {
        viewModelScope.launch(Dispatchers.IO) {
            _ui.update { it.copy(notice = "exporting log...") }
            val result = serverEngine.exportLog(uri)
            _ui.update {
                it.copy(
                    notice = result.fold(
                        { bytes -> "log exported (" + bytes / 1024 + " KB)" },
                        { t -> "log export failed: " + (t.message ?: t.javaClass.simpleName) },
                    ),
                )
            }
        }
    }

    /**
     * Copies a user-picked GGUF into the app's private model directory and selects it.
     *
     * A multi-gigabyte copy takes long enough that the user needs to see it moving, and
     * the persistable URI permission is released afterwards so the provider slot does not
     * leak.
     */
    fun importModel(uri: Uri) {
        if (_ui.value.importing != null) return
        val app = getApplication<Application>()
        viewModelScope.launch(Dispatchers.IO) {
            val name = displayName(uri) ?: "model.gguf"
            val size = statSize(uri)
            try {
                val stream = app.contentResolver.openInputStream(uri)
                if (stream == null) {
                    _ui.update { it.copy(notice = "$name could not be opened") }
                    return@launch
                }
                when (val result = llamaEngine.importModel(stream, name, size) { copied ->
                    _ui.update {
                        it.copy(
                            importing = ImportProgress(
                                name = name,
                                copiedMb = copied / BYTES_PER_MB,
                                totalMb = size / BYTES_PER_MB,
                            ),
                        )
                    }
                }) {
                    is ImportResult.Installed -> {
                        _ui.update {
                            it.copy(
                                importing = null,
                                modelsVersion = it.modelsVersion + 1,
                                showModels = true,
                            )
                        }
                        selectModel(result.file.absolutePath)
                    }

                    is ImportResult.Failed -> _ui.update {
                        it.copy(importing = null, notice = result.reason)
                    }
                }
            } catch (e: Throwable) {
                _ui.update { it.copy(importing = null, notice = "import failed: ${e.message}") }
            }
        }
    }

    /** The name the user sees in their file manager, not the content URI's last segment. */
    private fun displayName(uri: Uri): String? {
        val app = getApplication<Application>()
        app.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst() && !c.isNull(0)) return c.getString(0)
        }
        return uri.lastPathSegment?.substringAfterLast('/')
    }

    private fun statSize(uri: Uri): Long {
        val app = getApplication<Application>()
        app.contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { c ->
            if (c.moveToFirst() && !c.isNull(0)) return c.getLong(0)
        }
        return 0L
    }

    private fun appendDelta(turnId: String, delta: String) {
        if (delta.isEmpty()) return
        _ui.update { state ->
            val bubbles = state.bubbles.toMutableList()
            val index = bubbles.indexOfLast { it.id == turnId && it.role == "assistant" }
            if (index >= 0) {
                val assistant = bubbles.removeAt(index)
                bubbles += assistant.copy(text = assistant.text + delta)
            }
            state.copy(bubbles = bubbles)
        }
    }

    private fun appendThinking(turnId: String, delta: String) {
        if (delta.isEmpty()) return
        _ui.update { state ->
            val bubbles = state.bubbles.toMutableList()
            val index = bubbles.indexOfLast { it.id == turnId && it.role == "assistant" }
            if (index >= 0) {
                val assistant = bubbles.removeAt(index)
                bubbles += assistant.copy(thinking = assistant.thinking + delta)
            }
            state.copy(bubbles = bubbles)
        }
    }

    /**
     * Adds one tool result to the turn's single tool bubble.
     *
     * A turn that reaches for ten tools used to paint ten chips down the side of the
     * screen, which on the Fold's cover display pushed the actual reply off it. The
     * steps collect into one bubble the user can open when they want the detail.
     */
    private fun appendToolStep(turnId: String, result: dev.eternai.app.tools.ToolResult) {
        val step = ToolStep(
            name = result.name,
            label = toolLabel(result.name, result.ok),
            detail = toolDetail(result.payload),
            failed = !result.ok,
            imagePath = generatedImagePath(result.name, result.ok, result.payload),
        )
        _ui.update { state ->
            state.copy(bubbles = appendToolStep(state.bubbles, turnId, step))
        }
    }

    internal fun contextBubbles(turns: List<ConversationTurn>): List<Bubble> = projectBubbles(turns)

    /**
     * Records the exchange in the live context and the durable outbox.
     *
     * Even a failed reply is recorded: the question is real history, and the desktop journal
     * should show that the phone was offline rather than silently skipping the exchange.
     * Tool steps are recorded too, so a turn that happened offline arrives on the desktop
     * with the actions the edge model took still attached.
     */
    private suspend fun finalize(turnId: String, prompt: String, outcome: ToolLoop.ToolOutcome) {
        val reply = outcome.reply
        val seq = runCatching { eternApp.outbox.nextSeq() }.getOrDefault(0L)
        val ts = System.currentTimeMillis()
        val body = outcome.text.ifEmpty {
            // A stop pressed before the first token streamed left nothing to
            // keep; say so rather than pretending the model declined to answer.
            if (outcome.cancelled) "(stopped before answering)"
            else reply?.error ?: "(no reply)"
        }

        val turn = runCatching {
            newChatTurn(
                turnId = turnId,
                userText = prompt,
                assistantText = body,
                engine = reply?.engine ?: "edge",
                model = reply?.model.orEmpty(),
                deviceId = prefs.device?.deviceId.orEmpty(),
                seq = seq,
                ts = ts,
                toolMessages = outcome.steps,
                // The final answer's reasoning rides into the store so every
                // later request replays it and the model keeps thinking.
                reasoning = outcome.reasoning.ifBlank { null },
            )
        }.getOrElse { e ->
            _ui.update { it.copy(notice = describeError("could not record turn", e)) }
            return
        }

        val sync: SyncTurnDto = runCatching { syncTurnFromTurn(turn) }
            .getOrElse { e ->
                _ui.update { it.copy(notice = describeError("could not serialise turn", e)) }
                return
            }

        try {
            eternApp.appendTurn(sync)
        } catch (e: Exception) {
            _ui.update { it.copy(notice = describeError("outbox write failed", e)) }
        }

        _ui.update { state ->
            state.copy(
                notice = when {
                    outcome.cancelled -> "stopped after ${outcome.rounds} round(s)"
                    outcome.aborted -> "tool rounds exceeded the limit"
                    reply?.finish == Finish.Error -> reply.error
                    else -> state.notice
                },
                bubbles = state.bubbles.map {
                    if (it.id == turnId && it.role == "assistant") {
                        it.copy(text = it.text.ifEmpty { body }, streaming = false)
                    } else {
                        it
                    }
                },
            )
        }

        // Delivered online: the desktop already has this turn in its store, so hand over
        // anything else still queued behind it. This is the steady path that keeps
        // the offline journal mirror fresh, not just the manual Sync button.
        if (reply?.engine == "high_power" && reply.finish == Finish.Stop) {
            viewModelScope.launch(Dispatchers.IO) { eternApp.syncNow() }
        }

        // Journal browsing serves the same sandbox the edge model reads, so
        // refresh the local mirror on open when the desktop is unreachable.
        if (eternApp.prefs.device != null) {
            viewModelScope.launch(Dispatchers.IO) { eternApp.syncNow() }
        }

        if (prefs.speakReplies && reply?.finish == Finish.Stop) voiceOutput.speak(body)
    }

    private companion object {
        const val BYTES_PER_MB = 1024L * 1024L

        /** Same ceiling as the desktop composer, so both sides behave alike. */
        const val MAX_ATTACHMENTS = 4

        /** Longest edge of a composer thumbnail, in pixels. */
        const val PREVIEW_PX = 160

        /** Longest edge of a picture shown in a bubble; the dialog reuses it. */
        const val DISPLAY_PX = 1024

        /** Decoded pictures held for display, oldest evicted first. */
        const val IMAGE_CACHE_MAX = 12
    }

    override fun onCleared() {
        cancelListening()
        voiceInput.destroy()
        voiceOutput.shutdown()
        voiceScope.cancel()
        super.onCleared()
    }

    private fun describe(outcome: OutboxSync.SyncOutcome): String {
        val flush = outcome.flush
        val base = when {
            flush.error == "not paired" -> "not paired"
            flush.delivered > 0 -> "sent " + flush.delivered + " turn(s)"
            flush.error != null -> "sync failed: " + flush.error
            else -> "nothing to send"
        }
        val withMemory = when (val memory = outcome.memory) {
            null -> base
            else -> base + (memory.error?.let { ", memory sync failed: $it" } ?: ", memory synced")
        }
        val withPersonality = when (val personality = outcome.personality) {
            null -> withMemory
            else -> withMemory + (personality.error?.let { ", personality sync failed: $it" } ?: ", personality synced")
        }
        val withTranscript = when (val transcript = outcome.transcript) {
            is OutboxSync.TranscriptPull.Installed -> withPersonality + ", history " + transcript.turns + " turn(s)"
            is OutboxSync.TranscriptPull.Error -> withPersonality + ", history failed: " + transcript.message
            null -> withPersonality
        }
        val withDeletes = when (val deletes = outcome.deletes) {
            null -> withTranscript
            else -> if (deletes.replayed > 0) {
                withTranscript + ", replayed " + deletes.replayed + " deletion(s)"
            } else {
                withTranscript
            }
        }
        val withWindow = when (val w = outcome.window) {
            is OutboxSync.WindowPull.Installed -> withDeletes + ", window " + w.installed + "/" + w.proposed + " turn(s)"
            is OutboxSync.WindowPull.Error -> withDeletes + ", window failed: " + w.message
            null -> withDeletes
        }
        return when (val journal = outcome.journal) {
            null -> withWindow
            else -> withWindow + (journal.error?.let { ", journal sync failed: $it" } ?: ", journal ${journal.count} entr(ies)")
        }
    }

    private fun describeError(what: String, e: Throwable): String =
        what + ": " + (if (e is EternException) e.message else e.message ?: e.toString())
}

/** Role for the single bubble that holds a turn's tool calls. */
internal const val ROLE_TOOLS = "tools"

/**
 * Tokens held back for the desktop model's reply when sizing a high-power prompt.
 * Generous enough for a long answer plus a tool call, small next to a 200k window.
 */
internal const val HIGH_POWER_RESPONSE_RESERVE = 2048L

/** Assumed desktop window until a health probe reports the real one. */
private const val DEFAULT_HIGH_POWER_CTX = 8192L

/**
 * Context budget for a prompt aimed at the desktop model.
 *
 * The gateway publishes the engine's `n_ctx` in `/health`, so the phone normally knows the
 * real window. Before the first successful probe it assumes the edge budget rather than
 * guessing high: overrunning a window the model cannot serve is a hard failure, while
 * underusing it only costs memory.
 */
internal fun highPowerContext(nCtx: Long): Long =
    maxOf(if (nCtx > 0) nCtx else DEFAULT_HIGH_POWER_CTX, OutboxSync.DEFAULT_EDGE_CTX)

/**
 * Mirrors the desktop app's Desktop context size setting: a stored cap (0 =
 * unset) narrows the window the engine's `n_ctx` would otherwise allow, so a
 * user who runs a smaller `-c` or wants shorter prompts does not have to
 * guess at the edge.
 *
 * The cap carries the same 20% headroom as the desktop's trim: a window cut
 * right at the limit is pushed back over by the injected personality block
 * and one exchange, and the engine then re-reads its whole prompt on every
 * message. Trimming 20% below the cap keeps several exchanges between
 * reloads.
 */
internal const val HIGH_POWER_TRIM_HEADROOM = 0.8

internal fun cappedHighPowerContext(nCtx: Long, capTokens: Int): Long {
    val ctx = highPowerContext(nCtx)
    return if (capTokens > 0) {
        minOf(ctx, (capTokens.toLong() * HIGH_POWER_TRIM_HEADROOM).toLong())
    } else {
        ctx
    }
}

/**
 * Largest power of two that keeps the longest edge at or above [maxEdge].
 *
 * `BitmapFactory` only honours power-of-two subsampling, and decoding a camera
 * photo at full size costs ~4 bytes per pixel — 48 MB for a 12 MP image, which
 * is more than the app's whole heap once a transcript holds several.
 */
internal fun sampleSize(width: Int, height: Int, maxEdge: Int): Int {
    var sample = 1
    while (maxOf(width, height) / (sample * 2) >= maxEdge) sample *= 2
    return sample
}

/** Longest tool payload shown in the expanded group. */
private const val MAX_DETAIL_CHARS = 240

/** Id of the one tool bubble a turn owns; the turn id stays the prefix. */
internal fun toolGroupId(turnId: String): String = "$turnId:tools"

/**
 * Projects stored turns into chat bubbles.
 *
 * Everything the model did with tools in an exchange folds into a single bubble,
 * which is what the live turn shows while it streams, so a turn looks the same
 * before and after it is reloaded from disk.
 */
internal fun projectBubbles(turns: List<ConversationTurn>): List<ChatViewModel.Bubble> = buildList {
    turns.forEach { turn ->
        val steps = mutableListOf<ChatViewModel.ToolStep>()

        turn.messages.forEachIndexed { index, message ->
            when (message.role) {
                "user" -> if (message.content.isNotBlank()) {
                    add(ChatViewModel.Bubble("${turn.turnId}:$index", "user", message.content))
                }
                "assistant" -> if (message.content.isNotBlank()) {
                    add(ChatViewModel.Bubble("${turn.turnId}:$index", "assistant", message.content))
                }
                "tool" -> {
                    val failed = Regex("\"ok\"\\s*:\\s*false").containsMatchIn(message.content)
                    steps += ChatViewModel.ToolStep(
                        name = message.name ?: "tool",
                        label = toolLabel(message.name ?: "tool", !failed),
                        detail = toolDetail(message.content),
                        failed = failed,
                        imagePath = generatedImagePath(message.name ?: "tool", !failed, message.content),
                    )
                }
            }
        }

        if (steps.isNotEmpty()) {
            add(ChatViewModel.Bubble(toolGroupId(turn.turnId), ROLE_TOOLS, "", steps = steps))
        }
    }
}

/**
 * Folds a tool result into the turn's group, creating it on the first call.
 *
 * The group's id never changes, so the list keeps its position and its key while
 * steps are appended underneath the streaming reply.
 */
internal fun appendToolStep(
    bubbles: List<ChatViewModel.Bubble>,
    turnId: String,
    step: ChatViewModel.ToolStep,
): List<ChatViewModel.Bubble> {
    val id = toolGroupId(turnId)
    val index = bubbles.indexOfFirst { it.id == id }
    if (index < 0) {
        return bubbles + ChatViewModel.Bubble(id, ROLE_TOOLS, "", steps = listOf(step))
    }
    return bubbles.toMutableList().also { list ->
        list[index] = list[index].let { it.copy(steps = it.steps + step) }
    }
}

/**
 * One-line summary of a tool result for the expanded view.
 *
 * The payloads are what the model sees, and several of them carry a whole file or
 * web page under `content`/`text`. Showing that verbatim would be a wall of JSON,
 * so the bulk fields are dropped and what is left is flattened: arrays collapse to
 * their contents or a count, and a failure reads from its `error` object.
 */
internal fun toolDetail(payload: String): String {
    val envelope = runCatching { org.json.JSONObject(payload) }.getOrNull() ?: return truncateDetail(payload)
    if (!envelope.optBoolean("ok", true)) {
        // A failure carries `{"ok":false,"retryable":...,"error":{"kind":...,"message":...}}`.
        // The message is the only part worth reading; the rest is for the gateway.
        val message = (envelope.opt("error") as? org.json.JSONObject)?.optString("message")
            ?.ifBlank { null } ?: envelope.optString("message").ifBlank { null }
        if (message != null) return truncateDetail(message)
        val error = envelope.opt("error")
        if (error != null && error != org.json.JSONObject.NULL) {
            return truncateDetail(summarise(error, "error") ?: payload)
        }
    }
    // JSONObject has no defined key order, so order explicitly: the fields that
    // identify what was touched come first, the rest follow alphabetically.
    val parts = orderedKeys(envelope).mapNotNull { key ->
        if (key in DETAIL_SKIP_KEYS) null else summarise(envelope.opt(key), key)
    }
    return truncateDetail(parts.joinToString(" · "))
}

/** Fields worth leading with, in the order they read best. */
private val DETAIL_KEY_ORDER = listOf("path", "url", "query", "kind", "message", "status", "chars", "entries", "results", "count")

private fun orderedKeys(obj: org.json.JSONObject): List<String> {
    val present = buildList { obj.keys().forEach { add(it) } }
    val leading = DETAIL_KEY_ORDER.filter(present::contains)
    return leading + (present - leading.toSet()).sorted()
}

/** Fields that hold the body of a result rather than a description of it. */
private val DETAIL_SKIP_KEYS = setOf("ok", "retryable", "content", "text", "snippet", "body")

private fun summarise(value: Any?, key: String): String? = when (value) {
    null, org.json.JSONObject.NULL -> null
    is org.json.JSONArray -> {
        val names = (0 until value.length()).mapNotNull { value.opt(it) as? String }
        when {
            names.size == value.length() && names.joinToString(", ").length <= 120 ->
                "$key: " + names.joinToString(", ")
            else -> "$key: ${value.length()}"
        }
    }
    is org.json.JSONObject -> orderedKeys(value)
        .filterNot { it in DETAIL_SKIP_KEYS }
        .mapNotNull { summarise(value.opt(it), it) }
        .joinToString(" · ")
        .ifEmpty { null }
    is Boolean -> if (value) "$key: true" else null
    is String -> if (value.isEmpty() || value == "ok") null else "$key: $value"
    else -> "$key: $value"
}

private fun truncateDetail(body: String): String =
    if (body.length > MAX_DETAIL_CHARS) body.take(MAX_DETAIL_CHARS) + "…" else body

internal fun toolLabel(name: String, ok: Boolean): String {
    val action = when (name) {
        "read_file" -> "read a file"
        "write_file" -> "wrote a file"
        "list_dir" -> "listed a folder"
        "fetch_page" -> "fetched a page"
        "generate_image" -> "made an image"
        "web_search" -> "searched the web"
        "grep" -> "searched the files"
        "remember" -> "saved a memory"
        "recall" -> "searched memories"
        "journal_read" -> "read the journal"
        else -> "used $name"
    }
    return if (ok) action else "$action failed"
}

/** Successful `generate_image` results carry a stored sandbox path for display. */
internal fun generatedImagePath(name: String, ok: Boolean, payload: String): String? {
    if (!ok || name != "generate_image") return null
    val result = runCatching { org.json.JSONObject(payload) }.getOrNull() ?: return null
    if (result.optString("status") != "ok") return null
    return result.optString("path")
        .takeIf { it != "null" && ImageRefs.isReference(it) }
}
