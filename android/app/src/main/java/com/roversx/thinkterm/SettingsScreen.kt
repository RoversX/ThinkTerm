package com.roversx.thinkterm

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.BitmapFactory
import android.net.Uri
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.compose.animation.AnimatedContent
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.DesktopWindows
import androidx.compose.material.icons.filled.Remove
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.kyant.shapes.RoundedRectangle
import com.kyant.shapes.UnevenRoundedRectangle
import com.roversx.thinkterm.applock.AppLock
import java.util.Locale
import kotlinx.coroutines.delay

/// The app's preferences, in the prototype's eight sections (the iOS
/// SettingsSheet one to one). The Settings tab shows it with no terminal;
/// a terminal's menu shows it with one, and then the text size is the
/// live pane's and the log is offered.
@Composable
fun SettingsScreen(model: TerminalModel?, showLog: MutableState<Boolean>?, keyColumns: Int? = null, onDone: (() -> Unit)?) {
    val settings = AppSettings.get(LocalContext.current)
    // Reading the tag subscribes the screen: a language change relabels it.
    AppLanguage.tag
    // The pages gone into, from Settings' list: a section's page, and a
    // choice's screen over it.
    var pushed by remember { mutableStateOf(listOf<String>()) }
    RecordPage {
        when (pushed.lastOrNull()) {
            "diagnostics" -> PerformancePage.DIAGNOSTICS
            "timeline" -> PerformancePage.TIMELINE
            else -> PerformancePage.SETTINGS
        }
    }
    val push: (String) -> Unit = { pushed = pushed + it }
    val back: () -> Unit = { pushed = pushed.dropLast(1) }
    BackHandler(enabled = pushed.isNotEmpty(), onBack = back)

    AnimatedContent(
        targetState = pushed,
        transitionSpec = { pushTransition(targetState.size > initialState.size) },
        contentKey = { it.lastOrNull() ?: "" },
        label = "settings",
    ) { shown ->
        when (val top = shown.lastOrNull()) {
            null -> SettingsHome(onDone, push)
            "timeline" -> PerformanceTimeline(back)
            "language" -> OptionScreen(tr("language"), languages(), settings.language, back) { settings.language = it }
            "theme" -> ThemeScreen(settings, back)
            "lock.after" -> OptionScreen(tr("lock.after"), lockAfters(), AppLock.lockAfterSeconds.toString(), back) {
                AppLock.setLockAfter(it.toInt())
            }
            "k.keybar" -> KeyBarEditor(model, keyColumns, onBack = back)
            "tailscale" -> TailnetSettingsScreen(onBack = back)
            "licenses" -> LicensesScreen(onBack = back)
            else -> SettingsSection(top, settings, model, showLog, onDone, back, push)
        }
    }
}

/// A page Settings lists: its name, its icon (the desktop's) and its tile colour.
private class SettingsPage(val key: String, val title: () -> String, val icon: String, val tint: TileTint)

/// Apple's system colour: light mode's for the tile, dark mode's for the icon.
internal class TileTint(val light: Color, val dark: Color)

internal object TileColors {
    val gray = TileTint(Color(0xFF8E8E93), Color(0xFF8E8E93))
    val blue = TileTint(Color(0xFF007AFF), Color(0xFF0A84FF))
    val indigo = TileTint(Color(0xFF5856D6), Color(0xFF5E5CE6))
    val teal = TileTint(Color(0xFF30B0C7), Color(0xFF40C8E0))
    val orange = TileTint(Color(0xFFFF9500), Color(0xFFFF9F0A))
    val green = TileTint(Color(0xFF34C759), Color(0xFF30D158))
    val red = TileTint(Color(0xFFFF3B30), Color(0xFFFF453A))
    val purple = TileTint(Color(0xFFAF52DE), Color(0xFFBF5AF2))
}

private val SETTINGS_PAGES = listOf(
    SettingsPage("general", { tr("sec.general") }, "settings", TileColors.gray),
    SettingsPage("security", { tr("sec.security") }, "lock", TileColors.green),
    SettingsPage("appearance", { tr("sec.appearance") }, "palette", TileColors.blue),
    SettingsPage("terminal", { tr("sec.terminal") }, "square-terminal", TileColors.indigo),
    SettingsPage("interface", { tr("sec.interface") }, "columns-2", TileColors.teal),
    SettingsPage("agents", { tr("sec.agents") }, "sparkles", TileColors.purple),
    SettingsPage("keyboard", { tr("sec.keyboard") }, "keyboard", TileColors.gray),
    SettingsPage("gestures", { tr("sec.gestures") }, "pointer", TileColors.orange),
    SettingsPage("connection", { tr("sec.connection") }, "wifi", TileColors.green),
    SettingsPage("tailscale", { "Tailscale" }, "network", TileColors.blue),
    SettingsPage("diagnostics", { tr("diagnostics") }, "chart-no-axes-column", TileColors.red),
    SettingsPage("about", { tr("sec.about") }, "info", TileColors.gray),
)

private fun settingsPage(key: String) = SETTINGS_PAGES.first { it.key == key }

/// Settings' list: what there is to set, each with its icon on a tile of
/// its own, in iOS's groups.
@Composable
private fun SettingsHome(onDone: (() -> Unit)?, push: (String) -> Unit) {
    GroupedPage(tr("settings"), onBack = null, onDone = onDone) {
        Group(inset = TILE_ROW_INSET) {
            for (key in listOf("general", "security", "appearance", "terminal", "interface", "agents")) SettingsHomeRow(settingsPage(key), push)
        }
        Group(inset = TILE_ROW_INSET) {
            for (key in listOf("keyboard", "gestures", "connection", "tailscale")) SettingsHomeRow(settingsPage(key), push)
        }
        Group(inset = TILE_ROW_INSET) {
            SettingsHomeRow(settingsPage("diagnostics"), push)
            SettingsHomeRow(settingsPage("about"), push)
        }
    }
}

/// A page's row on the home list; the lock and Tailscale also show their state.
@Composable
private fun SettingsHomeRow(page: SettingsPage, push: (String) -> Unit) {
    GroupRow(onClick = { push(page.key) }) {
        GlassTile(page.icon, page.tint, modifier = Modifier.padding(end = TILE_TRAIL))
        when (page.key) {
            "security" -> RowTitleValue(page.title()) { RowValue(tr(if (AppLock.enabled) "status.on" else "status.off")) }
            "tailscale" -> RowTitleValue(page.title()) { TailnetState() }
            else -> RowTitle(page.title())
        }
        RowChevron()
    }
}

/// The tailnet's state, with a coloured dot while it is on.
@Composable
private fun TailnetState() {
    val state = if (TailnetStore.enabled) TailnetStore.status.state else "off"
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        if (state != "off") Box(Modifier.size(8.dp).background(TailnetStore.color, CircleShape))
        RowValue(
            when (state) {
                "off" -> tr("tn.off")
                "connected" -> tr("tn.connected.short")
                else -> TailnetStore.summary
            },
        )
    }
}

/// An icon tile lit like iOS's glass icons. Light mode: coloured tile, white
/// icon; dark mode: black tile, coloured icon. As the iOS app's GlassTile.
@Composable
internal fun GlassTile(icon: String, tint: TileTint, size: Dp = TILE_SIZE, modifier: Modifier = Modifier) {
    val dark = groupedColors().dark
    val shape = remember(size) { RoundedRectangle(size * 0.26f) }
    val ground = if (dark) {
        DARK_TILE
    } else {
        remember(tint) { Brush.verticalGradient(listOf(lerp(tint.light, Color.White, 0.1f), tint.light, lerp(tint.light, Color.Black, 0.08f))) }
    }
    Box(
        modifier
            .size(size)
            .background(ground, shape)
            .background(if (dark) DARK_TILE_SHEEN else TILE_SHEEN, shape)
            .border(maxOf(0.6.dp, size / 48), if (dark) DARK_TILE_RIM else TILE_RIM, shape),
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon(icon, size = size * 0.6f, tint = if (dark) tint.dark else Color.White, stroke = 2.5f)
    }
}

private val TILE_SHEEN = Brush.verticalGradient(0f to Color.White.copy(alpha = 0.12f), 0.5f to Color.White.copy(alpha = 0f))
private val TILE_RIM = Brush.verticalGradient(listOf(Color.White.copy(alpha = 0.45f), Color.White.copy(alpha = 0.05f), Color.White.copy(alpha = 0.15f)))
/// Dark mode: a black tile, sheen and rim quieter, so the icon carries the colour.
private val DARK_TILE = Brush.verticalGradient(listOf(Color(0xFF161618), Color.Black))
private val DARK_TILE_SHEEN = Brush.verticalGradient(0f to Color.White.copy(alpha = 0.08f), 0.5f to Color.White.copy(alpha = 0f))
private val DARK_TILE_RIM = Brush.verticalGradient(listOf(Color.White.copy(alpha = 0.3f), Color.White.copy(alpha = 0.04f), Color.White.copy(alpha = 0.1f)))

/// The project's home, as the desktop's About links it.
private const val ABOUT_REPO = "https://github.com/RoversX/thinkterm"

/// About, as the desktop's About page has it: the app and its version,
/// what it is built as and under, where it comes from, and who makes it.
@Composable
private fun ColumnScope.AboutContent(onDone: (() -> Unit)?, onLicenses: () -> Unit) {
    val context = LocalContext.current
    val colors = groupedColors()
    val info = remember(context) {
        runCatching { context.packageManager.getPackageInfo(context.packageName, PackageManager.PackageInfoFlags.of(0)) }.getOrNull()
    }
    val version = info?.versionName ?: "0"
    val build = info?.longVersionCode?.toString() ?: "0"
    val platform = "Android ${android.os.Build.VERSION.RELEASE} · ${android.os.Build.SUPPORTED_ABIS.firstOrNull() ?: ""}"
    val icon = remember(context) {
        runCatching { context.assets.open("app_icon.png").use { BitmapFactory.decodeStream(it)?.asImageBitmap() } }.getOrNull()
    }
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1400)
            copied = false
        }
    }
    fun open(address: String) {
        runCatching { context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(address))) }
    }

    // The head: the app's icon, its name, its version, and the way to copy
    // what a bug report needs on its first lines.
    Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally) {
        if (icon != null) Image(icon, contentDescription = null, modifier = Modifier.size(92.dp))
        Spacer(Modifier.height(10.dp))
        Text("ThinkTerm", color = colors.primary, fontSize = 28.sp, fontWeight = FontWeight.Bold)
        Spacer(Modifier.height(3.dp))
        Text(tr("about.versionline", version), color = colors.secondary, fontSize = 15.sp)
        Spacer(Modifier.height(14.dp))
        Row(
            Modifier
                .height(38.dp)
                .glass(LocalGroundGlass.current, colors.dark, CircleShape)
                .clickable {
                    val text = listOf(
                        "ThinkTerm $version",
                        "Build: $build",
                        "OS: Android ${android.os.Build.VERSION.RELEASE} (API ${android.os.Build.VERSION.SDK_INT})",
                        "Device: ${android.os.Build.MANUFACTURER} ${android.os.Build.MODEL}",
                    ).joinToString("\n")
                    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                    cm?.setPrimaryClip(ClipData.newPlainText("ThinkTerm", text))
                    copied = true
                }
                .padding(horizontal = 18.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            DesktopIcon(if (copied) "check" else "copy", size = 16.dp, tint = colors.primary)
            Spacer(Modifier.width(7.dp))
            Text(tr(if (copied) "copied" else "about.copy"), color = colors.primary, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
        }
    }

    Group(inset = TILE_ROW_INSET) {
        AboutRow("package", TileColors.blue, tr("version"), version)
        // A line of its own only when it says something the version does not.
        if (build != version) AboutRow("git-branch", TileColors.indigo, tr("about.build"), build)
        AboutRow("cpu", TileColors.teal, tr("about.platform"), platform)
        // As the packages declare it; the desktop's About says the same.
        AboutRow("scale", TileColors.orange, tr("about.license"), "GPL-3.0-only")
    }
    Group {
        AboutLink(tr("about.source")) { open(ABOUT_REPO) }
        AboutLink(tr("about.releasenotes")) { open("$ABOUT_REPO/releases") }
        // In the app, as the iPhone app has them: every license it ships.
        GroupRow(onClick = onLicenses) {
            RowTitle(tr("licenses"))
            RowChevron()
        }
        AboutLink(tr("about.privacy")) { open("$ABOUT_REPO/blob/main/PRIVACY.md") }
    }
    Group {
        // The first run's sky and pages again, over the app.
        GroupRow(onClick = {
            onDone?.invoke()
            LaunchSky.showAgain()
        }) { RowTitle(tr("ob.show"), color = LeadBlue) }
    }
    // Who makes it, at the foot.
    Row(
        Modifier.fillMaxWidth().padding(top = 36.dp, bottom = 12.dp),
        horizontalArrangement = Arrangement.Center,
        verticalAlignment = Alignment.Bottom,
    ) {
        // In the text's own colour, as the desktop draws it; the year a step
        // quieter.
        MakerLogo(30.dp, colors.primary)
        Spacer(Modifier.width(10.dp))
        Text("© 2026", color = colors.secondary, fontSize = 12.sp)
    }
}

/// One of About's facts: its tile, its name, and what it is.
@Composable
private fun AboutRow(icon: String, tint: TileTint, title: String, value: String) {
    GroupRow {
        GlassTile(icon, tint, modifier = Modifier.padding(end = TILE_TRAIL))
        RowTitleValue(title) { RowValue(value) }
    }
}

/// A page of the project's, opened in the browser.
@Composable
private fun AboutLink(title: String, onClick: () -> Unit) {
    GroupRow(onClick = onClick) {
        RowTitle(title)
        DesktopIcon("arrow-up-right", size = 18.dp, tint = groupedColors().tertiary, stroke = 2.5f)
    }
}

/// One of Settings' pages: its preferences, in titled sections.
@Composable
private fun SettingsSection(
    key: String,
    settings: AppSettings,
    model: TerminalModel?,
    showLog: MutableState<Boolean>?,
    onDone: (() -> Unit)?,
    onBack: () -> Unit,
    onPush: (String) -> Unit,
) {
    GroupedPage(settingsPage(key).title(), onBack = onBack) {
        when (key) {
            "general" -> Group {
                PushRow(tr("language"), label(languages(), settings.language)) { onPush("language") }
            }
            "security" -> {
                // The app lock (android/applock): turned on only once the
                // phone's check passes, so it can always be lifted.
                val context = LocalContext.current
                val activity = LocalActivity.current
                // On with no screen lock left (taken off since), the app is
                // not held shut: the footer says what puts it back.
                val canLock = AppLock.available(context)
                Group(footer = tr(if (canLock) "lock.note.android" else "lock.nopasscode.android")) {
                    // Either way only once the check passes: off too, or
                    // whoever holds the open app could take it off.
                    SwitchRow(tr("lock.app"), AppLock.enabled) { on ->
                        if (activity == null) return@SwitchRow
                        if (on) AppLock.turnOn(activity, tr("lock.reason.on")) else AppLock.turnOff(activity, tr("lock.reason.off"))
                    }
                    if (AppLock.enabled) {
                        PushRow(tr("lock.after"), label(lockAfters(), AppLock.lockAfterSeconds.toString())) { onPush("lock.after") }
                    }
                }
            }
            "appearance" -> {
                // A live preview of the choices below.
                TerminalPreview(settings, Modifier.padding(start = CARD_INSET, end = CARD_INSET, top = 16.dp))
                Group(tr("sec.colors")) {
                    val scheme = settings.schemeName
                    PushRow(
                        tr("theme"),
                        if (scheme == Schemes.FOLLOW_DESKTOP) tr("followhost") else scheme,
                        swatch = Schemes.background(scheme),
                    ) { onPush("theme") }
                    val levels = contrasts()
                    val level = levels.indexOfFirst { it.value == settings.contrast }.coerceAtLeast(0)
                    SegmentRow(tr("contrast"), levels.map { it.label }, level) { settings.contrast = levels[it].value }
                }
                Group(tr("sec.text")) {
                    if (model != null) LiveTextSize(model) else TextSizeStepper(settings)
                    FontRow(settings)
                }
            }
            "terminal" -> {
                Group(tr("sec.scroll")) {
                    SegmentRow(
                        tr("scroll.style"),
                        listOf(tr("scroll.stepped"), tr("scroll.smooth")),
                        if (settings.smoothScroll) 1 else 0,
                    ) { settings.smoothScroll = it == 1 }
                    SwitchRow(tr("scrollbar"), settings.scrollbar) { settings.scrollbar = it }
                }
                Group(tr("cursor")) {
                    CursorRow(settings)
                    SwitchRow(tr("cursor.blink"), settings.cursorBlink) { settings.cursorBlink = it }
                }
                Group(tr("sec.other")) {
                    SwitchRow(tr("bell"), settings.bell) { settings.bell = it }
                    val modes = resizes()
                    SegmentRow(
                        tr("resize.mode"),
                        modes.map { it.label },
                        modes.indexOfFirst { it.value == settings.resizeMode }.coerceAtLeast(0),
                    ) { settings.resizeMode = modes[it].value }
                }
            }
            "interface" -> {
                // A phone's sidebar over the terminal: over the whole screen,
                // or a drawer the screen slides off. A tablet keeps the drawer.
                if (LocalConfiguration.current.smallestScreenWidthDp < PHONE_WIDTH_DP) {
                    Group(tr("i.sidebar"), footer = tr("i.sidebar.note")) {
                        SegmentRow(
                            tr("i.sidebar.style"),
                            listOf(tr("i.sidebar.drawer"), tr("i.sidebar.cover")),
                            if (settings.sidebarCover) 1 else 0,
                        ) { settings.sidebarCover = it == 1 }
                    }
                }
                // The Threads home's projects by repository, every host's
                // together, or host by host.
                Group(tr("threads"), footer = tr("i.byrepo.note")) {
                    SwitchRow(tr("i.byrepo"), settings.byRepo) {
                        settings.byRepo = it
                        // Every host's session asks, or stops asking and
                        // forgets, now.
                        Sessions.all.forEach { model -> model.applyByRepo() }
                    }
                    if (settings.byRepo) {
                        SwitchRow(tr("i.repohost"), settings.repoHost) { settings.repoHost = it }
                    }
                }
                Group(tr("tabs")) {
                    TabWidthRow(tr("i.tab.width"), settings.windowTabWidth) { settings.windowTabWidth = it }
                    SwitchRow(tr("i.panebars"), settings.paneBars) { settings.paneBars = it }
                    TabWidthRow(tr("i.pane.tab.width"), settings.paneTabWidth, settings.paneBars) { settings.paneTabWidth = it }
                }
                Group(tr("sec.other")) {
                    SwitchRow(tr("sky.haptics"), settings.skyHaptics) { settings.skyHaptics = it }
                }
            }
            "agents" -> Group(footer = tr("chat.first.note")) {
                SwitchRow(tr("chat.first"), settings.chatFirst) { settings.chatFirst = it }
                val sizes = listOf("s", "m", "l", "xl")
                SegmentRow(
                    tr("chat.text"),
                    sizes.map { tr("chat.text.$it") },
                    sizes.indexOf(settings.chatText).coerceAtLeast(0),
                ) { settings.chatText = sizes[it] }
                SegmentRow(
                    tr("chat.reveal"),
                    listOf(tr("chat.reveal.stream"), tr("chat.reveal.blocks")),
                    if (settings.chatReveal == "blocks") 1 else 0,
                ) { settings.chatReveal = if (it == 1) "blocks" else "stream" }
            }
            "keyboard" -> Group {
                PushRow(tr("k.keybar"), tr(if (settings.keyBarRows == 2) "k.rows.two" else "k.rows.one")) { onPush("k.keybar") }
                SwitchRow(tr("k.haptics"), settings.hapticKeys) { settings.hapticKeys = it }
                SwitchRow(tr("keyboard.incognito"), settings.incognitoKeyboard) { settings.incognitoKeyboard = it }
            }
            "gestures" -> Group {
                SwitchRow(tr("g.pinch"), settings.pinchZoom) { settings.pinchZoom = it }
                SwitchRow(tr("g.twofinger"), settings.twoFingerHidesKeyboard) { settings.twoFingerHidesKeyboard = it }
                SwitchRow(tr("g.longpress"), settings.longPressSelects) { settings.longPressSelects = it }
            }
            "connection" -> {
                Group {
                    SwitchRow(tr("c.autoreconnect"), settings.autoReconnect) { settings.autoReconnect = it }
                    val keepAlive = settings.keepAliveSeconds
                    StepperRow(
                        tr("c.keepalive"),
                        if (keepAlive == 0) tr("off") else "$keepAlive s",
                        canMinus = keepAlive > 0,
                        canPlus = keepAlive < 300,
                        onMinus = { settings.keepAliveSeconds = (settings.keepAliveSeconds - 15).coerceIn(0, 300) },
                        onPlus = { settings.keepAliveSeconds = (settings.keepAliveSeconds + 15).coerceIn(0, 300) },
                    )
                    SwitchRow(tr("c.background"), settings.keepSessionInBackground) { settings.keepSessionInBackground = it }
                }
                Group(footer = tr("c.quic.foot")) {
                    SwitchRow(tr("c.quic"), settings.quic) { settings.quic = it }
                }
                // Hosts through the app's own tailnet node: a switch of
                // their own, that goes only with QUIC's.
                if (TailnetStore.supported) {
                    Group(footer = tr("c.quic.tailnet.foot")) {
                        SwitchRow(tr("c.quic.tailnet"), settings.quicTailnet, enabled = settings.quic) {
                            settings.quicTailnet = it
                        }
                    }
                }
                Group(footer = tr("monitor.setting.foot")) {
                    SwitchRow(tr("monitor.setting"), settings.serverStatus) { settings.serverStatus = it }
                }
            }
            "diagnostics" -> {
                PerformanceSection { onPush("timeline") }
                if (showLog != null) Group(footer = tr("showlog.foot")) {
                    SwitchRow(tr("showlog"), showLog.value) {
                        showLog.value = it
                        model?.wantsStats = it || settings.devMode
                    }
                    SwitchRow(tr("devmode"), settings.devMode) {
                        settings.devMode = it
                        model?.wantsStats = showLog.value || it
                    }
                }
            }
            "about" -> AboutContent(onDone) { onPush("licenses") }
        }
    }
}

/// The terminal fonts, each name in its own face.
@Composable
private fun FontRow(settings: AppSettings) {
    val context = LocalContext.current
    val faces = fonts()
    val families = remember(context) { faces.map { TerminalFonts.family(context, it.value) } }
    val chosen = faces.indexOfFirst { it.value == settings.fontFamily }.coerceAtLeast(0)
    SegmentRow(tr("font.family")) { modifier ->
        IosSegments(faces.map { it.label }, chosen, modifier, families) { settings.fontFamily = faces[it].value }
    }
}

/// The cursor's shapes, drawn.
@Composable
private fun CursorRow(settings: AppSettings) {
    val shapes = cursors()
    val chosen = shapes.indexOfFirst { it.value == settings.cursorStyle }.coerceAtLeast(0)
    SegmentRow(tr("cursor.style")) { modifier ->
        IosSegments(
            shapes.size,
            chosen,
            modifier,
            height = 36.dp,
            describe = { shapes[it].label },
            onSelect = { settings.cursorStyle = shapes[it].value },
        ) { index, on -> CursorShape(shapes[index].value, on) }
    }
}

/// A cursor shape drawn in a faint cell; "auto" is a word.
@Composable
private fun CursorShape(style: String, on: Boolean) {
    val colors = groupedColors()
    if (style == "auto") {
        Text(
            tr("cursor.auto.short"),
            color = colors.primary,
            fontSize = 13.sp,
            fontWeight = if (on) FontWeight.SemiBold else FontWeight.Normal,
            maxLines = 1,
        )
        return
    }
    Canvas(Modifier.size(12.dp, 18.dp)) {
        val thin = 2.dp.toPx()
        val corner = CornerRadius(1.5.dp.toPx())
        drawRoundRect(colors.tertiary, cornerRadius = corner)
        when (style) {
            "block" -> drawRoundRect(colors.primary, cornerRadius = corner)
            "bar" -> drawRect(colors.primary, size = Size(thin, size.height))
            "underline" -> drawRect(colors.primary, Offset(0f, size.height - thin), Size(size.width, thin))
        }
    }
}

// MARK: the pushed screens

/// The screen a push row opens: the choices, the current one ticked.
@Composable
private fun OptionScreen(
    title: String,
    options: List<Choice>,
    selected: String,
    onBack: () -> Unit,
    onPick: (String) -> Unit,
) {
    GroupedPage(title, onBack = onBack) {
        Group {
            for (option in options) {
                GroupRow(onClick = { onPick(option.value) }) {
                    RowTitle(option.label)
                    if (option.value == selected) DesktopIcon("check", size = 20.dp, tint = LeadBlue, stroke = 2.75f)
                }
            }
        }
    }
}

/// Theme rows' hairlines start at the name, past the chip.
private val THEME_ROW_INSET = ROW_INSET + SCHEME_CHIP_WIDTH + TILE_GAP

/// The colour schemes: a live preview, search, a Dark/Light filter and each
/// scheme's colours; the host's own first. Opens at the one in use.
@Composable
private fun ThemeScreen(settings: AppSettings, onBack: () -> Unit) {
    val context = LocalContext.current
    var query by remember { mutableStateOf("") }
    // 0 all, 1 dark, 2 light.
    var kind by remember { mutableIntStateOf(0) }
    val names = remember(query, kind) {
        val text = query.trim()
        Schemes.names.filter { name ->
            (text.isEmpty() || name.contains(text, ignoreCase = true)) && (kind == 0 || Schemes.isDark(name) == (kind == 1))
        }
    }
    // "Follow host" heads only the unfiltered list.
    val all = (if (query.isBlank() && kind == 0) listOf<String?>(null) else emptyList()) + names
    val list = rememberLazyListState(initialFirstVisibleItemIndex = (all.indexOf(settings.schemeName) - 2).coerceAtLeast(0))
    // A new search or filter starts at the top.
    var opened by remember { mutableStateOf(false) }
    LaunchedEffect(query, kind) {
        if (opened) list.scrollToItem(0) else opened = true
    }
    val face = remember(settings.fontFamily) { TerminalFonts.family(context, settings.fontFamily) }
    GroupedPage(tr("theme"), onBack = onBack, scroll = false) {
        TerminalPreview(settings, Modifier.padding(start = CARD_INSET, end = CARD_INSET, top = 14.dp), largest = 12.0)
        GlassSearchField(query, tr("theme.search"), Modifier.padding(start = CARD_INSET, end = CARD_INSET, top = 12.dp)) { query = it }
        IosSegments(
            listOf(tr("theme.all"), tr("theme.dark"), tr("theme.light")),
            kind,
            Modifier.fillMaxWidth().padding(start = CARD_INSET, end = CARD_INSET, top = 10.dp),
        ) { kind = it }
        val colors = groupedColors()
        val hairline = with(LocalDensity.current) { 1.toDp() }
        val foot = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding()
        EdgedList(
            list,
            Modifier.fillMaxSize(),
            contentPadding = PaddingValues(start = CARD_INSET, end = CARD_INSET, top = LIST_EDGE, bottom = 24.dp + foot),
        ) {
            itemsIndexed(all, key = { _, it -> it ?: Schemes.FOLLOW_DESKTOP }) { index, name ->
                // One card, cut at its first and last rows.
                val top = if (index == 0) CARD_RADIUS else 0.dp
                val bottom = if (index == all.lastIndex) CARD_RADIUS else 0.dp
                Column(
                    Modifier
                        .then(
                            if (top > 0.dp || bottom > 0.dp) {
                                Modifier.clip(UnevenRoundedRectangle(topStart = top, topEnd = top, bottomEnd = bottom, bottomStart = bottom))
                            } else {
                                Modifier
                            },
                        )
                        .background(colors.card),
                ) {
                    if (index > 0) {
                        Box(
                            Modifier
                                .fillMaxWidth()
                                .padding(start = THEME_ROW_INSET, end = ROW_INSET)
                                .height(hairline)
                                .background(colors.hairline),
                        )
                    }
                    if (name == null) {
                        FollowHostRow(settings.schemeName == Schemes.FOLLOW_DESKTOP) { settings.schemeName = Schemes.FOLLOW_DESKTOP }
                    } else {
                        ThemeRow(name, Schemes.palette(name), face, settings.schemeName == name) { settings.schemeName = name }
                    }
                }
            }
        }
    }
}

@Composable
private fun ThemeRow(name: String, palette: SchemePalette?, face: FontFamily, chosen: Boolean, onPick: () -> Unit) {
    val colors = groupedColors()
    GroupRow(onClick = onPick) {
        if (palette != null) {
            SchemeChip(palette, face, Modifier.padding(end = TILE_TRAIL))
        } else {
            Spacer(Modifier.width(SCHEME_CHIP_WIDTH + TILE_TRAIL))
        }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(5.dp)) {
            Text(name, color = colors.primary, fontSize = ROW_TEXT, maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (palette != null) SchemeDots(palette)
        }
        if (chosen) DesktopIcon("check", size = 20.dp, tint = LeadBlue, stroke = 2.75f)
    }
}

/// The host's own scheme: a computer where a scheme's chip would be.
@Composable
private fun FollowHostRow(chosen: Boolean, onPick: () -> Unit) {
    val colors = groupedColors()
    GroupRow(onClick = onPick) {
        Box(
            Modifier.padding(end = TILE_TRAIL).size(SCHEME_CHIP_WIDTH, 28.dp).background(colors.fill, RoundedRectangle(8.dp)),
            contentAlignment = Alignment.Center,
        ) {
            DesktopIcon("monitor", size = 18.dp, tint = colors.secondary)
        }
        RowTitle(tr("followhost"))
        if (chosen) DesktopIcon("check", size = 20.dp, tint = LeadBlue, stroke = 2.75f)
    }
}

// MARK: rows

/// A row that pushes a one-of-these screen and shows the choice.
@Composable
private fun PushRow(title: String, value: String, swatch: Color? = null, onClick: () -> Unit) {
    GroupRow(onClick = onClick) {
        RowTitleValue(title) {
            if (swatch != null) Swatch(swatch, CircleShape, 16.dp)
            RowValue(value)
        }
        RowChevron()
    }
}

/// A switch row: the whole row toggles it, and TalkBack reads it as one switch.
/// Not `enabled`: greyed, as iOS greys a disabled one, and TalkBack says so.
@Composable
internal fun SwitchRow(title: String, checked: Boolean, enabled: Boolean = true, onChange: (Boolean) -> Unit) {
    val touch = remember { MutableInteractionSource() }
    RowFrame(
        Modifier.toggleable(checked, touch, indication = null, enabled = enabled, role = Role.Switch, onValueChange = onChange),
    ) {
        RowTitle(title, color = if (enabled) null else groupedColors().tertiary)
        Box(if (enabled) Modifier else Modifier.alpha(DISABLED_ALPHA)) {
            IosSwitch(checked, interactionSource = touch, onChange = null)
        }
    }
}

/// How much of a disabled switch shows, as iOS draws one.
private const val DISABLED_ALPHA = 0.5f

@Composable
private fun TabWidthRow(title: String, width: Int, enabled: Boolean = true, change: (Int) -> Unit) {
    StepperRow(title, "$width dp", enabled && width > 100, enabled && width < 600,
        onMinus = { change((width - 20).coerceAtLeast(100)) },
        onPlus = { change((width + 20).coerceAtMost(600)) })
}

/// A value with a − / + stepper; a side greys out at its limit.
@Composable
private fun StepperRow(
    title: String,
    value: String,
    canMinus: Boolean = true,
    canPlus: Boolean = true,
    onMinus: () -> Unit,
    onPlus: () -> Unit,
) {
    GroupRow {
        RowTitleValue(title) { RowValue(value) }
        IosStepper(onMinus, onPlus, canMinus, canPlus)
    }
}

/// A title with the segments under it.
@Composable
private fun SegmentRow(title: String, options: List<String>, selected: Int, onSelect: (Int) -> Unit) =
    SegmentRow(title) { modifier -> IosSegments(options, selected, modifier, onSelect = onSelect) }

/// The same with segments of its own (fonts, cursor shapes).
@Composable
private fun SegmentRow(title: String, segments: @Composable (Modifier) -> Unit) {
    val colors = groupedColors()
    Column(Modifier.fillMaxWidth().background(colors.card).padding(horizontal = ROW_INSET, vertical = 12.dp)) {
        Text(title, color = colors.primary, fontSize = ROW_TEXT, lineHeight = 22.sp)
        Spacer(Modifier.height(10.dp))
        segments(Modifier.fillMaxWidth())
    }
}

@Composable
private fun Swatch(color: Color, shape: Shape, size: Dp) {
    Box(
        Modifier
            .size(size)
            .clip(shape)
            .background(color)
            .border(1.dp, groupedColors().secondary.copy(alpha = 0.35f), shape)
    )
}

// MARK: the text size

/// The open terminal's text size, stepped live; the size a new
/// connection starts at follows it.
@Composable
private fun LiveTextSize(model: TerminalModel) {
    StepperRow(
        tr("textsize"),
        // The size the buttons step and keep, not the core's word on it,
        // which waits for a connection to say.
        String.format(Locale.US, "%.0f pt", model.settings.fontSize),
        canMinus = model.settings.fontSize > MIN_TEXT,
        canPlus = model.settings.fontSize < MAX_TEXT,
        onMinus = { stepText(model, -1.0) },
        onPlus = { stepText(model, 1.0) },
    )
}

private fun stepText(model: TerminalModel, by: Double) {
    // Kept in the settings by the model, as a pinch is.
    model.stepFont(by)
}

@Composable
private fun TextSizeStepper(settings: AppSettings) {
    StepperRow(
        tr("textsize"),
        String.format(Locale.US, "%.0f pt", settings.fontSize),
        canMinus = settings.fontSize > MIN_TEXT,
        canPlus = settings.fontSize < MAX_TEXT,
        onMinus = { settings.fontSize = (settings.fontSize - 1).coerceIn(MIN_TEXT, MAX_TEXT) },
        onPlus = { settings.fontSize = (settings.fontSize + 1).coerceIn(MIN_TEXT, MAX_TEXT) },
    )
}

/// The text sizes the stepper keeps to, as `TerminalModel.stepFont` does.
private const val MIN_TEXT = 6.0
private const val MAX_TEXT = 40.0

// MARK: the choices

/// One choice: on a pushed picker screen, or a segment.
private class Choice(val value: String, val label: String)

private fun label(options: List<Choice>, value: String) =
    options.firstOrNull { it.value == value }?.label ?: value

private fun languages(): List<Choice> {
    val names = mapOf(
        "en-US" to "English",
        "zh-CN" to "简体中文",
        "ja-JP" to "日本語",
        "fr-FR" to "Français",
        "de-DE" to "Deutsch",
    )
    val tags = L10n.tags.ifEmpty { names.keys.toList() }
    return listOf(Choice("system", tr("system"))) + tags.map { Choice(it, names[it] ?: it) }
}

// The faces in the assets; the core shapes from font files, not the
// system's fonts. Changing one reconnects, since the glyph atlas is
// built for a face at connect time.
private fun fonts(): List<Choice> = listOf("JetBrains Mono", "Fira Code").map { Choice(it, it) }

private fun contrasts(): List<Choice> = listOf(
    Choice("off", tr("contrast.off")),
    Choice("3", tr("contrast.3")),
    Choice("45", tr("contrast.45")),
    Choice("7", tr("contrast.7")),
)

private fun cursors(): List<Choice> = listOf(
    Choice("auto", tr("cursor.auto")),
    Choice("block", tr("cursor.block")),
    Choice("bar", tr("cursor.bar")),
    Choice("underline", tr("cursor.underline")),
)

/// How long the app may be away before the lock asks again.
private fun lockAfters(): List<Choice> = AppLock.choices.map { Choice(it.toString(), tr("lock.after.$it")) }

private fun resizes(): List<Choice> = listOf(
    Choice("auto", tr("resize.auto")),
    Choice("live", tr("resize.live")),
    Choice("release", tr("resize.release")),
)
