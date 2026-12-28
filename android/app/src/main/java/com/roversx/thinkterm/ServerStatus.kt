package com.roversx.thinkterm

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.draw.scale
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import java.text.DateFormat
import java.util.Date
import java.util.Locale
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.sin
import kotlin.math.sqrt
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

// What the core publishes ("monitor", "monitor_processes"), read off the
// screen's thread (`MonitorViews`).

class MonitorSystem(
    val kind: String,
    val os: String,
    val kernel: String,
    val arch: String,
    val cpuModel: String,
    val cores: Int,
    val container: String?,
    val cpuLimit: Double?,
    val osId: String,
    val gpuDriver: String?,
    val cuda: String?,
)

/// `cores`: each one's user, system, nice, I/O wait and steal, in percent.
class MonitorCpu(
    val total: Double,
    val user: Double,
    val system: Double,
    val nice: Double?,
    val iowait: Double?,
    val steal: Double?,
    val cores: List<DoubleArray>,
)

class MonitorMemory(
    val total: Double,
    val used: Double,
    val cache: Double,
    val swapTotal: Double,
    val swapUsed: Double,
    val limited: Boolean,
)

class MonitorInterface(val name: String, val rx: Double, val tx: Double, val ip: String?)

class MonitorNetwork(val rx: Double, val tx: Double, val interfaces: List<MonitorInterface>)

class MonitorMount(val path: String, val used: Double, val total: Double)

class MonitorDisk(val read: Double, val write: Double, val combined: Boolean, val mounts: List<MonitorMount>)

/// `mem`: null where the driver does not say, as on Windows.
class MonitorGpuProcess(val pid: Int, val name: String, val mem: Double?)

class MonitorGpu(
    val name: String,
    val util: Double?,
    val memUsed: Double?,
    val memTotal: Double?,
    val temp: Double?,
    val fan: Double?,
    val power: Double?,
    val powerLimit: Double?,
    val processes: List<MonitorGpuProcess>,
)

class MonitorTemp(val name: String, val celsius: Double)

class MonitorNow(
    val ratesPending: Boolean,
    val uptime: Double?,
    val load: DoubleArray?,
    val cpu: MonitorCpu?,
    val memory: MonitorMemory?,
    val network: MonitorNetwork?,
    val disk: MonitorDisk?,
    val gpus: List<MonitorGpu>,
    val temps: List<MonitorTemp>,
)

/// `first` is the first sample's number, counted from the page's start;
/// `gpus`, each GPU's chart, in `MonitorNow.gpus`' order.
class MonitorHistory(
    val first: Int,
    val t: DoubleArray,
    val rx: DoubleArray,
    val tx: DoubleArray,
    val read: DoubleArray,
    val write: DoubleArray,
    val gpus: List<MonitorGpuHistory>,
)

/// A GPU's use and how full its memory is, in percent, one per `t`; NaN
/// where the card did not say, or had not been seen yet.
class MonitorGpuHistory(val util: DoubleArray, val mem: DoubleArray)

class MonitorLoadHistory(val t: DoubleArray, val one: DoubleArray, val five: DoubleArray, val fifteen: DoubleArray)

class MonitorSnapshot(
    val revision: Long,
    /// "waiting", "starting", "live", "unsupported", "failed", "disconnected".
    val state: String,
    val reason: String?,
    val interval: Int,
    val latencyMs: Int?,
    val system: MonitorSystem?,
    val now: MonitorNow?,
    val history: MonitorHistory,
    val loadHistory: MonitorLoadHistory,
    /// When the charts' `t` was 0, milliseconds since 1970.
    val startedMs: Double,
) {
    fun millis(t: Double) = (startedMs + t * 1000).toLong()
}

class MonitorProcess(val pid: Int, val name: String, val user: String, val cpu: Double?, val mem: Double)

class MonitorProcesses(
    val revision: Long,
    val state: String,
    val reason: String?,
    val query: String,
    val matched: Int,
    val total: Int,
    val rows: List<MonitorProcess>,
)

object MonitorViews {
    private fun JSONObject.optDoubleOrNull(key: String): Double? = if (has(key) && !isNull(key)) getDouble(key) else null
    private fun JSONObject.optStringOrNull(key: String): String? = if (has(key) && !isNull(key)) getString(key) else null
    private fun JSONArray?.doubles(): DoubleArray = this?.let { a -> DoubleArray(a.length()) { a.getDouble(it) } } ?: DoubleArray(0)
    /// Numbers of which some may be null: NaN for those.
    private fun JSONArray?.shares(): DoubleArray = this?.let { a -> DoubleArray(a.length()) { if (a.isNull(it)) Double.NaN else a.getDouble(it) } } ?: DoubleArray(0)
    private fun <T> JSONArray?.list(read: (JSONObject) -> T): List<T> =
        this?.let { a -> List(a.length()) { read(a.getJSONObject(it)) } } ?: emptyList()

    fun snapshot(json: String): MonitorSnapshot? = runCatching {
        val o = JSONObject(json)
        val system = o.optJSONObject("system")?.let { s ->
            MonitorSystem(
                kind = s.optString("kind"),
                os = s.optString("os"),
                kernel = s.optString("kernel"),
                arch = s.optString("arch"),
                cpuModel = s.optString("cpu_model"),
                cores = s.optInt("cores"),
                container = s.optStringOrNull("container"),
                cpuLimit = s.optDoubleOrNull("cpu_limit"),
                osId = s.optString("os_id"),
                gpuDriver = s.optStringOrNull("gpu_driver"),
                cuda = s.optStringOrNull("cuda"),
            )
        }
        val now = o.optJSONObject("now")?.let { n ->
            MonitorNow(
                ratesPending = n.getBoolean("rates_pending"),
                uptime = n.optDoubleOrNull("uptime"),
                load = n.optJSONArray("load")?.doubles(),
                cpu = n.optJSONObject("cpu")?.let { c ->
                    val cores = c.optJSONArray("cores")
                    MonitorCpu(
                        c.getDouble("total"),
                        c.getDouble("user"),
                        c.getDouble("system"),
                        c.optDoubleOrNull("nice"),
                        c.optDoubleOrNull("iowait"),
                        c.optDoubleOrNull("steal"),
                        if (cores == null) emptyList() else List(cores.length()) { cores.getJSONArray(it).doubles() },
                    )
                },
                memory = n.optJSONObject("memory")?.let { m ->
                    MonitorMemory(m.getDouble("total"), m.getDouble("used"), m.getDouble("cache"), m.getDouble("swap_total"), m.getDouble("swap_used"), m.optBoolean("limited"))
                },
                network = n.optJSONObject("network")?.let { w ->
                    MonitorNetwork(
                        w.getDouble("rx"),
                        w.getDouble("tx"),
                        w.optJSONArray("interfaces").list { MonitorInterface(it.getString("name"), it.getDouble("rx"), it.getDouble("tx"), it.optStringOrNull("ip")) },
                    )
                },
                disk = n.optJSONObject("disk")?.let { d ->
                    MonitorDisk(
                        d.getDouble("read"),
                        d.getDouble("write"),
                        d.optBoolean("combined"),
                        d.optJSONArray("mounts").list { MonitorMount(it.getString("path"), it.getDouble("used"), it.getDouble("total")) },
                    )
                },
                gpus = n.optJSONArray("gpus").list { g ->
                    MonitorGpu(
                        g.optString("name"),
                        g.optDoubleOrNull("util"),
                        g.optDoubleOrNull("mem_used"),
                        g.optDoubleOrNull("mem_total"),
                        g.optDoubleOrNull("temp"),
                        g.optDoubleOrNull("fan"),
                        g.optDoubleOrNull("power"),
                        g.optDoubleOrNull("power_limit"),
                        g.optJSONArray("processes").list { MonitorGpuProcess(it.getInt("pid"), it.getString("name"), it.optDoubleOrNull("mem")) },
                    )
                },
                temps = n.optJSONArray("temps").list { MonitorTemp(it.getString("name"), it.getDouble("celsius")) },
            )
        }
        val h = o.getJSONObject("history")
        val l = o.getJSONObject("load_history")
        MonitorSnapshot(
            revision = o.getLong("revision"),
            state = o.getString("state"),
            reason = o.optStringOrNull("reason"),
            interval = o.optInt("interval", AppSettings.DEFAULT_MONITOR_INTERVAL),
            latencyMs = if (o.isNull("latency_ms")) null else o.optInt("latency_ms"),
            system = system,
            now = now,
            history = MonitorHistory(
                h.optInt("first"),
                h.optJSONArray("t").doubles(),
                h.optJSONArray("rx").doubles(),
                h.optJSONArray("tx").doubles(),
                h.optJSONArray("read").doubles(),
                h.optJSONArray("write").doubles(),
                h.optJSONArray("gpus").list { MonitorGpuHistory(it.optJSONArray("util").shares(), it.optJSONArray("mem").shares()) },
            ),
            loadHistory = MonitorLoadHistory(
                l.optJSONArray("t").doubles(),
                l.optJSONArray("one").doubles(),
                l.optJSONArray("five").doubles(),
                l.optJSONArray("fifteen").doubles(),
            ),
            startedMs = o.optDouble("started_ms", 0.0),
        )
    }.getOrNull()

    fun processes(json: String): MonitorProcesses? = runCatching {
        val o = JSONObject(json)
        MonitorProcesses(
            revision = o.getLong("revision"),
            state = o.getString("state"),
            reason = o.optStringOrNull("reason"),
            query = o.optString("query"),
            matched = o.optInt("matched"),
            total = o.optInt("total"),
            rows = o.optJSONArray("rows").list {
                MonitorProcess(it.getInt("pid"), it.getString("name"), it.optString("user"), it.optDoubleOrNull("cpu"), it.getDouble("mem"))
            },
        )
    }.getOrNull()
}

/// The page's numbers and its process list, apart from the terminal's
/// model: a sample every few seconds redraws what reads it and nothing
/// else. Once the page (or the list) has let go, a sample still on its
/// way is dropped. Main thread only.
class ServerMonitorFeed {
    var snapshot by mutableStateOf<MonitorSnapshot?>(null)
        private set
    var processes by mutableStateOf<MonitorProcesses?>(null)
        private set
    private var stopped = true
    private var processesStopped = true

    fun take(next: MonitorSnapshot) {
        if (!stopped && next.revision > (snapshot?.revision ?: 0)) snapshot = next
    }

    fun take(next: MonitorProcesses) {
        if (!processesStopped && next.revision > (processes?.revision ?: 0)) processes = next
    }

    fun resume() {
        stopped = false
    }

    fun stop() {
        stopped = true
        snapshot = null
        stopProcesses()
    }

    fun resumeProcesses() {
        processesStopped = false
    }

    fun stopProcesses() {
        processesStopped = true
        processes = null
    }
}

/// No list has come for this search yet: the host is still reading.
private fun MonitorProcesses?.waiting() = this == null || total == 0 && state !in listOf("failed", "unsupported", "live")

// Colours and numbers.

/// The page's colours: grey for everything that is not data, and for each
/// card one hue, running from one shade to the next across its title, its
/// lines, rings and bars. Red is kept for warnings. The light mode's shades
/// are a step deeper, to read on white. The iOS app's own.
private class Ink(private val dark: Boolean) {
    private fun pick(light: Long, darkOne: Long) = Color(if (dark) darkOne else light)
    private fun pair(darkOnes: Pair<Long, Long>, lights: Pair<Long, Long>) =
        if (dark) listOf(Color(darkOnes.first), Color(darkOnes.second)) else listOf(Color(lights.first), Color(lights.second))

    val cpu = pair(0xFF22D3EE to 0xFF0EA5E9, 0xFF0891B2 to 0xFF0284C7)
    val load = pair(0xFFFBBF24 to 0xFFF97316, 0xFFD97706 to 0xFFC2410C)
    val memory = pair(0xFFC084FC to 0xFFF0ABFC, 0xFF9333EA to 0xFFC026D3)
    val network = pair(0xFF60A5FA to 0xFF818CF8, 0xFF2563EB to 0xFF4F46E5)
    val networkSoft = pair(0xFF93C5FD to 0xFFC7D2FE, 0xFF60A5FA to 0xFF818CF8)
    val disk = pair(0xFF34D399 to 0xFF2DD4BF, 0xFF059669 to 0xFF0D9488)
    val diskSoft = pair(0xFF6EE7B7 to 0xFF99F6E4, 0xFF34D399 to 0xFF2DD4BF)
    val gpu = pair(0xFFA3E635 to 0xFF4ADE80, 0xFF65A30D to 0xFF16A34A)
    /// A GPU's use in its bars: the card's green without the lime, which
    /// reads harsh in filled bars. Its memory takes the memory card's
    /// purple.
    val gpuUse = pair(0xFF22C55E to 0xFF4ADE80, 0xFF16A34A to 0xFF22C55E)
    val temps = pair(0xFFFDBA74 to 0xFFFB7185, 0xFFEA580C to 0xFFE11D48)
    val processes = pair(0xFFFB7185 to 0xFFF472B6, 0xFFE11D48 to 0xFFDB2777)
    /// Cool to hot, for a temperature.
    val heat = listOf(Color(0xFF22C55E), Color(0xFFEAB308), Color(0xFFF97316), Color(0xFFEF4444))

    /// Processor time: user, system, steal, I/O wait, nice, in iOS's own
    /// colours and an order whose neighbours stay apart for colour-blind
    /// eyes (red never beside green).
    val kinds = listOf(
        pick(0xFF32ADE6, 0xFF64D2FF),
        pick(0xFFFF3B30, 0xFFFF453A),
        pick(0xFFFF9500, 0xFFFF9F0A),
        pick(0xFF5856D6, 0xFF5E5CE6),
        pick(0xFF34C759, 0xFF30D158),
    )

    /// The load's lines, a warm ramp from the quickest to the slowest
    /// (validated to stay apart).
    val one = pick(0xFF9A3412, 0xFFF97316)
    val five = pick(0xFFEA580C, 0xFFFBBF24)
    val fifteen = pick(0xFFF59E0B, 0xFFFEF3C7)

    /// The cards a grey off the black ground, as iOS's own pages of cards
    /// are; white on the grouped grey in the light.
    val card = pick(0xFFFFFFFF, 0xFF1C1C1E)
    /// What is not in use: a pill off, a ring's rest, a bar's track.
    val off = pick(0xFFE5E5EA, 0xFF3A3A3C)
    val good = Color(0xFF22C55E)
    val serious = Color(0xFFF59E0B)
    val critical = Color(0xFFEF4444)

    /// A meter's fill by how full it is: its own hue, amber near full, red
    /// full.
    fun fill(share: Float, base: List<Color>) = if (share >= 0.9f) listOf(critical, critical) else if (share >= 0.8f) listOf(serious, serious) else base
}

object MonitorFormat {
    private val units = listOf("B", "KB", "MB", "GB", "TB", "PB")

    private fun scaled(value: Double, base: Double): String {
        var x = max(0.0, value)
        var i = 0
        while (x >= base && i < units.lastIndex) {
            x /= base
            i++
        }
        return if (i == 0) "${x.toLong()} B" else String.format(Locale.getDefault(), if (x >= 100) "%.0f %s" else "%.1f %s", x, units[i])
    }

    /// Files, disks and rates, as iOS's file counts: by thousands.
    fun bytes(value: Double) = scaled(value, 1000.0)

    /// Memory, as iOS's memory counts: by 1024s.
    fun memory(value: Double) = scaled(value, 1024.0)

    fun rate(value: Double) = tr("monitor.rate", bytes(value))

    fun percent(value: Double) =
        if (value > 0 && value < 10) String.format(Locale.getDefault(), "%.1f%%", value) else String.format(Locale.getDefault(), "%.0f%%", value)

    /// "3d 4h", "5h 12m", "8m".
    fun duration(seconds: Double): String {
        val s = max(0.0, seconds).toLong()
        val d = s / 86400
        val h = s % 86400 / 3600
        val m = s % 3600 / 60
        return when {
            d > 0 -> tr("monitor.d", d) + " " + tr("monitor.h", h)
            h > 0 -> tr("monitor.h", h) + " " + tr("monitor.m", m)
            else -> tr("monitor.m", m)
        }
    }

    fun celsius(value: Double) = String.format(Locale.getDefault(), "%.0f°C", value)
}

// The page.

/// How far back the rate charts reach: about 90 samples, at most 5 minutes.
private fun windowOf(interval: Int) = min(300.0, max(interval, 1) * 90.0)

/// A connected computer's Server Status, from its menu on Threads or the
/// terminal sidebar's row: what the host is doing, read every few seconds
/// over the connection's own session. The charts keep running for one
/// minute on return to the app, never in the background. Its busiest
/// programs are read with it, for the table at its foot; the full list,
/// searched, is a page of its own over it.
@Composable
fun ServerStatusScreen(host: Host, onBack: () -> Unit) {
    RecordPage { PerformancePage.SERVER_STATUS }
    val settings = AppSettings.get(LocalContext.current)
    AppLanguage.tag
    val model = Sessions.existing(host.id)
    if (model == null) {
        GroupedPage(tr("monitor.title"), onBack) {
            Group { GroupRow { RowTitle(tr("monitor.waiting")) } }
        }
        return
    }
    val interval = settings.monitorInterval
    var listed by remember { mutableStateOf(false) }
    // The full list's search; none for the table on the page.
    var query by remember { mutableStateOf("") }
    val currentQuery by rememberUpdatedState(query)
    val folds = remember { Folds(settings.monitorFolded) { settings.monitorFolded = it } }
    // The programs are read while their table is unfolded or their list
    // is on show, and not otherwise.
    val wantsProcesses = listed || !folds.has("processes")
    val currentWants by rememberUpdatedState(wantsProcesses)
    // Sessions stops all monitors when the last screen goes away.
    // Asked again at another pace, the charts are kept.
    val lifecycle = androidx.compose.ui.platform.LocalLifecycleOwner.current.lifecycle
    DisposableEffect(model, interval) {
        val observer = androidx.lifecycle.LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START -> {
                    model.monitorStart(interval)
                    model.monitorProcesses(currentWants, currentQuery)
                }
                else -> {}
            }
        }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }
    DisposableEffect(model) { onDispose { model.monitorLeave() } }
    // Asked once typing pauses: each search is a new run on the host.
    var searched by remember { mutableStateOf(false) }
    LaunchedEffect(query) {
        if (!searched) {
            searched = true
            return@LaunchedEffect
        }
        delay(400)
        model.monitorProcesses(currentWants, query)
    }
    var unfolded by remember { mutableStateOf(wantsProcesses) }
    LaunchedEffect(wantsProcesses) {
        if (unfolded != wantsProcesses) {
            unfolded = wantsProcesses
            model.monitorProcesses(wantsProcesses, currentQuery)
        }
    }
    BackHandler(enabled = listed) {
        listed = false
        query = ""
    }

    androidx.compose.runtime.CompositionLocalProvider(LocalFolds provides folds) {
        AnimatedContent(
            targetState = listed,
            transitionSpec = { pushTransition(targetState) },
            label = "server-status",
        ) { full ->
            if (full) {
                ProcessPage(model, query, { query = it }) {
                    listed = false
                    query = ""
                }
            } else {
                StatusPage(model, host.display, interval, onInterval = {
                    settings.monitorInterval = it
                }, onRetry = {
                    // Both again: a list that failed with the stats is
                    // not asked again by the stats alone.
                    model.monitorStart(interval)
                    model.monitorProcesses(currentWants, currentQuery)
                }, onRetryProcesses = {
                    model.monitorProcesses(currentWants, currentQuery)
                }, onProcesses = { listed = true }, onBack = onBack)
            }
        }
    }
}

/// Figures of even width on the page, so they hold still as they change.
@Composable
private fun EvenFigures(content: @Composable () -> Unit) {
    androidx.compose.runtime.CompositionLocalProvider(
        androidx.compose.material3.LocalTextStyle provides androidx.compose.material3.LocalTextStyle.current.merge(TextStyle(fontFeatureSettings = "tnum")),
        content = content,
    )
}

@Composable
private fun StatusPage(
    model: TerminalModel,
    hostName: String,
    interval: Int,
    onInterval: (Int) -> Unit,
    onRetry: () -> Unit,
    onRetryProcesses: () -> Unit,
    onProcesses: () -> Unit,
    onBack: () -> Unit,
) = EvenFigures { StatusCards(model, hostName, interval, onInterval, onRetry, onRetryProcesses, onProcesses, onBack) }

@Composable
private fun StatusCards(
    model: TerminalModel,
    hostName: String,
    interval: Int,
    onInterval: (Int) -> Unit,
    onRetry: () -> Unit,
    onRetryProcesses: () -> Unit,
    onProcesses: () -> Unit,
    onBack: () -> Unit,
) {
    val settings = AppSettings.get(LocalContext.current)
    val snapshot = model.serverMonitor.snapshot
    val colors = groupedColors()
    val ink = remember(colors.dark) { Ink(colors.dark) }
    var picking by remember { mutableStateOf(false) }
    var sort by remember { mutableStateOf(settings.monitorSort) }
    // The window's width, not the device's: a tablet, a phone on its side,
    // a window beside another app's each get the columns that fit them.
    val wide = androidx.compose.ui.platform.LocalConfiguration.current.screenWidthDp.dp >= TWO_COLUMNS_AT
    GroupedPage(
        hostName,
        onBack,
        largeTitle = false,
        ground = pageGround(),
        readableWidth = if (wide) TWO_COLUMNS_WIDTH else READABLE_WIDTH,
        trailing = {
            Box {
                GlassTextButton(tr("monitor.seconds", interval)) { picking = true }
                AppMenu(expanded = picking, onDismissRequest = { picking = false }) {
                    for (seconds in AppSettings.MONITOR_INTERVALS) {
                        AppMenuItem(
                            text = { Text(tr("monitor.seconds", seconds)) },
                            selected = seconds == interval,
                            onClick = {
                                picking = false
                                onInterval(seconds)
                            },
                        )
                    }
                }
            }
        },
    ) {
        Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp).padding(top = 8.dp), verticalArrangement = Arrangement.spacedBy(18.dp)) {
            HostHead(snapshot, hostName, ink, wide)
            StateNote(snapshot, onRetry)
            val now = snapshot?.now
            if (snapshot != null && now != null) {
                // Shares and rates need a second sample: till it comes, their
                // cards stand ready with dashes, so the page does not jump
                // down when they fill.
                val pending = now.ratesPending
                if (wide) {
                    // The processors and their load on the left, where the
                    // eye starts; memory, network, disks and temperatures on
                    // the right.
                    Row(horizontalArrangement = Arrangement.spacedBy(18.dp), verticalAlignment = Alignment.Top) {
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(18.dp)) {
                            ProcessorCards(snapshot, now, pending, ink)
                        }
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(18.dp)) {
                            OtherCards(snapshot, now, pending, ink)
                        }
                    }
                } else {
                    ProcessorCards(snapshot, now, pending, ink)
                    OtherCards(snapshot, now, pending, ink)
                }
                // Under both columns, the whole width: room for more of each
                // program.
                ProcessesCard(model.serverMonitor, sort, { sort = it; settings.monitorSort = it }, ink, now.memory?.total, onRetryProcesses, onProcesses)
                Text(tr("monitor.foot"), color = colors.secondary, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 6.dp))
            }
        }
    }
}

/// From this width on the cards stand in two columns, each still as wide as
/// a phone's one; and the widest the two run, past which they would only
/// stretch.
private val TWO_COLUMNS_AT = 760.dp
private val TWO_COLUMNS_WIDTH = 1100.dp

/// The processors' cards: their shares, their load, a GPU's. One column's
/// top, or the left one of two.
@Composable
private fun ProcessorCards(snapshot: MonitorSnapshot, now: MonitorNow, pending: Boolean, ink: Ink) {
    if (now.cpu != null || pending) CpuCard(now.cpu, snapshot.system, now.temps.firstOrNull { t -> t.name == "CPU" }?.celsius, ink)
    if (now.load != null && snapshot.loadHistory.t.isNotEmpty()) LoadCard(now.load, snapshot, snapshot.system?.cores ?: 0, ink)
    if (now.gpus.isNotEmpty()) GpuCard(now.gpus, snapshot.system, snapshot, ink)
}

/// The rest: memory, network, disks, temperatures. Under the processors' in
/// one column, beside them in two.
@Composable
private fun OtherCards(snapshot: MonitorSnapshot, now: MonitorNow, pending: Boolean, ink: Ink) {
    now.memory?.let { MemoryCard(it, ink) }
    if (now.network != null || pending) NetworkCard(now.network, snapshot, ink)
    now.disk?.let { DiskCard(it, snapshot, ink) }
    if (now.temps.isNotEmpty()) TempsCard(now.temps, ink)
}

/// The page's ground: black in the dark, so the cards stand off it; the
/// grouped grey in the light.
@Composable
private fun pageGround() = if (MaterialTheme.colorScheme.surface.luminance() < 0.5f) Color.Black else Color(0xFFF2F2F7)

// The head.

/// The computer: its system's mark, its name and its system, and a line of
/// what it is, with how quickly it answers.
@Composable
private fun HostHead(snapshot: MonitorSnapshot?, hostName: String, ink: Ink, wide: Boolean) {
    val colors = groupedColors()
    val system = snapshot?.system
    Column(Modifier.padding(horizontal = 4.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            OsMark(system?.osId ?: "", system?.kind ?: "")
            Spacer(Modifier.width(14.dp))
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(hostName, color = colors.primary, fontSize = 26.sp, fontWeight = FontWeight.Bold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                val os = system?.os?.ifEmpty { null } ?: system?.kernel?.ifEmpty { null }
                if (os != null) {
                    val brand = osMark(system?.osId ?: "", system?.kind ?: "").color
                    Text(
                        os,
                        // The mark's colour, lighter on the black.
                        color = if (colors.dark) androidx.compose.ui.graphics.lerp(brand, Color.White, 0.4f) else androidx.compose.ui.graphics.lerp(brand, Color.Black, 0.1f),
                        fontSize = 14.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
        val now = snapshot?.now
        if (now != null && system != null) {
            Facts(snapshot, system, now, ink, wide)
            system.container?.let { Text(tr("monitor.container", it), color = colors.secondary, fontSize = 13.sp) }
        }
    }
}

/// What the computer is, a name over each figure, two to a row: how
/// quickly it answers, its processors, its memory, how long it has been up.
/// One to a row at the largest text sizes; on a wide page (`wide`) twice as
/// many. A figure too long for its column goes on to a second line, so none
/// is cut short.
@Composable
private fun Facts(snapshot: MonitorSnapshot, system: MonitorSystem, now: MonitorNow, ink: Ink, wide: Boolean) {
    val colors = groupedColors()
    // Each name and its figure; the latency's (null) is drawn with its dot.
    val facts = buildList<Pair<String, String?>> {
        add(tr("monitor.latency.label") to null)
        add(tr("monitor.cores.label") to system.cores.toString())
        now.memory?.let { add(tr("monitor.memory.label") to MonitorFormat.memory(it.total)) }
        now.uptime?.let { add(tr("monitor.uptime") to MonitorFormat.duration(it)) }
    }
    val columns = (if (androidx.compose.ui.platform.LocalDensity.current.fontScale >= 1.5f) 1 else 2) * (if (wide) 2 else 1)
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        for (start in facts.indices step columns) {
            Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                for (i in start until start + columns) {
                    Column(Modifier.weight(1f).semantics(mergeDescendants = true) {}, verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        if (i < facts.size) {
                            val (name, figure) = facts[i]
                            Text(name, color = colors.secondary, fontSize = 12.sp)
                            if (figure == null) Latency(snapshot, ink) else Text(figure, color = colors.primary, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                }
            }
        }
    }
}

/// How quickly the host answers: a dot green when quick, amber when slow,
/// red when very slow, beating once with each sample; grey, "paused",
/// while nothing comes.
@Composable
private fun Latency(snapshot: MonitorSnapshot, ink: Ink) {
    val colors = groupedColors()
    val live = snapshot.state == "live"
    val ms = snapshot.latencyMs
    val dot = when {
        !live -> colors.tertiary
        ms == null || ms < 100 -> ink.good
        ms < 300 -> ink.serious
        else -> ink.critical
    }
    val beat = remember { Animatable(1f) }
    LaunchedEffect(snapshot.revision) {
        if (live) {
            beat.snapTo(1.6f)
            beat.animateTo(1f, tween(350, easing = FastOutSlowInEasing))
        }
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.size(7.dp).scale(beat.value).clip(CircleShape).background(dot))
        Spacer(Modifier.width(6.dp))
        Text(
            if (live) ms?.let { tr("monitor.ms", it) } ?: tr("monitor.every", snapshot.interval) else tr("monitor.paused"),
            color = if (live) colors.primary else colors.secondary,
            fontSize = 15.sp,
            fontWeight = FontWeight.SemiBold,
        )
    }
}

/// The system's mark on its colour; a plain server for one there is no
/// mark of.
private class OsMarkLook(val name: String, val brand: Boolean, val color: Color, val ink: Color = Color.White)

/// The system's mark and its colour.
private fun osMark(id: String, kind: String): OsMarkLook {
    fun Mark(name: String, brand: Boolean, color: Color, ink: Color = Color.White) = OsMarkLook(name, brand, color, ink)
    return when (if (kind == "macos") "macos" else id) {
        "macos" -> Mark("apple", true, Color(0xFF1C1C1E))
        // The app carries no Windows mark.
        "windows" -> Mark("monitor", false, Color(0xFF0078D4))
        "ubuntu" -> Mark("ubuntu", true, Color(0xFFE95420))
        "debian" -> Mark("debian", true, Color(0xFFA81D33))
        "raspbian" -> Mark("raspberrypi", true, Color(0xFFA22846))
        "fedora" -> Mark("fedora", true, Color(0xFF51A2DA))
        "rhel" -> Mark("redhat", true, Color(0xFFEE0000))
        "centos" -> Mark("centos", true, Color(0xFF262577))
        "nixos" -> Mark("nixos", true, Color(0xFF5277C3))
        "almalinux" -> Mark("almalinux", true, Color(0xFF1C1C1E))
        "linuxmint" -> Mark("linuxmint", true, Color(0xFF86BE43))
        "opensuse", "opensuse-leap", "opensuse-tumbleweed", "sles" -> Mark("opensuse", true, Color(0xFF73BA25))
        "manjaro" -> Mark("manjaro", true, Color(0xFF35BFA4))
        "pop" -> Mark("popos", true, Color(0xFF48B9C7))
        "gentoo" -> Mark("gentoo", true, Color(0xFF54487A))
        "" -> Mark("server", false, Color(0xFF8E8E93))
        // Some distribution IDs omit the Linux suffix used by the icon catalog.
        else -> when (val brand = (if (id == "archarm") "arch" else id) + "linux") {
            "archlinux" -> Mark(brand, true, Color(0xFF1793D1))
            "alpinelinux" -> Mark(brand, true, Color(0xFF0D597F))
            "rockylinux" -> Mark(brand, true, Color(0xFF10B981))
            "kalilinux" -> Mark(brand, true, Color(0xFF557C94))
            else -> if (kind == "linux") Mark("linux", true, Color(0xFFFCC624), Color.Black) else Mark("server", false, Color(0xFF8E8E93))
        }
    }
}

@Composable
private fun OsMark(id: String, kind: String) {
    val mark = osMark(id, kind)
    // Its colour lit from the top left, as an app's icon is, and a hairline
    // edge, brighter where the light falls.
    val shape = RoundedCornerShape(16.dp)
    val lit = androidx.compose.ui.graphics.lerp(mark.color, Color.White, 0.2f)
    val shaded = androidx.compose.ui.graphics.lerp(mark.color, Color.Black, 0.15f)
    val edge = Brush.linearGradient(listOf(Color.White.copy(alpha = 0.5f), androidx.compose.ui.graphics.lerp(mark.color, Color.White, 0.3f).copy(alpha = 0.25f)))
    Box(
        Modifier.size(64.dp).clip(shape).background(Brush.linearGradient(listOf(lit, shaded))).border(1.dp, edge, shape),
        contentAlignment = Alignment.Center,
    ) {
        if (mark.brand) BrandIcon(mark.name, size = 36.dp, tint = mark.ink) else DesktopIcon(mark.name, size = 32.dp, tint = mark.ink)
    }
}

/// How the page's channel stands, when it is anything but live with
/// numbers to show.
@Composable
private fun StateNote(snapshot: MonitorSnapshot?, retry: () -> Unit) {
    val colors = groupedColors()
    when (snapshot?.state) {
        null, "starting", "waiting" -> if (snapshot?.now == null) {
            Panel {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp, color = colors.secondary)
                    Spacer(Modifier.width(10.dp))
                    Text(tr(if (snapshot?.state == "waiting") "monitor.waiting" else "monitor.starting"), color = colors.secondary, fontSize = 15.sp)
                }
            }
        }
        "disconnected" -> Text(tr("monitor.disconnected"), color = colors.secondary, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 6.dp))
        "unsupported" -> Panel { Text(tr("monitor.unsupported", snapshot.reason ?: "?"), color = colors.secondary, fontSize = 15.sp) }
        "failed" -> Panel {
            Text(tr("monitor.failed"), color = colors.primary, fontSize = 16.sp, fontWeight = FontWeight.SemiBold)
            snapshot.reason?.takeIf { it.isNotEmpty() }?.let { Text(it, color = colors.secondary, fontSize = 13.sp) }
            CapsuleButton(tr("monitor.retry"), lead = true, ink = colors.accent, onClick = retry)
        }
        else -> {}
    }
}

// Cards.

/// A rounded card on the page's ground.
@Composable
private fun Panel(content: @Composable ColumnScope.() -> Unit) {
    val ink = Ink(groupedColors().dark)
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(28.dp)).background(ink.card).padding(18.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
        content = content,
    )
}

/// The cards folded to their heads, by name, comma between
/// (`AppSettings.monitorFolded`): the process table's at first. Kept
/// between visits and for every computer.
private class Folds(initial: String, private val save: (String) -> Unit) {
    var stored by mutableStateOf(initial)
        private set

    fun has(card: String) = stored.split(',').any { it == card }

    fun toggle(card: String) {
        val cards = stored.split(',').filter { it.isNotEmpty() }.toMutableList()
        if (!cards.remove(card)) cards += card
        stored = cards.joinToString(",")
        save(stored)
    }
}

private val LocalFolds = staticCompositionLocalOf<Folds?> { null }

/// A card under its symbol and name in its own colour, and what it says at
/// the end of that line. A tap on that line folds the card to it, with the
/// card's figure of the moment (`summary`) at its end, and opens it again.
@Composable
private fun MonitorCard(
    icon: String,
    title: String,
    tint: List<Color>,
    fold: String,
    summary: String? = null,
    accessory: @Composable RowScope.() -> Unit = {},
    content: @Composable ColumnScope.() -> Unit,
) {
    val colors = groupedColors()
    val folds = LocalFolds.current
    val folded = folds?.has(fold) == true
    val turn by animateFloatAsState(if (folded) -90f else 0f, tween(280, easing = FastOutSlowInEasing), label = "fold")
    // The card's foot under its head once folded, coming as the rest goes.
    val foot by animateDpAsState(if (folded) 18.dp else 0.dp, tween(280, easing = FastOutSlowInEasing), label = "fold-foot")
    val ink = Ink(colors.dark)
    Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(28.dp)).background(ink.card)) {
        Row(
            Modifier
                .fillMaxWidth()
                .clickable(interactionSource = null, indication = null) { folds?.toggle(fold) }
                .padding(start = 18.dp, end = 18.dp, top = 18.dp, bottom = foot)
                .semantics { if (folded) stateDescription = tr("monitor.folded") },
            verticalAlignment = Alignment.CenterVertically,
        ) {
            DesktopIcon(icon, size = 20.dp, tint = tint[0])
            Spacer(Modifier.width(8.dp))
            Text(
                title,
                style = TextStyle(brush = Brush.horizontalGradient(tint), fontSize = 18.sp, fontWeight = FontWeight.SemiBold),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (folded) {
                if (summary != null) Text(summary, color = colors.secondary, fontSize = 14.sp, fontWeight = FontWeight.Medium, maxLines = 1)
            } else {
                accessory()
            }
            Spacer(Modifier.width(8.dp))
            DesktopIcon("chevron-down", size = 16.dp, tint = colors.tertiary, modifier = Modifier.rotate(turn))
        }
        AnimatedVisibility(
            visible = !folded,
            enter = expandVertically(tween(280, easing = FastOutSlowInEasing), expandFrom = Alignment.Top) + fadeIn(tween(220)),
            exit = shrinkVertically(tween(280, easing = FastOutSlowInEasing), shrinkTowards = Alignment.Top) + fadeOut(tween(160)),
        ) {
            Column(Modifier.fillMaxWidth().padding(start = 18.dp, end = 18.dp, top = 14.dp, bottom = 18.dp), verticalArrangement = Arrangement.spacedBy(14.dp), content = content)
        }
    }
}

@Composable
private fun Divider() = HorizontalDivider(thickness = 0.5.dp, color = groupedColors().hairline)

/// A large figure that rolls to each new value, its unit small beside it.
@Composable
private fun BigFigure(value: Double?, unit: String) {
    val colors = groupedColors()
    val shown by animateFloatAsState((value ?: 0.0).toFloat(), tween(350, easing = FastOutSlowInEasing), label = "figure")
    Row {
        Text(if (value == null) "–" else shown.roundToInt().toString(), color = colors.primary, fontSize = 40.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.alignByBaseline())
        Spacer(Modifier.width(2.dp))
        Text(unit, color = colors.secondary, fontSize = 20.sp, modifier = Modifier.alignByBaseline())
    }
}

/// `cpu` is null till the first share comes.
@Composable
private fun CpuCard(cpu: MonitorCpu?, system: MonitorSystem?, temp: Double?, ink: Ink) {
    val colors = groupedColors()
    // Time stolen by a hypervisor: a virtual machine's, shown once seen
    // rather than coming and going with each sample; never on a machine of
    // its own, where it is always 0. Kept here, not in the card's body, so
    // folding the card does not forget it.
    var stealSeen by remember { mutableStateOf(false) }
    val stealNow = (cpu?.steal ?: 0.0) > 0
    androidx.compose.runtime.SideEffect { if (stealNow) stealSeen = true }
    val summary = (cpu?.let { "${it.total.roundToInt()}%" } ?: "–") + (temp?.let { " · " + MonitorFormat.celsius(it) } ?: "")
    MonitorCard("cpu", tr("monitor.cpu.usage"), ink.cpu, "cpu", summary, accessory = {
        temp?.let { Text(MonitorFormat.celsius(it), color = ink.cpu[0], fontSize = 14.sp) }
    }) {
        Row {
            Box(Modifier.alignByBaseline()) { BigFigure(cpu?.total, "%") }
            Spacer(Modifier.width(8.dp))
            val model = system?.cpuModel?.takeIf { it.isNotEmpty() }
            if (model != null) {
                // 1.5, 0.25, 120: three figures at most, none but real ones.
                val limit = system.cpuLimit?.let { " · " + tr("monitor.limit.cpu", java.math.BigDecimal(it).round(java.math.MathContext(3)).stripTrailingZeros().toPlainString()) } ?: ""
                Text(
                    model + limit,
                    color = colors.secondary,
                    fontSize = 14.sp,
                    maxLines = 1,
                    overflow = TextOverflow.MiddleEllipsis,
                    textAlign = TextAlign.End,
                    modifier = Modifier.weight(1f).alignByBaseline(),
                )
            }
        }
        if (cpu == null) {
            // As many rows as there will be, all off.
            val count = max(system?.cores ?: 1, 1)
            CoreRows(List(count) { DoubleArray(0) }, tr("monitor.cores", count), ink, pending = true)
        } else if (cpu.cores.isEmpty()) {
            CoreRows(listOf(doubleArrayOf(cpu.user, cpu.system, cpu.nice ?: 0.0, cpu.iowait ?: 0.0, cpu.steal ?: 0.0)), tr("monitor.cpu.usage"), ink)
        } else {
            CoreRows(cpu.cores, tr("monitor.cores", cpu.cores.size), ink)
        }
        Divider()
        CpuLegend(cpu, system?.cores ?: cpu?.cores?.size ?: 0, stealSeen || stealNow, ink)
    }
}

/// The share of each kind of time, colour by colour, and the count of
/// processors before them. Till the first share comes (`cpu` null),
/// Linux's kinds with dashes: a Mac's share comes with its first sample.
@Composable
private fun CpuLegend(cpu: MonitorCpu?, cores: Int, steal: Boolean, ink: Ink) {
    val colors = groupedColors()
    val parts = mutableListOf<Triple<String, Color?, String>>(
        Triple(tr("monitor.cores.label"), null, if (cores > 0) cores.toString() else "–"),
        Triple(tr("monitor.cpu.user"), ink.kinds[0], cpu?.let { MonitorFormat.percent(it.user) } ?: "–"),
        Triple(tr("monitor.cpu.system"), ink.kinds[1], cpu?.let { MonitorFormat.percent(it.system) } ?: "–"),
    )
    if (cpu == null) {
        parts += Triple(tr("monitor.cpu.iowait"), ink.kinds[3], "–")
        parts += Triple(tr("monitor.cpu.nice"), ink.kinds[4], "–")
    } else {
        if (steal) cpu.steal?.let { parts += Triple(tr("monitor.cpu.steal"), ink.kinds[2], MonitorFormat.percent(it)) }
        cpu.iowait?.let { parts += Triple(tr("monitor.cpu.iowait"), ink.kinds[3], MonitorFormat.percent(it)) }
        cpu.nice?.let { parts += Triple(tr("monitor.cpu.nice"), ink.kinds[4], MonitorFormat.percent(it)) }
    }
    Row(Modifier.fillMaxWidth()) {
        for ((label, color, value) in parts) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    if (color != null) {
                        Box(Modifier.size(width = 5.dp, height = 11.dp).clip(RoundedCornerShape(2.dp)).background(color))
                        Spacer(Modifier.width(4.dp))
                    }
                    Text(label, color = colors.secondary, fontSize = 11.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                Text(value, color = colors.primary, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, maxLines = 1)
            }
        }
    }
}

/// Each processor a row of pills, lit from the left in the colour of what
/// its time went to, its share at the end; one row under another, however
/// many there are.
/// `label` is what a screen reader calls them: "8 cores", or the
/// processor's use when the one row stands for all of it (macOS gives no
/// core's own).
@Composable
private fun CoreRows(cores: List<DoubleArray>, label: String, ink: Ink, pending: Boolean = false) {
    val colors = groupedColors()
    // A share's figure is one of 101: each laid out once, not again for
    // each core at each sample.
    val measurer = rememberTextMeasurer(cacheSize = 101)
    val figure = TextStyle(fontSize = 12.sp, color = colors.primary, fontFeatureSettings = "tnum")
    val unit = SpanStyle(fontSize = 10.sp, color = colors.secondary)
    val pitch = 16.dp
    Canvas(
        Modifier.fillMaxWidth().height(pitch * cores.size).semantics {
            contentDescription = label + ": " + if (pending) "–" else cores.joinToString(", ") { MonitorFormat.percent(min(it.sum(), 100.0)) }
        },
    ) {
        val labelWidth = 38.dp.toPx()
        val pillPitch = 8.5.dp.toPx()
        val count = max(4, ((size.width - labelWidth + 3.5.dp.toPx()) / pillPitch).toInt())
        val pill = Size(4.5.dp.toPx(), 9.dp.toPx())
        val rowPitch = pitch.toPx()
        // user, system, steal, I/O wait, nice: the core's own order is
        // user, system, nice, I/O wait, steal.
        val order = intArrayOf(0, 1, 4, 3, 2)
        for ((row, core) in cores.withIndex()) {
            val y = row * rowPitch + (rowPitch - pill.height) / 2
            // How many pills each kind lights, from the left.
            var sum = 0.0
            val bounds = IntArray(5) { k ->
                sum += core.getOrElse(order[k]) { 0.0 }
                (min(sum, 100.0) / 100 * count).roundToInt()
            }
            for (p in 0 until count) {
                val kind = bounds.indexOfFirst { p < it }
                drawRoundRect(
                    if (kind >= 0) ink.kinds[kind] else ink.off,
                    Offset(p * pillPitch, y),
                    pill,
                    CornerRadius(pill.width / 2),
                )
            }
            // A dash for each figure till the shares come.
            val text = measurer.measure(
                buildAnnotatedString {
                    if (pending) {
                        withStyle(unit) { append("–") }
                    } else {
                        append(min(core.sum(), 100.0).roundToInt().toString())
                        withStyle(unit) { append("%") }
                    }
                },
                figure,
            )
            drawText(text, topLeft = Offset(size.width - text.size.width, row * rowPitch + (rowPitch - text.size.height) / 2))
        }
    }
}

@Composable
private fun LoadCard(load: DoubleArray, snapshot: MonitorSnapshot, cores: Int, ink: Ink) {
    val h = snapshot.loadHistory
    MonitorCard("activity", tr("monitor.load.title"), ink.load, "load", load.take(3).joinToString(" · ") { String.format(Locale.getDefault(), "%.2f", it) }) {
        TimeChart(
            snapshot,
            h.t,
            listOf(
                ChartSeries(tr("monitor.load.1"), ink.one, h.one),
                ChartSeries(tr("monitor.load.5"), ink.five, h.five),
                ChartSeries(tr("monitor.load.15"), ink.fifteen, h.fifteen),
            ),
            3600.0,
            height = 150.dp,
            guide = if (cores > 0) Pair(cores.toDouble(), tr("monitor.cores", cores)) else null,
        )
        Row {
            LineKey(ink.one, tr("monitor.load.1"), load.getOrNull(0), Modifier.weight(1f))
            LineKey(ink.five, tr("monitor.load.5"), load.getOrNull(1), Modifier.weight(1f))
            LineKey(ink.fifteen, tr("monitor.load.15"), load.getOrNull(2), Modifier.weight(1f))
        }
    }
}

/// A line's key, and its latest value under it, rolling to each new one.
@Composable
private fun LineKey(color: Color, label: String, value: Double?, modifier: Modifier) {
    val colors = groupedColors()
    val shown by animateFloatAsState((value ?: 0.0).toFloat(), tween(350, easing = FastOutSlowInEasing), label = "load")
    Column(modifier, verticalArrangement = Arrangement.spacedBy(3.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Box(Modifier.size(width = 16.dp, height = 3.dp).clip(CircleShape).background(color))
            Spacer(Modifier.width(6.dp))
            Text(label, color = colors.secondary, fontSize = 12.sp)
        }
        Text(
            if (value == null) "–" else String.format(Locale.getDefault(), "%.2f", shown),
            color = colors.primary,
            fontSize = 22.sp,
            fontWeight = FontWeight.SemiBold,
        )
    }
}

@Composable
private fun MemoryCard(memory: MonitorMemory, ink: Ink) {
    val colors = groupedColors()
    val total = max(memory.total, 1.0)
    // What a program could have now: the free and the cache given back.
    val available = max(0.0, memory.total - memory.used)
    val uncached = max(0.0, available - memory.cache)
    val summary = MonitorFormat.memory(memory.used) + " · " + MonitorFormat.percent(memory.used / total * 100)
    MonitorCard("memory-stick", tr("monitor.memory.title"), ink.memory, "memory", summary, accessory = {
        if (memory.limited) Text(tr("monitor.limited"), color = colors.secondary, fontSize = 12.sp)
    }) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Ring(listOf((memory.used / total).toFloat() to ink.memory, (memory.cache / total).toFloat() to ink.memory.map { it.copy(alpha = 0.3f) }), 14.dp, ink, Modifier.size(124.dp)) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    Text(tr("monitor.total"), color = colors.secondary, fontSize = 12.sp)
                    Text(MonitorFormat.memory(memory.total), color = colors.primary, fontSize = 17.sp, fontWeight = FontWeight.SemiBold)
                }
            }
            Spacer(Modifier.width(22.dp))
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Share(ink.memory[0], MonitorFormat.memory(memory.used), memory.used / total, tr("monitor.memory.used"))
                Share(ink.memory[0].copy(alpha = 0.3f), MonitorFormat.memory(memory.cache), memory.cache / total, tr("monitor.memory.cache"))
                Share(ink.off, MonitorFormat.memory(uncached), uncached / total, tr("monitor.memory.uncached"))
            }
        }
        InfoPair(tr("monitor.memory.available"), MonitorFormat.memory(available))
        if (memory.swapTotal > 0) {
            val share = memory.swapUsed / memory.swapTotal
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Row {
                    Text(tr("monitor.swap"), color = colors.primary, fontSize = 15.sp, modifier = Modifier.weight(1f))
                    Text(
                        tr("monitor.used.of", MonitorFormat.memory(memory.swapUsed), MonitorFormat.memory(memory.swapTotal)) + " · " + MonitorFormat.percent(share * 100),
                        color = colors.secondary,
                        fontSize = 15.sp,
                    )
                }
                Meter(share.toFloat(), ink.memory, ink, 8.dp)
            }
        }
    }
}

/// A figure, its share, and what it is, by its colour.
@Composable
private fun Share(color: Color, value: String, share: Double, label: String) {
    val colors = groupedColors()
    Row(verticalAlignment = Alignment.Top) {
        Box(Modifier.padding(top = 5.dp).size(9.dp).clip(CircleShape).background(color))
        Spacer(Modifier.width(8.dp))
        Column {
            Text(value, color = colors.primary, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
            Text(MonitorFormat.percent(share * 100) + " " + label, color = colors.secondary, fontSize = 12.sp)
        }
    }
}

/// The colour `share` of the way along colours spread evenly, as a
/// gradient blends them.
private fun along(colors: List<Color>, share: Float): Color {
    if (colors.size < 2) return colors.firstOrNull() ?: Color.Transparent
    val p = share.coerceIn(0f, 1f) * (colors.size - 1)
    val k = min(p.toInt(), colors.size - 2)
    return androidx.compose.ui.graphics.lerp(colors[k], colors[k + 1], p - k)
}

/// A ring of parts, each its share of the whole from the top, round at the
/// ends, the rest the track, something in the middle; or, as a gauge, three
/// quarters of one, open at the foot. Each part eases to its new share. A
/// part's colours run along it; on a scale (`whole`) they run along the
/// whole ring instead, so the colour where it ends says where on the scale
/// it is.
@Composable
private fun Ring(parts: List<Pair<Float, List<Color>>>, width: Dp, ink: Ink, modifier: Modifier, gauge: Boolean = false, whole: Boolean = false, middle: @Composable () -> Unit) {
    val shares = parts.map { (share, _) -> animateFloatAsState(share.coerceIn(0f, 1f), tween(400), label = "ring").value }
    Box(modifier, contentAlignment = Alignment.Center) {
        Canvas(Modifier.matchParentSize()) {
            val stroke = width.toPx()
            val inset = stroke / 2
            val arc = Size(size.width - stroke, size.height - stroke)
            val span = if (gauge) 270f else 360f
            val start = if (gauge) 135f else -90f
            drawArc(ink.off, start, span, false, Offset(inset, inset), arc, style = Stroke(stroke, cap = StrokeCap.Round))
            val radius = (min(size.width, size.height) - stroke) / 2
            // A round end, a dot of its colour where the arc's angle is.
            fun end(angle: Float, color: Color) {
                val a = Math.toRadians(angle.toDouble())
                drawCircle(color, stroke / 2, Offset(center.x + radius * cos(a).toFloat(), center.y + radius * sin(a).toFloat()))
            }
            var at = 0f
            for ((i, part) in parts.withIndex()) {
                val sweep = shares[i] * span
                if (sweep > 0.5f) {
                    // The hue's gradient along the arc, turned so the
                    // sweep's zero is where the arc begins.
                    val begin = start + at * span
                    val reach = if (whole) span else sweep
                    val stops = part.second.mapIndexed { k, c -> (k.toFloat() / max(1, part.second.size - 1) * reach / 360f).coerceAtMost(1f) to c }.toTypedArray()
                    rotate(begin) {
                        drawArc(Brush.sweepGradient(*stops, center = center), 0f, sweep, false, Offset(inset, inset), arc, style = Stroke(stroke, cap = StrokeCap.Butt))
                    }
                    // One part ends round, each end a dot of its own
                    // colour: a gradient round a ring has one colour where
                    // a nearly full ring's two ends meet. Parts side by
                    // side meet flat.
                    if (parts.size == 1) {
                        end(begin, part.second.first())
                        end(begin + sweep, if (whole) along(part.second, sweep / span) else part.second.last())
                    }
                }
                at += shares[i]
            }
        }
        middle()
    }
}

/// `network` is null till the first rates come.
@Composable
private fun NetworkCard(network: MonitorNetwork?, snapshot: MonitorSnapshot, ink: Ink) {
    val colors = groupedColors()
    val history = snapshot.history
    val interfaces = network?.interfaces ?: emptyList()
    val primary = interfaces.firstOrNull { it.ip != null } ?: interfaces.firstOrNull()
    MonitorCard("network", tr("monitor.network.title"), ink.network, "network", network?.let { "↑ " + MonitorFormat.rate(it.tx) + "  ↓ " + MonitorFormat.rate(it.rx) } ?: "–") {
        if (primary != null) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                // "wlan0", "wlp3s0"; on Windows "Wi-Fi", "WLAN".
                DesktopIcon(if (primary.name.startsWith("w", ignoreCase = true)) "wifi" else "cable", size = 16.dp, tint = colors.secondary)
                Spacer(Modifier.width(6.dp))
                Text(primary.name, color = colors.primary, fontSize = 15.sp, fontFamily = FontFamily.Monospace, modifier = Modifier.weight(1f))
                primary.ip?.let { Text(it, color = colors.secondary, fontSize = 15.sp, fontFamily = FontFamily.Monospace) }
            }
        }
        Row {
            Rate("circle-arrow-up", ink.network[0], tr("monitor.up"), network?.tx, Modifier.weight(1f))
            Rate("circle-arrow-down", ink.networkSoft[0], tr("monitor.down"), network?.rx, Modifier.weight(1f))
        }
        RateBars(
            snapshot,
            history,
            BarSeries(tr("monitor.up"), "↑", ink.network, history.tx),
            BarSeries(tr("monitor.down"), "↓", ink.networkSoft, history.rx),
            120.dp,
            ink,
        )
        val others = interfaces.filter { it !== primary }
        if (others.isNotEmpty()) {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                for (nic in others) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        // Windows gives an interface a name of several words:
                        // the rates keep their place, and an address with no
                        // room beside the name goes under it.
                        FlowRow(
                            Modifier.weight(1f),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            itemVerticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(nic.name, color = colors.primary, fontSize = 13.sp, fontFamily = FontFamily.Monospace, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                            nic.ip?.let {
                                Text(it, color = colors.tertiary, fontSize = 11.sp, fontFamily = FontFamily.Monospace, maxLines = 1)
                            }
                        }
                        Spacer(Modifier.width(8.dp))
                        Text("↑ " + MonitorFormat.rate(nic.tx) + "  ↓ " + MonitorFormat.rate(nic.rx), color = colors.secondary, fontSize = 12.sp, maxLines = 1)
                    }
                }
            }
        }
    }
}

/// A rate under its symbol, its colour the chart's; it rolls to each new
/// value. A dash till the first comes (`value` null).
@Composable
private fun Rate(icon: String, color: Color, label: String, value: Double?, modifier: Modifier = Modifier) {
    val colors = groupedColors()
    val shown by animateFloatAsState((value ?: 0.0).toFloat(), tween(350, easing = FastOutSlowInEasing), label = "rate")
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        DesktopIcon(icon, size = 22.dp, tint = color)
        Spacer(Modifier.width(8.dp))
        Column {
            Text(label, color = colors.secondary, fontSize = 12.sp)
            Text(if (value == null) "–" else MonitorFormat.rate(shown.toDouble()), color = colors.primary, fontSize = 22.sp, fontWeight = FontWeight.SemiBold, maxLines = 1)
        }
    }
}

@Composable
private fun DiskCard(disk: MonitorDisk, snapshot: MonitorSnapshot, ink: Ink) {
    val history = snapshot.history
    val summary = if (disk.combined) MonitorFormat.rate(disk.read)
    else tr("monitor.read") + " " + MonitorFormat.rate(disk.read) + "  " + tr("monitor.write") + " " + MonitorFormat.rate(disk.write)
    MonitorCard("hard-drive", tr("monitor.disk.title"), ink.disk, "disk", summary) {
        if (disk.combined) {
            Rate("activity", ink.disk[0], tr("monitor.disk.io"), disk.read)
            RateBars(snapshot, history, BarSeries(tr("monitor.disk.io"), "", ink.disk, history.read), null, 100.dp, ink)
        } else {
            Row {
                // Out of the disk, its bars rising; into it, falling.
                Rate("hard-drive-upload", ink.disk[0], tr("monitor.read"), disk.read, Modifier.weight(1f))
                Rate("hard-drive-download", ink.diskSoft[0], tr("monitor.write"), disk.write, Modifier.weight(1f))
            }
            RateBars(
                snapshot,
                history,
                BarSeries(tr("monitor.read"), tr("monitor.read"), ink.disk, history.read),
                BarSeries(tr("monitor.write"), tr("monitor.write"), ink.diskSoft, history.write),
                120.dp,
                ink,
            )
        }
        if (disk.mounts.isNotEmpty()) {
            Column(verticalArrangement = Arrangement.spacedBy(14.dp)) {
                for (mount in disk.mounts) {
                    MeterRow(
                        mount.path,
                        tr("monitor.used.of", MonitorFormat.bytes(mount.used), MonitorFormat.bytes(mount.total)) +
                            " · " + MonitorFormat.percent(if (mount.total > 0) mount.used / mount.total * 100 else 0.0),
                        if (mount.total > 0) (mount.used / mount.total).toFloat() else 0f,
                        ink.disk,
                        ink,
                    )
                }
            }
        }
    }
}

@Composable
private fun GpuCard(gpus: List<MonitorGpu>, system: MonitorSystem?, snapshot: MonitorSnapshot, ink: Ink) {
    val colors = groupedColors()
    // Their use on average, and the warmest.
    val use = gpus.mapNotNull { it.util }
    val summary = listOfNotNull(
        use.takeIf { it.isNotEmpty() }?.let { "${it.average().roundToInt()}%" },
        gpus.mapNotNull { it.temp }.maxOrNull()?.let(MonitorFormat::celsius),
    ).joinToString(" · ")
    MonitorCard("cpu", tr("monitor.gpu.title"), ink.gpu, "gpu", summary) {
        if (system?.gpuDriver != null || system?.cuda != null) {
            Row {
                system.gpuDriver?.let {
                    Text(tr("monitor.gpu.driver") + ": ", color = colors.primary, fontSize = 15.sp)
                    Text(it, color = colors.secondary, fontSize = 15.sp)
                }
                Spacer(Modifier.weight(1f))
                system.cuda?.let {
                    Text("CUDA: ", color = colors.primary, fontSize = 15.sp)
                    Text(it, color = colors.secondary, fontSize = 15.sp)
                }
            }
        }
        for ((index, gpu) in gpus.withIndex()) {
            if (index > 0) Divider()
            GpuBox(index, gpu, snapshot, ink)
        }
    }
}

/// One GPU: four rings, its use and memory over the last few minutes, then
/// its memory, its power and the programs on it.
@Composable
private fun GpuBox(index: Int, gpu: MonitorGpu, snapshot: MonitorSnapshot, ink: Ink) {
    val colors = groupedColors()
    val memShare = gpu.memUsed?.let { used -> gpu.memTotal?.takeIf { it > 0 }?.let { used / it } } ?: 0.0
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Row {
            Text("GPU $index", color = ink.gpu[1], fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
            Spacer(Modifier.weight(1f))
            Text(gpu.name, color = colors.secondary, fontSize = 15.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        Row(Modifier.fillMaxWidth()) {
            Dial(tr("monitor.gpu.util"), ((gpu.util ?: 0.0) / 100).toFloat(), gpu.util?.let { "${it.roundToInt()}%" } ?: "–", ink.gpu, ink, Modifier.weight(1f))
            Dial(tr("monitor.gpu.mem"), memShare.toFloat(), "${(memShare * 100).roundToInt()}%", ink.gpu, ink, Modifier.weight(1f))
            Dial(tr("monitor.gpu.fan"), ((gpu.fan ?: 0.0) / 100).toFloat(), gpu.fan?.let { "${it.roundToInt()}%" } ?: "–", ink.gpu, ink, Modifier.weight(1f))
            // On the temperature card's scale, 20 °C to 100 °C, in its
            // colours: a cool GPU is green, not red at its tip.
            Dial(tr("monitor.gpu.temp"), gpu.temp?.let { ((it - 20) / 80).coerceIn(0.03, 1.0).toFloat() } ?: 0f, gpu.temp?.let { "${it.roundToInt()}°C" } ?: "–", ink.heat, ink, Modifier.weight(1f), gauge = true)
        }
        GpuBars(snapshot, gpu, snapshot.history.gpus.getOrNull(index), ink)
        Divider()
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            val used = gpu.memUsed
            val total = gpu.memTotal
            if (used != null && total != null) InfoPair(tr("monitor.gpu.vram"), MonitorFormat.memory(used) + " / " + MonitorFormat.memory(total))
            gpu.power?.let { power ->
                InfoPair(tr("monitor.gpu.power"), "${power.roundToInt()} W" + (gpu.powerLimit?.let { " / ${it.roundToInt()} W" } ?: ""))
            }
            InfoPair(tr("monitor.gpu.procs"), gpu.processes.size.toString())
        }
        if (gpu.processes.isNotEmpty()) {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Row {
                    Text(tr("monitor.pid"), color = ink.gpu[1], fontSize = 13.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.width(64.dp))
                    Text(tr("monitor.process"), color = ink.gpu[1], fontSize = 13.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.weight(1f))
                    Text(tr("monitor.gpu.mem"), color = ink.gpu[1], fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                }
                for (app in gpu.processes) {
                    Row {
                        Text("${app.pid}", color = colors.primary, fontSize = 13.sp, modifier = Modifier.width(64.dp))
                        // nvidia-smi says "[Not Found]" of a program it cannot see (another namespace's).
                        Text(app.name.takeUnless { it.startsWith("[") } ?: "—", color = colors.secondary, fontSize = 13.sp, maxLines = 1, overflow = TextOverflow.MiddleEllipsis, modifier = Modifier.weight(1f))
                        Text(app.mem?.let { MonitorFormat.memory(it) } ?: "—", color = colors.primary, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                    }
                }
            }
        }
    }
}

/// A GPU's use rising over the middle and how full its memory is falling
/// under it, as bars over the minutes the network's cover, each half to
/// 100 %. A half the card gives no figure for ("[N/A]") is left out.
@Composable
private fun GpuBars(snapshot: MonitorSnapshot, gpu: MonitorGpu, chart: MonitorGpuHistory?, ink: Ink) {
    val use = gpu.util?.let { now ->
        BarSeries(tr("monitor.gpu.util"), tr("monitor.gpu.util"), ink.gpuUse, chart?.util ?: DoubleArray(0), now)
    }
    val used = gpu.memUsed
    val total = gpu.memTotal
    val memory = if (used != null && total != null && total > 0) {
        BarSeries(tr("monitor.gpu.mem"), tr("monitor.gpu.mem"), ink.memory, chart?.mem ?: DoubleArray(0), min(used / total * 100, 100.0))
    } else {
        null
    }
    val upper = use ?: memory ?: return
    val lower = if (use == null) null else memory
    RateBars(snapshot, snapshot.history, upper, lower, if (lower == null) 100.dp else 120.dp, ink, percent = true)
}

@Composable
private fun InfoPair(label: String, value: String) {
    val colors = groupedColors()
    Row {
        Text(label, color = colors.primary, fontSize = 15.sp, modifier = Modifier.weight(1f))
        Text(value, color = colors.secondary, fontSize = 15.sp)
    }
}

/// A ring with its figure in it and its name over it.
@Composable
private fun Dial(label: String, share: Float, text: String, colors: List<Color>, ink: Ink, modifier: Modifier, gauge: Boolean = false) {
    val grouped = groupedColors()
    Column(modifier, horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(label, color = grouped.secondary, fontSize = 12.sp, maxLines = 1)
        Ring(listOf(share to colors), 7.dp, ink, Modifier.size(62.dp), gauge = gauge, whole = gauge) {
            Text(text, color = grouped.primary, fontSize = 13.sp, fontWeight = FontWeight.Bold, maxLines = 1)
        }
    }
}

@Composable
private fun TempsCard(temps: List<MonitorTemp>, ink: Ink) {
    val colors = groupedColors()
    MonitorCard("thermometer", tr("monitor.temps"), ink.temps, "temps", temps.maxOfOrNull { it.celsius }?.let(MonitorFormat::celsius)) {
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            for (temp in temps) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(temp.name, color = colors.primary, fontSize = 16.sp, maxLines = 1, modifier = Modifier.width(76.dp))
                    Spacer(Modifier.width(12.dp))
                    TempScale(temp.celsius, ink, Modifier.weight(1f))
                    Row(Modifier.width(72.dp), horizontalArrangement = Arrangement.End, verticalAlignment = Alignment.CenterVertically) {
                        if (temp.celsius >= 85) {
                            DesktopIcon("triangle-alert", size = 15.dp, tint = ink.critical, modifier = Modifier.semantics { contentDescription = tr("monitor.hot") })
                            Spacer(Modifier.width(4.dp))
                        }
                        Text(
                            MonitorFormat.celsius(temp.celsius),
                            color = if (temp.celsius >= 90) ink.critical else if (temp.celsius >= 80) ink.serious else colors.secondary,
                            fontSize = 16.sp,
                        )
                    }
                }
            }
        }
    }
}

// Marks.

/// A temperature on a scale from 20 °C to 100 °C, coloured from cool to hot
/// along it, so the colour at its end says how warm it is.
@Composable
private fun TempScale(celsius: Double, ink: Ink, modifier: Modifier) {
    val share by animateFloatAsState(((celsius - 20) / 80).toFloat().coerceIn(0.03f, 1f), tween(350), label = "temp")
    val scale = remember(ink) { Brush.horizontalGradient(ink.heat) }
    Canvas(modifier.height(6.dp)) {
        val radius = CornerRadius(size.height / 2)
        drawRoundRect(ink.off, cornerRadius = radius)
        clipRect(0f, 0f, size.width * share, size.height) {
            drawRoundRect(scale, cornerRadius = radius)
        }
    }
}

/// A label, how full, and a meter for it.
@Composable
private fun MeterRow(label: String, detail: String, share: Float, tint: List<Color>, ink: Ink) {
    val colors = groupedColors()
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(verticalAlignment = Alignment.Bottom) {
            Text(label, color = colors.primary, fontSize = 15.sp, fontFamily = FontFamily.Monospace, maxLines = 1, overflow = TextOverflow.MiddleEllipsis, modifier = Modifier.weight(1f))
            Spacer(Modifier.width(8.dp))
            Text(detail, color = colors.secondary, fontSize = 12.sp, maxLines = 1)
        }
        Meter(share, tint, ink, 6.dp)
    }
}

@Composable
private fun Meter(share: Float, tint: List<Color>, ink: Ink, height: Dp) {
    val shown by animateFloatAsState(share.coerceIn(0f, 1f), tween(350), label = "meter")
    Canvas(Modifier.fillMaxWidth().height(height)) {
        val radius = CornerRadius(size.height / 2)
        drawRoundRect(ink.off, cornerRadius = radius)
        val w = if (shown > 0f) max(size.height, size.width * shown) else 0f
        if (w > 0f) drawRoundRect(Brush.horizontalGradient(ink.fill(shown, tint), startX = 0f, endX = max(w, 1f)), size = Size(w, size.height), cornerRadius = radius)
    }
}

// The chart.

/// A load line: its name, and its colour for the line, its key and dot.
private class ChartSeries(val label: String, val color: Color, val values: DoubleArray)

/// The load chart's scale: a round step, at most four of them to the top.
private fun loadSteps(peak: Double): Pair<Double, Double> {
    val want = max(peak * 1.1, 0.5)
    val step = listOf(0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0).firstOrNull { ceil(want / it) <= 4 } ?: 1000.0
    return Pair(ceil(want / step) * step, step)
}

/// A monotone curve through the points (no overshoot between samples), as
/// iOS's charts draw theirs.
private fun monotone(xs: FloatArray, ys: FloatArray): Path {
    val path = Path()
    val n = xs.size
    if (n == 0) return path
    path.moveTo(xs[0], ys[0])
    if (n == 1) return path
    val d = FloatArray(n - 1) { (ys[it + 1] - ys[it]) / max(xs[it + 1] - xs[it], 1e-3f) }
    val m = FloatArray(n)
    m[0] = d[0]
    m[n - 1] = d[n - 2]
    for (i in 1 until n - 1) m[i] = if (d[i - 1] * d[i] <= 0f) 0f else (d[i - 1] + d[i]) / 2f
    for (i in 0 until n - 1) {
        if (d[i] == 0f) {
            m[i] = 0f
            m[i + 1] = 0f
        } else {
            val a = m[i] / d[i]
            val b = m[i + 1] / d[i]
            val s = a * a + b * b
            if (s > 9f) {
                val t = 3f / sqrt(s)
                m[i] = t * a * d[i]
                m[i + 1] = t * b * d[i]
            }
        }
    }
    for (i in 0 until n - 1) {
        val h = xs[i + 1] - xs[i]
        path.cubicTo(xs[i] + h / 3, ys[i] + m[i] * h / 3, xs[i + 1] - h / 3, ys[i + 1] - m[i + 1] * h / 3, xs[i + 1], ys[i + 1])
    }
    return path
}

/// Ticks a little apart on round times through `from..to` (seconds since
/// 1970), and how far apart.
private fun timeTicks(from: Double, to: Double): Pair<List<Double>, Double> {
    val span = to - from
    val step = listOf(15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0).firstOrNull { span / it <= 3.5 } ?: 3600.0
    val first = ceil(from / step) * step
    return Pair(generateSequence(first) { it + step }.takeWhile { it <= to }.toList(), step)
}

/// The load over the time of day: thin lines over a faint wash, the latest
/// point marked, the hours under it with a dashed line each, a scale at the
/// side; a finger drawn across it says the values then. Each new sample
/// slides in from the right as the past slides out at the left. A guide is
/// a level drawn across ("8 cores"), shown once the values come near it.
@Composable
private fun TimeChart(
    snapshot: MonitorSnapshot,
    times: DoubleArray,
    series: List<ChartSeries>,
    window: Double,
    height: Dp,
    guide: Pair<Double, String>? = null,
) {
    val colors = groupedColors()
    val last = times.lastOrNull() ?: 0.0
    // As wide as what there is, until there is the whole window: a page
    // just opened draws across the chart, not in a corner of it.
    val reach = min(window, max(last - (times.firstOrNull() ?: 0.0), 1.0))
    val end by animateFloatAsState(last.toFloat(), tween(300, easing = FastOutSlowInEasing), label = "chart-end")
    val span by animateFloatAsState(reach.toFloat(), tween(300, easing = FastOutSlowInEasing), label = "chart-span")
    val firstShown = max(0, times.indexOfFirst { it >= last - reach } - 1)
    val peak = series.maxOfOrNull { s -> (firstShown until min(times.size, s.values.size)).maxOfOrNull { s.values[it] } ?: 0.0 } ?: 0.0
    val shownGuide = guide?.takeIf { peak >= it.first * 0.6 }
    val (top, step) = loadSteps(max(peak, shownGuide?.first ?: 0.0))
    val shownTop by animateFloatAsState(top.toFloat(), tween(300), label = "chart-top")
    val measurer = rememberTextMeasurer()
    val labelStyle = TextStyle(fontSize = 10.sp, color = colors.secondary, fontFeatureSettings = "tnum")
    val tipStyle = TextStyle(fontSize = 11.sp, color = colors.primary, fontFeatureSettings = "tnum")
    var picked by remember { mutableStateOf<Float?>(null) }
    val clock = remember { DateFormat.getTimeInstance(DateFormat.SHORT) }
    val clockSeconds = remember { DateFormat.getTimeInstance(DateFormat.MEDIUM) }
    val axisLabel = { v: Double -> String.format(Locale.getDefault(), if (step < 1) "%.2f" else "%.0f", v) }
    val valueLabel = { v: Double -> String.format(Locale.getDefault(), "%.2f", v) }
    Canvas(
        Modifier
            .fillMaxWidth()
            .height(height)
            .pointerInput(Unit) {
                detectHorizontalDragGestures(
                    onDragStart = { picked = it.x },
                    onDragEnd = { picked = null },
                    onDragCancel = { picked = null },
                ) { change, _ ->
                    change.consume()
                    picked = change.position.x
                }
            }
            .semantics {
                contentDescription = series.joinToString(", ") { s -> s.label + " " + (s.values.lastOrNull()?.let(valueLabel) ?: "–") }
            },
    ) {
        // The scale's values, and a column at the side as wide as the
        // widest of them: a "10" leaves the plot more room than a "0.25".
        val steps = (top / step).roundToInt()
        val levels = (0..steps).map { k -> Pair(1f - k.toFloat() / steps, k * step) }
        val levelTexts = levels.map { (_, value) -> measurer.measure(axisLabel(value), labelStyle) }
        val axis = (levelTexts.maxOfOrNull { it.size.width } ?: 0) + 8.dp.toPx()
        val foot = 16.dp.toPx()
        // Room at the right for the latest point's dot.
        val pad = 7.dp.toPx()
        val plotW = size.width - axis
        val plotH = size.height - foot
        val from = end - span
        val topValue = max(shownTop, 0.1f)
        val room = plotH - 1.dp.toPx()
        fun x(t: Double) = ((t - from) / span).toFloat() * (plotW - pad)
        fun y(v: Double) = plotH - (min(v, topValue.toDouble()) / topValue).toFloat() * room
        // The hours under it, each with a dashed line.
        val origin = snapshot.startedMs / 1000
        val (ticks, tickStep) = timeTicks(origin + from, origin + end)
        for (tick in ticks) {
            val tx = x(tick - origin)
            if (tx < 0f || tx > plotW - pad) continue
            drawLine(colors.hairline.copy(alpha = 0.6f), Offset(tx, 0f), Offset(tx, plotH), strokeWidth = 1f, pathEffect = PathEffect.dashPathEffect(floatArrayOf(6f, 6f)))
            // Seconds only where the ticks are closer than a minute.
            val text = measurer.measure((if (tickStep < 60) clockSeconds else clock).format(Date((tick * 1000).toLong())), labelStyle)
            drawText(text, topLeft = Offset((tx - text.size.width / 2f).coerceIn(0f, plotW - text.size.width), plotH + 3.dp.toPx()))
        }
        // The scale: a hairline a step, and their values at the side.
        for ((index, level) in levels.withIndex()) {
            val gy = (level.first * plotH).coerceIn(0.5f, plotH - 0.5f)
            drawLine(colors.hairline.copy(alpha = 0.5f), Offset(0f, gy), Offset(plotW, gy), strokeWidth = 1f)
            val text = levelTexts[index]
            drawText(text, topLeft = Offset(size.width - text.size.width, (gy - text.size.height / 2f).coerceIn(0f, plotH - text.size.height)))
        }
        // The guide, a dashed level with what it is over its left end.
        shownGuide?.let { (level, name) ->
            val gy = y(level)
            if (gy >= 0f) {
                drawLine(colors.secondary.copy(alpha = 0.6f), Offset(0f, gy), Offset(plotW, gy), strokeWidth = 1.dp.toPx(), pathEffect = PathEffect.dashPathEffect(floatArrayOf(8f, 6f)))
                val text = measurer.measure(name, labelStyle)
                drawText(text, topLeft = Offset(2.dp.toPx(), max(0f, gy - text.size.height - 1.dp.toPx())))
            }
        }
        val ends = mutableListOf<Pair<Offset, Color>>()
        clipRect(0f, 0f, plotW, plotH) {
            for (s in series) {
                val count = min(times.size, s.values.size)
                if (firstShown >= count) continue
                val xs = FloatArray(count - firstShown) { x(times[firstShown + it]) }
                val ys = FloatArray(count - firstShown) { y(s.values[firstShown + it]) }
                val line = monotone(xs, ys)
                val area = Path().apply {
                    addPath(line)
                    lineTo(xs.last(), plotH)
                    lineTo(xs.first(), plotH)
                    close()
                }
                // Strongest at the line, fading toward the foot.
                drawPath(area, Brush.verticalGradient(listOf(s.color.copy(alpha = 0.1f), s.color.copy(alpha = 0f)), startY = 0f, endY = plotH))
                drawPath(line, s.color, style = Stroke(2.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
                ends += Offset(xs.last(), ys.last()) to s.color
            }
        }
        // The latest points, once they have slid in.
        for ((at, color) in ends) {
            if (at.x > plotW - pad + 0.5f) continue
            drawCircle(colors.card, 6.dp.toPx(), at)
            drawCircle(color, 4.dp.toPx(), at)
        }
        // The values where the finger is.
        val px = picked
        if (px != null && times.isNotEmpty()) {
            var best = -1
            for (i in firstShown until times.size) if (best < 0 || abs(x(times[i]) - px) < abs(x(times[best]) - px)) best = i
            if (best >= 0) tooltip(snapshot, times, series, best, x(times[best]).coerceIn(0f, plotW), plotW, plotH, ::y, measurer, labelStyle, tipStyle, clockSeconds, valueLabel, colors.card, colors.hairline, colors.secondary)
        }
    }
}

private fun DrawScope.tooltip(
    snapshot: MonitorSnapshot,
    times: DoubleArray,
    series: List<ChartSeries>,
    best: Int,
    rx: Float,
    plotW: Float,
    plotH: Float,
    y: (Double) -> Float,
    measurer: androidx.compose.ui.text.TextMeasurer,
    labelStyle: TextStyle,
    tipStyle: TextStyle,
    clock: DateFormat,
    valueLabel: (Double) -> String,
    card: Color,
    hairline: Color,
    secondary: Color,
) {
    drawLine(secondary.copy(alpha = 0.35f), Offset(rx, 0f), Offset(rx, plotH), strokeWidth = 1.dp.toPx())
    val head = measurer.measure(clock.format(Date(snapshot.millis(times[best]))), labelStyle)
    val lines = listOf(head) + series.map { s -> measurer.measure(s.label + "  " + (s.values.getOrNull(best)?.let(valueLabel) ?: "–"), tipStyle) }
    val dot = 8.dp.toPx()
    val padIn = 8.dp.toPx()
    val w = lines.maxOf { it.size.width } + dot + padIn * 2
    val h = lines.sumOf { it.size.height } + padIn * 2
    val left = if (rx + 8.dp.toPx() + w <= plotW) rx + 8.dp.toPx() else max(0f, rx - 8.dp.toPx() - w)
    drawRoundRect(card, Offset(left, 0f), Size(w, h), CornerRadius(8.dp.toPx()))
    drawRoundRect(hairline, Offset(left, 0f), Size(w, h), CornerRadius(8.dp.toPx()), style = Stroke(1f))
    var ty = padIn
    for ((i, text) in lines.withIndex()) {
        if (i > 0) {
            val s = series[i - 1]
            drawCircle(s.color, 3.dp.toPx(), Offset(left + padIn + 3.dp.toPx(), ty + text.size.height / 2f))
            val vy = y(s.values.getOrElse(best) { 0.0 })
            drawCircle(card, 5.dp.toPx(), Offset(rx, vy))
            drawCircle(s.color, 3.5.dp.toPx(), Offset(rx, vy))
        }
        drawText(text, topLeft = Offset(left + padIn + if (i > 0) dot else 0f, ty))
        ty += text.size.height
    }
}

/// A rate chart's series: its name, what its chip says before its figure
/// ("↑", "Read", or nothing), its hue, and one value a sample (a share not
/// known is NaN); `now`, what its chip says with no bar framed, if not its
/// half's top.
private class BarSeries(val label: String, val mark: String, val colors: List<Color>, val values: DoubleArray, val now: Double? = null)

/// A bar's samples, averaged, and its latest sample's time.
private class Bar(val id: Int, val up: Double, val down: Double, val t: Double)

/// A rate as bars over the last few minutes, a few samples to a bar (as
/// many as fit the width): the first series rising over the middle and the
/// second, if there is one, falling under it, each half to its own scale,
/// whose top the chip at its left says. Each bar has a track behind it, so
/// the minutes still to come show empty; new bars slide in at the right,
/// the newest growing as its samples come. A finger drawn across it frames
/// a bar, and the chips say its values and the foot its time. Shares
/// (`percent`, a GPU's) stand each half on 100 %, and their chips say the
/// figure now.
@Composable
private fun RateBars(snapshot: MonitorSnapshot, history: MonitorHistory, upper: BarSeries, lower: BarSeries?, height: Dp, ink: Ink, percent: Boolean = false) {
    val times = history.t
    val colors = groupedColors()
    val measurer = rememberTextMeasurer()
    val chipStyle = TextStyle(fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = colors.primary, fontFeatureSettings = "tnum")
    val footStyle = TextStyle(fontSize = 11.sp, color = colors.secondary, fontFeatureSettings = "tnum")
    val clock = remember { DateFormat.getTimeInstance(DateFormat.MEDIUM) }
    var picked by remember { mutableStateOf<Float?>(null) }
    val figure = { v: Double -> if (v.isNaN()) "–" else if (percent) MonitorFormat.percent(v) else MonitorFormat.rate(v) }
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        // A bar is `per` samples, `per` the least that fits the window's
        // samples into bars at least 9 dp apart. Bars go by the samples'
        // numbers, not their times, so each holds `per` of them however far
        // apart they came, and a sample stays in its bar as new ones come.
        val interval = max(snapshot.interval, 1).toDouble()
        val capacity = max(1, (windowOf(snapshot.interval) / interval).roundToInt())
        val fit = max(8, (maxWidth / 9.dp).toInt())
        val per = max(1, (capacity + fit - 1) / fit)
        val count = (capacity + per - 1) / per
        val newest = if (times.isEmpty()) 0 else (history.first + times.size - 1) / per
        val bars = remember(times, upper.values, lower?.values, per, count) {
            // Each half's sum and how many samples it has: a share not
            // known counts for neither.
            val sums = HashMap<Int, DoubleArray>()
            for ((i, t) in times.withIndex()) {
                val b = (history.first + i) / per
                if (b <= newest - count) continue
                val sum = sums.getOrPut(b) { DoubleArray(5) }
                val up = upper.values.getOrElse(i) { Double.NaN }
                if (!up.isNaN()) {
                    sum[0] += up
                    sum[1] += 1
                }
                val down = lower?.values?.getOrElse(i) { Double.NaN } ?: Double.NaN
                if (!down.isNaN()) {
                    sum[2] += down
                    sum[3] += 1
                }
                sum[4] = t
            }
            // A half with nothing known in its bar is NaN; a bar with
            // nothing known at all is its track alone, as one still to come.
            sums.keys.sorted().mapNotNull { b ->
                sums.getValue(b).let {
                    if (it[1] == 0.0 && it[3] == 0.0) null else Bar(b, if (it[1] > 0) it[0] / it[1] else Double.NaN, if (it[3] > 0) it[2] / it[3] else Double.NaN, it[4])
                }
            }
        }
        val peakUp = bars.maxOfOrNull { it.up.takeUnless(Double::isNaN) ?: 0.0 } ?: 0.0
        val peakDown = bars.maxOfOrNull { it.down.takeUnless(Double::isNaN) ?: 0.0 } ?: 0.0
        // Each half to its own top; a kilobyte a second at least, so an
        // idle line's few bytes stay small. A share's is the whole.
        val wholeUp = if (percent) 100.0 else max(peakUp, 1024.0)
        val wholeDown = if (percent) 100.0 else max(peakDown, 1024.0)
        val topUp by animateFloatAsState(wholeUp.toFloat(), tween(300), label = "bars-up")
        val topDown by animateFloatAsState(wholeDown.toFloat(), tween(300), label = "bars-down")
        // Bars of another size are other bars: no sliding between them.
        val slide by key(per) { animateFloatAsState(newest.toFloat(), tween(300, easing = FastOutSlowInEasing), label = "bars-slide") }
        // The newest bar grows from nothing and then eases to each new
        // average of its samples.
        val last = bars.lastOrNull()?.takeIf { it.id == newest }
        val growUp = remember { Animatable(0f) }
        val growDown = remember { Animatable(0f) }
        var growing by remember { mutableIntStateOf(Int.MIN_VALUE) }
        LaunchedEffect(newest, last?.up, last?.down) {
            if (growing != newest) {
                growUp.snapTo(0f)
                growDown.snapTo(0f)
                growing = newest
            }
            launch { growUp.animateTo((last?.up?.takeUnless(Double::isNaN) ?: 0.0).toFloat(), tween(300)) }
            launch { growDown.animateTo((last?.down?.takeUnless(Double::isNaN) ?: 0.0).toFloat(), tween(300)) }
        }
        Canvas(
            Modifier
                .fillMaxWidth()
                .height(height + 20.dp)
                .pointerInput(Unit) {
                    detectHorizontalDragGestures(
                        onDragStart = { picked = it.x },
                        onDragEnd = { picked = null },
                        onDragCancel = { picked = null },
                    ) { change, _ ->
                        change.consume()
                        picked = change.position.x
                    }
                }
                .semantics {
                    contentDescription = listOfNotNull(upper, lower).joinToString(", ") { s -> s.label + " " + ((s.now ?: s.values.lastOrNull())?.takeUnless(Double::isNaN)?.let(figure) ?: "–") }
                },
        ) {
            val plotW = size.width
            val plotH = height.toPx()
            val pitch = plotW / count
            val barW = max(2f, (pitch * 0.56f))
            val mirror = lower != null
            val base = if (mirror) plotH / 2 else plotH
            val room = if (mirror) plotH / 2 else plotH
            val gap = if (mirror) 1.5.dp.toPx() else 0f
            // Bar b's middle; the newest at the right once it has slid in.
            fun x(b: Int) = plotW - (slide - b + 0.5f) * pitch
            fun length(v: Double, top: Float) = if (v.isNaN() || v <= 0) 0f else max(barW, ((room - gap) * (v / top)).toFloat()).coerceAtMost(room - gap)
            val radius = CornerRadius(barW / 2)
            val upBrush = Brush.verticalGradient(listOf(upper.colors.last(), upper.colors.first()), startY = 0f, endY = base)
            val downBrush = lower?.let { Brush.verticalGradient(listOf(it.colors.first(), it.colors.last()), startY = base, endY = plotH) }
            val track = ink.off.copy(alpha = 0.55f)
            clipRect(0f, 0f, plotW, plotH) {
                for (b in (floor(slide).toInt() - count)..newest) {
                    val cx = x(b)
                    if (cx < -pitch || cx > plotW + pitch) continue
                    drawRoundRect(track, Offset(cx - barW / 2, 0f), Size(barW, plotH), radius)
                }
                for (bar in bars) {
                    val cx = x(bar.id)
                    if (cx < -pitch || cx > plotW + pitch) continue
                    val newestOne = bar.id == newest
                    val up = if (newestOne) (if (growing == newest) growUp.value.toDouble() else 0.0) else bar.up
                    val down = if (newestOne) (if (growing == newest) growDown.value.toDouble() else 0.0) else bar.down
                    val hu = length(up, topUp)
                    if (hu > 0f) drawRoundRect(upBrush, Offset(cx - barW / 2, base - gap - hu), Size(barW, hu), radius)
                    if (downBrush != null) {
                        val hd = length(down, topDown)
                        if (hd > 0f) drawRoundRect(downBrush, Offset(cx - barW / 2, base + gap), Size(barW, hd), radius)
                    }
                }
            }
            // The bar under the finger, framed, and its time under it.
            val px = picked
            val selected = px?.let { at -> (slide + 0.5f - (plotW - at) / pitch).roundToInt().let { b -> bars.firstOrNull { it.id == b } } }
            if (selected != null) {
                val cx = x(selected.id)
                val frameW = barW + 8.dp.toPx()
                val frameRadius = CornerRadius(frameW / 2)
                drawRoundRect(colors.primary.copy(alpha = 0.06f), Offset(cx - frameW / 2, -3.dp.toPx()), Size(frameW, plotH + 6.dp.toPx()), frameRadius)
                drawRoundRect(colors.primary.copy(alpha = 0.85f), Offset(cx - frameW / 2, -3.dp.toPx()), Size(frameW, plotH + 6.dp.toPx()), frameRadius, style = Stroke(2.dp.toPx()))
            }
            // The foot: how far back it reaches, and now; or the framed
            // bar's time.
            val footY = plotH + 5.dp.toPx()
            if (selected != null) {
                val text = measurer.measure(clock.format(Date(snapshot.millis(selected.t))), footStyle)
                drawText(text, topLeft = Offset((x(selected.id) - text.size.width / 2f).coerceIn(0f, plotW - text.size.width), footY))
            } else {
                val seconds = (count * per * interval).roundToInt()
                val from = measurer.measure(if (seconds < 120) tr("monitor.ago.s", seconds) else tr("monitor.ago.m", seconds / 60), footStyle)
                val now = measurer.measure(tr("monitor.now"), footStyle)
                drawText(from, topLeft = Offset(0f, footY))
                drawText(now, topLeft = Offset(plotW - now.size.width, footY))
            }
            // A half's figure, over its bars at the left: the framed bar's,
            // or the half's top (a share's now).
            fun chip(series: BarSeries, value: Double, top: Boolean) {
                val text = measurer.measure((if (series.mark.isEmpty()) "" else series.mark + " ") + figure(value), chipStyle)
                val padX = 8.dp.toPx()
                val padY = 3.dp.toPx()
                val w = text.size.width + padX * 2
                val h = text.size.height + padY * 2
                val at = Offset(4.dp.toPx(), if (top) 4.dp.toPx() else plotH - h - 4.dp.toPx())
                val shape = CornerRadius(h / 2)
                drawRoundRect(colors.card.copy(alpha = 0.92f), at, Size(w, h), shape)
                drawRoundRect(series.colors.first().copy(alpha = 0.22f), at, Size(w, h), shape)
                drawText(text, topLeft = Offset(at.x + padX, at.y + padY))
            }
            // No chips over an empty chart: no scale yet to say.
            if (bars.isNotEmpty()) {
                chip(upper, selected?.up ?: upper.now ?: wholeUp, top = true)
                if (lower != null) chip(lower, selected?.down ?: lower.now ?: wholeDown, top = false)
            }
        }
    }
}

// The process list.

private fun sorted(rows: List<MonitorProcess>, sort: String) =
    if (sort == "memory") rows.sortedByDescending { it.mem } else rows.sortedWith(compareByDescending<MonitorProcess> { it.cpu ?: -1.0 }.thenByDescending { it.mem })

/// The busiest programs, a table at the page's foot, and a row under it
/// that opens the full list. Folded, as it is at first, the host is not
/// asked for them.
@Composable
private fun ProcessesCard(feed: ServerMonitorFeed, sort: String, onSort: (String) -> Unit, ink: Ink, memoryTotal: Double?, retry: () -> Unit, open: () -> Unit) {
    MonitorCard("sliders-vertical", tr("monitor.processes"), ink.processes, "processes") {
        // Read here, so a new list redraws this card and not the page.
        val now = feed.processes
        // Folding lets the list go at once: the rows stay while the card
        // closes over them, rather than a "reading" in their place.
        var kept by remember { mutableStateOf<MonitorProcesses?>(null) }
        androidx.compose.runtime.SideEffect { if (now != null) kept = now }
        val list = now ?: kept
        val failed = list != null && list.state in listOf("failed", "unsupported")
        ProcessTable(
            sorted(list?.rows ?: emptyList(), sort).take(8),
            sort,
            onSort,
            list.waiting(),
            ink,
            memoryTotal = memoryTotal,
            failure = if (failed) list.reason ?: "" else null,
            retry = if (list?.state == "failed") retry else null,
        )
        Row(
            Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).clickable(onClick = open).padding(vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(tr("monitor.all"), color = ink.processes[0], fontSize = 15.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
            DesktopIcon("chevron-right", size = 16.dp, tint = ink.processes[0])
        }
    }
}

/// PID, name, user, processor and memory, the sorted column's head marked
/// and a tap on a head sorting by it. `failure` is the computer's reason
/// the list could not be read ("" when it gave none). Given the room
/// (`PROCESSES_ROOMY_AT`), the user's name has more of it and each
/// program's share of the memory (`memoryTotal`) has a column too.
@Composable
private fun ProcessTable(
    rows: List<MonitorProcess>,
    sort: String,
    onSort: (String) -> Unit,
    waiting: Boolean,
    ink: Ink,
    memoryTotal: Double? = null,
    failure: String? = null,
    retry: (() -> Unit)? = null,
) = BoxWithConstraints {
    val roomy = maxWidth >= PROCESSES_ROOMY_AT
    // The memory's total, when the shares have a column.
    val sharesOf = memoryTotal?.takeIf { roomy && it > 0 }
    val colors = groupedColors()
    val pid = 58.dp
    val user = if (roomy) 110.dp else 64.dp
    val cpu = 54.dp
    val share = 66.dp
    val mem = 66.dp
    val head = TextStyle(color = ink.processes[0], fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
    Column {
        Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(bottom = 8.dp)) {
            Text(tr("monitor.pid"), style = head, modifier = Modifier.width(pid))
            Text(tr("monitor.process"), style = head, modifier = Modifier.weight(1f))
            Text(tr("monitor.user"), style = head, modifier = Modifier.width(user), maxLines = 1)
            SortHead("cpu", tr("monitor.cpu.col"), sort, onSort, head, ink, cpu)
            if (sharesOf != null) Text(tr("monitor.memshare.col"), style = head, modifier = Modifier.width(share), maxLines = 1, textAlign = TextAlign.End)
            SortHead("memory", tr("monitor.mem.col"), sort, onSort, head, ink, mem)
        }
        Divider()
        if (waiting) {
            Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(vertical = 10.dp)) {
                CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp, color = colors.secondary)
                Spacer(Modifier.width(8.dp))
                Text(tr("monitor.starting"), color = colors.secondary, fontSize = 14.sp)
            }
        } else if (failure != null) {
            Column(Modifier.padding(vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    DesktopIcon("triangle-alert", size = 15.dp, tint = ink.serious)
                    Spacer(Modifier.width(6.dp))
                    Text(tr("monitor.failed"), color = ink.serious, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
                }
                if (failure.isNotEmpty()) Text(failure, color = colors.secondary, fontSize = 13.sp, maxLines = 3, overflow = TextOverflow.Ellipsis)
                if (retry != null) {
                    Text(
                        tr("monitor.retry"),
                        color = ink.processes[0],
                        fontSize = 14.sp,
                        fontWeight = FontWeight.Medium,
                        modifier = Modifier.clip(RoundedCornerShape(6.dp)).clickable(onClick = retry).padding(vertical = 2.dp),
                    )
                }
            }
        } else if (rows.isEmpty()) {
            Text(tr("monitor.processes.none"), color = colors.secondary, fontSize = 14.sp, modifier = Modifier.padding(vertical = 10.dp))
        }
        for (row in rows) {
            androidx.compose.runtime.key(row.pid) {
                Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(vertical = 7.dp)) {
                    Cell("${row.pid}", colors.primary, Modifier.width(pid))
                    Cell(row.name, colors.primary, Modifier.weight(1f), middle = true)
                    Cell(row.user, colors.secondary, Modifier.width(user))
                    Cell(row.cpu?.let { String.format(Locale.getDefault(), "%.1f", it) } ?: "–", colors.primary, Modifier.width(cpu), end = true, bold = sort == "cpu")
                    if (sharesOf != null) Cell(String.format(Locale.getDefault(), "%.1f", row.mem / sharesOf * 100), colors.primary, Modifier.width(share), end = true)
                    Cell(MonitorFormat.memory(row.mem), colors.primary, Modifier.width(mem), end = true, bold = sort == "memory")
                }
            }
        }
    }
}

/// From this width on the process table gives the user's name more room
/// and each program's share of the memory a column.
private val PROCESSES_ROOMY_AT = 560.dp

@Composable
private fun Cell(text: String, color: Color, modifier: Modifier, end: Boolean = false, bold: Boolean = false, middle: Boolean = false, size: TextUnit = 14.sp) {
    Text(
        text,
        color = color,
        fontSize = size,
        fontWeight = if (bold) FontWeight.SemiBold else null,
        maxLines = 1,
        overflow = if (middle) TextOverflow.MiddleEllipsis else TextOverflow.Ellipsis,
        textAlign = if (end) TextAlign.End else null,
        modifier = modifier.padding(end = 4.dp),
    )
}

@Composable
private fun SortHead(key: String, title: String, sort: String, onSort: (String) -> Unit, style: TextStyle, ink: Ink, width: Dp) {
    Row(
        Modifier.width(width).clickable { onSort(key) },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.End,
    ) {
        Text(title, style = style, maxLines = 1)
        if (sort == key) DesktopIcon("chevron-down", size = 12.dp, tint = ink.processes[0])
    }
}

/// Every one of the busiest programs, searched by name; the search goes to
/// the host with the page's own reading.
@Composable
private fun ProcessPage(model: TerminalModel, query: String, onQuery: (String) -> Unit, onBack: () -> Unit) =
    EvenFigures { ProcessList(model, query, onQuery, onBack) }

@Composable
private fun ProcessList(model: TerminalModel, query: String, onQuery: (String) -> Unit, onBack: () -> Unit) {
    val settings = AppSettings.get(LocalContext.current)
    val colors = groupedColors()
    val ink = remember(colors.dark) { Ink(colors.dark) }
    val list = model.serverMonitor.processes
    var sort by remember { mutableStateOf(settings.monitorSort) }
    GroupedPage(tr("monitor.processes"), onBack, ground = pageGround()) {
        GlassSearchField(query, tr("monitor.search"), Modifier.padding(horizontal = 16.dp).padding(top = 8.dp), onQuery)
        Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp).padding(top = 14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Panel {
                ProcessTable(
                    sorted(list?.rows ?: emptyList(), sort),
                    sort,
                    { sort = it; settings.monitorSort = it },
                    list.waiting(),
                    ink,
                    memoryTotal = model.serverMonitor.snapshot?.now?.memory?.total,
                )
            }
            if (list != null && !list.waiting()) {
                val footer = when {
                    list.state == "failed" && list.reason != null -> list.reason
                    list.total == 0 -> null
                    list.query.isEmpty() -> tr("monitor.processes.shown", list.rows.size, list.total)
                    else -> tr("monitor.processes.matched", list.matched)
                }
                footer?.let { Text(it, color = colors.secondary, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 8.dp)) }
            }
        }
    }
}
