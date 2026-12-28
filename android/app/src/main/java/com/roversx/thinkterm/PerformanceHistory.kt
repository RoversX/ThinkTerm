package com.roversx.thinkterm

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.BatteryManager
import android.os.Debug
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.system.Os
import android.system.OsConstants
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.roversx.thinkterm.core.performanceCounters
import com.roversx.thinkterm.core.setPerformanceRecording
import java.util.WeakHashMap
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit

/// One foreground recorder for the process. The UI thread takes counter
/// snapshots only. No sampler wakes a terminal or asks a host for data.
internal object PerformanceHistory {
    private const val PERIOD = 30_000L
    private const val PREFERENCE = "performanceRecording"
    private val main = Handler(Looper.getMainLooper())
    private val io = ThreadPoolExecutor(1, 1, 30, TimeUnit.SECONDS, LinkedBlockingQueue()) { run ->
        Thread(run, "performance-io").apply { isDaemon = true }
    }.apply { allowCoreThreadTimeOut(true) }

    @SuppressLint("StaticFieldLeak")
    private lateinit var app: Context
    private lateinit var store: PerformanceStore
    private val preferences get() = app.getSharedPreferences("diagnostics", Context.MODE_PRIVATE)
    var enabled by mutableStateOf(false)
        private set
    var samples by mutableStateOf<List<PerformanceSample>>(emptyList())
        private set

    private class Reading {
        val at = SystemClock.elapsedRealtime()
        val cpu = Process.getElapsedCpuTime()
        val mainNS = Debug.threadCpuTimeNanos()
        val counters = performanceCounters()
    }

    private var resumed = 0
    private var first = true
    private var baseline: Reading? = null
    private var workerStart: PerformanceThreads.Reading? = null
    private val hz by lazy { runCatching { Os.sysconf(OsConstants._SC_CLK_TCK) }.getOrDefault(0L) }
    private var snapshots = 0
    private var replies = 0
    private var refreshes = 0
    private var warnings = 0
    private var scrollOwner: Any? = null
    private var scrollingSince = 0L
    private var scrolled = 0L
    private var network = "unknown"
    private var thermal = "unknown"
    private var charging = "unknown"
    private var lowPower = false
    private var keyboard: Boolean? = null
    private val pages = linkedMapOf<Any, PerformancePage>()
    private val timeline = mutableListOf<PerformanceRow>()
    private var lastContext: PerformanceRow? = null
    private var omitted = 0
    private var nextHost = 0
    private val traces = WeakHashMap<TerminalModel, PerformanceTrace>()
    private val closed = mutableListOf<HostReading>()
    private var hostsOmitted = 0

    fun init(context: Context) {
        if (::app.isInitialized) return
        app = context.applicationContext
        store = PerformanceStore(app.cacheDir)
        enabled = preferences.getBoolean(PREFERENCE, false)
        // Expire yesterday's recordings on the store queue even when
        // recording is off and Diagnostics is never opened again.
        load()
    }

    fun load() {
        io.execute { publish(store.load()) }
    }

    private fun publish(rows: List<PerformanceSample>) {
        main.post { samples = rows }
    }

    fun setRecording(value: Boolean) {
        if (enabled == value) return
        enabled = value
        preferences.edit().putBoolean(PREFERENCE, value).apply()
        if (value) {
            if (resumed > 0) start()
        } else {
            stop("recording_off")
            traces.clear()
            pages.clear()
            keyboard = null
        }
    }

    fun resume() {
        if (++resumed != 1 || !::app.isInitialized) return
        // The process may have spent a day in the background.
        if (samples.isNotEmpty()) load()
        if (enabled) start()
    }

    fun pause() {
        if (resumed > 0 && --resumed == 0) stop("inactive")
    }

    private val tick = object : Runnable {
        override fun run() {
            if (baseline == null) return
            sample("timer")
            main.postDelayed(this, PERIOD)
        }
    }

    private fun start() {
        if (baseline != null) return
        readSystem()
        reset()
        setPerformanceRecording(true)
        main.postDelayed(tick, PERIOD)
    }

    private fun reset() {
        val start = Reading()
        baseline = start
        first = true
        closed.clear()
        hostsOmitted = 0
        for (model in Sessions.all) {
            model.core.view("network_reset")
            traces[model] = PerformanceTrace(traces[model]?.number ?: nextHost++)
            trace(model, 0)
        }
        beginInterval()
        io.execute { workerStart = readWorkers(start.at) }
    }

    private fun beginInterval() {
        snapshots = 0
        replies = 0
        warnings = 0
        refreshes = 0
        scrolled = 0
        scrollingSince = baseline?.at ?: 0L
        omitted = 0
        timeline.clear()
        lastContext = null
        contextChanged(0L)
    }

    private fun stop(reason: String) {
        if (baseline == null) return
        main.removeCallbacks(tick)
        sample(reason)
        setPerformanceRecording(false)
        baseline = null
        scrollOwner = null
        timeline.clear()
        lastContext = null
        closed.clear()
        io.execute {
            workerStart = null
            store.flush()
        }
    }

    fun clear(done: (Boolean) -> Unit) {
        // The serialized delete follows all older checkpoints. Start a
        // new boundary now so no pre-clear bytes enter the next sample.
        io.execute {
            val ok = runCatching { store.clear() }.getOrDefault(false)
            main.post {
                if (ok) samples = emptyList()
                done(ok)
            }
        }
        traces.clear()
        nextHost = 0
        if (baseline != null) {
            main.removeCallbacks(tick)
            reset()
            main.postDelayed(tick, PERIOD)
        }
    }

    private fun readSystem() {
        val power = app.getSystemService(PowerManager::class.java)
        thermal = when (power?.currentThermalStatus) {
            PowerManager.THERMAL_STATUS_NONE -> "nominal"
            PowerManager.THERMAL_STATUS_LIGHT -> "light"
            PowerManager.THERMAL_STATUS_MODERATE -> "moderate"
            PowerManager.THERMAL_STATUS_SEVERE -> "severe"
            PowerManager.THERMAL_STATUS_CRITICAL -> "critical"
            PowerManager.THERMAL_STATUS_EMERGENCY -> "emergency"
            PowerManager.THERMAL_STATUS_SHUTDOWN -> "shutdown"
            else -> "unknown"
        }
        lowPower = power?.isPowerSaveMode == true
        val battery = runCatching { app.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED)) }.getOrNull()
        charging = when (battery?.getIntExtra(BatteryManager.EXTRA_STATUS, -1)) {
            BatteryManager.BATTERY_STATUS_FULL -> "full"
            BatteryManager.BATTERY_STATUS_CHARGING -> "charging"
            BatteryManager.BATTERY_STATUS_DISCHARGING -> "unplugged"
            BatteryManager.BATTERY_STATUS_NOT_CHARGING -> "not_charging"
            else -> "unknown"
        }
        network = runCatching {
            val manager = app.getSystemService(ConnectivityManager::class.java)
            val path = manager?.activeNetwork?.let { manager.getNetworkCapabilities(it) }
            when {
                path == null -> "offline"
                path.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
                path.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
                path.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "wired"
                else -> "other"
            }
        }.getOrDefault("unknown")
    }

    fun networkChanged() {
        if (baseline == null) return
        readSystem()
        contextChanged()
    }

    fun keyboardChanged(visible: Boolean) {
        keyboard = visible
        contextChanged()
    }

    fun show(owner: Any, page: PerformancePage?) {
        if (page == null) pages.remove(owner) else pages[owner] = page
        // Navigation can present and dismiss multiple screens in one pass.
        main.removeCallbacks(pageChanged)
        if (baseline != null) main.post(pageChanged)
    }

    private val pageChanged = Runnable { contextChanged() }

    private fun agent(model: TerminalModel?): String {
        if (model?.chatWith == null) return "none"
        val chat = model.chat ?: return "connecting"
        if (chat.writing.isNotEmpty()) return "streaming"
        return when (chat.state) {
            "idle", "working", "connecting", "blocked", "problem" -> chat.state
            else -> "unknown"
        }
    }

    fun contextChanged(offset: Long? = null) {
        val start = baseline ?: return
        val models = Sessions.all
        val visible = models.firstOrNull { it.isOnScreen }
        val level = pages.values.maxOfOrNull { it.level }
        // ON_PAUSE can remove the last marker before the final sample.
        // Keep the page we left without carrying it into the next resume.
        val page = pages.values.lastOrNull { it.level == level }?.wire
            ?: lastContext?.get("page")?.takeIf { resumed == 0 } ?: "unclassified"
        if (first && lastContext?.get("page") == "unclassified") {
            PerformanceSample.resolveInitialPage(timeline, page)?.let { lastContext = it }
        }
        val context = perfRow(
            "page" to page, "agent_state" to agent(visible), "network" to network,
            "reconnecting" to models.any { it.reconnecting }, "tailnet_enabled" to TailnetStore.enabled,
            "thermal" to thermal, "low_power" to lowPower, "charging" to charging,
            "tailnet_state" to perfTailnetState(TailnetStore.status.state), "keyboard_visible" to keyboard,
        )
        if (context == lastContext) return
        lastContext = context
        val event = context + ("+seconds" to perfSeconds(offset ?: (SystemClock.elapsedRealtime() - start.at)))
        if (timeline.size == 16) {
            timeline[15] = event
            omitted++
        } else timeline.add(event)
    }

    fun applied(model: TerminalModel, reply: Boolean) {
        if (baseline == null) return
        if (reply) replies++ else snapshots++
        if (model.isOnScreen && lastContext?.get("agent_state") != agent(model)) contextChanged()
    }

    fun refreshed() {
        if (baseline != null) refreshes++
    }

    fun memoryWarning() {
        if (baseline != null) warnings++
    }

    fun scroll(owner: Any, active: Boolean) {
        if (baseline == null) return
        if (active) {
            if (scrollOwner == null) scrollingSince = SystemClock.elapsedRealtime()
            scrollOwner = owner
        } else if (scrollOwner === owner) {
            scrolled += SystemClock.elapsedRealtime() - scrollingSince
            scrollOwner = null
        }
    }

    private fun trace(model: TerminalModel, at: Long): PerformanceTrace {
        val trace = traces.getOrPut(model) { PerformanceTrace(nextHost++) }
        trace.observe(at, model.isOnScreen, model.hostDotState().wire)
        return trace
    }

    fun hostChanged(model: TerminalModel) {
        val start = baseline ?: return
        if (model !in Sessions.all) return
        trace(model, SystemClock.elapsedRealtime() - start.at)
        contextChanged()
    }

    fun hostClosed(model: TerminalModel) {
        val start = baseline ?: return
        val at = SystemClock.elapsedRealtime() - start.at
        if (closed.size < PerformanceTrace.LIMIT) {
            closed.add(trace(model, at).drain(at, model.core.view("network_interval"), removed = true))
        } else hostsOmitted++
        traces.remove(model)
        contextChanged()
    }

    private val build by lazy {
        val info = runCatching { app.packageManager.getPackageInfo(app.packageName, 0) }.getOrNull()
            ?: return@lazy "NA"
        val version = info.versionName?.takeIf { it.matches(Regex("[0-9.]{1,32}")) } ?: "dev"
        version + " (" + info.longVersionCode + ")"
    }

    private fun readWorkers(at: Long): PerformanceThreads.Reading? {
        val now = SystemClock.elapsedRealtime()
        // A delayed background read must not charge another interval.
        if (now - at > 250) return null
        return runCatching { PerformanceThreads.read(now) }.getOrNull()
    }

    private fun sample(reason: String) {
        val start = baseline ?: return
        readSystem()
        val end = Reading()
        val ms = end.at - start.at
        if (ms < 1000 || end.cpu < start.cpu) return
        contextChanged(ms)
        val models = Sessions.all.sortedByDescending { it.isOnScreen }
        val visible = models.firstOrNull { it.isOnScreen }
        val hosts = models.map { trace(it, ms).drain(ms, it.core.view("network_interval")) } + closed
        val kept = hosts.take(PerformanceTrace.LIMIT)
        val moments = timeline.toList()
        val context = moments.last()
        val page = context.getValue("page")
        val interval = PerformanceSample.intervalLabel(moments, omitted)
        val cpu = 100.0 * (end.cpu - start.cpu) / ms
        val mainCPU = if (start.mainNS >= 0 && end.mainNS >= start.mainNS) (end.mainNS - start.mainNS) / (ms * 10_000.0) else null
        val a = start.counters
        val b = end.counters
        val time = System.currentTimeMillis()
        val row = perfRow(
            "seconds" to perfSeconds(ms), "cpu_percent" to perfDecimal(cpu), "thermal" to thermal,
            "page_at_end" to page, "reconnecting" to context["reconnecting"], "tailnet_enabled" to TailnetStore.enabled,
            "terminal_frames" to b.frames - a.frames, "mux_rx_B" to b.muxRx - a.muxRx, "mux_tx_B" to b.muxTx - a.muxTx,
            "chat_rx_B" to b.chatRx - a.chatRx, "chat_tx_B" to b.chatTx - a.chatTx, "upload_tx_B" to b.uploadTx - a.uploadTx,
            "chat_snapshots" to snapshots, "reply_updates" to replies, "chat_rows" to visible?.chat?.rows?.size,
            "low_power" to lowPower, "memory_warnings" to warnings, "interval" to interval,
            "main_thread_cpu_percent" to mainCPU?.let { perfDecimal(it) },
            "foreground_segment_start" to first, "interval_end_reason" to reason,
            "connected_sessions_at_end" to models.count { it.listReady() && !it.reconnecting },
            "reconnecting_sessions_at_end" to models.count { it.reconnecting },
            "visible_session_reconnecting_at_end" to visible?.reconnecting,
            "ready_sessions_at_end" to models.count { it.hostDotState() == HostDot.UP },
            "visible_session_ready_at_end" to visible?.let { it.hostDotState() == HostDot.UP },
            "network_hosts_omitted" to (hostsOmitted + hosts.size - kept.size),
            "chat_scroll_ms" to (scrolled + if (scrollOwner == null) 0 else end.at - scrollingSince),
            "view_refreshes" to refreshes, "transitions_omitted" to omitted,
        )
        closed.clear()
        hostsOmitted = 0
        first = false
        baseline = end
        if (reason == "timer") beginInterval()
        io.execute {
            val workers = readWorkers(end.at)
            val groups = PerformanceThreads.interval(workerStart, workers, hz)
            workerStart = workers
            val residual = if (groups.isEmpty() || mainCPU == null) null else {
                val used = PerformanceThreads.roles.sumOf { groups.getValue(it + "_cpu_percent").toDouble() }
                perfDecimal((cpu - mainCPU - used).coerceAtLeast(0.0))
            }
            val pss = if (SystemClock.elapsedRealtime() - end.at > 250) null else {
                runCatching { Debug.getPss().takeIf { it > 0 }?.div(1024) }.getOrNull()
            }
            val events = mutableListOf<PerformanceRow>()
            val readings = kept.map { it.decode(store.hostBase, events) }
            val details = row + perfRow("app_build" to build, "pss_MiB" to pss)
            val stats = groups + perfRow("residual_cpu_percent" to residual)
            publish(store.add(PerformanceSample(time, details, moments, stats, readings, events)))
        }
    }
}
