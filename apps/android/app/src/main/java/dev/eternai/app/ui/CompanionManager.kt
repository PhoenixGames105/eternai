package dev.eternai.app.ui

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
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
) {
    var companions by remember { mutableStateOf(registry.list()) }
    var activeId by remember { mutableStateOf(registry.activeId(prefs)) }
    var showCreateForm by remember { mutableStateOf(false) }
    var showRenameForm by remember { mutableStateOf<CompanionRegistry.CompanionInfo?>(null) }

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
                        onDuplicate = { /* TODO: duplicate UI */ },
                        onDelete = if (companion.id == CompanionRegistry.DEFAULT_ID) null else {
                            {
                                registry.delete(prefs, companion)
                                companions = registry.list()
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
                registry.create(prefs, id, name)
                companions = registry.list()
                showCreateForm = false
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