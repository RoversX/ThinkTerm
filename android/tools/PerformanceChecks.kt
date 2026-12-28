package com.roversx.thinkterm

/// JVM checks. Compile with PerformanceReport.kt and PerformanceThreads.kt,
/// then pipe the output through ios/tools/expand-performance.py.
fun main() {
    // Field 2 can contain spaces and parentheses. No raw thread name
    // should survive parsing, even if it contains a known name.
    fun stat(name: String, start: Long, user: Long, system: Long): String =
        "7 ($name) S 0 0 0 0 0 0 0 0 0 0 $user $system 0 0 0 0 0 0 $start 0 0"
    fun thread(start: Long, ticks: Long) = checkNotNull(PerformanceThreads.parse(stat("thinkterm-net", start, ticks, 8)))
    check(PerformanceThreads.parse(stat("example (thinkterm-net)", 1, 0, 0)) == null)
    check(PerformanceThreads.parse("7 (thinkterm-core) S") == null)
    check(PerformanceThreads.parse(stat("quic-1", 1, 20, 7))?.ticks == 27L)
    check(PerformanceThreads.parse(stat("tailnet-holder", 1, 0, 0))?.role == "holder")
    val before = PerformanceThreads.Reading(5, listOf(thread(200, 3)))
    val after = PerformanceThreads.Reading(2005, listOf(thread(200, 53)))
    val reused = PerformanceThreads.Reading(2005, listOf(thread(300, 103)))
    check(PerformanceThreads.interval(null, after, 100).isEmpty())
    check(PerformanceThreads.interval(before, after, 0).isEmpty())
    val workers = PerformanceThreads.interval(before, after, 100)
    check(workers["ssh_cpu_percent"] == "25.00")
    val changes = PerformanceThreads.interval(before, reused, 100)
    check(changes["ssh_cpu_percent"] == "0.00")
    check(changes["ssh_newly_seen"] == "1" && changes["ssh_no_longer_seen"] == "1")

    check(perfTailnetState("needs_approval") == "needs_approval")
    check(perfTailnetState("needs_login") == "needs_login")
    check(perfTailnetState("other") == "unknown")
    val idle = perfRow("page" to "chat", "agent_state" to "idle", "keyboard_visible" to false,
        "tailnet_state" to perfTailnetState("needs_approval"), "+seconds" to "0.000")
    val typing = idle + ("keyboard_visible" to "true")
    val working = idle + ("agent_state" to "working")
    val server = idle + ("page" to "serverStatus")
    check(PerformanceSample.intervalLabel(listOf(idle, typing), 0) == "chat/idle")
    check(PerformanceSample.intervalLabel(listOf(idle, working), 0) == "mixed")
    check(PerformanceSample.intervalLabel(listOf(idle, server), 0) == "mixed")
    check(PerformanceSample.intervalLabel(listOf(server), 0) == "serverStatus")
    check(PerformanceSample.intervalLabel(listOf(idle, idle), 1) == "mixed")
    val unknown = idle + ("page" to "unclassified")
    val first = mutableListOf(unknown, unknown + mapOf("keyboard_visible" to "true", "+seconds" to "0.017"))
    check(PerformanceSample.resolveInitialPage(first, "diagnostics")?.get("keyboard_visible") == "true")
    check(first.first()["+seconds"] == "0.000" && first.last()["+seconds"] == "0.017")
    check(PerformanceSample.intervalLabel(first, 0) == "diagnostics")
    first.add(unknown)
    check(PerformanceSample.resolveInitialPage(first, "settings") == null)
    check(PerformanceSample.intervalLabel(first, 0) == "mixed")

    val now = 2 * PerformanceSample.DAY
    fun sample(time: Long, seconds: Int, cpu: Int) = PerformanceSample(
        time, perfRow("cpu_percent" to cpu, "seconds" to seconds, "page_at_end" to "chat",
            "interval" to "chat/idle", "main_thread_cpu_percent" to null, "low_power" to false),
        listOf(idle), workers,
        listOf(perfRow("host" to "A", "dot" to "green", "mux_rx_B" to 1234)),
        listOf(perfRow("host" to "A", "+seconds" to "0.011", "event" to "attached", "detail" to "")),
    )
    val a = sample(now - 30000, 10, 10)
    val b = sample(now, 30, 30)
    check(PerformanceSample.mean(listOf(a, b)) == 25.0)
    check(PerformanceSample.recent(listOf(a.copy(time = 1), a, b, b.copy(time = now + 1)), now) == listOf(a, b))
    val resumed = PerformanceSample.recent(listOf(a, b), now + PerformanceSample.DAY)
    check(resumed.single() === b)
    check(PerformanceSample.recent(resumed, now + PerformanceSample.DAY + 1).isEmpty())
    val rows = PerformanceSample.recent(List(300) { sample(now - 299000 + it * 1000, 1, 10) }, now)
    check(rows.size == 240 && rows.last().time == now)
    val retained = PerformanceSample.recent(rows + sample(now, 1, 10), now)
    check(retained.map { it.timelineKey }.distinct().size == 240)
    check(retained.dropLast(1).map { it.timelineKey } == rows.drop(1).map { it.timelineKey })
    val report = PerformanceReport.copy(rows.dropLast(1) + b.copy(interval = b.interval + ("low_power" to "true")), "test")
    check("Compact v1." in report && "low_power=false" in report && "low_power=true" in report)
    check("needs_approval" in report)
    check("host,A" !in report && "thinkterm-net" !in report)
    check("NA" in report)
    val full = b.copy(events = List(100) { b.events.first() })
    val clipped = PerformanceReport.copy(List(240) { full }, "test")
    check(clipped.length in 1..320000 && "Omitted" in clipped)
    print(report)
}
