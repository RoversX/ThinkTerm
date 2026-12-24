package com.roversx.thinkterm

import android.content.Context
import android.content.SharedPreferences
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlin.properties.ReadWriteProperty
import kotlin.reflect.KProperty

/// The app's preferences, one object for every screen: the Settings tab
/// edits them with no terminal open, and an open terminal follows them
/// as they change. The keys and values are the iOS app's
/// (ios/Sources/AppSettings.swift), so the two stay one design.
class AppSettings private constructor(private val prefs: SharedPreferences) {
    companion object {
        const val DEFAULT_MONITOR_INTERVAL = 5
        val MONITOR_INTERVALS = listOf(3, DEFAULT_MONITOR_INTERVAL, 7)
        @Volatile private var instance: AppSettings? = null

        fun get(context: Context): AppSettings = instance ?: synchronized(this) {
            instance ?: AppSettings(
                context.applicationContext.getSharedPreferences("thinkterm-settings", Context.MODE_PRIVATE)
            ).also { instance = it }
        }

        /// Only after `get` has run once (MainActivity does), for code
        /// with no Context at hand.
        val shared: AppSettings get() = instance ?: error("AppSettings.get(context) first")
    }

    // MARK: general

    /// A tag of strings.json, or "system" to follow the phone's.
    var language by pref("lang", "system") { AppLanguage.tag = it }
    /// The first run's pages were gone through (`Onboarding`).
    var onboarded by pref("onboarded", false)

    // MARK: appearance

    /// A scheme name from schemes.json, or "desktop" to follow the host's.
    var schemeName by pref("scheme.name", Schemes.FOLLOW_DESKTOP)
    /// The text size a connection starts at, in points.
    var fontSize by pref("font.size", 11.0)
    /// One of the bundled faces; a change reconnects to shape with it.
    var fontFamily by pref("font.family", "JetBrains Mono")
    /// "off", "3", "45" or "7": a WCAG floor text is lifted to.
    var contrast by pref("text.contrast", "off")

    // MARK: terminal

    /// Smooth (by the pixel, with inertia) or stepped (whole rows).
    var smoothScroll by pref("scroll.smooth", true)
    /// A thin bar at the right while the scrollback moves.
    var scrollbar by pref("scroll.bar", false)
    /// "auto" (the program's), "block", "bar" or "underline".
    var cursorStyle by pref("cursor.style", "block")
    var cursorBlink by pref("cursor.blink", true)
    /// A pane's bell buzzes the phone.
    var bell by pref("bell", false)
    /// The terminal's keyboard is asked not to learn from what is typed
    /// (Gboard shows its incognito look). Password fields always are.
    var incognitoKeyboard by pref("keyboard.incognito", true)
    /// "auto" or "live": the server's panes follow a divider drag as it
    /// goes; "release": once, when the finger lifts.
    var resizeMode by pref("resize.mode", "auto")

    // MARK: interface

    /// The bars over split panes; off, the rows go to the terminal.
    var paneBars by pref("ui.panebars", true)
    var windowTabWidth by pref("ui.tab.width", 180)
    var paneTabWidth by pref("ui.pane.tab.width", 180)
    /// On a phone held upright, the terminal's sidebar covers the whole
    /// screen, coming in over it as the screen blurs away, and goes with a
    /// swipe to the left, or back; off, it is the drawer the screen slides
    /// off. A wide screen keeps its column either way, a tablet its drawer.
    var sidebarCover by pref("ui.sidebar.cover", true)
    /// How the sidebar shows the Spaces: "list", every Space a row that
    /// folds, or "menu", the Space on show with the others in its menu, as
    /// the desktop's sidebar has them.
    var spaces by pref("ui.spaces", "list")
    /// Threads lists only the threads the Status panel has something in
    /// (the eye in its bar), kept from one launch to the next.
    var agentsOnly by pref("home.agents", false)
    /// Threads home lists the projects of every host by the git repository
    /// they are in, rather than host by host.
    var byRepo by pref("home.repos", false)
    /// The host whose Space the lists show (Threads home, a terminal's
    /// sidebar): the one looked at last, kept from one launch to the next.
    var spaceHost by pref("spaces.host", "")
    /// Threads home and the sidebar share "all" across host switches.
    /// A single Space is "", and "repos" applies on Threads home only.
    var homeView by pref("home.view", "")
    /// A repository's group says the host its remote is on, not only the
    /// owner: `github.com/owner/repo`.
    var repoHost by pref("home.repos.host", false)
    /// The starry sky is felt as well as seen: at launch, and as a
    /// connection's sky rushes off (`SkyHaptics`).
    var skyHaptics by pref("sky.haptics", true)
    /// On a wide screen, whether the sidebar stays beside the terminal.
    var sidebarPinned by pref("sidebar.pinned", true)
    var agentsPinned by pref("sidebar.agents.pinned", false)
    var sidebarWidth by pref("sidebar.width", 280)
    var agentsWidth by pref("sidebar.agents.width", 300)
    /// A tap on an agent in the Agents list, or on a thread one runs in on
    /// Threads, opens its chat (Codex, Pi, OpenCode) rather than its
    /// terminal; off, its chat button still does.
    var chatFirst by pref("chat.first", false) { chatFirstAsked = true }
    /// Whether such a tap opens the chat or the terminal was chosen:
    /// asked at the first tap on an agent with a chat (`ChatFirstAsk`), or
    /// set here. Whoever had set it before it was asked is not asked.
    var chatFirstAsked by pref("chat.first.asked", prefs.contains("chat.first"))
    /// How large the chat's text is: "s", "m", "l" or "xl".
    var chatText by pref("chat.text", "m")
    /// How a reply shows while the agent writes it: "stream", growing as it
    /// is written, or "blocks", each part shown once written whole.
    var chatReveal by pref("chat.reveal", "stream")

    // MARK: keyboard

    var hapticKeys by pref("key.haptics", true)
    /// The key panel opens with the software keyboard.
    var autoKeyPanel by pref("key.autopanel", false)
    /// How many rows of keys the bar has: 1, scrolling along, or 2, every
    /// key in sight.
    var keyBarRows by pref("keybar.rows", 1)
    /// The keys of the bar of one row and of the bar of two, as
    /// [KeyBarLayout.encode] writes them; empty for the keys it comes with.
    var keyBarOne by pref("keybar.one", "")
    var keyBarTwo by pref("keybar.two", "")

    /// The bar's keys by row, for one row or two.
    fun keyBar(two: Boolean, columns: Int = 7): List<List<String>> =
        KeyBarLayout.decode(if (two) keyBarTwo else keyBarOne, two, columns)

    /// Keep [rows] as the bar's keys for one row or two; null, back to the
    /// keys it comes with.
    fun setKeyBar(two: Boolean, rows: List<List<String>>?) {
        val stored = rows?.let { KeyBarLayout.encode(it) } ?: ""
        if (two) keyBarTwo = stored else keyBarOne = stored
    }

    // MARK: gestures

    var pinchZoom by pref("gesture.pinch", true)
    var twoFingerHidesKeyboard by pref("gesture.twofinger", true)
    var longPressSelects by pref("gesture.longpress", true)

    // MARK: connection

    var autoReconnect by pref("conn.autoreconnect", true) {
        Sessions.all.forEach { it.applyAutoReconnect() }
    }
    /// Seconds between ssh keep-alives, 0 for none; the next connection
    /// takes it.
    var keepAliveSeconds by pref("conn.keepalive", 30)
    /// Hold the connection when the app goes to the background; off,
    /// drop it at once and redial on return.
    var keepSessionInBackground by pref("conn.background", true) { Sessions.connectionsChanged() }
    /// Move a connection to QUIC once signed in over SSH, where the host's
    /// ThinkTerm offers it; the next connection takes it. On unless turned
    /// off: only a change is stored, so a phone that turned it off keeps
    /// it off.
    var quic by pref("conn.quic", true) { Sessions.all.forEach { it.applyQuic() } }
    /// Move a host reached through the app's own tailnet to QUIC through
    /// it too, with `quic` on; the next connection takes it. Off unless
    /// turned on.
    var quicTailnet by pref("conn.quictailnet", false) { Sessions.all.forEach { it.applyQuic() } }
    /// A connected computer's menu offers its Server Status page.
    var serverStatus by pref("monitor.enabled", true)
    /// The Server Status page's seconds between samples (3, 5 or 7), and
    /// how its process list is sorted ("cpu" or "memory").
    var monitorInterval by pref("monitor.interval", DEFAULT_MONITOR_INTERVAL)
    init {
        if (monitorInterval !in MONITOR_INTERVALS) monitorInterval = DEFAULT_MONITOR_INTERVAL
    }
    var monitorSort by pref("monitor.sort", "cpu")
    /// The Server Status cards folded to their heads, by name, comma
    /// between ("cpu,processes"); the process table's, at first.
    var monitorFolded by pref("monitor.folded", "processes")
    /// The notification that keeps connections up (`ConnectionService`) was
    /// asked leave to show once already.
    var notificationsAsked by pref("conn.notificationsasked", false)
    /// Where a host's install of ThinkTerm from here downloads the release
    /// from: "auto", "direct" or a mirror's host, as the desktop's setting
    /// of the same name (`InstallCard`).
    var downloadSource by pref("install.source", "auto")
    /// A host's update from here hands the running server's sessions to
    /// the new version rather than ask to stop it, as on the desktop.
    var keepSessionsOnUpdate by pref("install.keepsessions", true)

    // MARK: diagnostics

    var devMode by pref("dev.mode", false)

    /// A preference as Compose state: reads subscribe, writes persist.
    private inline fun <reified T> pref(key: String, default: T, crossinline changed: (T) -> Unit = {}) =
        object : ReadWriteProperty<AppSettings, T> {
            private var state by mutableStateOf(load(key, default))

            override fun getValue(thisRef: AppSettings, property: KProperty<*>): T = state

            override fun setValue(thisRef: AppSettings, property: KProperty<*>, value: T) {
                if (state == value) return
                state = value
                store(key, value)
                changed(value)
            }
        }

    @Suppress("UNCHECKED_CAST")
    private fun <T> load(key: String, default: T): T = when (default) {
        is String -> (prefs.getString(key, default) ?: default) as T
        is Boolean -> prefs.getBoolean(key, default) as T
        is Int -> prefs.getInt(key, default) as T
        is Double -> (if (prefs.contains(key)) prefs.getFloat(key, default.toFloat()).toDouble() else default) as T
        else -> default
    }

    private fun <T> store(key: String, value: T) {
        val e = prefs.edit()
        when (value) {
            is String -> e.putString(key, value)
            is Boolean -> e.putBoolean(key, value)
            is Int -> e.putInt(key, value)
            is Double -> e.putFloat(key, value.toFloat())
        }
        e.apply()
    }
}
