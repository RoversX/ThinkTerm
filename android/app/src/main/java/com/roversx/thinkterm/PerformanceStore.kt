package com.roversx.thinkterm

import android.util.AtomicFile
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/// Accessed on a single background queue. Encode only the new interval on
/// each checkpoint. One line per sample lets an interrupted or old recording
/// lose a row without making the rest unreadable.
internal class PerformanceStore(directory: File) {
    private val file = AtomicFile(File(directory, "performance-history-v1.jsonl"))
    private val rows = ArrayDeque<Entry>()
    private var bytes = 0
    private var loaded = false
    private var pending = 0
    var hostBase = 0
        private set

    private data class Entry(val sample: PerformanceSample, val line: ByteArray)

    private fun encode(sample: PerformanceSample): ByteArray = JSONObject().apply {
        put("time", sample.time)
        put("interval", JSONObject(sample.interval))
        put("timeline", JSONArray(sample.timeline.map { JSONObject(it) }))
        put("workers", JSONObject(sample.workers))
        put("hosts", JSONArray(sample.hosts.map { JSONObject(it) }))
        put("events", JSONArray(sample.events.map { JSONObject(it) }))
    }.toString().toByteArray()

    private fun decode(line: String): PerformanceSample {
        fun row(value: JSONObject): PerformanceRow =
            value.keys().asSequence().associateWith { key -> value.getString(key) }
        val value = JSONObject(line)
        fun table(key: String, limit: Int): List<PerformanceRow> {
            val array = value.getJSONArray(key)
            require(array.length() <= limit)
            return List(array.length()) { row(array.getJSONObject(it)) }
        }
        val sample = PerformanceSample(
            value.getLong("time"), row(value.getJSONObject("interval")), table("timeline", 16),
            row(value.getJSONObject("workers")), table("hosts", PerformanceTrace.LIMIT),
            table("events", PerformanceTrace.LIMIT * 48),
        )
        require(sample.seconds.isFinite() && sample.seconds > 0 && sample.cpu.isFinite() && sample.cpu >= 0)
        require(sample.timeline.isNotEmpty() && sample.page.isNotEmpty())
        return sample
    }

    private fun append(entry: Entry) {
        rows.addLast(entry)
        bytes += entry.line.size + 1
        while (rows.size > PerformanceSample.LIMIT || bytes > MAX_BYTES) {
            bytes -= rows.removeFirst().line.size + 1
        }
    }

    private fun trim(now: Long): Boolean =
        rows.removeAll {
            val old = now - it.sample.time !in 0..PerformanceSample.DAY
            if (old) bytes -= it.line.size + 1
            old
        }

    fun load(now: Long = System.currentTimeMillis()): List<PerformanceSample> {
        if (!loaded) {
            loaded = true
            runCatching {
                file.openRead().use { input ->
                    if (input.channel.size() > MAX_BYTES) return@use
                    input.bufferedReader().forEachLine { line ->
                        val sample = runCatching { decode(line) }.getOrNull() ?: return@forEachLine
                        append(Entry(sample, line.toByteArray()))
                    }
                }
            }
            // New sessions never reuse a letter still in the file.
            for (row in rows) for (host in row.sample.hosts) {
                val label = host["host"] ?: continue
                if (label.length in 1..5 && label.all { it in 'A'..'Z' }) {
                    hostBase = maxOf(hostBase, label.fold(0) { n, c -> n * 26 + (c - 'A') + 1 })
                }
            }
        }
        if (trim(now)) {
            pending++
            flush()
        }
        return rows.map { it.sample }
    }

    fun add(sample: PerformanceSample): List<PerformanceSample> {
        append(Entry(sample, encode(sample)))
        pending++
        if (rows.size == 1 || pending >= 5) flush()
        return load()
    }

    fun flush() {
        if (pending == 0) return
        trim(System.currentTimeMillis())
        val stream = runCatching { file.startWrite() }.getOrNull() ?: return
        try {
            for (entry in rows) {
                stream.write(entry.line)
                stream.write('\n'.code)
            }
            file.finishWrite(stream)
            pending = 0
        } catch (_: Exception) {
            file.failWrite(stream)
        }
    }

    fun clear(): Boolean {
        file.delete()
        if (file.baseFile.exists()) return false
        loaded = true
        pending = 0
        bytes = 0
        hostBase = 0
        rows.clear()
        return true
    }

    private companion object {
        const val MAX_BYTES = 2 * 1024 * 1024
    }
}
