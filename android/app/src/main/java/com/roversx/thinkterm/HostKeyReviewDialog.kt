package com.roversx.thinkterm

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.SecureFlagPolicy

/// A stopped connection cannot be approved here. The old host stays
/// unchanged until a verified draft with its own login is saved.
@Composable
internal fun HostKeyReviewDialog(
    store: HostStore,
    review: HostKeyReview,
    onClose: () -> Unit,
    isCurrent: () -> Boolean = { true },
    onKept: (Host) -> Unit = {},
) {
    var entered by remember(review) { mutableStateOf("") }
    var confirmed by remember(review) { mutableStateOf<String?>(null) }
    var edit by remember(review) { mutableStateOf<HostKeyEdit?>(null) }
    var failed by remember(review) { mutableStateOf(false) }
    val fingerprint = review.received ?: entered.trim()
    val other = review.suggestion(fingerprint, store.hosts)
    val sameLogin = other?.user == review.source.user
    val current = review.current(store.hosts) && (review.source.knownHost != null || other != null)
    val valid = HostKeyReview.valid(fingerprint) && fingerprint != review.source.knownHost
    val editing = edit
    if (editing != null) {
        Dialog(
            onDismissRequest = onClose,
            properties = DialogProperties(usePlatformDefaultWidth = false, securePolicy = SecureFlagPolicy.SecureOn),
        ) {
            Surface(Modifier.fillMaxSize()) {
                HostEditScreen(
                    store = store, host = editing.draft, verification = editing, onCancel = onClose,
                    onSave = { draft, secret, passphrase ->
                        val saved = if (isCurrent()) store.keepVerified(editing, draft, secret, passphrase) else null
                        if (saved == null) {
                            failed = true
                        } else {
                            if (!editing.adding) Sessions.replacedHostKey(saved, review.source, store)
                            onKept(saved)
                            onClose()
                        }
                    },
                )
            }
        }
        if (failed) {
            AlertDialog(
                onDismissRequest = { failed = false },
                text = { Text(tr("hostkey.unsaved")) },
                confirmButton = { TextButton(onClick = { failed = false }) { Text(tr("ok")) } },
            )
        }
        return
    }

    AlertDialog(
        onDismissRequest = onClose,
        title = { Text(tr(if (review.jump) "hostkey.jump" else "f.hostkey")) },
        text = {
            Column(
                modifier = Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Text(review.source.display, style = MaterialTheme.typography.titleMedium)
                Text(review.source.hostname + ":" + review.source.port)
                if (review.received != null) {
                    Text(tr("hostkey.stopped"), color = MaterialTheme.colorScheme.error)
                }
                if (current && other != null) {
                    Text(tr("hostkey.match"), style = MaterialTheme.typography.labelLarge)
                    Text(other.display, style = MaterialTheme.typography.titleMedium)
                    Text(hostLine(store, other))
                    Text(tr("hostkey.usematch"))
                }
                review.source.knownHost?.let {
                    Text(tr("hostkey.previous"), style = MaterialTheme.typography.labelLarge)
                    SelectionContainer { Text(it, fontFamily = FontFamily.Monospace) }
                }
                if (review.received == null) {
                    OutlinedTextField(
                        value = entered, onValueChange = { entered = it; confirmed = null },
                        label = { Text(tr("hostkey.received")) }, placeholder = { Text("SHA256:…") },
                        modifier = Modifier.fillMaxWidth(),
                        textStyle = MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace),
                    )
                } else {
                    Text(tr("hostkey.received"), style = MaterialTheme.typography.labelLarge)
                    SelectionContainer { Text(fingerprint, fontFamily = FontFamily.Monospace) }
                }
                when {
                    !current -> Text(tr("hostkey.stale"))
                    sameLogin -> Unit
                    !valid -> if (fingerprint.isNotEmpty()) Text(tr("hostkey.invalid"))
                    confirmed != fingerprint -> Text(tr("hostkey.verify"))
                    else -> Text(tr("hostkey.separate"))
                }
            }
        },
        confirmButton = {
            when {
                !current || sameLogin -> TextButton(onClick = onClose) { Text(tr("done")) }
                !valid -> Unit
                confirmed != fingerprint -> TextButton(onClick = { confirmed = fingerprint }) {
                    Text(tr("hostkey.verified"))
                }
                else -> Column {
                    TextButton(onClick = { edit = HostKeyEdit(review, fingerprint, adding = true) }) {
                        Text(tr("hostkey.another"))
                    }
                    TextButton(onClick = { edit = HostKeyEdit(review, fingerprint, adding = false) }) {
                        Text(tr("hostkey.replace"), color = MaterialTheme.colorScheme.error)
                    }
                }
            }
        },
        dismissButton = {
            if (current && !sameLogin) TextButton(onClick = onClose) { Text(tr("cancel")) }
        },
    )
}
