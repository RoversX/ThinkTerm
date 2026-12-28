package com.roversx.thinkterm

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.os.Build
import android.os.PersistableBundle
import android.widget.Toast
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.text.DateFormat
import java.util.Date

@Composable
internal fun PerformanceSection(timeline: () -> Unit) {
    val context = LocalContext.current
    val colors = groupedColors()
    val scope = rememberCoroutineScope()
    val history = PerformanceHistory
    val samples = history.samples
    var confirming by remember { mutableStateOf(false) }
    var copying by remember { mutableStateOf<Job?>(null) }
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { history.load() }
    LaunchedEffect(copied) {
        if (copied) {
            delay(2000)
            copied = false
        }
    }
    Group(title = tr("perf.title"), footer = tr("perf.foot")) {
        SwitchRow(tr("perf.record"), history.enabled, onChange = history::setRecording)
        if (samples.isNotEmpty()) {
            GroupRow {
                RowTitle(tr("perf.mean"))
                RowValue(perfDecimal(PerformanceSample.mean(samples), 1) + "%")
            }
            GroupRow {
                RowTitle(tr("perf.peak"))
                RowValue(perfDecimal(samples.maxOf { it.cpu }, 1) + "%")
            }
            samples.mapNotNull { it.pss }.maxOrNull()?.let { memory ->
                GroupRow {
                    RowTitle(tr("perf.memory"))
                    RowValue("$memory MiB PSS")
                }
            }
            GroupRow(onClick = timeline) {
                RowTitle(tr("perf.timeline"))
                RowValue(samples.size.toString())
                RowChevron()
            }
            GroupRow(onClick = {
                if (copying == null) copying = scope.launch {
                    val text = withContext(Dispatchers.Default) {
                        val sdk = Build.VERSION.SDK_INT.toString()
                        PerformanceReport.copy(PerformanceSample.recent(samples, System.currentTimeMillis()), "API $sdk")
                    }
                    copied = runCatching {
                        check(text.isNotEmpty())
                        val clip = ClipData.newPlainText(tr("perf.title"), text)
                        clip.description.extras = PersistableBundle().apply {
                            putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
                        }
                        checkNotNull(context.getSystemService(ClipboardManager::class.java)).setPrimaryClip(clip)
                    }.isSuccess
                    copying = null
                    if (!copied) Toast.makeText(context, tr("perf.copy.failed"), Toast.LENGTH_SHORT).show()
                }
            }) {
                RowTitle(tr(if (copied) "copied" else "perf.copy"), color = colors.accent)
                if (copying != null) RowValue("…")
            }
        } else if (history.enabled) {
            GroupRow { RowTitle(tr("perf.wait"), color = colors.secondary) }
        }
        GroupRow(onClick = { confirming = true }) { RowTitle(tr("perf.clear"), color = colors.destructive) }
    }
    if (confirming) AlertDialog(
        onDismissRequest = { confirming = false },
        title = { Text(tr("perf.clear.confirm")) },
        confirmButton = {
            TextButton(onClick = {
                confirming = false
                copying?.cancel()
                copying = null
                copied = false
                history.clear { ok ->
                    if (!ok) Toast.makeText(context, tr("perf.clear.failed"), Toast.LENGTH_SHORT).show()
                }
            }) { Text(tr("delete"), color = colors.destructive) }
        },
        dismissButton = { TextButton(onClick = { confirming = false }) { Text(tr("cancel")) } },
    )
}

@Composable
internal fun PerformanceTimeline(back: () -> Unit) {
    val samples = PerformanceHistory.samples
    val colors = groupedColors()
    val foot = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding()
    val date = remember { DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.MEDIUM) }
    GroupedPage(tr("perf.timeline"), onBack = back, scroll = false) {
        LazyColumn(contentPadding = PaddingValues(bottom = foot + 24.dp)) {
            itemsIndexed(samples.asReversed(), key = { _, sample -> sample.timelineKey }) { index, sample ->
                var open by remember { mutableStateOf(index == 0) }
                Group {
                    GroupRow(onClick = { open = !open }) {
                        Column(Modifier.weight(1f).padding(vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                            Text(date.format(Date(sample.time)), color = colors.primary, fontWeight = FontWeight.SemiBold)
                            val memory = sample.pss?.let { " · $it MiB PSS" }.orEmpty()
                            Text(perfDecimal(sample.cpu, 1) + "% CPU · " + perfDecimal(sample.seconds, 1) + " s" + memory, color = colors.primary)
                            val last = sample.timeline.last()
                            val page = if (sample.page == "mixed") tr("perf.mixed") else PerformancePage.title(last["page"])
                            Text(page + " · " + network(last["network"]), color = colors.secondary)
                        }
                        DesktopIcon("chevron-down", Modifier.rotate(if (open) 180f else 0f), size = 16.dp, tint = colors.secondary)
                    }
                    if (open) {
                        GroupRow {
                            Column(Modifier.fillMaxWidth().padding(vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(5.dp)) {
                                val interval = sample.interval
                                interval.measured("main_thread_cpu_percent")?.let {
                                    Detail(tr("perf.main", it).replace("%%", "%"))
                                }
                                for ((i, event) in sample.timeline.withIndex()) {
                                    Detail("+" + event["+seconds"] + " s  " + label(event, sample.timeline.getOrNull(i - 1)))
                                }
                                interval.measured("transitions_omitted")?.takeIf { it != "0" }?.let { Detail(tr("perf.omitted", it)) }
                                Detail(tr("perf.updates", interval["chat_snapshots"] ?: "0", interval["reply_updates"] ?: "0"))
                                Detail(tr("perf.activity", perfSeconds(interval["chat_scroll_ms"]?.toLongOrNull() ?: 0L), interval["view_refreshes"] ?: "0"))
                                Detail(tr("perf.net.summary", interval["ready_sessions_at_end"] ?: "0", interval["connected_sessions_at_end"] ?: "0"))
                                interval.measured("network_hosts_omitted")?.takeIf { it != "0" }?.let { Detail(tr("perf.net.omitted", it)) }
                            }
                        }
                        for (host in sample.hosts) HostDetails(host, sample.events)
                    }
                }
            }
        }
    }
}

@Composable
private fun Detail(text: String) {
    Text(text, color = groupedColors().secondary, fontSize = 14.sp, lineHeight = 19.sp)
}

private fun PerformanceRow.measured(key: String) = this[key]?.takeUnless { it == "NA" || it.isEmpty() }

private fun network(value: String?) = when (value) {
    "wifi" -> "Wi-Fi"
    "cellular" -> tr("perf.cellular")
    "wired" -> tr("perf.wired")
    "other" -> tr("perf.othernet")
    "offline" -> tr("offline")
    else -> tr("perf.unknown")
}

private fun label(row: PerformanceRow, last: PerformanceRow?) = buildList {
    add(PerformancePage.title(row["page"]))
    when (row["agent_state"]) {
        "idle" -> add(tr("st.idle"))
        "working" -> add(tr("st.running"))
        "connecting" -> add(tr("connecting"))
        "streaming" -> add(tr("perf.streaming"))
        "blocked" -> add(tr("perf.blocked"))
        "problem" -> add(tr("perf.problem"))
    }
    if (last?.get("network") != row["network"]) add(network(row["network"]))
    if (last?.get("thermal") != row["thermal"]) add(tr("perf.thermal") + " " + row["thermal"])
    if (last?.get("charging") != row["charging"]) add(tr("perf.charge") + " " + row["charging"])
    if (last?.get("tailnet_state") != row["tailnet_state"] || last?.get("tailnet_enabled") != row["tailnet_enabled"]) {
        add("Tailscale " + if (row["tailnet_enabled"] == "true") row["tailnet_state"] else tr("off"))
    }
    for ((key, title) in listOf("low_power" to "perf.lowpower", "reconnecting" to "reconnect")) {
        if (last?.get(key) != row[key] && (last != null || row[key] == "true")) {
            add(tr(title) + " " + tr(if (row[key] == "true") "perf.on" else "off"))
        }
    }
    val keyboard = row.measured("keyboard_visible")
    if (keyboard != null && keyboard != last?.get("keyboard_visible")) add(tr(if (keyboard == "true") "keyboard.show" else "keyboard.hide"))
}.joinToString(" · ")

private fun term(value: String?) = when (value) {
    null, "", "NA", "other" -> tr("perf.unknown")
    "ssh", "quic", "dns" -> value.uppercase()
    "jump" -> tr("f.jump")
    "offline" -> tr("offline")
    "disconnect" -> tr("conn.disconnected")
    else -> tr("perf.net." + value)
}

@Composable
private fun HostDetails(host: PerformanceRow, events: List<PerformanceRow>) {
    val name = host["host"] ?: return
    var open by remember(name) { mutableStateOf(false) }
    GroupRow(onClick = { open = !open }) {
        Column(Modifier.weight(1f).padding(vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            val title = buildList {
                add(tr("perf.net.host", name))
                if (host["visible"] == "true") add(tr("perf.net.yes"))
                host.measured("transport")?.let { add(term(it)) }
                host.measured("route")?.let { add(term(it)) }
            }
            Text(title.joinToString(" · "), fontWeight = FontWeight.Medium, color = groupedColors().primary)
            Detail(term(host["dot"]) + " · " + term(host["core_readiness"]))
            Detail(tr("perf.net.counts", host["redials"] ?: "0", host["mux_timeouts"] ?: "0"))
            if (open) {
                if (host["transport"] == "quic") Detail(term("ssh_path") + " · " + term(host["ssh_route"]))
                Detail("Mux ↓ " + host["mux_rx_B"] + " B ↑ " + host["mux_tx_B"] + " B")
                Detail(tr("chat.open") + " ↓ " + host["chat_rx_B"] + " B ↑ " + host["chat_tx_B"] + " B")
                host.measured("upload_tx_B")?.takeIf { it != "0" }?.let { Detail(tr("perf.net.upload", "$it B")) }
                val layouts = host.measured("hidden_list_panes_requests")
                val sessions = host.measured("hidden_session_state_requests")
                if (layouts != null && sessions != null && (host["visible"] != "true" || layouts != "0" || sessions != "0")) {
                    Detail(tr("perf.net.hidden", layouts, sessions))
                }
                host.measured("terminal_mean_ms")?.let { Detail(tr("perf.net.latency", it, host["terminal_max_ms"] ?: "NA")) }
                host.measured("last_terminal_reply_age_ms")?.let { Detail(tr("perf.net.lastReply", it)) }
                host.measured("unready_ms")?.let { Detail(tr("perf.net.wait", it)) }
                val opening = host.measured("chat_opening_ms")
                if (opening != null) {
                    Detail(tr("perf.net.opening", opening))
                } else {
                    host.measured("chat")?.takeUnless { it == "none" }?.let {
                        Detail(tr("chat.open") + " · " + term(if (it == "opening") "dial" else it))
                    }
                }
                host.measured("quic_rtt_ms")?.let { Detail("QUIC RTT $it ms") }
                host.measured("quic_loss_percent")?.let { Detail(tr("perf.net.loss", it).replace("%%", "%")) }
                for (event in events) {
                    if (event["host"] != name) continue
                    val kind = event["event"]
                    val text = buildList {
                        if (kind != "visible" && kind != "readiness") add(term(kind))
                        event.measured("detail")?.let { add(term(it)) }
                        event.measured("duration_ms")?.let { add("$it ms") }
                    }
                    Detail("+" + event["+seconds"] + " s  " + text.joinToString(" · "))
                }
                host.measured("events_omitted")?.takeIf { it != "0" }?.let { Detail(tr("perf.omitted", it)) }
            }
        }
        DesktopIcon("chevron-down", Modifier.rotate(if (open) 180f else 0f), size = 16.dp, tint = groupedColors().secondary)
    }
}
