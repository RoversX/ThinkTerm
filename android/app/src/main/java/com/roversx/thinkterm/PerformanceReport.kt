package com.roversx.thinkterm

import java.time.Instant
import java.util.Locale
import java.util.concurrent.atomic.AtomicLong

internal typealias PerformanceRow = Map<String, String>
internal fun perfRow(vararg fields: Pair<String, Any?>): PerformanceRow =
    fields.associate { (key, value) -> key to (value?.toString() ?: "NA") }

internal fun perfDecimal(value: Double, places: Int = 2): String = String.format(Locale.ROOT, "%." + places + "f", value)
internal fun perfSeconds(ms: Long): String = perfDecimal(ms / 1000.0, 3)
internal fun perfTailnetState(state: String) = when (state) {
    "off", "failed", "starting", "connected", "needs_login", "needs_approval" -> state
    else -> "unknown"
}

internal data class PerformanceSample(
    val time: Long,
    val interval: PerformanceRow,
    val timeline: List<PerformanceRow>,
    val workers: PerformanceRow,
    val hosts: List<PerformanceRow>,
    val events: List<PerformanceRow>,
) {
    // Kept with the in-memory sample, never exported. Wall time alone
    // can repeat after the device clock changes.
    val timelineKey = nextKey.getAndIncrement()
    val cpu get() = interval.getValue("cpu_percent").toDouble()
    val seconds get() = interval.getValue("seconds").toDouble()
    val pss get() = interval["pss_MiB"]?.toIntOrNull()
    val page get() = interval.getValue("interval")

    companion object {
        private val nextKey = AtomicLong()
        const val LIMIT = 240
        const val DAY = 86_400_000L

        fun recent(samples: List<PerformanceSample>, now: Long) =
            samples.filter { now - it.time in 0..DAY }.takeLast(LIMIT)

        /// Recording may start before Compose registers its first page.
        /// Keep the original timestamps and any keyboard or network changes.
        fun resolveInitialPage(timeline: MutableList<PerformanceRow>, page: String): PerformanceRow? {
            if (page == "unclassified" || timeline.isEmpty() || timeline.any { it["page"] != "unclassified" }) return null
            for (i in timeline.indices) timeline[i] = timeline[i] + ("page" to page)
            return timeline.last() - "+seconds"
        }

        fun intervalLabel(timeline: List<PerformanceRow>, omitted: Int): String {
            val last = timeline.lastOrNull() ?: return "unclassified"
            val page = last.getValue("page")
            if (omitted > 0 || timeline.any { it["page"] != page ||
                (page == "chat" && it["agent_state"] != last["agent_state"]) }) return "mixed"
            return if (page == "chat") "chat/" + last.getValue("agent_state") else page
        }

        fun mean(samples: List<PerformanceSample>): Double =
            if (samples.isEmpty()) 0.0 else samples.sumOf { it.cpu * it.seconds } / samples.sumOf { it.seconds }
    }
}

/// Same table layout and interval references as the iOS report. The compact
/// form can also be expanded by ios/tools/expand-performance.py.
internal object PerformanceReport {
    private const val CLIP_LIMIT = 320_000
    private val interval = ("time,seconds,cpu_percent,pss_MiB,thermal,page_at_end,reconnecting,tailnet_enabled," +
        "terminal_frames,mux_rx_B,mux_tx_B,app_build,chat_rx_B,chat_tx_B,upload_tx_B,chat_snapshots,reply_updates," +
        "chat_rows,low_power,memory_warnings,interval,main_thread_cpu_percent,foreground_segment_start,interval_end_reason," +
        "connected_sessions_at_end,reconnecting_sessions_at_end,visible_session_reconnecting_at_end,ready_sessions_at_end," +
        "visible_session_ready_at_end,network_hosts_omitted,chat_scroll_ms,view_refreshes,transitions_omitted").split(',')
    private val timeline = "+seconds,page,agent_state,network,reconnecting,tailnet_enabled,thermal,low_power,charging,tailnet_state,keyboard_visible".split(',')
    private val workers = listOf("residual_cpu_percent") + PerformanceThreads.roles.flatMap { role ->
        listOf("cpu_percent", "seen_at_end", "newly_seen", "no_longer_seen").map { role + "_" + it }
    }
    private val hosts = ("host,captured_at_s,visible,dot,core_readiness,unready_ms,transport,route,ssh_route,redials," +
        "mux_rx_B,mux_tx_B,chat_rx_B,chat_tx_B,upload_tx_B,terminal_replies,terminal_mean_ms,terminal_max_ms," +
        "last_terminal_reply_age_ms,mux_timeouts,chat,chat_opening_ms,quic_rtt_ms,quic_sent_packets,quic_lost_packets," +
        "quic_loss_percent,events_omitted,push_rx_B,get_lines_rx_B,list_panes_rx_B,list_panes_replies," +
        "session_state_rx_B,session_state_replies,hidden_list_panes_requests,hidden_session_state_requests").split(',')
    private val events = "+seconds,host,event,detail,duration_ms".split(',')

    /// Leave room in the clipboard transaction for UTF-16 and system
    /// metadata. Keep whole intervals and state any omission in the report.
    fun copy(samples: List<PerformanceSample>, system: String): String {
        var kept = samples
        while (kept.isNotEmpty()) {
            val text = render(kept, system, samples.size - kept.size)
            if (text.length <= CLIP_LIMIT) return text
            val count = (kept.size.toLong() * CLIP_LIMIT / text.length).toInt().coerceIn(1, kept.size)
            if (kept.size == 1) break
            kept = kept.takeLast(count.coerceAtMost(kept.size - 1))
        }
        return ""
    }

    private fun render(samples: List<PerformanceSample>, system: String, skipped: Int): String = buildString {
        val peak = samples.maxBy { it.cpu }
        val memory = samples.mapNotNull { it.pss }.maxOrNull()?.toString() ?: "NA"
        appendLine("ThinkTerm Android foreground performance | Android $system")
        if (skipped > 0) appendLine("Clipboard size limit. Omitted $skipped older intervals.")
        appendLine("CPU (100% = one core): mean " + perfDecimal(PerformanceSample.mean(samples)) +
            "%, peak interval " + peak.cpu + "% at " + Instant.ofEpochMilli(peak.time) + " (" + peak.page + ")")
        appendLine("Peak sampled PSS: $memory MiB. PSS and worker CPU are sampled off the UI thread.")
        appendLine("UTC times mark interval ends. Offsets are seconds from interval start. Mixed intervals have no per-page CPU attribution.")
        appendLine("Chat scroll time includes animated scrolling. View refreshes count new core view revisions read by the UI across all sessions.")
        appendLine("Mux bytes are payloads over SSH or QUIC. Chat and upload bytes are SSH channel payloads. Transport overhead is excluded.")
        appendLine("Reconnecting covers any session. Connected counts attached sessions excluding lost links. Ready counts use the green sidebar dot.")
        for ((page, group) in samples.groupBy { it.page }.toSortedMap()) {
            val seconds = group.sumOf { it.seconds }
            fun rate(key: String) = group.sumOf { it.interval[key]?.toLongOrNull() ?: 0L } / seconds
            appendLine(page + ": " + perfDecimal(seconds, 1) + " s, CPU " + perfDecimal(PerformanceSample.mean(group)) +
                "%, " + perfDecimal(rate("terminal_frames"), 1) + " terminal fps, mux RX/TX " +
                perfDecimal(rate("mux_rx_B") / 1024) + "/" + perfDecimal(rate("mux_tx_B") / 1024) + " KiB/s")
        }
        appendLine("Compact v1. # identifies an interval by its UTC end. After | headers give defaults (1-based position.name=value including #), rows override them (name=value). No carryover. NA means unavailable.")
        fun table(header: List<String>, keep: Set<String>, prefix: String = "", get: (PerformanceSample) -> List<PerformanceRow>) {
            val rows = samples.flatMapIndexed { i, sample -> get(sample).map { (i + 1) to it } }
            if (rows.isEmpty()) return
            val defaults = linkedMapOf<String, String>()
            for (key in header) {
                if (key in keep) continue
                val counts = rows.groupingBy { it.second[key] ?: "NA" }.eachCount()
                val best = counts.maxBy { it.value }
                // Omit a column only when its saved cells pay for the header and overrides.
                if (best.value * (best.key.length + 1) > (rows.size - best.value) * (key.length + 3) + 10) {
                    defaults[key] = best.key
                }
            }
            val varying = header.filterNot { it in defaults }
            append(prefix).append("#,").append(varying.joinToString(","))
            if (defaults.isNotEmpty()) append(" | ").append(defaults.entries.joinToString(",") { (key, value) ->
                (header.indexOf(key) + 2).toString() + "." + key + "=" + value
            })
            appendLine()
            for ((number, row) in rows) {
                append('#').append(number)
                for (key in varying) {
                    append(',')
                    val value = row[key] ?: "NA"
                    if (key == "+seconds" && value != "NA") append('+')
                    append(value)
                }
                var separator = " | "
                for ((key, default) in defaults) {
                    val value = row[key] ?: "NA"
                    if (value != default) {
                        append(separator).append(key).append('=').append(value)
                        separator = ","
                    }
                }
                appendLine()
            }
        }
        table(interval, setOf("time", "seconds", "cpu_percent", "pss_MiB", "page_at_end", "interval", "main_thread_cpu_percent")) {
            listOf(it.interval + ("time" to Instant.ofEpochMilli(it.time).toString()))
        }
        table(timeline, setOf("+seconds", "page", "agent_state"), "Timeline: ") { it.timeline }
        appendLine("Worker CPU: only threads seen at both endpoints are attributed. Residual includes short-lived and unclassified work. Unavailable worker readings are NA.")
        table(workers, setOf("residual_cpu_percent")) { listOf(it.workers) }
        appendLine("Network by anonymous host. Letters identify sessions within a run. Unobserved hosts have no active readiness check.")
        appendLine("Routes describe the connection at capture. QUIC RTT is for the current path. Packet and loss counts are cumulative for this connection. Redials, replies and bytes cover the interval.")
        appendLine("Push, GetLines, ListPanes and session state bytes count whole mux frames when decoded. Push excludes pings and pongs. Reply columns exclude pushes.")
        appendLine("Hidden requests count ListPanes and session state queries queued while neither the terminal nor its list was visible.")
        table(hosts, setOf("host", "captured_at_s", "dot", "core_readiness", "mux_rx_B", "mux_tx_B")) { it.hosts }
        appendLine("Network events use seconds from interval start. Transport and attach timings start at dial. Chat timings start at opening. Readiness durations cover observed waits.")
        table(events, events.toSet()) { it.events }
    }
}
