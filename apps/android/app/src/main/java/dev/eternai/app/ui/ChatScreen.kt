package dev.eternai.app.ui

import androidx.compose.ui.platform.LocalContext
import dev.eternai.app.EternApplication

import android.Manifest
import android.content.pm.PackageManager
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.AutoAwesome
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Book
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Download
import androidx.compose.material.icons.filled.MenuBook
import androidx.compose.material.icons.filled.Memory
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Notifications
import androidx.compose.material.icons.filled.Psychology
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.OutlinedIconButton
import androidx.compose.foundation.Image
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.layout.ContentScale
import dev.eternai.app.engine.ImageRefs
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Slider
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.Canvas
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.material3.LocalContentColor
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.Dp
import kotlinx.coroutines.flow.first
import androidx.compose.ui.unit.dp
import android.widget.Toast
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.eternai.app.data.MAX_EDGE_MAX_TOKENS
import dev.eternai.app.data.MAX_HIGH_POWER_CTX
import dev.eternai.app.data.MIN_EDGE_MAX_TOKENS
import dev.eternai.app.viewmodel.ChatViewModel

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ChatScreen(vm: ChatViewModel) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    var prompt by rememberSaveable { mutableStateOf("") }
    var deviceName by rememberSaveable { mutableStateOf("Galaxy Fold") }
    var showCompanionManager by remember { mutableStateOf(false) }

    if (showCompanionManager) {
        val app = LocalContext.current.applicationContext as EternApplication
        CompanionManagerSheet(
            onDismiss = { showCompanionManager = false },
            prefs = app.prefs,
            registry = app.companions,
            onCompanionChanged = { vm.refreshCompanionName() },
            onSelect = { vm.switchCompanion(it) },
            onPublish = { id, name, personality -> vm.publishCompanion(id, name, personality) },
            onDuplicate = { sourceId, id, name, copyMemory -> vm.duplicateCompanion(sourceId, id, name, copyMemory) },
            onOpen = { vm.syncCompanionsFromGateway() },
            onDelete = { id -> vm.deleteCompanion(id) },
        )
    }

    // The recogniser needs RECORD_AUDIO at runtime; the mic is only offered once
    // it has been granted, so a tap never silently does nothing.
    val micPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (!granted) vm.cancelListening()
    }
    LaunchedEffect(ui.listening) {
        // A reply that starts while dictation is open would be read over the
        // user's own voice; drop the session instead.
        if (ui.listening && ui.busy) vm.cancelListening()
    }
    DisposableEffect(Unit) {
        onDispose { vm.cancelListening() }
    }

    val micContext = LocalContext.current
    fun onMic() {
        if (ui.listening) {
            // The transcript from a stopped session arrives through the callback
            // registered when dictation started.
            vm.toggleMic { }
            return
        }
        val granted = ContextCompat.checkSelfPermission(micContext, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED
        if (granted) {
            vm.toggleMic { transcript ->
                prompt = if (prompt.isBlank()) transcript else "$prompt $transcript"
            }
        } else {
            micPermission.launch(Manifest.permission.RECORD_AUDIO)
        }
    }

    // The Fold's cover display is ~400dp wide while the inner one is ~690dp, so
    // the bar and the input row have to fall back to a stacked layout below the
    // point where a single row stops fitting.
    val wide = LocalConfiguration.current.screenWidthDp >= 520

    Scaffold(
        topBar = {
            // The cover display is ~400dp wide: the status has to ellipsize and the
            // secondary actions collapse into an overflow menu, otherwise the title
            // and chips squeeze each other into multiple lines.
            TopAppBar(
                title = {
                    // The title slot is not a RowScope, so it cannot be weighted;
                    // ellipsizing alone keeps a long label from pushing the actions
                    // off the end of a cover-display bar.
                    Text(
                        ui.companionName.ifBlank { "eternAI" },
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                },
                actions = {
                    StatusChip(ui, wide)
                    if (wide) {
                        TextButton(onClick = { showCompanionManager = true }) {
                            Text("Companions")
                        }
                        TextButton(onClick = { vm.showModelPicker() }, enabled = !ui.busy) {
                            Text("Settings")
                        }
                        TextButton(onClick = { vm.syncNow() }, enabled = ui.paired && !ui.busy) {
                            Text("Sync")
                        }
                    } else {
                        OverflowMenu(
                            modelEnabled = !ui.busy,
                            syncEnabled = ui.paired && !ui.busy,
                            onCompanions = { showCompanionManager = true },
                            onModel = { vm.showModelPicker() },
                            onSync = { vm.syncNow() },
                        )
                    }
                },
            )
        },
    ) { padding ->
        // Android 15 draws edge-to-edge and stops resizing the window for the
        // keyboard, so adjustResize no longer lifts anything: the input row has to
        // move by the IME inset itself. That inset is measured from the bottom of
        // the screen and therefore includes the navigation bar the scaffold has
        // already padded, so only the part above it is added here.
        val density = LocalDensity.current
        val imeBottom = WindowInsets.ime.getBottom(density)
        val barBottom = WindowInsets.navigationBars.getBottom(density)
        val keyboardHeight = with(density) { (imeBottom - barBottom).coerceAtLeast(0).toDp() }

        Column(
            Modifier
                .fillMaxSize()
                .padding(padding)
                .padding(bottom = keyboardHeight)
                .padding(horizontal = 12.dp),
        ) {
            if (!ui.paired) {
                PairingSheet(vm, deviceName) { deviceName = it }
                return@Column
            }

            ui.notice?.let { notice ->
                Card(
                    Modifier
                        .fillMaxWidth()
                        .padding(bottom = 8.dp),
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceVariant),
                ) {
                    Row(
                        Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            notice,
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier
                                .weight(1f)
                                .padding(12.dp),
                        )
                        TextButton(onClick = { vm.consumeNotice() }) { Text("OK") }
                    }
                }
            }

            val listState = rememberLazyListState()
            val bubbles = ui.bubbles
            // Pictures are fetched lazily and only while online: the transcript
            // stores references, so a bubble needs its bytes fetched once and
            // then shows them from the cache. Keyed on the referenced paths
            // rather than the bubble list: streaming rebuilds the list on every
            // token, and re-running the loader per token would cancel the
            // in-flight decode and make on-screen images blink out and back.
            val imagePaths = remember(bubbles) {
                (bubbles.flatMap { bubble -> ImageRefs.refs(bubble.text) } +
                    bubbles.flatMap { bubble -> bubble.steps.mapNotNull { it.imagePath } })
                    .distinct()
            }
            LaunchedEffect(imagePaths) {
                vm.loadImages(imagePaths)
            }
            // The turn's tool group is seeded before the first token so the list never
            // grows mid-turn, which means the bubble that actually grows is the reply
            // itself — that is what auto-scroll has to follow, not the last row.
            val streaming = bubbles.lastOrNull { it.streaming }
            StickToBottom(
                listState = listState,
                bubbleCount = bubbles.size,
                lastTextLength = streaming?.text?.length ?: 0,
                busy = ui.busy,
                keyboardHeight = keyboardHeight,
            )

            Box(Modifier.weight(1f)) {
                if (bubbles.isEmpty()) {
                    Text(
                        "Offline prompts are answered by the edge model and queued for the " +
                            "desktop; online prompts go straight to the high power model.",
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(16.dp),
                    )
                } else {
                    LazyColumn(
                        state = listState,
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                        modifier = Modifier.fillMaxSize(),
                    ) {
                        // While a turn streams, its user and assistant bubbles both
                        // carry the bare turn id, so the role is part of the key.
                        items(bubbles, key = { it.id + it.role }) { bubble ->
                            BubbleRow(
                                bubble,
                                images = ui.images,
                                onDelete = { vm.deleteBubble(bubble.id) },
                                onSaveImage = { vm.saveImageToGallery(it) },
                            )
                        }
                        // The turn's tool group is seeded before the first token so the
                        // list does not grow mid-turn; only a group with steps, or a
                        // reply that has not started, counts as the tail of the turn.
                        val tail = bubbles.lastOrNull { it.role != "tools" || it.steps.isNotEmpty() }
                        if (ui.busy && tail?.role != "assistant") {
                            item {
                                Row(verticalAlignment = Alignment.CenterVertically) {
                                    CircularProgressIndicator(Modifier.height(16.dp).widthIn(max = 16.dp))
                                    Spacer(Modifier.height(8.dp))
                                }
                            }
                        }
                    }
                }
            }

            // On the cover display a single row leaves the text field so narrow
            // that even its label wraps to three lines, so the voice toggles move
            // to a second row and the field keeps the full width.
            val picker = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri ->
                if (uri != null) vm.attach(uri)
            }
            fun onAttach() {
                picker.launch(
                    PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly),
                )
            }
            AttachmentStrip(ui.attachments, onRemove = { vm.removeAttachment(it) })
            if (wide) {
                Row(
                    Modifier
                        .fillMaxWidth()
                        .padding(top = 8.dp, bottom = 12.dp),
                    verticalAlignment = Alignment.Bottom,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    VoiceControls(
                        ui,
                        listening = ui.listening,
                        onMic = { onMic() },
                        onToggleSpeak = { vm.toggleSpeakReplies() },
                    )
                    if (ui.vision) AttachButton(enabled = !ui.busy, onAttach = { onAttach() })
                    OutlinedTextField(
                        value = prompt,
                        onValueChange = { prompt = it },
                        label = { PromptLabel(ui) },
                        maxLines = 5,
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(max = 160.dp),
                    )
                    SendButton(
                        busy = ui.busy,
                        enabled = prompt.isNotBlank() || ui.attachments.any { it.path != null },
                        onSend = {
                            vm.send(prompt, ui.attachments)
                            prompt = ""
                        },
                        onStop = { vm.stop() },
                    )
                }
            } else {
                Column(
                    Modifier
                        .fillMaxWidth()
                        .padding(top = 8.dp, bottom = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Row(
                        Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.Bottom,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        OutlinedTextField(
                            value = prompt,
                            onValueChange = { prompt = it },
                            label = { PromptLabel(ui) },
                            maxLines = 5,
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(max = 160.dp),
                        )
                        SendButton(
                            busy = ui.busy,
                            enabled = prompt.isNotBlank() || ui.attachments.any { it.path != null },
                            onSend = {
                                vm.send(prompt, ui.attachments)
                                prompt = ""
                            },
                            onStop = { vm.stop() },
                        )
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        VoiceControls(
                            ui,
                            listening = ui.listening,
                            onMic = { onMic() },
                            onToggleSpeak = { vm.toggleSpeakReplies() },
                        )
                        if (ui.vision) AttachButton(enabled = !ui.busy, onAttach = { onAttach() })
                    }
                }
            }
        }

        if (ui.showModels) {
            ModelSheet(vm)
        }

        if (ui.showServerLog) {
            ServerLogSheet(vm)
        }

        if (ui.showJournal) {
            JournalSheet(vm)
        }
    }
}

/**
 * Tails the embedded llama.cpp server's log file.
 *
 * The server writes straight to disk, so the viewer just re-reads the tail on
 * a timer rather than plumbing a second in-process stream.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ServerLogSheet(vm: ChatViewModel) {
    var lines by remember { mutableStateOf("reading log...") }
    LaunchedEffect(Unit) {
        while (true) {
            lines = vm.readServerLog()
            kotlinx.coroutines.delay(1500)
        }
    }

    // The log lives in app-private storage, which no file manager can reach on
    // Android 11+, so the system's create-document flow is the only way out.
    val exporter = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("text/plain")) { uri: Uri? ->
        if (uri != null) vm.exportLog(uri)
    }

    ModalBottomSheet(onDismissRequest = { vm.hideServerLog() }) {
        Column(Modifier.padding(horizontal = 20.dp, vertical = 8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Server log", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
            }
            Text(
                vm.serverLogPath,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(8.dp))
            Box(
                Modifier
                    .fillMaxWidth()
                    .heightIn(max = 420.dp)
                    .verticalScroll(rememberScrollState()),
            ) {
                Text(
                    lines,
                    style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                )
            }
            Spacer(Modifier.height(16.dp))
            OutlinedButton(
                onClick = { exporter.launch("llama-server-" + System.currentTimeMillis() + ".txt") },
                modifier = Modifier.fillMaxWidth(),
            ) { Text("Export full log") }
            Spacer(Modifier.height(16.dp))
        }
    }
}

/**
 * Overflow entry point for the secondary actions on a narrow screen.
 *
 * "Companions", "Settings" and "Sync" are used rarely enough that a menu is
 * cheaper than the three text buttons would cost on the cover display.
 */
@Composable
private fun OverflowMenu(
    modelEnabled: Boolean,
    syncEnabled: Boolean,
    onCompanions: () -> Unit,
    onModel: () -> Unit,
    onSync: () -> Unit,
) {
    var open by remember { mutableStateOf(false) }
    Box {
        IconButton(onClick = { open = true }) {
            Icon(Icons.Filled.MoreVert, contentDescription = "More actions")
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            DropdownMenuItem(
                text = { Text("Companions") },
                onClick = {
                    open = false
                    onCompanions()
                },
            )
            DropdownMenuItem(
                text = { Text("Settings") },
                enabled = modelEnabled,
                onClick = {
                    open = false
                    onModel()
                },
            )
            DropdownMenuItem(
                text = { Text("Sync now") },
                enabled = syncEnabled,
                onClick = {
                    open = false
                    onSync()
                },
            )
        }
    }
}

/**
 * Placeholder for the prompt field, kept to a single line so a narrow screen
 * cannot stack it into three lines and shrink the field itself.
 */
@Composable
private fun PromptLabel(ui: ChatViewModel.UiState) {
    Text(
        when {
            ui.listening -> "Listening..."
            ui.online -> "Ask the desktop"
            else -> "Ask the edge model"
        },
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
    )
}

/** Dictation and read-aloud toggles; grouped so they can share a row. */
@Composable
private fun VoiceControls(
    ui: ChatViewModel.UiState,
    listening: Boolean,
    onMic: () -> Unit,
    onToggleSpeak: () -> Unit,
) {
    val compact = PaddingValues(horizontal = 12.dp, vertical = 6.dp)
    if (ui.voiceAvailable) {
        OutlinedButton(
            onClick = onMic,
            enabled = !ui.busy || listening,
            contentPadding = compact,
        ) {
            Text(if (listening) "Listening" else "Mic", maxLines = 1)
        }
    }
    OutlinedButton(
        onClick = onToggleSpeak,
        contentPadding = compact,
    ) {
        Text(if (ui.speakReplies) "Speak on" else "Speak off", maxLines = 1)
    }
}

/**
 * Opens the system photo picker. Only shown while a vision-capable desktop model
 * is the one being prompted; the edge model cannot see pictures.
 */
@Composable
private fun AttachButton(enabled: Boolean, onAttach: () -> Unit) {
    OutlinedIconButton(onClick = onAttach, enabled = enabled) {
        Icon(Icons.Filled.Add, contentDescription = "Attach a picture")
    }
}

/**
 * Icon-only send control, which becomes the stop control while a turn runs.
 *
 * A text button costs ~90dp of the ~400dp cover display, which is what left the
 * prompt field unusable, so the stop affordance reuses the same footprint. The
 * glyph is drawn rather than taken from `material-icons` because the stop icon
 * lives in the extended artifact this build does not carry.
 */
@Composable
private fun SendButton(busy: Boolean, enabled: Boolean, onSend: () -> Unit, onStop: () -> Unit) {
    if (busy) {
        FilledIconButton(
            onClick = onStop,
            colors = IconButtonDefaults.filledIconButtonColors(
                containerColor = MaterialTheme.colorScheme.errorContainer,
                contentColor = MaterialTheme.colorScheme.onErrorContainer,
            ),
        ) {
            val tint = LocalContentColor.current
            Canvas(
                Modifier
                    .size(18.dp)
                    .semantics { contentDescription = "Stop generating" },
            ) {
                val side = size.minDimension * 0.62f
                drawRoundRect(
                    color = tint,
                    topLeft = Offset((size.width - side) / 2f, (size.height - side) / 2f),
                    size = Size(side, side),
                    cornerRadius = CornerRadius(side * 0.18f),
                )
            }
        }
        return
    }
    FilledIconButton(onClick = onSend, enabled = enabled) {
        Icon(Icons.AutoMirrored.Filled.Send, contentDescription = "Send")
    }
}

/**
 * Follows the conversation only while the user is already at the bottom.
 *
 * The previous behaviour re-scrolled on every streamed token, which fought any
 * attempt to read a long reply while it was still being written. Scrolling up
 * (or dragging up) detaches, and returning to the bottom re-attaches.
 */
@Composable
private fun StickToBottom(
    listState: LazyListState,
    bubbleCount: Int,
    lastTextLength: Int,
    busy: Boolean,
    keyboardHeight: Dp,
) {
    var following by remember { mutableStateOf(true) }
    var initialPositioned by remember { mutableStateOf(false) }
    var lastCount by remember { mutableStateOf(bubbleCount) }

    // A bubble taller than the viewport can never report itself as fully
    // visible, so "at bottom" means the last item is the last one laid out and
    // nothing further can be scrolled to.
    fun atBottom(): Boolean {
        val info = listState.layoutInfo
        val last = info.visibleItemsInfo.lastOrNull() ?: return true
        return last.index >= info.totalItemsCount - 1 && !listState.canScrollForward
    }

    // Sending a message always re-attaches, even if the user had scrolled up to
    // re-read something older.
    LaunchedEffect(bubbleCount) {
        if (bubbleCount > lastCount) following = true
        lastCount = bubbleCount
    }

    // History arrives asynchronously after the screen first composes. Wait for
    // the lazy list to measure those rows, then start with the newest content in
    // view instead of leaving the user at the beginning of a long transcript.
    LaunchedEffect(bubbleCount) {
        if (initialPositioned || bubbleCount == 0) return@LaunchedEffect
        val totalItems = snapshotFlow { listState.layoutInfo.totalItemsCount }
            .first { it >= bubbleCount }
        if (totalItems > 0) {
            listState.scrollToItem(totalItems - 1)
            listState.scrollBy(100_000f)
        }
        initialPositioned = true
    }

    // Direction is sampled from the scroll position itself rather than from the
    // settled drag state: waiting for the gesture to end would let a token that
    // arrives in between yank the view back down over the user's finger.
    LaunchedEffect(listState) {
        var previous: Pair<Int, Int>? = null
        snapshotFlow {
            listState.firstVisibleItemIndex to listState.firstVisibleItemScrollOffset
        }.collect { current ->
            val before = previous
            previous = current
            val scrolledUp = before != null &&
                (current.first < before.first ||
                    (current.first == before.first && current.second < before.second))
            following = if (scrolledUp) false else atBottom() || following
        }
    }

    LaunchedEffect(bubbleCount, lastTextLength, busy, keyboardHeight) {
        if (bubbleCount == 0 || !following) return@LaunchedEffect
        if (listState.isScrollInProgress) return@LaunchedEffect
        // A plain scrollBy (not animateScrollToItem) keeps up with tokens that
        // arrive faster than an animation frame and never jumps over a bubble.
        listState.scrollBy(100_000f)
    }
}

@Composable
private fun StatusChip(ui: ChatViewModel.UiState, wide: Boolean) {
    val (label, tint) = when {
        !ui.paired -> "not paired" to MaterialTheme.colorScheme.outline
        ui.online -> "desktop" to MaterialTheme.colorScheme.primary
        else -> "edge" to MaterialTheme.colorScheme.tertiary
    }
    Row(
        verticalAlignment = Alignment.CenterVertically,
        modifier = Modifier
            .clip(CircleShape)
            .background(MaterialTheme.colorScheme.surfaceVariant)
            .padding(horizontal = 10.dp, vertical = 6.dp),
    ) {
        Box(
            Modifier
                .size(8.dp)
                .clip(CircleShape)
                .background(tint),
        )
        Spacer(Modifier.width(6.dp))
        Text(
            label,
            style = MaterialTheme.typography.labelSmall,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        // The engine/model name is only useful once it is actually known, and
        // only affordable on a screen wide enough to show it.
        if (wide && ui.online && ui.model.isNotBlank()) {
            Text(
                " · " + ui.model,
                style = MaterialTheme.typography.labelSmall,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.widthIn(max = 220.dp),
            )
        }
    }
}

/**
 * Lets the user choose which GGUF the edge engine loads.
 *
 * Models are not downloaded here: they are copied into the app's files
 * directory (the path is shown), which keeps a multi-gigabyte transfer out of
 * the app and lets the same file be reused after a reinstall.
 */
/** Sections of the settings sheet; the menu lists them and each opens its own page. */
private enum class SettingsSection(val title: String, val summary: String) {
    EdgeModel(
        "Edge model",
        "Installed models, reply length, and thinking",
    ),
    DesktopModel(
        "Desktop model",
        "Thinking and reasoning effort for the high-power model",
    ),
    ImageGenerator(
        "Image generator",
        "Steps, CFG scale, and appended prompt text",
    ),
    Engine(
        "Edge engine",
        "Embedded server, compute backend, and log",
    ),
    Personality(
        "Personality",
        "Shared style preference for both models",
    ),
    CheckIns(
        "Proactive check-ins",
        "How often the companion reaches out when you are away",
    ),
    Memory(
        "Memory",
        "Read and edit the companion's MEMORY.md",
    ),
    Journal(
        "Journal",
        "Browse, read, and delete the desktop's daily summaries",
    ),
    Data(
        "Conversation data",
        "Clear this phone's context and the desktop's stored turns",
    ),
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ModelSheet(vm: ChatViewModel) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    var section by remember { mutableStateOf<SettingsSection?>(null) }
    LaunchedEffect(ui.showModels) {
        if (ui.showModels) {
            section = null
            vm.refreshPersonality()
            vm.refreshImageSettings()
        }
    }

    ModalBottomSheet(onDismissRequest = { vm.hideModelPicker() }) {
        Column(
            Modifier
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 20.dp, vertical = 8.dp),
        ) {
            val current = section
            if (current == null) {
                Text("Settings", style = MaterialTheme.typography.titleMedium)
                Spacer(Modifier.height(8.dp))
                SettingsSection.entries.forEach { entry ->
                    SettingsMenuRow(entry) {
                        if (entry == SettingsSection.Journal) {
                            // The journal is a whole browsing surface, not a
                            // settings page: it replaces the settings sheet
                            // rather than nesting inside it, so a dismiss or
                            // the back arrow lands on the menu.
                            vm.hideModelPicker()
                            vm.showJournal()
                        } else {
                            section = entry
                        }
                    }
                }
            } else {
                SettingsPageHeader(current.title, onBack = { section = null })
                when (current) {
                    SettingsSection.EdgeModel -> EdgeModelSection(vm, ui)
                    SettingsSection.DesktopModel -> DesktopModelSection(vm, ui)
                    SettingsSection.ImageGenerator -> ImageGeneratorSection(vm, ui)
                    SettingsSection.Engine -> EngineSection(vm, ui)
                    SettingsSection.Personality -> PersonalitySection(vm, ui)
                    SettingsSection.CheckIns -> CheckInsSection(vm, ui)
                    SettingsSection.Memory -> MemorySection(vm, ui)
                    SettingsSection.Data -> DataSection(vm)
                    SettingsSection.Journal -> {}
                }
            }
            Spacer(Modifier.height(16.dp))
        }
    }
}

@Composable
private fun SettingsMenuRow(section: SettingsSection, onClick: () -> Unit) {
    ListItem(
        headlineContent = { Text(section.title) },
        supportingContent = { Text(section.summary) },
        leadingContent = {
            val icon = when (section) {
                SettingsSection.EdgeModel -> Icons.Filled.Memory
                SettingsSection.DesktopModel -> Icons.Filled.Computer
                SettingsSection.ImageGenerator -> Icons.Filled.Image
                SettingsSection.Engine -> Icons.Filled.AutoAwesome
                SettingsSection.Personality -> Icons.Filled.Psychology
                SettingsSection.CheckIns -> Icons.Filled.Notifications
                SettingsSection.Memory -> Icons.Filled.MenuBook
                SettingsSection.Journal -> Icons.Filled.Book
                SettingsSection.Data -> Icons.Filled.Settings
            }
            Icon(icon, contentDescription = null)
        },
        trailingContent = {
            Icon(Icons.Filled.KeyboardArrowDown, contentDescription = null)
        },
        colors = ListItemDefaults.colors(containerColor = Color.Transparent),
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .clickable(onClick = onClick),
    )
}

@Composable
private fun SettingsPageHeader(title: String, onBack: () -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        IconButton(onClick = onBack) {
            Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
        }
        Text(title, style = MaterialTheme.typography.titleMedium)
    }
    Spacer(Modifier.height(8.dp))
}

@Composable
private fun EdgeModelSection(vm: ChatViewModel, ui: ChatViewModel.UiState) {
    val models = remember(ui.modelsVersion) { vm.availableModels() }

    // The model directory is private storage, unreachable for a file manager on
    // Android 11+, so importing through the system picker is the only way in.
    // "*/*" because most managers report a GGUF as application/octet-stream at best.
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) vm.importModel(uri)
    }

    Column {
        Text(
            "Models live in " + vm.modelsDirectory + ", which only this app can read.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.height(12.dp))

        val importing = ui.importing
        if (importing != null) {
            val fraction = if (importing.totalMb > 0) {
                (importing.copiedMb.toFloat() / importing.totalMb.toFloat()).coerceIn(0f, 1f)
            } else {
                0f
            }
            LinearProgressIndicator(
                progress = { fraction },
                modifier = Modifier.fillMaxWidth(),
            )
            Spacer(Modifier.height(6.dp))
            Text(
                "Copying " + importing.name + ": " + importing.copiedMb.toString() + " MB" +
                    if (importing.totalMb > 0) " of " + importing.totalMb.toString() + " MB" else "",
                style = MaterialTheme.typography.bodySmall,
            )
            Spacer(Modifier.height(12.dp))
        } else {
            OutlinedButton(
                onClick = { picker.launch(arrayOf("*/*")) },
                modifier = Modifier.fillMaxWidth(),
            ) { Text("Import GGUF") }
            Spacer(Modifier.height(12.dp))
        }

        if (models.isEmpty()) {
            Text(
                "No models installed. Offline prompts will fail until one is added.",
                style = MaterialTheme.typography.bodyMedium,
            )
        } else {
            models.forEach { option ->
                val selected = option.path == vm.selectedModelPath
                Row(
                    Modifier
                        .fillMaxWidth()
                        .padding(vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text(option.name, style = MaterialTheme.typography.bodyMedium)
                        Text(
                            option.sizeMb.toString() + " MB",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (selected) {
                        Text("in use", style = MaterialTheme.typography.labelLarge)
                    } else {
                        Button(
                            onClick = {
                                vm.selectModel(option.path)
                                vm.hideModelPicker()
                            },
                            enabled = !ui.busy,
                        ) { Text("Use") }
                    }
                }
            }
        }
        Spacer(Modifier.height(16.dp))

        var maxTokens by remember(ui.edgeMaxTokens) {
            mutableStateOf(ui.edgeMaxTokens.toFloat())
        }
        Text(
            "Maximum reply length: " + maxTokens.toInt() + " tokens",
            style = MaterialTheme.typography.bodyMedium,
        )
        Slider(
            value = maxTokens,
            onValueChange = { maxTokens = it },
            onValueChangeFinished = { vm.setEdgeMaxTokens(maxTokens.toInt()) },
            valueRange = MIN_EDGE_MAX_TOKENS.toFloat()..MAX_EDGE_MAX_TOKENS.toFloat(),
            steps = 199,
            modifier = Modifier.fillMaxWidth(),
        )
        Text(
            "The context window limits the actual reply length. Older turns are trimmed first; " +
                "if needed, the reply cap is reduced to fit.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.height(16.dp))

        Row(
            Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text("Think before answering", style = MaterialTheme.typography.bodyMedium)
                Text(
                    "Reasoning models spend minutes writing out their chain of thought " +
                        "before any answer appears. Turning this off makes them reply " +
                        "directly. Changing it reloads the model.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Spacer(Modifier.width(12.dp))
            Switch(
                checked = ui.edgeThinking,
                onCheckedChange = { vm.toggleEdgeThinking() },
            )
        }
    }
}

@Composable
private fun DesktopModelSection(vm: ChatViewModel, ui: ChatViewModel.UiState) {
    Column {
        Text(
            "Reasoning for the high-power model, sent with each prompt while the " +
                "desktop is reachable. Engine default sends nothing and leaves your " +
                "llama.cpp launch flags in charge. Models whose template has no " +
                "thinking switch ignore both controls.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.height(8.dp))
        Text("Thinking", style = MaterialTheme.typography.bodyMedium)
        Spacer(Modifier.height(4.dp))
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            REMOTE_THINKING_OPTIONS.forEach { (value, label) ->
                FilterChip(
                    selected = ui.remoteThinking == value,
                    onClick = { vm.setRemoteThinking(value) },
                    label = { Text(label) },
                )
            }
        }
        Spacer(Modifier.height(8.dp))
        Text(
            "Reasoning effort",
            style = MaterialTheme.typography.bodyMedium,
            color = if (ui.remoteThinking == "off") {
                MaterialTheme.colorScheme.onSurfaceVariant
            } else {
                MaterialTheme.colorScheme.onSurface
            },
        )
        Spacer(Modifier.height(4.dp))
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            REMOTE_EFFORT_OPTIONS.forEach { (value, label) ->
                FilterChip(
                    selected = ui.remoteReasoningEffort == value,
                    enabled = ui.remoteThinking != "off",
                    onClick = { vm.setRemoteReasoningEffort(value) },
                    label = { Text(label) },
                )
            }
        }
        Spacer(Modifier.height(16.dp))

        var ctxCap by remember(ui.highPowerCtxCap) {
            mutableStateOf(if (ui.highPowerCtxCap > 0) ui.highPowerCtxCap.toFloat() else 0f)
        }
        Text(
            if (ctxCap <= 0f) "Context size: engine default"
            else "Context size: " + kfmt(ctxCap),
            style = MaterialTheme.typography.bodyMedium,
        )
        Slider(
            value = ctxCap,
            onValueChange = { ctxCap = it },
            onValueChangeFinished = { vm.setHighPowerCtxCap(ctxCap.toInt()) },
            valueRange = 0f..MAX_HIGH_POWER_CTX.toFloat(),
            // A wide range needs visible steps: the far left is "no cap".
            steps = 31,
        )
        Text(
            "Caps how much conversation is sent with each prompt to the high-power " +
                "model, mirroring the desktop app's setting. The far left follows " +
                "the engine's own window; the engine's -c limit still applies.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** Formats a token count the way the slider does: 8192 → 8k, 262144 → 256k. */
private fun kfmt(tokens: Float): String =
    if (tokens >= 1024f) "${(tokens / 1024f).toInt()}k tokens" else "${tokens.toInt()} tokens"

@Composable
private fun ImageGeneratorSection(vm: ChatViewModel, ui: ChatViewModel.UiState) {
    var draft by remember(ui.imageSettings) { mutableStateOf(ui.imageSettings) }
    Column {
        Text(
            "Shared with the desktop. The appended text is always added to the end of the positive prompt.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Row(
            Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text("Let the model decide steps and CFG scale", style = MaterialTheme.typography.bodyMedium)
                Text(
                    "When enabled, the model's tool arguments are used. Appended prompt text still applies.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Switch(
                checked = draft.modelDecides,
                onCheckedChange = { draft = draft.copy(modelDecides = it) },
            )
        }
        Text(
            "Sampling steps: ${draft.steps}",
            style = MaterialTheme.typography.bodyMedium,
            color = if (draft.modelDecides) {
                MaterialTheme.colorScheme.onSurfaceVariant
            } else {
                MaterialTheme.colorScheme.onSurface
            },
        )
        Slider(
            value = draft.steps.toFloat(),
            onValueChange = { draft = draft.copy(steps = it.toInt()) },
            valueRange = 1f..150f,
            enabled = !draft.modelDecides,
        )
        Text(
            "CFG scale: " + "%.1f".format(draft.cfgScale),
            style = MaterialTheme.typography.bodyMedium,
            color = if (draft.modelDecides) {
                MaterialTheme.colorScheme.onSurfaceVariant
            } else {
                MaterialTheme.colorScheme.onSurface
            },
        )
        Slider(
            value = draft.cfgScale,
            onValueChange = { draft = draft.copy(cfgScale = it) },
            valueRange = 0f..30f,
            enabled = !draft.modelDecides,
        )
        OutlinedTextField(
            value = draft.sampler,
            onValueChange = { draft = draft.copy(sampler = it.take(64)) },
            label = { Text("Sampler") },
            supportingText = {
                Text("Leave empty to keep the image server's last-used sampler. For example, Euler a or DPM++ 2M.")
            },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )
        OutlinedTextField(
            value = draft.scheduler,
            onValueChange = { draft = draft.copy(scheduler = it.take(64)) },
            label = { Text("Scheduler") },
            supportingText = {
                Text("Leave empty for automatic. For example, karras or exponential.")
            },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )
        OutlinedTextField(
            value = draft.appendedText,
            onValueChange = { draft = draft.copy(appendedText = it.take(2000)) },
            label = { Text("Appended positive-prompt text") },
            supportingText = { Text("For example, a LoRA activation tag. Maximum 2000 characters.") },
            modifier = Modifier.fillMaxWidth(),
            minLines = 2,
            maxLines = 4,
        )
        OutlinedButton(
            onClick = { vm.saveImageSettings(draft) },
            enabled = !ui.busy,
            modifier = Modifier.fillMaxWidth(),
        ) { Text("Save image generator settings") }
        ui.imageSettingsStatus?.let {
            Text(
                it,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun EngineSection(vm: ChatViewModel, ui: ChatViewModel.UiState) {
    Column {
        Row(
            Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text("Embedded llama.cpp server", style = MaterialTheme.typography.bodyMedium)
                Text(
                    "Edge prompts are served by the official llama.cpp server running " +
                        "inside the app. Turning this off falls back to the legacy " +
                        "built-in engine, which is useful for comparing output quality.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Spacer(Modifier.width(12.dp))
            Switch(
                checked = ui.engineIsServer,
                onCheckedChange = { vm.toggleEdgeEngine() },
            )
        }
        if (ui.engineIsServer) {
            Spacer(Modifier.height(8.dp))
            Text("Compute backend", style = MaterialTheme.typography.bodyMedium)
            Text(
                "CPU is the fastest option measured on this device. The GPU " +
                    "backends are experimental: on the Fold 5 neither Vulkan nor " +
                    "OpenCL beat the CPU, and a GPU start that fails falls back " +
                    "to CPU automatically.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(8.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                vm.availableBackends.forEach { backend ->
                    FilterChip(
                        selected = ui.edgeBackend == backend,
                        onClick = { vm.setEdgeBackend(backend) },
                        label = {
                            Text(if (backend.isGpu) "${backend.label} (exp)" else backend.label)
                        },
                    )
                }
            }
            Spacer(Modifier.height(8.dp))
            OutlinedButton(
                onClick = { vm.showServerLog() },
                modifier = Modifier.fillMaxWidth(),
            ) { Text("View server log") }
        }
    }
}

@Composable
private fun PersonalitySection(vm: ChatViewModel, ui: ChatViewModel.UiState) {
    var draft by remember(ui.personality) { mutableStateOf(ui.personality) }
    Column {
        Text(
            "A style preference used by both models. It affects tone only and does not " +
                "replace system instructions, change tools, or alter memory rules. " +
                "Changes sync when connected; the newest edit is kept.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.height(8.dp))
        OutlinedTextField(
            value = draft,
            onValueChange = { value ->
                if (value.codePointCount(0, value.length) <= 2000) draft = value
            },
            label = { Text("Personality / style") },
            placeholder = { Text("For example: warm, curious, and concise") },
            minLines = 3,
            maxLines = 5,
            modifier = Modifier.fillMaxWidth(),
        )
        Spacer(Modifier.height(8.dp))
        Button(
            onClick = { vm.savePersonality(draft) },
            modifier = Modifier.fillMaxWidth(),
            enabled = !ui.busy,
        ) { Text("Save personality") }
        ui.personalitySyncStatus?.let { status ->
            Spacer(Modifier.height(4.dp))
            Text(status, style = MaterialTheme.typography.bodySmall)
        }
    }
}

/** Cadence for proactive check-ins; the worker re-reads these every wake. */
@Composable
private fun CheckInsSection(vm: ChatViewModel, ui: ChatViewModel.UiState) {
     var idleHours by remember(ui.outreachIdleHours) {
         mutableStateOf(ui.outreachIdleHours.toFloat())
     }
     var minGapHours by remember(ui.outreachMinGapHours) {
         mutableStateOf(ui.outreachMinGapHours.toFloat())
     }
     var quietStart by remember(ui.outreachQuietStartHour) {
         mutableStateOf(ui.outreachQuietStartHour.toFloat())
     }
     var quietEnd by remember(ui.outreachQuietEndHour) {
         mutableStateOf(ui.outreachQuietEndHour.toFloat())
     }
     Column {
         Text(
             "The companion reaches out with a short greeting when you have not " +
                 "talked for a while and the desktop is reachable. Waits are " +
                 "device-local hours.",
             style = MaterialTheme.typography.bodySmall,
             color = MaterialTheme.colorScheme.onSurfaceVariant,
         )
         Spacer(Modifier.height(12.dp))

         Text(
             if (idleHours.toInt() <= 0) {
                 "Idle before reaching out: any time"
             } else {
                 "Idle before reaching out: ${idleHours.toInt()}h"
             },
             style = MaterialTheme.typography.bodyMedium,
         )
         Slider(
             value = idleHours,
             onValueChange = { idleHours = it },
             onValueChangeFinished = { vm.setOutreachIdleHours(idleHours.toInt()) },
             valueRange = 0f..24f,
             steps = 23,
             modifier = Modifier.fillMaxWidth(),
         )

         Text(
             "Gap between greetings: at least ${minGapHours.toInt()}h",
             style = MaterialTheme.typography.bodyMedium,
         )
         Slider(
             value = minGapHours,
             onValueChange = { minGapHours = it },
             onValueChangeFinished = { vm.setOutreachMinGapHours(minGapHours.toInt()) },
             valueRange = 1f..12f,
             steps = 10,
             modifier = Modifier.fillMaxWidth(),
         )
         Text(
             "Each wait is randomized between the minimum gap and twice it, so " +
                 "greetings do not fall on a predictable clock.",
             style = MaterialTheme.typography.bodySmall,
             color = MaterialTheme.colorScheme.onSurfaceVariant,
         )

         Spacer(Modifier.height(8.dp))
         Text("Quiet hours: ignore anything between", style = MaterialTheme.typography.bodyMedium)
         Text(
             "${"%02d".format(quietStart.toInt())}:00 to ${"%02d".format(quietEnd.toInt())}:00",
             style = MaterialTheme.typography.bodyLarge,
         )
         Slider(
             value = quietStart,
             onValueChange = { quietStart = it },
             onValueChangeFinished = { vm.setOutreachQuietStartHour(quietStart.toInt()) },
             valueRange = 0f..23f,
             steps = 22,
             modifier = Modifier.fillMaxWidth(),
         )
         Slider(
             value = quietEnd,
             onValueChange = { quietEnd = it },
             onValueChangeFinished = { vm.setOutreachQuietEndHour(quietEnd.toInt()) },
             valueRange = 0f..23f,
             steps = 22,
             modifier = Modifier.fillMaxWidth(),
         )
         Text(
             if (quietStart.toInt() == quietEnd.toInt()) {
                 "Start and end match, so check-ins are never quiet-blocked."
             } else {
                 "Quiet hours may cross midnight; the end hour is when greetings resume."
             },
             style = MaterialTheme.typography.bodySmall,
             color = MaterialTheme.colorScheme.onSurfaceVariant,
         )
         Spacer(Modifier.height(8.dp))
         Text(
             "Reachability is checked, not guessed: an unreachable desktop re-arms " +
                 "the timer silently and the edge model stays unloaded.",
             style = MaterialTheme.typography.bodySmall,
             color = MaterialTheme.colorScheme.onSurfaceVariant,
         )
         Spacer(Modifier.height(12.dp))
         Row(
             Modifier.fillMaxWidth(),
             verticalAlignment = Alignment.CenterVertically,
         ) {
             Column(Modifier.weight(1f)) {
                 Text("Enable check-ins", style = MaterialTheme.typography.bodyMedium)
                 Text(
                     if (ui.outreachEnabled) {
                         "On — the companion reaches out when the timers allow."
                     } else {
                         "Off — no check-ins. Turn on to let the companion start conversations."
                     },
                     style = MaterialTheme.typography.bodySmall,
                     color = MaterialTheme.colorScheme.onSurfaceVariant,
                 )
             }
             Switch(
                 checked = ui.outreachEnabled,
                 onCheckedChange = { vm.setOutreachEnabled(it) },
             )
         }
         Spacer(Modifier.height(12.dp))
         OutlinedButton(
             onClick = { vm.triggerOutreach() },
             modifier = Modifier.fillMaxWidth(),
         ) {
             Text("Test check-in now")
         }
         Spacer(Modifier.height(12.dp))
         Row(
             Modifier.fillMaxWidth(),
             verticalAlignment = Alignment.CenterVertically,
         ) {
             Column(Modifier.weight(1f)) {
                 Text("Test mode", style = MaterialTheme.typography.bodyMedium)
                 Text(
                     if (ui.outreachTestMode) {
                         "On — a check-in arrives on every wake (~30 min). " +
                             "Turn off when done testing, or greetings will keep coming."
                     } else {
                         "Fires a check-in on every wake for faster testing. " +
                             "A check-in will arrive immediately when enabled."
                     },
                     style = MaterialTheme.typography.bodySmall,
                     color = MaterialTheme.colorScheme.onSurfaceVariant,
                 )
             }
             Switch(
                 checked = ui.outreachTestMode,
                 onCheckedChange = { vm.setOutreachTestMode(it) },
             )
         }
         Text(
             "Skips the timer and quiet hours; requires an open pairing and a " +
                 "reachable desktop. The greeting still lands in the chat.",
             style = MaterialTheme.typography.bodySmall,
             color = MaterialTheme.colorScheme.onSurfaceVariant,
         )
     }
}

@Composable
private fun MemorySection(vm: ChatViewModel, ui: ChatViewModel.UiState) {
    LaunchedEffect(Unit) { vm.refreshMemory() }
    Column {
        Text(
            "The companion's long-term memory file (MEMORY.md). The model " +
                "appends facts with its remember tool; you can edit it here. " +
                "Saves keep a dated backup of the previous version. The file " +
                "may grow without limit — the model reads it by grep and line " +
                "ranges instead of loading all of it.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.height(8.dp))
        OutlinedTextField(
            value = vm.memoryDraft,
            onValueChange = { vm.memoryDraft = it },
            label = { Text("MEMORY.md" + if (ui.memoryTokens > 0) " (~${ui.memoryTokens} tokens)" else "") },
            modifier = Modifier.fillMaxWidth(),
            minLines = 6,
            maxLines = 12,
            enabled = !ui.memorySaving,
        )
        Spacer(Modifier.height(8.dp))
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(
                onClick = { vm.refreshMemory() },
                enabled = ui.paired && !ui.memorySaving && !ui.memoryLoading,
            ) { Text("Reload") }
            Button(
                onClick = { vm.commitMemory() },
                enabled = ui.paired && !ui.memorySaving && !ui.memoryLoading,
            ) {
                Text(if (ui.memorySaving) "Saving…" else "Save memory")
            }
        }
    }
}

/** One journal display category; matches the gateway's filename classifier. */
private data class JournalCategory(val kind: String, val title: String, val icon: String)

@Composable
private fun JournalFilterChip(label: String, selected: Boolean, onClick: () -> Unit) {
    FilterChip(
        selected = selected,
        onClick = onClick,
        label = { Text(label) },
    )
}

/**
 * Browses the desktop's Journal folder: entries newest-first, grouped by
 * category (daily summaries vs the phone's edge-session digests), tap to
 * read, the trash icon to delete (with confirmation).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun JournalSheet(vm: ChatViewModel) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    var confirmDelete by remember { mutableStateOf<String?>(null) }

    // The gateway classifies each digest: "daily" (the desktop's day
    // summaries), "sync" (what the phone wrote while it was away), or
    // anything else hand-made. The chips filter, the section headers group.
    val journalCategories = listOf(
        JournalCategory("daily", "Daily summaries", "\uD83D\uDCC5"),
        JournalCategory("sync", "Phone sessions", "\uD83D\uDCF1"),
        JournalCategory("other", "Other", "\uD83D\uDCDD"),
    )

    ModalBottomSheet(onDismissRequest = { vm.hideJournal() }) {
        Column(
            Modifier
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 20.dp, vertical = 8.dp),
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                // Back returns to the settings menu, which replaced this sheet.
                IconButton(onClick = { vm.hideJournal(); vm.showModelPicker() }) {
                    Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
                }
                Text("Journal", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                TextButton(onClick = { vm.refreshJournal() }) { Text("Refresh") }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                JournalFilterChip("All", ui.journalKindFilter == "", onClick = { vm.setJournalKindFilter("") })
                journalCategories.take(2).forEach { cat ->
                    JournalFilterChip(
                        cat.title,
                        selected = ui.journalKindFilter == cat.kind,
                        onClick = { vm.setJournalKindFilter(cat.kind) },
                    )
                }
            }
            Spacer(Modifier.height(8.dp))
            val visibleFiles = ui.journalFiles?.let { all ->
                if (ui.journalKindFilter.isEmpty()) {
                    all
                } else {
                    all.filter { it.kind == ui.journalKindFilter }
                }
            }
            when {
                ui.journalLoading && visibleFiles == null -> {
                    Spacer(Modifier.height(8.dp))
                    Text("Loading entries…", style = MaterialTheme.typography.bodySmall)
                }
                visibleFiles == null -> Text(
                    "Pair with the desktop gateway to browse the journal.",
                    style = MaterialTheme.typography.bodyMedium,
                )
                visibleFiles.isEmpty() -> Text(
                    if (ui.journalKindFilter.isEmpty()) "No journal entries yet."
                    else "No entries in this category yet.",
                    style = MaterialTheme.typography.bodyMedium,
                )
                else -> journalCategories.forEach { cat ->
                    val files = visibleFiles.filter { it.kind == cat.kind }
                    if (files.isNotEmpty()) {
                        Text(
                            "${cat.icon}  ${cat.title} (${files.size})",
                            style = MaterialTheme.typography.labelLarge,
                            color = MaterialTheme.colorScheme.primary,
                            modifier = Modifier.padding(top = 10.dp, bottom = 4.dp),
                        )
                        files.forEach { file ->
                            val open = ui.journalOpen == file.name
                            Row(
                                Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 4.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column(
                                    Modifier
                                        .weight(1f)
                                        .clip(RoundedCornerShape(8.dp))
                                        .clickable { vm.toggleJournalEntry(file.name) },
                                ) {
                                    Text(
                                        file.name,
                                        style = MaterialTheme.typography.bodyMedium,
                                        color = if (open) {
                                            MaterialTheme.colorScheme.primary
                                        } else {
                                            MaterialTheme.colorScheme.onSurface
                                        },
                                    )
                                    Text(
                                        file.kind + " · " + file.sizeBytes.toString() + " B",
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                IconButton(onClick = { confirmDelete = file.name }) {
                                    Icon(
                                        Icons.Filled.Delete,
                                        contentDescription = "Delete " + file.name,
                                        tint = MaterialTheme.colorScheme.error,
                                    )
                                }
                            }
                            if (open) {
                                Card(
                                    shape = RoundedCornerShape(10.dp),
                                    colors = CardDefaults.cardColors(
                                        containerColor = MaterialTheme.colorScheme.surfaceVariant,
                                    ),
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(bottom = 8.dp),
                                ) {
                                    Text(
                                        ui.journalContent ?: "…",
                                        style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                                        modifier = Modifier.padding(12.dp),
                                    )
                                }
                            }
                        }
                    }
                }
            }
            Spacer(Modifier.height(16.dp))
        }
    }

    val doomed = confirmDelete
    if (doomed != null) {
        AlertDialog(
            onDismissRequest = { confirmDelete = null },
            title = { Text("Delete $doomed?") },
            text = { Text("This permanently deletes the entry from the desktop's Journal folder. Journal entries already summarised into memory are not affected.") },
            confirmButton = {
                TextButton(
                    onClick = {
                        confirmDelete = null
                        vm.deleteJournalEntry(doomed)
                    },
                ) { Text("Delete", color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = {
                TextButton(onClick = { confirmDelete = null }) { Text("Cancel") }
            },
        )
    }
}

@Composable
private fun DataSection(vm: ChatViewModel) {
    var confirmClear by remember { mutableStateOf(false) }
    Column {
        OutlinedButton(
            onClick = { confirmClear = true },
            modifier = Modifier.fillMaxWidth(),
        ) { Text("Clear conversation context") }
    }

    if (confirmClear) {
        AlertDialog(
            onDismissRequest = { confirmClear = false },
            title = { Text("Clear the conversation?") },
            text = {
                Text(
                    "Deletes this phone's conversation and asks the desktop to delete the " +
                        "turns it stored for this device. Anything still waiting to sync is " +
                        "sent first, so it still reaches the journal. Journal entries are kept.\n\n" +
                        "Use this when earlier bad replies keep showing up in the model's output."
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        confirmClear = false
                        vm.clearContext()
                        vm.hideModelPicker()
                    },
                ) { Text("Clear") }
            },
            dismissButton = {
                TextButton(onClick = { confirmClear = false }) { Text("Cancel") }
            },
        )
    }
}

// Reasoning choices for the desktop model, mirroring the desktop shell's two
// selects. The empty value is "engine default" and must send nothing.
private val REMOTE_THINKING_OPTIONS = listOf("" to "Engine default", "on" to "On", "off" to "Off")
private val REMOTE_EFFORT_OPTIONS = listOf(
    "" to "Template default",
    "xhigh" to "Extra high",
    "medium" to "Medium",
    "low" to "Low",
)

/** Everything in a tool group, as the clipboard sees it. */
private fun toolGroupText(steps: List<ChatViewModel.ToolStep>): String =
    steps.joinToString("\n") { step ->
        if (step.detail.isEmpty()) step.label else step.label + ": " + step.detail
    }

/**
 * A run of tool calls folded into one bubble.
 *
 * Ten chips down the side of the cover display used to push the reply itself off
 * screen, so the group stays a single line until it is tapped open. The header
 * keeps the count, any failures, and the most recent step, which is all the
 * feedback a streaming turn needs.
 */
@Composable
private fun ToolGroupCard(
    bubble: ChatViewModel.Bubble,
    images: Map<String, android.graphics.Bitmap?>,
    onZoom: (String) -> Unit,
    onLongPress: () -> Unit,
    onSaveImage: (String) -> Unit,
) {
    var expanded by rememberSaveable(bubble.id) { mutableStateOf(false) }
    val count = bubble.steps.size
    val failed = bubble.steps.count { it.failed }
    val header = buildString {
        append(if (count == 1) "1 tool call" else "$count tool calls")
        append(
            when (failed) {
                0 -> ""
                1 -> " · 1 failed"
                else -> " · $failed failed"
            },
        )
        if (!expanded) bubble.steps.lastOrNull()?.let { append(" · " + it.label) }
    }

    Card(
        shape = RoundedCornerShape(14.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceVariant),
        border = BorderStroke(
            1.dp,
            if (failed > 0) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.outlineVariant,
        ),
        modifier = Modifier
            .widthIn(max = 520.dp)
            .pointerInput(bubble.id) {
                // One detector owns both gestures; a `clickable` child would fight
                // the long-press that opens the copy/delete menu.
                detectTapGestures(
                    onTap = { expanded = !expanded },
                    onLongPress = { onLongPress() },
                )
            },
    ) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    header,
                    style = MaterialTheme.typography.labelLarge,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    color = if (failed > 0) MaterialTheme.colorScheme.error
                    else MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.weight(1f),
                )
                Icon(
                    if (expanded) Icons.Filled.KeyboardArrowUp else Icons.Filled.KeyboardArrowDown,
                    contentDescription = if (expanded) "Collapse tool calls" else "Expand tool calls",
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            if (expanded) {
                bubble.steps.forEachIndexed { index, step ->
                    Column(Modifier.padding(top = if (index == 0) 10.dp else 8.dp)) {
                        Text(
                            step.label,
                            style = MaterialTheme.typography.labelMedium,
                            color = if (step.failed) MaterialTheme.colorScheme.error
                            else MaterialTheme.colorScheme.onSurface,
                        )
                        if (step.detail.isNotEmpty()) {
                            Text(
                                step.detail,
                                style = MaterialTheme.typography.bodySmall
                                    .copy(fontFamily = FontFamily.Monospace),
                                maxLines = 6,
                                overflow = TextOverflow.Ellipsis,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            }
            bubble.steps.mapNotNull { it.imagePath }.distinct().forEach { path ->
                MessageImage(path, images[path], onZoom = { onZoom(path) }, onSave = { onSaveImage(path) })
            }
        }
    }
}

@Composable
private fun BubbleRow(
    bubble: ChatViewModel.Bubble,
    images: Map<String, android.graphics.Bitmap?>,
    onDelete: () -> Unit,
    onSaveImage: (String) -> Unit,
) {
    // Long-press opens a small menu. Copy alone used to be the whole gesture, but
    // deleting a message the model keeps re-reading needs an escape hatch that is
    // not buried in Settings.
    val clipboard = LocalClipboardManager.current
    val context = LocalContext.current
    var menuOpen by remember(bubble.id) { mutableStateOf(false) }
    var confirmDelete by remember(bubble.id) { mutableStateOf(false) }
    var zoomed by remember(bubble.id) { mutableStateOf<String?>(null) }
    val deletable = !bubble.streaming
    val copyText = if (bubble.role == "tools") toolGroupText(bubble.steps) else bubble.text
    val copyable = copyText.isNotBlank() && deletable
    val menuModifier = if (deletable) {
        Modifier.pointerInput(bubble.id) {
            detectTapGestures(onLongPress = { menuOpen = true })
        }
    } else {
        Modifier
    }
    // The stored message keeps `[[images/…]]` markers; the prose reads better
    // without them, and the pictures get their own row underneath.
    val refs = ImageRefs.refs(bubble.text)
    val prose = if (refs.isEmpty()) bubble.text else ImageRefs.strip(bubble.text)

    val fromUser = bubble.role == "user"
    Row(
        Modifier.fillMaxWidth(),
        horizontalArrangement = if (fromUser) Arrangement.End else Arrangement.Start,
    ) {
        // The menu is anchored to the bubble itself so it drops where the finger
        // was, rather than at the far edge of the row.
        Box {
            if (bubble.role == "tools") {
                ToolGroupCard(
                    bubble = bubble,
                    images = images,
                    onZoom = { zoomed = it },
                    onLongPress = { if (deletable) menuOpen = true },
                    onSaveImage = onSaveImage,
                )
            } else {
                Card(
                    shape = RoundedCornerShape(14.dp),
                    colors = CardDefaults.cardColors(
                        containerColor = if (fromUser) {
                            MaterialTheme.colorScheme.primary
                        } else {
                            MaterialTheme.colorScheme.surfaceVariant
                        },
                    ),
                    modifier = Modifier.widthIn(max = 520.dp).then(menuModifier),
                ) {
                    Column(Modifier.padding(12.dp)) {
                        if (bubble.thinking.isNotEmpty()) {
                            // The live reasoning stream: presentational, dimmed, and
                            // deliberately kept out of the reply text.
                            Text(
                                bubble.thinking,
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                modifier = Modifier.padding(bottom = 6.dp),
                            )
                        }
                        if (bubble.streaming && prose.isEmpty() && bubble.thinking.isEmpty()) {
                            Text("...", style = MaterialTheme.typography.bodyMedium)
                        } else {
                            MessageBody(prose)
                        }
                        if (refs.isNotEmpty()) {
                            refs.forEach { path ->
                                MessageImage(
                                    path,
                                    images[path],
                                    onZoom = { zoomed = path },
                                    onSave = { onSaveImage(path) },
                                )
                            }
                        }
                    }
                }
            }
            zoomed?.let { path ->
                images[path]?.let { bitmap ->
                    ImageDialog(bitmap, onDismiss = { zoomed = null })
                }
            }
            DropdownMenu(expanded = menuOpen, onDismissRequest = { menuOpen = false }) {
                DropdownMenuItem(
                    text = { Text("Copy") },
                    enabled = copyable,
                    onClick = {
                        menuOpen = false
                        clipboard.setText(AnnotatedString(copyText))
                        Toast.makeText(context, "copied to clipboard", Toast.LENGTH_SHORT).show()
                    },
                )
                DropdownMenuItem(
                    text = { Text("Delete") },
                    onClick = {
                        menuOpen = false
                        confirmDelete = true
                    },
                )
            }
        }
    }

    if (confirmDelete) {
        // Deleting takes the whole exchange, not just this bubble, because the
        // store and the sync protocol both key on turns — say so before it goes.
        AlertDialog(
            onDismissRequest = { confirmDelete = false },
            title = { Text("Delete this exchange?") },
            text = {
                Text(
                    "Removes this message together with its reply and any tool steps, " +
                        "here and on the desktop. The desktop is told immediately, or " +
                        "as soon as you reconnect if it is offline."
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        confirmDelete = false
                        onDelete()
                    },
                ) { Text("Delete") }
            },
            dismissButton = {
                TextButton(onClick = { confirmDelete = false }) { Text("Cancel") }
            },
        )
    }
}

/**
 * One bubble's prose: plain text, or text with GFM tables rendered as real
 * tables. Only table markup is interpreted (mirrored on desktop); anything
 * else — including anything inside a fenced code block — is shown verbatim.
 */
@Composable
private fun MessageBody(text: String) {
    if (!Markdown.mayContainMarkdown(text)) {
        Text(text, style = MaterialTheme.typography.bodyMedium)
        return
    }
    val segments = remember(text) { Markdown.parse(text) }
    segments.forEach { segment ->
        when (segment) {
            is Segment.Text -> if (segment.text.isNotEmpty()) {
                Text(segment.text, style = MaterialTheme.typography.bodyMedium)
            }
            is Segment.Table -> MessageTable(segment.header, segment.rows)
        }
    }
}

/** Spaces of breathing room on each side of a cell's content. */
internal const val TABLE_PAD = 2

/** Longest cell that keeps its own line; longer ones wrap at this width. */
internal const val TABLE_WRAP = 24

/**
 * The padded ASCII-art layout: one list of screen rows, each row a list of
 * monospace cells already padded to its column width, plus the logical data
 * row each screen row belongs to (0 = header). Wrapped cells contribute
 * several screen rows that share one data row, so zebra striping can follow
 * the data row instead of flickering per screen line.
 */
internal data class PaddedTable(val rows: List<List<String>>, val rowIndexes: List<Int>)

/**
 * Builds the padded monospace table.
 *
 * Every column is as wide as its longest cell — in characters, which in a
 * monospace font is also its width — plus [TABLE_PAD] spaces on each side,
 * and every cell is padded to that width, so content lines up exactly like
 * a plain-text table. Cells longer than [TABLE_WRAP] wrap at that width so
 * one huge cell cannot stretch the table off the screen.
 *
 * Pure function, no composition and no pixel measurement: the character grid
 * *is* the layout, which is why it cannot drift the way measured layouts do.
 */
internal fun paddedTable(header: List<String>, rows: List<List<String>>): PaddedTable {
    fun contentWidth(text: String) = minOf(text.length, TABLE_WRAP)
    val widths = IntArray(header.size) { col ->
        var widest = contentWidth(header[col])
        rows.forEach { row ->
            widest = maxOf(widest, contentWidth(row.getOrNull(col).orEmpty()))
        }
        widest + TABLE_PAD * 2
    }

    /**
     * One cell's screen lines: content up to [TABLE_WRAP] chars, hard-wrapped
     * into lines of that width, then padded to the column width.
     */
    fun cellLines(text: String, width: Int): List<String> {
        if (text.length <= TABLE_WRAP) {
            return listOf(text.padEnd(width))
        }
        return text.windowed(TABLE_WRAP, TABLE_WRAP, partialWindows = true).map { piece ->
            piece.padEnd(width)
        }
    }

    val out = mutableListOf<List<String>>()
    val owners = mutableListOf<Int>()
    // Header row: headers stay on one line (they are short by nature); a
    // longer one is truncated rather than wrapping into phantom rows.
    out += header.mapIndexed { col, cell ->
        cell.take(widths[col]).padEnd(widths[col])
    }
    owners += 0
    rows.forEachIndexed { dataIndex, row ->
        val cells = header.indices.map { col ->
            cellLines(row.getOrNull(col).orEmpty(), widths[col])
        }
        val height = cells.maxOf { it.size }
        for (line in 0 until height) {
            out += header.indices.map { col -> cells[col].getOrNull(line) ?: " ".repeat(widths[col]) }
            // Every screen line of a wrapped cell keeps the data-row id, so
            // striping follows the row, not the line.
            owners += dataIndex + 1
        }
    }
    return PaddedTable(out, owners)
}

/**
 * Renders a GFM table as monospace ASCII art; see [paddedTable] for the
 * layout rules. This composable only draws the grid: the header line is
 * tinted, body lines zebra-striped.
 */
@Composable
private fun MessageTable(header: List<String>, rows: List<List<String>>) {
    val mono = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace)
    val headBg = MaterialTheme.colorScheme.surfaceContainerHighest
    val surface = MaterialTheme.colorScheme.surface
    val zebra = MaterialTheme.colorScheme.surfaceContainerLow
    val grid = remember(header, rows) { paddedTable(header, rows) }

    Column(
        Modifier
            .fillMaxWidth()
            .padding(vertical = 6.dp)
            .horizontalScroll(rememberScrollState()),
    ) {
        grid.rows.forEachIndexed { lineIndex, cells ->
            // The data-row id decides the stripe, so a wrapped cell's extra
            // lines stay the same colour as the row they belong to.
            val dataRow = grid.rowIndexes.getOrElse(lineIndex) { lineIndex }
            val isHeader = dataRow == 0
            Row {
                cells.forEach { cell ->
                    val background = when {
                        isHeader -> headBg
                        dataRow % 2 == 0 -> surface
                        else -> zebra
                    }
                    Box(Modifier.background(background)) {
                        Text(
                            cell,
                            style = mono,
                            color = MaterialTheme.colorScheme.onSurface,
                        )
                    }
                }
            }
        }
    }
}

/**
 * One picture attached to a message.
 *
 * A path the app cannot fetch — offline, or deleted on the desktop — degrades to
 * the reference as text, which is exactly what the model is shown in that case.
 */
@Composable
private fun MessageImage(
    path: String,
    bitmap: android.graphics.Bitmap?,
    onZoom: () -> Unit,
    onSave: (() -> Unit)? = null,
) {
    if (bitmap == null) {
        Text(
            path,
            style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        return
    }
    Column(Modifier.padding(top = 6.dp)) {
        Image(
            bitmap = bitmap.asImageBitmap(),
            contentDescription = path,
            contentScale = ContentScale.Fit,
            modifier = Modifier
                .widthIn(max = 260.dp)
                .heightIn(max = 260.dp)
                .clip(RoundedCornerShape(10.dp))
                .pointerInput(path) { detectTapGestures(onTap = { onZoom() }) },
        )
        if (onSave != null) {
            TextButton(
                onClick = onSave,
                contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
            ) {
                Icon(
                    Icons.Filled.Download,
                    contentDescription = null,
                    modifier = Modifier.size(14.dp),
                )
                Spacer(Modifier.width(4.dp))
                Text("Save", style = MaterialTheme.typography.labelSmall)
            }
        }
    }
}

/**
 * Tap a picture to see it fill the screen; tap anywhere to close.
 *
 * Full-screen rather than an AlertDialog: generated pictures are often small
 * (512–1024 px), and an AlertDialog widths-constraining the content leaves them
 * looking like thumbnails. The scrim swallows taps, so any tap dismisses.
 */
@Composable
private fun ImageDialog(bitmap: android.graphics.Bitmap, onDismiss: () -> Unit) {
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Box(
            Modifier
                .fillMaxSize()
                .background(Color.Black.copy(alpha = 0.92f))
                .pointerInput(Unit) { detectTapGestures(onTap = { onDismiss() }) },
            contentAlignment = Alignment.Center,
        ) {
            Image(
                bitmap = bitmap.asImageBitmap(),
                contentDescription = null,
                contentScale = ContentScale.Fit,
                modifier = Modifier.fillMaxSize(),
            )
        }
    }
}

/**
 * Thumbnails waiting in the composer, with the picture count still free.
 *
 * Nothing is shown until an upload has produced a path, so a picture that failed
 * to leave the phone never looks like it was sent.
 */
@Composable
private fun AttachmentStrip(attachments: List<ChatViewModel.Attachment>, onRemove: (String) -> Unit) {
    if (attachments.isEmpty()) return
    Row(
        Modifier
            .fillMaxWidth()
            .padding(bottom = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        attachments.forEach { item ->
            Box(Modifier.size(56.dp)) {
                if (item.uploading || item.preview == null) {
                    Card(
                        shape = RoundedCornerShape(8.dp),
                        modifier = Modifier.fillMaxSize(),
                    ) {
                        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                            CircularProgressIndicator(Modifier.size(18.dp))
                        }
                    }
                } else {
                    Image(
                        bitmap = item.preview.asImageBitmap(),
                        contentDescription = item.name,
                        contentScale = ContentScale.Crop,
                        modifier = Modifier
                            .fillMaxSize()
                            .clip(RoundedCornerShape(8.dp)),
                    )
                }
                IconButton(
                    onClick = { onRemove(item.id) },
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .size(20.dp)
                        .background(MaterialTheme.colorScheme.scrim.copy(alpha = 0.6f), CircleShape),
                ) {
                    Text("×", color = Color.White, style = MaterialTheme.typography.labelLarge)
                }
            }
        }
    }
}

