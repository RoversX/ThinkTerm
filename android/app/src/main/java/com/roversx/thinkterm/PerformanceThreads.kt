package com.roversx.thinkterm

import java.io.File

/// Only a recognized role and CPU ticks leave the parser. A thread ID can
/// be reused between snapshots, so match its start tick as well.
internal object PerformanceThreads {
    val roles = listOf("tailnet", "holder", "ssh", "core", "quic", "async_io")
    data class Thread(val id: Int, val start: Long, val role: String, val ticks: Long)
    data class Reading(val at: Long, val threads: List<Thread>)

    fun parse(stat: String): Thread? {
        val begin = stat.indexOf('(')
        val end = stat.lastIndexOf(')')
        if (begin < 1 || end <= begin || end + 2 >= stat.length) return null
        val name = stat.substring(begin + 1, end)
        val role = when {
            name == "thinkterm-core" -> "core"
            name == "thinkterm-net" -> "ssh"
            name == "tailnet-holder" -> "holder"
            name == "tailnet" -> "tailnet"
            name.startsWith("quic-") && name.drop(5).toIntOrNull() != null -> "quic"
            name == "async-io" -> "async_io"
            else -> return null
        }
        // Fields after comm start with state (3), utime/stime are 14/15.
        val fields = stat.substring(end + 2).split(' ', limit = 21)
        if (fields.size < 20) return null
        val user = fields[11].toLongOrNull() ?: return null
        val system = fields[12].toLongOrNull() ?: return null
        return Thread(
            stat.substring(0, begin).trim().toIntOrNull() ?: return null,
            fields[19].toLongOrNull() ?: return null,
            role, user + system,
        )
    }

    /// Read only this process, off the UI thread, at interval boundaries.
    /// On a device that restricts procfs, leave worker CPU unavailable.
    fun read(at: Long): Reading? {
        val files = File("/proc/self/task").listFiles() ?: return null
        if (files.isEmpty() || files.size > 512) return null
        val threads = mutableListOf<Thread>()
        var readable = false
        for (dir in files) {
            val stat = runCatching { File(dir, "stat").bufferedReader().use { it.readLine() } }.getOrNull() ?: continue
            readable = true
            parse(stat)?.let { threads.add(it) }
        }
        return if (readable) Reading(at, threads) else null
    }

    fun interval(before: Reading?, after: Reading?, hz: Long): Map<String, String> {
        if (before == null || after == null || hz <= 0 || after.at <= before.at) return emptyMap()
        val previous = before.threads.associateBy { it.id }
        return buildMap {
            for (role in roles) {
                val current = after.threads.filter { it.role == role }
                var matched = 0
                var ticks = 0L
                for (thread in current) {
                    val old = previous[thread.id] ?: continue
                    if (old.role != role || old.start != thread.start || old.ticks > thread.ticks) continue
                    matched++
                    ticks += thread.ticks - old.ticks
                }
                put(role + "_cpu_percent", perfDecimal(100_000.0 * ticks / hz / (after.at - before.at)))
                put(role + "_seen_at_end", current.size.toString())
                put(role + "_newly_seen", (current.size - matched).toString())
                put(role + "_no_longer_seen", (before.threads.count { it.role == role } - matched).toString())
            }
        }
    }
}
