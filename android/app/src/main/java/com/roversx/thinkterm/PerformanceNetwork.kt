package com.roversx.thinkterm

import org.json.JSONObject

/// The host is known by its in-memory model only. The core returns counters
/// and fixed categories through network_interval, never a copy of the log.
internal class PerformanceTrace(val number: Int) {
    private var visible: Boolean? = null
    private var dot: String? = null
    private val changes = mutableListOf<PerformanceRow>()
    private var omitted = 0

    fun observe(at: Long, shown: Boolean, color: String) {
        if (shown != visible) {
            if (visible != null || shown) record(at, "visible", if (shown) "yes" else "no")
            visible = shown
        }
        if (color != dot) {
            dot = color
            record(at, "dot", color)
        }
    }

    private fun record(at: Long, kind: String, detail: String) {
        val row = perfRow("+seconds" to perfSeconds(at), "event" to kind, "detail" to detail)
        if (changes.size == 16) {
            changes[15] = row
            omitted++
        } else changes.add(row)
    }

    fun drain(at: Long, raw: String, removed: Boolean = false): HostReading {
        if (removed) record(at, "removed", "")
        val reading = HostReading(number, at, visible == true, dot ?: "NA", raw, changes.toList(), omitted)
        changes.clear()
        omitted = 0
        return reading
    }

    companion object {
        const val LIMIT = 32
        fun label(number: Int): String {
            var n = number
            var text = ""
            do {
                text = ('A' + n % 26) + text
                n = n / 26 - 1
            } while (n >= 0)
            return text
        }
    }
}

/// Decoded off the UI thread. Pick out the individual columns so that an
/// unrelated field added to the core later cannot enter a recording.
internal class HostReading(
    val number: Int, val at: Long, val visible: Boolean, val dot: String,
    private val raw: String, private val changes: List<PerformanceRow>, private val omitted: Int,
) {
    fun decode(base: Int, events: MutableList<PerformanceRow>): PerformanceRow {
        val label = PerformanceTrace.label(number + base)
        val data = runCatching { JSONObject(raw) }.getOrNull()
        fun count(field: String) = (data?.opt(field) as? Number)?.toLong()
        fun duration(field: String) = count(field)?.let { perfDecimal(it / 1000.0, 3) }
        fun category(field: String) = data?.optString(field)?.takeIf { it in categories }
        val sent = count("sent")
        val lost = count("lost")
        val replies = count("replies") ?: 0
        val network = data?.optJSONArray("events")
        val all = changes.toMutableList()
        if (network != null) {
            for (i in 0 until minOf(network.length(), 32)) {
                val event = network.optJSONObject(i) ?: continue
                val offset = (at - event.optLong("age_ms", 0)).coerceIn(0L, at)
                all.add(perfRow(
                    "+seconds" to perfSeconds(offset),
                    "event" to event.optString("kind").takeIf { it in kinds },
                    "detail" to event.optString("detail").takeIf { it.isEmpty() || it in categories },
                    "duration_ms" to (event.opt("duration_ms") as? Number)?.toLong(),
                ))
            }
        }
        all.sortBy { it.getValue("+seconds").toDouble() }
        for (row in all) events.add(row + ("host" to label))
        return perfRow(
            "host" to label, "captured_at_s" to perfSeconds(at), "visible" to visible, "dot" to dot,
            "core_readiness" to category("readiness"), "unready_ms" to count("waiting_ms"),
            "transport" to category("transport"), "route" to category("route"), "ssh_route" to category("ssh_route"),
            "redials" to count("reconnects"), "mux_rx_B" to count("mux_rx"), "mux_tx_B" to count("mux_tx"),
            "chat_rx_B" to count("chat_rx"), "chat_tx_B" to count("chat_tx"), "upload_tx_B" to count("upload_tx"),
            "terminal_replies" to count("replies"),
            "terminal_mean_ms" to count("reply_us")?.takeIf { replies > 0 }?.let { perfDecimal(it / 1000.0 / replies, 3) },
            "terminal_max_ms" to duration("max_reply_us")?.takeIf { replies > 0 },
            "last_terminal_reply_age_ms" to count("last_reply_ms"), "mux_timeouts" to count("timeouts"),
            "chat" to (category("chat") ?: "none"), "chat_opening_ms" to count("opening_ms"),
            "quic_rtt_ms" to duration("rtt_us"), "quic_sent_packets" to sent, "quic_lost_packets" to lost,
            "quic_loss_percent" to if (sent != null && sent > 0 && lost != null) perfDecimal(100.0 * lost / sent, 3) else null,
            "events_omitted" to (omitted + (count("omitted") ?: 0)),
            "push_rx_B" to count("push_rx"), "get_lines_rx_B" to count("lines_rx"),
            "list_panes_rx_B" to count("layout_rx"), "list_panes_replies" to count("layout_replies"),
            "session_state_rx_B" to count("session_rx"), "session_state_replies" to count("session_replies"),
            "hidden_list_panes_requests" to count("hidden_layout_requests"),
            "hidden_session_state_requests" to count("hidden_session_requests"),
        )
    }

    private companion object {
        val kinds = setOf(
            "dial", "redial", "ssh", "quic", "ssh_path", "quic_failed", "ssh_failed", "quic_retired",
            "attached", "link_down", "attach_failed", "dial_failed", "disconnect", "readiness",
            "chat_open", "chat_exec_queued", "chat_first_event", "chat_ready", "chat_failed", "chat_close",
        )
        val categories = setOf(
            "system", "tailnet", "jump", "quic", "ssh", "down", "offline", "attaching", "ready", "unobserved",
            "mux_wait", "chat_wait", "opening", "dial", "receipt", "no_stream", "no_reply", "host_key", "auth", "chat_error",
            "timeout", "unavailable", "refused", "unreachable", "dns", "missing_cli", "no_server", "version",
            "reset", "closed", "dropped", "remote_exit", "other",
        )
    }
}
