package dev.eternai.app.ui

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import dev.eternai.app.data.CompanionRegistry
import dev.eternai.app.data.Prefs

/**
 * Bottom sheet for companion management: list, create, rename, delete, duplicate.
 * The default companion cannot be deleted. Duplicating copies personality but
 * starts with fresh memory and chat (the user's choice during duplication).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun CompanionManagerSheet(
    onDismiss: () -> Unit,
    prefs: Prefs,
    registry: CompanionRegistry,
    onCompanionChanged: () -> Unit,
    onSelect: (String) -> Unit,
    onPublish: (id: String, name: String, personality: String) -> Unit = { _, _, _ -> },
    /**
     * Duplicates the companion on the gateway (personality, transcript,
     * memory); the local registry edit is the caller's.
     */
    onDuplicate: (sourceId: String, id: String, name: String, copyMemory: Boolean) -> Unit = { _, _, _, _ -> },
    /** Reconciles the local list with the gateway's before the user acts. */
    onOpen: () -> Unit = {},
    /** Deletes the companion on the gateway; the registry edit is local. */
    onDelete: (id: String) -> Unit = {},
) {
    var companions by remember { mutableStateOf(registry.list()) }
    var activeId by remember { mutableStateOf(registry.activeId(prefs)) }
    var showCreateForm by remember { mutableStateOf(false) }
    var showRenameForm by remember { mutableStateOf<CompanionRegistry.CompanionInfo?>(null) }
    var showDuplicateForm by remember { mutableStateOf<CompanionRegistry.CompanionInfo?>(null) }

    // Pull the gateway's view once on open, then repaint the list when that
    // pull settles so a desktop-side create/delete shows up without a reopen.
    LaunchedEffect(Unit) {
        onOpen()
        delay(1500)
        companions = registry.list()
        activeId = registry.activeId(prefs)
    }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(16.dp)
        ) {
            Text("Companions", style = MaterialTheme.typography.headlineSmall)
            Spacer(Modifier.height(16.dp))

            LazyColumn(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                items(companions) { companion ->
                    CompanionRow(
                        companion = companion,
                        isActive = companion.id == activeId,
                        onSelect = {
                            // Persist the choice, then let the caller rebuild
                            // context (VM switch) so sync follows the companion.
                            registry.setActive(prefs, companion.id)
                            activeId = companion.id
                            onSelect(companion.id)
                            onDismiss()
                        },
                        onRename = { showRenameForm = companion },
                        onDuplicate = { showDuplicateForm = companion },
                        onDelete = if (companion.id == CompanionRegistry.DEFAULT_ID) null else {
                            {
                                registry.delete(prefs, companion)
                                companions = registry.list()
                                if (activeId == companion.id) activeId = registry.activeId(prefs)
                                // Gateway delete and, if needed, the context
                                // fallback run in the background.
                                onDelete(companion.id)
                                onCompanionChanged()
                            }
                        },
                    )
                }
            }

            Spacer(Modifier.height(16.dp))

            Button(
                onClick = { showCreateForm = true },
                modifier = Modifier.fillMaxWidth()
            ) {
                Icon(Icons.Default.Add, contentDescription = null)
                Spacer(Modifier.width(8.dp))
                Text("New companion")
            }

            Spacer(Modifier.height(8.dp))
        }
    }

    if (showCreateForm) {
        CreateCompanionDialog(
            onDismiss = { showCreateForm = false },
            onCreate = { id, name ->
                val companion = registry.create(prefs, id, name)
                onPublish(companion.id, companion.name, companion.personality)
                companions = registry.list()
                showCreateForm = false
                // Creating implies the user wants to talk to the new companion;
                // activate it so turns are recorded and synced under its id
                // instead of silently continuing the previous one.
                registry.setActive(prefs, companion.id)
                activeId = companion.id
                onSelect(companion.id)
                onDismiss()
            }
        )
    }

    showDuplicateForm?.let { source ->
        DuplicateCompanionDialog(
            source = source,
            onDismiss = { showDuplicateForm = null },
            onDuplicate = { id, name, copyMemory ->
                val companion = registry.create(
                    prefs,
                    id,
                    name,
                    personality = prefs.personalityFor(source.id),
                    copyFrom = if (copyMemory) source else null,
                )
                onPublish(companion.id, companion.name, companion.personality)
                // The gateway copy carries the personality and transcript the
                // local duplicate would otherwise miss (the source's history
                // lives on the desktop, not in this phone's directory). The
                // local create already stamped the personality pref, so its
                // sync timestamp wins and the gateway does not clobber it.
                onDuplicate(source.id, companion.id, companion.name, copyMemory)
                companions = registry.list()
                showDuplicateForm = null
                // Same as create: the duplicate becomes the active companion.
                registry.setActive(prefs, companion.id)
                activeId = companion.id
                onSelect(companion.id)
                onDismiss()
            }
        )
    }

    showRenameForm?.let { companion ->
        RenameCompanionDialog(
            companion = companion,
            onDismiss = { showRenameForm = null },
            onRename = { newName ->
                registry.rename(companion, newName)
                companions = registry.list()
                showRenameForm = null
            }
        )
    }
}

@Composable
private fun CompanionRow(
    companion: CompanionRegistry.CompanionInfo,
    isActive: Boolean,
    onSelect: () -> Unit,
    onRename: () -> Unit,
    onDuplicate: () -> Unit,
    onDelete: (() -> Unit)?,
) {
    Card(
        onClick = onSelect,
        colors = CardDefaults.cardColors(
            containerColor = if (isActive) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surface
        )
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(12.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(companion.name, style = MaterialTheme.typography.titleMedium)
                if (isActive) {
                    Text("(active)", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
            IconButton(onClick = onRename) {
                Icon(Icons.Default.Edit, contentDescription = "Rename")
            }
            IconButton(onClick = onDuplicate) {
                Icon(Icons.Default.ContentCopy, contentDescription = "Duplicate")
            }
            if (onDelete != null) {
                IconButton(onClick = onDelete) {
                    Icon(Icons.Default.Delete, contentDescription = "Delete")
                }
            }
        }
    }
}

@Composable
private fun CreateCompanionDialog(
    onDismiss: () -> Unit,
    onCreate: (id: String, name: String) -> Unit,
) {
    var name by remember { mutableStateOf("") }
    var id by remember { mutableStateOf("") }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("New companion") },
        text = {
            Column {
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("Name") },
                    singleLine = true
                )
                Spacer(Modifier.height(8.dp))
                OutlinedTextField(
                    value = id,
                    onValueChange = { id = it.lowercase().filter { c -> c.isLetterOrDigit() || c == '-' || c == '_' } },
                    label = { Text("ID (lowercase, no spaces)") },
                    singleLine = true
                )
            }
        },
        confirmButton = {
            TextButton(
                onClick = { onCreate(id, name) },
                enabled = id.isNotBlank() && name.isNotBlank()
            ) {
                Text("Create")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel")
            }
        }
    )
}

/**
 * Duplicate dialog: new id and name, plus an opt-in to copy the source's
 * memory and journal files. The duplicate starts as a separate conversation;
 * nothing is copied automatically.
 */
@Composable
private fun DuplicateCompanionDialog(
    source: CompanionRegistry.CompanionInfo,
    onDismiss: () -> Unit,
    onDuplicate: (id: String, name: String, copyMemory: Boolean) -> Unit,
) {
    var name by remember { mutableStateOf("${source.name} copy") }
    var id by remember { mutableStateOf("${source.id}-copy") }
    var copyMemory by remember { mutableStateOf(false) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Duplicate ${source.name}") },
        text = {
            Column {
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("Name") },
                    singleLine = true
                )
                Spacer(Modifier.height(8.dp))
                OutlinedTextField(
                    value = id,
                    onValueChange = { id = it.lowercase().filter { c -> c.isLetterOrDigit() || c == '-' || c == '_' } },
                    label = { Text("ID (lowercase, no spaces)") },
                    singleLine = true
                )
                Spacer(Modifier.height(8.dp))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Checkbox(checked = copyMemory, onCheckedChange = { copyMemory = it })
                    Text("Copy memory and journal", style = MaterialTheme.typography.bodyMedium)
                }
            }
        },
        confirmButton = {
            TextButton(
                onClick = { onDuplicate(id, name, copyMemory) },
                enabled = id.isNotBlank() && name.isNotBlank()
            ) {
                Text("Duplicate")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel")
            }
        }
    )
}

@Composable
private fun RenameCompanionDialog(
    companion: CompanionRegistry.CompanionInfo,
    onDismiss: () -> Unit,
    onRename: (newName: String) -> Unit,
) {
    var name by remember { mutableStateOf(companion.name) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Rename companion") },
        text = {
            OutlinedTextField(
                value = name,
                onValueChange = { name = it },
                label = { Text("Name") },
                singleLine = true
            )
        },
        confirmButton = {
            TextButton(
                onClick = { onRename(name) },
                enabled = name.isNotBlank()
            ) {
                Text("Rename")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel")
            }
        }
    )
}