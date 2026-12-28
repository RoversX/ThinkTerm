package com.roversx.thinkterm

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.util.Log
import android.view.Choreographer
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.Color
import com.roversx.thinkterm.core.ChatAttachment
import com.roversx.thinkterm.core.ConnectRequest
import com.roversx.thinkterm.core.Core
import com.roversx.thinkterm.core.JumpHost
import com.roversx.thinkterm.core.Notify
import com.roversx.thinkterm.core.ViewSet
import java.io.File
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.UUID

/// How long a list of a host's threads waits, at least, between reads of
/// the views while the host's terminal is off screen.
private const val LIST_REFRESH_MS = 250L

/// How long a redial goes unsaid (`TerminalModel.redialQuiet`).
private const val QUIET_REDIAL_MS = 2_500L

/// Frames in a row with nothing to draw or read before the frame loop
/// rests (`TerminalModel.tick`): about half a second at 60 Hz.
private const val IDLE_FRAMES_BEFORE_REST = 30
/// Minimum interval between maintenance frames while chat covers the terminal.
private const val HELD_FRAME_MS = 1000L

/// How long the connection card waits for a dial back from the background
/// (`TerminalModel.cardHeld`).
private const val CARD_HOLD_MS = 3_000L
/// How long a file asked for of the host is waited for before the sheet
/// says it could not be had.
private const val CHAT_FILE_WAIT_MS = 20_000L
/// Files the host showed kept at once (a picture's is large).
private const val CHAT_FILES_KEPT = 6
/// Small pictures of the chat kept at once.
private const val CHAT_THUMBS_KEPT = 160

/// The shell's side of the thread contract. `Notify` calls arrive on the
/// core thread; nothing here blocks them and nothing here calls back into
/// the core from inside one. The Choreographer callback is the only place
/// `render` is called; the core only ever *asks* for a frame.
///
/// One model per connection: the screen that shows a host makes one and
/// shuts it down when it goes. The shape follows ios/Sources/TerminalModel.swift.
class TerminalModel(
    private val context: Context,
    val store: HostStore,
    host: Host,
) {
    val core: Core
    val settings = AppSettings.get(context)

    /// The host this screen shows; edited in place from the failure card.
    private var currentHost by mutableStateOf(host)
    var host: Host
        get() = currentHost
        set(value) {
            val changed = currentHost.autoConnect != value.autoConnect
            currentHost = value
            if (changed) applyAutoReconnect()
        }
    val autoReconnect: Boolean get() = currentHost.autoConnect && settings.autoReconnect

    internal fun applyAutoReconnect() {
        core.setSetting("auto-reconnect", autoReconnect.toString())
    }

    /// Whether the next connections may move to QUIC (`AppSettings.quic`),
    /// and those through the app's own tailnet too (`quicTailnet`); one up
    /// now stays as it is.
    internal fun applyQuic() {
        core.setSetting("quic", settings.quic.toString())
        core.setSetting("quic_tailnet", settings.quicTailnet.toString())
    }

    /// The server is asked which git repository each project is in only
    /// while Threads home groups by them; off, what was known is forgotten.
    internal fun applyByRepo() {
        core.setWantsRepos(settings.byRepo)
    }
    /// A key to approve: the host's own, or (`jump`) that of the jump host
    /// it is reached through, which `endpoint` is then.
    /// A key to approve. `shownAt` is the other address of the host's that
    /// showed it, when its own did not: one to check is that host first.
    data class HostKeyChallenge(
        val requestId: String,
        val endpoint: Host,
        val fingerprint: String,
        val jump: Boolean = false,
        val shownAt: String = "",
        val review: HostKeyReview? = null,
    )
    var pendingHostKey by mutableStateOf<HostKeyChallenge?>(null)
        private set
    private var activeRequestId: String? = null
    private var requestedHost: Host? = null
    /// The jump host as the request dialled it, if it went through one.
    private var requestedJump: Host? = null


    // The App's views, refreshed when the core says something changed.
    var tabs by mutableStateOf<TabsView?>(null)
        private set
    var threads by mutableStateOf<ThreadsView?>(null)
        private set
    var sidebar by mutableStateOf<SidebarView?>(null)
        private set
    var tree by mutableStateOf<TreeView?>(null)
        private set
    var navs by mutableStateOf<List<NavView>>(emptyList())
        private set
    var dividers by mutableStateOf<List<PaneDivider>>(emptyList())
        private set
    /// The panes of the tab on show, for the switcher under the terminal.
    var panes by mutableStateOf<PanesView?>(null)
        private set
    /// Every pane an agent runs in, for the right sidebar.
    var agents by mutableStateOf<AgentsView?>(null)
        private set
    val currentAgents: AgentsView?
        get() = agents?.takeIf {
            listReady() && !reconnecting && it.known && it.connection > connectionBefore && it.connection == core.viewsConnection()
        }
    var status by mutableStateOf<StatusView?>(null)
        private set
    /// The screens of the overview's cards, and their pictures.
    val screens = ScreenPictures(context, face = { settings.fontFamily }) { pane -> core.requestScreenPreview(pane.toUInt()) }
    var title by mutableStateOf("")
        private set
    var connection by mutableStateOf("")
        private set
    /// The host's other address the connection went through, when it went
    /// through one (`Notify.onPublished` "via"); none while it is down.
    var reachedVia by mutableStateOf<String?>(null)
        private set
    /// Whether QUIC carries the connection (`Notify.onPublished`
    /// "transport"); false while it is down.
    var reachedQuic by mutableStateOf(false)
        private set
    var attached by mutableStateOf(false)
        private set
    var composing by mutableStateOf<String?>(null)
    var ctrlSticky by mutableStateOf(false)
    var altSticky by mutableStateOf(false)
    var logText by mutableStateOf("")
        private set
    var stats by mutableStateOf("")
        private set
    /// A selection was just copied; the status line says so for a moment.
    var copied by mutableStateOf(false)
        private set
    /// The App's remark for the status line: a passing one goes after a
    /// few seconds, a sticky one (the connection is down) stays until the
    /// App takes it back.
    var toastText by mutableStateOf<String?>(null)
        private set
    var chatCleanupWarning by mutableStateOf(false)
        private set
    private val hideCleanupWarning = Runnable { chatCleanupWarning = false }
    /// `toastText` is the App's sticky word on the connection, which the
    /// connection card says itself while it is up.
    var toastSticky by mutableStateOf(false)
        private set
    /// The App's connection is down: redialing by itself, or -- without
    /// `autoReconnect` -- left for the user's retry (`linkIs`).
    var reconnecting by mutableStateOf(false)
        private set
    /// A recent mux answer, and the chat on show (if any) ready for input.
    var sessionReady by mutableStateOf(false)
        private set
    /// A redial just begun by itself: for its first moments nothing says
    /// so, and one back within them -- the usual one, on the way back to
    /// the app -- leaves the terminal as it was, without a word.
    var redialQuiet by mutableStateOf(false)
        private set
    private val redialSpoken = Runnable { redialQuiet = false }
    /// Dialled again on the way back from the background: for its first
    /// moments the last frame stays in sight with a line over its top, and
    /// the connection card waits. A failure, or the pane, ends it at once.
    var cardHeld by mutableStateOf(false)
        private set
    private val releaseCard = Runnable { cardHeld = false }
    /// The terminal's background, as the App paints it: the chrome around
    /// the terminal takes the same colour.
    var background by mutableStateOf(Color(0xFF1C1C1C))
        private set
    /// The App's font size in points, from its layout view.
    var fontPt by mutableStateOf(11.0)
        private set
    /// The focused pane's place in its scrollback: rows above the bottom,
    /// and rows there are; changes for a moment show the scrollbar.
    var scrollAbove by mutableStateOf(0.0)
        private set
    var scrollMax by mutableStateOf(0)
        private set
    var scrollShown by mutableStateOf(false)
        private set
    /// The App's cell size in dp, from its layout view.
    var cellWidth = 8.0
        private set
    var cellHeight = 20.0
        private set
    /// The log view is open: the stats are worth refreshing.
    var wantsStats = false
        set(value) {
            if (field == value) return
            field = value
            updateStatsPolling()
        }
    /// Where the caret is, in dp from the terminal's origin (the App's
    /// IME anchor), for the selection handles and the composition popup.
    var cursorLeft = 8.0
    var cursorTop = 8.0
    var cursorWidth = 2.0
    var cursorHeight = 20.0

    /// Only the visible terminal lends a surface. A frame requested before
    /// its arrival is still owed when the render loop wakes.
    var generation: ULong = 0uL
        set(value) {
            field = value
            if (value != 0uL) wakeForFrame()
        }

    /// Which view lent that surface (`TerminalHostView`): Android can put a
    /// second copy of the app's screen over the first, each with a view of
    /// this terminal, and only the lender gives it back.
    var surfaceLender = 0

    /// The view sets these so the core can ask for the keyboard and the
    /// selection can be redrawn when the screen changes.
    var onFocusRequested: (() -> Unit)? = null
    /// The connection changed under an open IME composition: the view
    /// lets it go, so it does not land in whatever comes next.
    var onDropComposition: (() -> Unit)? = null
    /// The keyboard's options changed: the view starts its input over so
    /// the IME reads them again.
    var onImeOptionsChanged: (() -> Unit)? = null
    /// Something other than the keyboard typed (the key bar, a paste, a
    /// snippet), or the line is another pane's now: a word the keyboard is
    /// making on the terminal as it goes is let go, so its next change does
    /// not land in what came after it.
    var onLineDisturbed: (() -> Unit)? = null
    /// The key panel is up in the keyboard's place.
    var panelOpen by mutableStateOf(false)
    // One visit, cancelled by a manual selection. Changing the requested
    // Space must not lose a thread the server is still activating.
    private data class TerminalEntry(var space: String?, var saved: String? = null, var activating: Boolean = false)
    private var terminalEntry: TerminalEntry? = null
    private var sidebarOpen = false
    private val lastThreads = context.getSharedPreferences("thinkterm.threads", Context.MODE_PRIVATE)
    private var appliedIncognito = settings.incognitoKeyboard
    /// The followed preferences as last applied (`followedSettings`).
    private var appliedSettings: List<Any?> = emptyList()
    /// The text size last given the core (`applyFontSize`): one changed from
    /// another screen meanwhile is given on the way back (`enterScreen`).
    private var appliedFontSize = 0.0
    var onScreenChanged: (() -> Unit)? = null
    /// The terminal went out of sight, or is in sight again (`outOfSight`).
    var onSightChanged: (() -> Unit)? = null
    var onHideKeyboard: (() -> Unit)? = null
    /// The terminal takes the keys and the keyboard comes up.
    var onShowKeyboard: (() -> Unit)? = null
    /// Where the copy and paste chip goes, in dp from the terminal's origin
    /// (a selection's head cell's top-left, or where a right click let
    /// go), or null for none.
    var selectionMenuAt by mutableStateOf<Pair<Double, Double>?>(null)
    /// Whether the chip has something to copy: a right click with nothing
    /// selected offers its Paste alone, its Copy greyed.
    var selectionMenuCopies by mutableStateOf(true)
    /// The link where the chip was opened, which its Open opens: the way to
    /// one in a program that takes taps itself (`linkAt`).
    var selectionMenuLink by mutableStateOf<String?>(null)
    /// The pane the chip was opened over, the focused one then
    /// (`openClipChip`).
    private var selectionMenuPane: UInt? = null
    /// The focused pane as the layout last said it.
    private var layoutFocused: Int? = null
    /// The selection was put away, by the chip or by anything else: the
    /// view lets go of the ends it was keeping, so the next tap is a tap
    /// rather than the one that puts a selection away.
    var onSelectionGone: (() -> Unit)? = null
    /// A selection stands in the terminal, with or without its chip: a
    /// drag from the screen's edge is then no pull of the sidebar.
    var holdsSelection: () -> Boolean = { false }

    val smoothScroll: Boolean get() = settings.smoothScroll

    /// Whether anyone sees the terminal: its screen is up, in an app in
    /// front. The core puts a tab zoomed for want of room back to its split
    /// while nobody looks at it here, as iOS tells it.
    private var onScreen = false
    private var inFront = true
    private fun updateShown() = core.setShown(onScreen && inFront)

    /// This host's terminal is the screen up.
    val isOnScreen: Boolean get() = onScreen

    /// A list shows this host's threads while its terminal is off screen
    /// (`setViewsListed`): the views are read for it, a few times a second
    /// at most, as the core says they changed -- and not while the app is
    /// in the background, where nobody sees the list.
    private var listed = false
    private val listRefreshQueued = AtomicBoolean(false)
    private val listRefresh = Runnable {
        listRefreshQueued.set(false)
        if (listed && !onScreen && inFront && changePending.getAndSet(false)) refreshViews()
    }

    /// From any thread: a change the list should see is read soon.
    private fun queueListRefresh() {
        if (listRefreshQueued.compareAndSet(false, true)) main.postDelayed(listRefresh, LIST_REFRESH_MS)
    }

    /// The published views read last (`refreshViews`), and the connection
    /// the core was on before the current one was asked for.
    private var lastViews: ViewSet? = null
    private var connectionBefore = 0uL

    private val frameNeeded = AtomicBoolean(false)
    /// Up while the chat covers the terminal, or the full-screen sidebar
    /// lies settled over it: a frame the core asks for is drawn once a
    /// second at most (`heldFrame`), and at once when neither covers it.
    private val drawingHeld = AtomicBoolean(false)
    /// What holds it, main thread only: the chat (`openChat`), and the
    /// sidebar over the screen (`holdUnderCover`).
    private var chatHolds = false
    private var coverHolds = false
    private val heldFrameQueued = AtomicBoolean(false)
    // The core still services stalled requests and completed uploads under chat;
    // under the sidebar it paints what shows through the blur. Coalesce those
    // requests, and let an idle chat sleep.
    private val heldFrame = Runnable {
        heldFrameQueued.set(false)
        if (drawingHeld.get() && running && generation != 0uL && frameNeeded.getAndSet(false)) core.render()
    }

    private fun wakeForFrame() {
        if (!drawingHeld.get()) {
            wakeLoop()
        } else if (frameNeeded.get() && heldFrameQueued.compareAndSet(false, true)) {
            main.postDelayed(heldFrame, HELD_FRAME_MS)
        }
    }

    /// Held while the chat or the full-screen sidebar covers the terminal;
    /// let go, it draws at once what it came to meanwhile.
    private fun applyHold() {
        val hold = chatHolds || coverHolds
        drawingHeld.set(hold)
        if (hold) {
            wakeForFrame()
        } else {
            frameNeeded.set(true)
            wakeLoop()
        }
    }

    /// The full-screen sidebar has settled over the terminal (`true`), or
    /// moves, or is gone. Blurred away under it, the terminal need not draw
    /// at the display's rate: it draws once a second, as under the chat,
    /// and at once again the moment the sidebar moves.
    fun holdUnderCover(hold: Boolean) {
        if (hold == coverHolds) return
        coverHolds = hold
        applyHold()
    }

    /// A page, a sidebar, the overview or the connection page lies over the
    /// terminal (`coverTerminal`).
    private var covered = false
    /// Nobody sees the terminal: something lies over it, or a chat does. Its
    /// view may have the keys all the same, and drops what is typed.
    val outOfSight: Boolean get() = covered || chatWith != null

    fun coverTerminal(covers: Boolean) {
        if (covers == covered) return
        covered = covers
        onSightChanged?.invoke()
    }

    private val changePending = AtomicBoolean(false)
    /// The frame loop rests while there is nothing to draw or read: up while
    /// it rests, and taken by whatever wakes it (`wakeLoop`). Every frame
    /// otherwise wakes the main thread at the display's rate, a frame drawn
    /// or not, which is battery and heat spent on a terminal sitting still.
    private val loopResting = AtomicBoolean(false)
    /// Frames in a row that found nothing to do; main thread only.
    private var idleFrames = 0
    /// The frame callback is posted and not yet run; main thread only, so
    /// a wake and a start never post it twice.
    private var tickPosted = false
    private val main = Handler(Looper.getMainLooper())
    private val choreographer = Choreographer.getInstance()
    /// The frame loop runs: the terminal is on screen in an app in front.
    private var running = false
    private var connected = false
    private val logLines = ArrayDeque<String>()
    private var toastShown: String? = null
    private var appliedFamily = ""

    private val tick = object : Choreographer.FrameCallback {
        override fun doFrame(frameTimeNanos: Long) {
            tickPosted = false
            if (!running) return
            var busy = false
            if (generation != 0uL && !drawingHeld.get() && frameNeeded.getAndSet(false)) {
                core.render()
                busy = true
            }
            if (changePending.getAndSet(false)) {
                refreshViews()
                busy = true
            }
            idleFrames = if (busy) 0 else idleFrames + 1
            // While covered, heldFrame handles rendering and the next
            // published change wakes the loop. One idle tick suffices.
            if (busy || (!drawingHeld.get() && idleFrames < IDLE_FRAMES_BEFORE_REST)) {
                postTick()
                return
            }
            // Nothing for a while: the loop stops until the core asks for a
            // frame or publishes views. One asked for between this frame's
            // look and the flag going up found the loop awake and did not
            // wake it: looked at again now that the flag is up.
            idleFrames = 0
            loopResting.set(true)
            if ((generation != 0uL && !drawingHeld.get() && frameNeeded.get()) || changePending.get()) wakeLoop()
        }
    }

    private fun postTick() {
        if (tickPosted) return
        tickPosted = true
        choreographer.postFrameCallback(tick)
    }

    /// From any thread: the loop resting is set going again, once.
    private fun wakeLoop() {
        if (!loopResting.compareAndSet(true, false)) return
        main.post { if (running) postTick() }
    }

    private val statsTick = object : Runnable {
        override fun run() {
            if (!running || !wantsStats || chatWith != null) return
            val current = core.stats()
            if (current != stats) stats = current
            main.postDelayed(this, 500)
        }
    }

    private fun updateStatsPolling() {
        main.removeCallbacks(statsTick)
        if (running && wantsStats && chatWith == null) main.post(statsTick)
    }

    init {
        core = Core(Sink())
        updateShown()
        applyScheme()
        applyScrollMode()
        applyTerminalPrefs()
        applyFontSize()
        applyAutoReconnect()
        applyQuic()
        applyByRepo()
        appliedFamily = settings.fontFamily
        appliedSettings = followedSettings()
    }

    /// The preferences the terminal follows, as one value: what the screen
    /// watches, and what a session off screen meanwhile catches up on.
    fun followedSettings(): List<Any?> = listOf(
        settings.schemeName, settings.smoothScroll, settings.cursorStyle, settings.cursorBlink,
        settings.contrast, settings.resizeMode, settings.paneBars, settings.fontFamily,
        settings.incognitoKeyboard, settings.language,
    )

    /// The preferences the open terminal follows: the screen calls this
    /// when any of them changes (a snapshot read in a composable), and
    /// coming back on screen when they changed while it was away.
    fun settingsChanged() {
        appliedSettings = followedSettings()
        applyScheme()
        applyScrollMode()
        applyTerminalPrefs()
        if (settings.incognitoKeyboard != appliedIncognito) {
            appliedIncognito = settings.incognitoKeyboard
            onImeOptionsChanged?.invoke()
        }
        // A face is shaped at connect time: the connection is made again.
        if (settings.fontFamily != appliedFamily) {
            appliedFamily = settings.fontFamily
            if (host.autoConnect && connection.startsWith("pane ")) {
                disconnect()
                connect()
            }
        }
    }

    // MARK: connection

    /// The chosen face first, the symbols fallback after it.
    private fun fontPaths(): List<String> {
        val face = if (settings.fontFamily == "Fira Code") "FiraCode-Regular.ttf" else "JetBrainsMono-Regular.ttf"
        return Assets.fontPaths(context, face)
    }

    /// The sidebar can choose a Space before the terminal is on screen.
    fun preferChatOnEntry(space: String?) {
        if (chatWith != null) return
        terminalEntry = terminalEntry?.copy(space = space) ?: TerminalEntry(space)
        resumeEntryIfReady()
    }

    /// Browsing Spaces should not mark the thread underneath as read.
    fun setSidebarOpen(open: Boolean) {
        sidebarOpen = open
        if (!open) resumeEntryIfReady()
    }

    // A list reader can have consumed all these views before the screen
    // appeared. Only the visible terminal may activate a saved thread.
    private fun resumeEntryIfReady() {
        val entry = terminalEntry ?: return
        if (!onScreen || !inFront || sidebarOpen || reconnecting || !connection.startsWith("pane ")) return
        val views = lastViews ?: return
        if (views.connection <= connectionBefore || views.revision < core.viewsRevision()) return
        val tree = tree ?: return
        if (tree.chatPane != null) return
        val current = tree.spaces.firstOrNull { it.current } ?: return
        if (entry.space != null && entry.space != current.id) return
        val saved = entry.saved
        if (saved != null) {
            val target = tree.thread { it.id == saved }
            val applicable = entry.space == null || target?.first?.current == true
            if (target != null && applicable && !target.second.selected && !target.second.deleting) {
                if (entry.activating) return
                entry.activating = true
                onLineDisturbed?.invoke()
                core.sideClick("thread", saved, null)
                return
            }
            // A vanished target cannot be replaced by the previous pane.
            if (entry.activating && (target == null || target.second.deleting)) {
                terminalEntry = null
                return
            }
            if (!entry.activating || !applicable) entry.saved = null
        }
        if (!settings.chatFirstAsked || !settings.chatFirst || chatWith != null) {
            terminalEntry = null
            rememberThread()
            return
        }
        val pane = panes?.panes?.firstOrNull { it.focused }?.pane ?: return
        val agents = currentAgents ?: return
        // The sidebar initially shows the first Space. The attached tab
        // can belong to any Space unless the user explicitly picked one.
        terminalEntry = null
        rememberThread()
        val (space, selected) = tree.thread { it.selected } ?: return
        if (entry.space != null && !space.current) return
        if (!selected.live || selected.deleting) return
        val agent = agents.rows.firstOrNull { it.pane == pane && it.thread == selected.id && it.chat } ?: return
        if (!space.current) setSpace(space.id)
        openChat(agent)
    }

    private fun rememberThread() {
        if (!onScreen || !inFront || reconnecting || terminalEntry != null) return
        val current = threads?.current?.id ?: return
        val key = "last." + host.id
        if (lastThreads.getString(key, null) != current) lastThreads.edit().putString(key, current).apply()
    }

    /// The screen went away but the connection stays: the frame loop
    /// rests until the screen is back, and the views catch up then.
    fun leaveScreen() {
        sidebarOpen = false
        terminalEntry = null
        onScreen = false
        updateShown()
        PerformanceHistory.hostChanged(this)
        updateRunning()
        if (listed) queueListRefresh()
    }

    fun enterScreen() {
        onScreen = true
        updateShown()
        PerformanceHistory.hostChanged(this)
        updateRunning()
        resumeEntryIfReady()
        // Changed from another screen while this one was away.
        if (followedSettings() != appliedSettings) settingsChanged()
        if (settings.fontSize != appliedFontSize) applyFontSize()
    }

    /// The frame loop runs while the terminal is on screen in an app in
    /// front, and rests otherwise; the views catch up when it starts.
    private fun updateRunning() {
        val want = onScreen && inFront
        if (want == running) return
        running = want
        if (want) {
            loopResting.set(false)
            idleFrames = 0
            postTick()
            if (drawingHeld.get()) wakeForFrame()
            updateStatsPolling()
            changePending.set(true)
        } else {
            choreographer.removeFrameCallback(tick)
            tickPosted = false
            // Stopped, not resting: nothing is to start it but coming back.
            loopResting.set(false)
            main.removeCallbacks(statsTick)
        }
    }

    /// A host as edited, onto its session. A changed connection that was up
    /// is made again on the edit, as is one the terminal's own Save asks
    /// for; that Save with nothing changed retries one that is down. Each
    /// is the user's tap or a session they had open, not a connection made
    /// by itself, so the host's `autoConnect` has no say in it. One lost and
    /// left for the user's retry is down, though its status still names the
    /// pane: an edit elsewhere is not that retry.
    fun applyHostEdit(saved: Host, credentialsChanged: Boolean, connectOnSave: Boolean) {
        val changed = !host.sameSshConnection(saved) || credentialsChanged
        val lost = reconnecting && !autoReconnect
        val redial = if (changed) (isConnected && !lost) || connectOnSave else connectOnSave && connectionDown
        if (changed) {
            files.hostChanged()
            disconnect()
        }
        host = saved
        if (redial) connect()
    }

    /// Whether the connection is down and left for the user's retry: it
    /// stopped, or it was lost with nothing to make it again by itself (its
    /// status then still names the pane).
    private val connectionDown: Boolean
        get() = when (ConnectionPhase.of(connection)) {
            is ConnectionPhase.Failed, ConnectionPhase.Disconnected -> true
            null -> reconnecting && !autoReconnect
            else -> false
        }

    fun connect() {
        // A dial of its own: whoever holds the card back holds it for this
        // one, after the call (`enteredForeground`).
        endCardHold()
        pausedForBackground = false
        clearHostKeyRequest()
        val requestId = UUID.randomUUID().toString()
        activeRequestId = requestId
        requestedHost = host
        // A new connection's views are all new, even ones that read the
        // same; the core may still have the last one's out until it is up.
        lastViews = null
        connectionBefore = core.viewsConnection()
        val saved = lastThreads.getString("last." + host.id, null)
        terminalEntry = if (chatWith == null) TerminalEntry(terminalEntry?.space, saved) else null
        val h = host
        if (draftsOf != h.id) {
            chatDrafts.clear()
            chatDraft = ChatDraft()
            for (files in draftFiles.values) for (file in files) chatDetach(file, discard = false)
            draftFiles.clear()
            draftsOf = h.id
        }
        // One whose jump host is gone is not dialled some other way.
        val jump = store.jumpOf(h)
        if (h.jumpHost != null && jump == null) {
            connected = false
            connection = "failed: " + tr("jump.missing")
            return
        }
        requestedJump = jump
        connected = true
        val secret = if (h.id == Host.PROBE_ID) probeKey() else store.secret(h.credentialAccount)
        val passphrase = if (h.id == Host.PROBE_ID) null else store.passphrase(h.credentialAccount)
        log(if (jump == null) "shell: connecting" else "shell: connecting through a jump host")
        core.connect(
            ConnectRequest(
                requestId = requestId,
                host = h.hostname,
                port = h.port.coerceIn(1, 65535).toUShort(),
                otherAddresses = listOf(h.otherAddresses),
                user = h.user,
                authKind = h.auth,
                secret = secret,
                passphrase = passphrase,
                knownHost = h.knownHost,
                jump = jump?.let { j ->
                    JumpHost(
                        host = j.hostname,
                        port = j.port.coerceIn(1, 65535).toUShort(),
                        otherAddresses = listOf(j.otherAddresses),
                        user = j.user,
                        authKind = j.auth,
                        secret = store.secret(j.credentialAccount),
                        passphrase = store.passphrase(j.credentialAccount),
                        knownHost = j.knownHost,
                    )
                },
                remoteCommand = h.remoteCommand,
                deviceId = store.deviceId,
                keepaliveSecs = settings.keepAliveSeconds.coerceAtLeast(0).toUInt(),
                fontPaths = fontPaths(),
                sizePt = settings.fontSize,
            ),
            painter = AndroidGlyphPainter(),
        )
    }

    /// The probe's throwaway key travels in the APK, not the preferences.
    private fun probeKey(): String = try {
        context.assets.open("probe_key").bufferedReader().use { it.readText() }
    } catch (e: Throwable) {
        Log.w("thinkterm", "no probe_key asset: $e")
        ""
    }

    fun disconnect() {
        terminalEntry = null
        endCardHold()
        clearHostKeyRequest()
        connected = false
        core.disconnect()
    }

    private fun clearHostKeyRequest() {
        activeRequestId = null
        requestedHost = null
        requestedJump = null
        pendingHostKey = null
        PerformanceHistory.hostChanged(this)
    }

    private fun currentHostKeyEndpoint(requestId: String): Host? =
        requestedHost?.takeIf { activeRequestId == requestId && host.knownHost == null && host.sameSshConnection(it) }

    /// The jump host this request dialled, as the store has it now -- with
    /// the key pinned for it since, if one was -- while it is reached the
    /// same way. The host's own key, pinned or not, has no say in it.
    private fun currentJumpEndpoint(requestId: String): Host? {
        val asked = requestedJump?.takeIf { activeRequestId == requestId } ?: return null
        return store.hosts.firstOrNull { it.id == asked.id }?.takeIf { it.sameJumpWay(asked) && it.credentialVersion == asked.credentialVersion }
    }

    /// The key a host's question is about was pinned in the store since the
    /// dial was made: approved in another session -- the jump host's own, or
    /// one through it, or the other way about. The dial is made again with
    /// it, rather than the question put twice or left unasked.
    private fun pinnedSince(endpoint: Host): Boolean {
        val pinned = store.hosts.firstOrNull { it.id == endpoint.id }?.knownHost ?: return false
        if (endpoint.id == host.id) host = host.copy(knownHost = pinned)
        connect()
        return true
    }

    /// The host's pinned key forgotten: the connection up now stays, and
    /// the next dial -- the core's own redial of this one too -- asks for
    /// the key the host has now.
    fun forgetHostKey() {
        files.hostChanged()
        host = host.copy(knownHost = null)
        // That redial is still this request's, now without its pin: the
        // question it asks is this one's to put to the user.
        requestedHost = requestedHost?.copy(knownHost = null)
        pendingHostKey = null
        core.forgetHostKey()
    }

    /// As `forgetHostKey`, for the jump host this one is reached through.
    fun forgetJumpHostKey() {
        files.hostChanged()
        requestedJump = requestedJump?.copy(knownHost = null)
        if (pendingHostKey?.jump == true) pendingHostKey = null
        core.forgetJumpHostKey()
    }

    fun stopForHostKeyChange(saved: Host) {
        closeChat()
        draftsOf = null
        disconnect()
        // Revoke again on the core thread after the last dial has stopped.
        core.forgetHostKey()
        if (host.id == saved.id) host = saved
    }

    /// The jump host this host is reached through was edited: a session up
    /// through it is made again the new way, as one is on an edit of its
    /// own host. One lost and left for the user's retry stays so.
    fun applyJumpHostEdit() {
        val lost = reconnecting && !autoReconnect
        val redial = isConnected && !lost
        files.hostChanged()
        disconnect()
        if (redial) connect()
    }

    fun approveHostKey(challenge: HostKeyChallenge) {
        if (challenge.review != null) return
        if (challenge.jump) {
            val now = currentJumpEndpoint(challenge.requestId)?.takeIf { it.sameJumpWay(challenge.endpoint) } ?: return
            // One pinned meanwhile, in another session, is the one dialled
            // with: a key it does not match is the failure's to say.
            if (now.knownHost == null && !store.rememberHostKey(challenge.endpoint, challenge.fingerprint)) {
                disconnect()
                return
            }
            connect()
            return
        }
        if (currentHostKeyEndpoint(challenge.requestId)?.sameSshConnection(challenge.endpoint) != true) return
        if (host.id != Host.PROBE_ID && !store.rememberHostKey(challenge.endpoint, challenge.fingerprint)) {
            disconnect()
            return
        }
        host = host.copy(knownHost = challenge.fingerprint)
        connect()
    }

    val canSendSnippet: Boolean
        get() = chatWith == null && listReady() && !reconnecting

    /// "idle" is a core that has not dialled yet: a terminal page opened on
    /// it must dial, as iOS's does, not wait on a connection never asked for.
    val isConnected: Boolean
        get() = connection.isNotEmpty() && !connection.startsWith("disconnected") &&
            !connection.startsWith("failed") && !connection.startsWith("idle")

    /// What keeps connections up while the app is away is for this one
    /// (`Sessions.connectionsChanged`): attached, or redialing by itself
    /// (the status names the pane all the while), or on its way in -- asked
    /// for on screen, it may only come up once the app is away. One lost
    /// and left for the user's retry holds nothing up.
    val keepsUp: Boolean
        get() = if (connection.startsWith("pane ")) !(reconnecting && !autoReconnect)
        else connection.startsWith("connecting") || connection.startsWith("connected")

    /// Leaving the screen for good: the frame loop stops, then the core.
    fun shutdown() {
        PerformanceHistory.hostClosed(this)
        clearHostKeyRequest()
        main.removeCallbacks(pollUploads)
        files.leave()
        // Their copies, which nothing reads once the core is down.
        for (upload in uploads) if (upload.ended == null) upload.file.parentFile?.deleteRecursively()
        copier.shutdown()
        screens.letGo()
        chatHolds = false
        coverHolds = false
        drawingHeld.set(false)
        main.removeCallbacks(heldFrame)
        running = false
        listed = false
        choreographer.removeFrameCallback(tick)
        main.removeCallbacks(statsTick)
        main.removeCallbacks(listRefresh)
        core.disconnect()
        core.shutdown()
    }

    /// A photo or file picker of this screen's is up: the system's own
    /// screen over the app, not the app put away. What is picked goes up
    /// on this connection, so the setting below does not drop it meanwhile.
    var picking = false

    /// The app left the screen. The socket lives as long as the process
    /// does; with the setting off, it is dropped now and redialed on return.
    fun enteredBackground() {
        inFront = false
        monitorStop()
        if (listed) core.setViewsListed(false)
        updateShown()
        updateRunning()
        core.memoryWarning()
        // Attached, or on its way (a failed dial waiting to be made again
        // reads "connecting" too): dropped now, and dialled again on return.
        val wanted = connection.startsWith("pane ") || connection.startsWith("connecting")
        if (!settings.keepSessionInBackground && !picking && wanted) {
            disconnect()
            pausedForBackground = true
        }
    }

    fun enteredForeground() {
        inFront = true
        updateShown()
        updateRunning()
        if (listed) setViewsListed(true)
        // Only what the background took down comes back: a session the
        // user disconnected stays so.
        if (pausedForBackground) {
            pausedForBackground = false
            if (host.autoConnect) {
                connect()
                holdCard()
            }
        } else {
            checkConnection()
        }
    }

    /// What a wait or a network change cut is found out now, and what was
    /// already down is tried again at once.
    fun checkConnection() = core.checkConnection()

    /// The background took the connection down; the foreground brings it back.
    /// Meanwhile the connection page stays away: a "disconnected" of the
    /// app's own making is not one to show, in the recent apps' picture of
    /// it or as the app comes back (`connectionCovers`).
    var pausedForBackground by mutableStateOf(false)
        private set

    /// See `cardHeld`.
    private fun holdCard() {
        main.removeCallbacks(releaseCard)
        cardHeld = true
        main.postDelayed(releaseCard, CARD_HOLD_MS)
    }

    private fun endCardHold() {
        main.removeCallbacks(releaseCard)
        cardHeld = false
    }

    // MARK: input

    fun key(name: String, ctrl: Boolean = false, alt: Boolean = false, shift: Boolean = false) {
        terminalEntry = null
        // A sticky modifier is spent by the next key whether or not that
        // key brought the modifier itself, so it never lingers past it.
        val stickyCtrl = takeCtrl()
        val stickyAlt = takeAlt()
        onLineDisturbed?.invoke()
        core.key(name, ctrl || stickyCtrl, alt || stickyAlt, shift)
    }

    /// Text from the keyboard. A sticky Ctrl or Alt turns a single
    /// character into a chord instead.
    fun text(text: String) {
        terminalEntry = null
        if ((ctrlSticky || altSticky) && text.length == 1) {
            key(text)
            return
        }
        onLineDisturbed?.invoke()
        core.text(text)
    }

    fun pasteFromClipboard() {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        val text = cm.primaryClip?.getItemAt(0)?.coerceToText(context)?.toString() ?: return
        paste(text)
    }

    /// `text` into the pane as a paste rather than as typing: a program
    /// that asked for pastes bracketed gets it so, and does not run each
    /// line as it arrives.
    fun paste(text: String) {
        terminalEntry = null
        if (text.isEmpty()) return
        onLineDisturbed?.invoke()
        core.paste(text)
    }

    /// The copy and paste chip, at `x`, `y` in dp from the terminal's
    /// origin, over the pane focused now: the one its Copy and Paste act
    /// on. `copies`: whether a selection is there for its Copy.
    fun openClipChip(x: Double, y: Double, copies: Boolean) {
        selectionMenuCopies = copies
        selectionMenuPane = core.focusedPane()
        selectionMenuLink = linkAt(x, y)
        selectionMenuAt = Pair(x, y)
    }

    /// The link under `x`, `y` in dp from the terminal's origin that a tap
    /// opens: a web page's, or an address to mail a program wrote as a
    /// link; null for none, and for a `tap` where the program there has
    /// the mouse (the tap is its).
    fun linkAt(x: Double, y: Double, tap: Boolean = false): String? = core.linkAt(x, y, tap).ifEmpty { null }

    // MARK: search

    /// The search bar over the terminal is up (`FindBar`): what it looks
    /// for in the scrollback of the pane in front, and how the search
    /// stands -- how many matches, which is in hand (1, the newest), and
    /// whether more are being looked for (`onPublished`'s "search").
    var finding by mutableStateOf(false)
        private set
    var findText by mutableStateOf("")
        private set
    var findCount by mutableIntStateOf(0)
        private set
    var findCurrent by mutableIntStateOf(0)
        private set
    var findSearching by mutableStateOf(false)
        private set
    /// Typing waits a moment before it asks, as the desktop's bar does: a
    /// word typed is one search, not one a letter.
    private val findLater = Runnable {
        findWaiting = false
        core.search(findText, false)
    }
    /// `findLater` is on its way.
    private var findWaiting = false

    /// The chip's Find: the bar up, looking for the first line of what is
    /// selected, if anything is.
    fun findFromMenu() {
        val selected = if (selectionMenuCopies) core.selectedText().orEmpty() else ""
        clearSelection()
        finding = true
        find(selected.lineSequence().firstOrNull().orEmpty().trim().take(200))
    }

    /// What the bar says meanwhile is the new text's: nothing found yet,
    /// being looked for -- not the old search's count and arrows.
    fun find(text: String) {
        findText = text
        main.removeCallbacks(findLater)
        findWaiting = text.isNotEmpty()
        if (text.isEmpty()) {
            core.search("", false)
            return
        }
        findCount = 0
        findCurrent = 0
        findSearching = true
        main.postDelayed(findLater, 250)
    }

    /// The next match up the scrollback (`older`) or down it.
    fun findStep(older: Boolean) {
        if (findCount > 0) core.searchStep(older)
    }

    /// Return in the bar: a search still waiting to ask is asked now;
    /// else on to the next match up.
    fun findSubmit() {
        if (findWaiting) {
            main.removeCallbacks(findLater)
            findLater.run()
            return
        }
        findStep(older = true)
    }

    fun endFind() {
        main.removeCallbacks(findLater)
        findWaiting = false
        finding = false
        findText = ""
        core.search("", false)
    }

    private fun searchIs(json: String) {
        val told = if (json.isEmpty()) null else runCatching { org.json.JSONObject(json) }.getOrNull()
        findCount = told?.optInt("count") ?: 0
        findCurrent = told?.optInt("current") ?: 0
        findSearching = told?.optBoolean("searching") ?: false
    }

    // MARK: ThinkTerm on the host

    /// ThinkTerm's install on the host from here, or its update to this
    /// app's release, as the core tells it (`onPublished`'s
    /// "host_install"): the connection page shows it (`InstallCard`) in
    /// place of its card. Null when there is none.
    var install by mutableStateOf<HostInstall?>(null)
        private set
    /// The job whose end has already dialled again.
    private var installDialled = 0L

    /// This app's version: the release the host is brought to.
    private val appVersion: String by lazy {
        runCatching { context.packageManager.getPackageInfo(context.packageName, 0).versionName }.getOrNull() ?: "dev"
    }

    /// Install ThinkTerm on the host, which has none, or (`update`) bring
    /// its older one to this app's release.
    fun installStart(update: Boolean) = core.hostInstall(update, appVersion)

    fun installAnswer(go: Boolean) {
        val source = install?.chosenSource(settings.downloadSource) ?: "auto"
        core.hostInstallAnswer(go, source, settings.keepSessionsOnUpdate)
    }

    fun installRestart(restart: Boolean) = core.hostInstallRestart(restart)

    fun installClose() {
        install = null
        core.hostInstallClose()
    }

    private fun installIs(json: String) {
        val told = HostInstall.of(json)
        install = told
        // Done, and the host now answers with this release: connect, once.
        if (told != null && told.reconnects && installDialled != told.id) {
            installDialled = told.id
            main.postDelayed({
                if (install?.id == told.id) {
                    installClose()
                    connect()
                }
            }, 1200)
        }
    }

    /// The chip's Open: its link, and the chip put away with any selection
    /// it stood over.
    fun openLinkFromMenu() {
        val link = selectionMenuLink ?: return
        selectionMenuAt = null
        clearSelection()
        openLink(context, link)
    }

    /// Whether the chip still stands over the focused pane. Another one
    /// focused since -- a tab picked, its pane gone -- takes the chip away
    /// instead: its Paste is not for a pane it was not opened over.
    private fun chipOverFocus(): Boolean {
        if (selectionMenuPane != null && core.focusedPane() == selectionMenuPane) return true
        selectionMenuAt = null
        return false
    }

    /// The chip's Paste: the clipboard into the pane, and the chip put away
    /// with any selection it stood over, as its Copy puts them away.
    fun pasteFromMenu() {
        if (!chipOverFocus()) return
        clearSelection()
        pasteFromClipboard()
    }

    /// The chip's Copy.
    fun copyFromMenu() {
        if (chipOverFocus()) copySelection()
    }

    fun copyToClipboard(text: String) {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        cm.setPrimaryClip(ClipData.newPlainText("thinkterm", text))
        showCopied()
    }

    /// Copy with no word on screen: the button that copied says so itself.
    fun copyQuietly(text: String) {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        cm.setPrimaryClip(ClipData.newPlainText("thinkterm", text))
    }

    private fun takeCtrl(): Boolean = ctrlSticky.also { if (it) ctrlSticky = false }
    private fun takeAlt(): Boolean = altSticky.also { if (it) altSticky = false }

    fun pointer(kind: String, x: Double, y: Double) = core.pointer(kind, x, y)

    fun wheel(x: Double, y: Double, lines: Double) = core.wheel(x, y, lines)

    fun wheelPx(x: Double, y: Double, px: Double) = core.wheelPx(x, y, px)

    /// A pinch's step, and the settings' live text size: a point on the
    /// text size every pane takes, kept in the settings, so the next
    /// connection and the next launch start at it too. (The core's own
    /// step, the desktop's Cmd+= for one pane, lives only as long as the
    /// connection; on a phone a pinch is the text size.)
    fun stepFont(by: Double) {
        val size = Math.round(settings.fontSize + by).toDouble().coerceIn(6.0, 40.0)
        if (size == settings.fontSize) return
        settings.fontSize = size
        applyFontSize()
    }

    /// The text size every pane takes, pinned, as iOS's. Apart from the
    /// rest of the settings (`settingsChanged`), which a pinch's every step
    /// would otherwise send again.
    private fun applyFontSize() {
        appliedFontSize = settings.fontSize
        core.setSetting("font", "{\"mode\":\"pinned\",\"pt\":${settings.fontSize}}")
    }

    /// The tab `by` places along the strip from the current one, shown.
    fun switchTab(by: Int) {
        val list = tabs?.tabs ?: return
        val at = list.indexOfFirst { it.current }
        if (at < 0) return
        val next = at + by
        if (next !in list.indices) return
        chromeClick("pane", pane = list[next].target)
    }

    // MARK: the App's chrome

    fun chromeClick(action: String, pane: Int? = null, tab: Int? = null) {
        terminalEntry = null
        onLineDisturbed?.invoke()
        core.chromeClick(action, pane?.toUInt(), tab?.toUInt())
    }

    fun sideClick(kind: String, id: String? = null, flag: Boolean? = null) {
        terminalEntry = null
        onLineDisturbed?.invoke()
        core.sideClick(kind, id, flag)
        if (kind == "new-thread") threadShows = ThreadShow(threadShows.count + 1, null)
    }

    /// The thread the sidebar was last asked to show; none for a new one,
    /// which has its name from the host. The overview closes into it.
    class ThreadShow(val count: Int, val thread: String?)

    var threadShows by mutableStateOf(ThreadShow(0, null))
        private set

    fun sideKey(key: String, value: String) = core.sideKey(key, value)

    /// Show a thread, switching the Space on show to its own first when
    /// it is in another one, so the strips follow.
    fun openThread(id: String, spaceId: String?) {
        if (spaceId != null && tree?.spaces?.firstOrNull { it.current }?.id != spaceId) core.setSpace(spaceId)
        sideClick("thread", id)
        threadShows = ThreadShow(threadShows.count + 1, id)
    }

    fun setSpace(id: String) = core.setSpace(id)

    /// A row dragged among its siblings and let go (`Core::move_row`):
    /// "thread" or "project", before `before` (null: last).
    fun moveRow(kind: String, id: String, before: String?) = core.moveRow(kind, id, before)

    /// One pane of a tab at a time, whole, where the screen has no room
    /// for a split's panes side by side.
    fun setOnePane(one: Boolean) = core.setOnePane(one)

    fun contextMenu(kind: String, id: String): List<MenuItem> = Views.menu(core.contextMenu(kind, id))

    /// The Server Status page's numbers, apart from the model's own state:
    /// each sample redraws that page and nothing else.
    val serverMonitor = ServerMonitorFeed()

    /// The files face of the right side panel.
    val files = HostFiles(core, context.cacheDir) { folder -> uploads.any { it.into == folder && it.ended == null } }

    /// The Server Status page is on show: the host's numbers every
    /// `interval` seconds until `monitorStop`.
    fun monitorStart(interval: Int) {
        serverMonitor.resume()
        core.monitorStart(interval.coerceIn(1, 60).toUInt())
    }

    /// Leave the charts sampling briefly, without updating a hidden page.
    fun monitorLeave() {
        core.monitorLeave()
        serverMonitor.stop()
    }

    /// The app left the screen, even if the page closed a moment before.
    fun monitorStop() {
        core.monitorStop()
        serverMonitor.stop()
    }

    /// The process list is on show, searched for `query`; or it is not.
    fun monitorProcesses(on: Boolean, query: String) {
        if (on) serverMonitor.resumeProcesses() else serverMonitor.stopProcesses()
        core.monitorProcesses(on, query)
    }

    /// Run a menu row. Copy and paste are the shell's to do.
    fun menuAction(id: String) {
        val outcome = Views.menuOutcome(core.menuAction(id)) ?: return
        outcome.copy?.let { copyToClipboard(it) }
        if (outcome.paste) pasteFromClipboard()
    }

    fun takeOver() = core.takeOver()

    /// Open or fold the sub-task list of the agent in `pane`.
    fun toggleSubtasks(pane: Int) = core.agentToggleSubtasks(pane.toUInt())

    // MARK: an agent's conversation as a chat

    /// Whom the chat on show is with: the pane, the agent as its detection
    /// names it, and where it is ("Project · Thread").
    data class ChatTarget(val pane: Int, val agent: String, val place: String, val thread: String?)

    /// The chat on show, over the terminal of its agent's pane; null when
    /// none is (`chat` is null too until its first view comes).
    var chatWith by mutableStateOf<ChatTarget?>(null)
        private set
    var chat by mutableStateOf<ChatView?>(null)
        private set
    /// The background tasks' line as last published alone ("chat_tasks"),
    /// between the chat's snapshots.
    private var pushedTasks by mutableStateOf<ChatTasksPublished?>(null)
    /// The background tasks' line: the snapshot's, or the one published
    /// since when it is newer.
    val chatTasks: ChatTasksLine?
        get() {
            val shown = chat?.tasks
            val pushed = pushedTasks ?: return shown
            if (pushed.subscription != chatSubscription || pushed.binding != chat?.binding ||
                pushed.revision < (shown?.revision ?: 0)) return shown
            return pushed.tasks
        }


    var chatSubscription by mutableLongStateOf(0L)
        private set
    private var chatRevision = 0L
    private var snapshotRequested = false

    private fun requestChatSnapshot() {
        if (chatWith == null || snapshotRequested) return
        snapshotRequested = true
        core.chatRequestSnapshot(chatSubscription.toULong())
    }

    /// Show `row`'s agent as a chat. The terminal under it goes to the
    /// agent's pane first, as a tap on the row always did: the chat's
    /// terminal button shows that terminal.
    fun openChat(row: AgentRow) = openChat(row.pane, row.agentId, row.place.ifEmpty { row.name }, row.thread)

    /// Show the agent in `pane` as a chat, in place of one on show.
    fun openChat(pane: Int, agent: String, place: String, thread: String? = null) {
        terminalEntry = null
        // Files picked for another chat are not for this one.
        if (chatWith?.let { it.pane != pane || it.agent != agent || agent == "soul" || agent == "codex" } == true) {
            parkChatFiles(chat)
        }
        if (!chatHolds) {
            chatHolds = true
            applyHold()
            main.removeCallbacks(statsTick)
            core.setTerminalCovered(true)
        }
        chromeClick("pane", pane = pane)
        chat = null
        chatThumbs.clear()
        chatThumbsKept.clear()
        chatShown.clear()
        chatShownKept.clear()
        chatShownLate.clear()
        chatFileAsked.clear()
        chatFileOpen = null
        chatSubscription++
        chatRevision = 0
        snapshotRequested = false
        chatWith = ChatTarget(pane, agent, place.ifEmpty { agent }, thread)
        PerformanceHistory.contextChanged()
        onSightChanged?.invoke()
        chatDraft = chatDrafts.getOrPut(draftKey(null)) { ChatDraft() }
        core.chatSubscribe(pane.toUInt(), agent, chatSubscription.toULong())
    }

    /// The agent a notification was about: its chat when it has one, else
    /// its pane.
    fun showAgent(link: AgentLink) {
        if (link.chat) {
            openChat(link.pane, link.agent, link.place, link.thread)
        } else {
            closeChat()
            chromeClick("pane", pane = link.pane)
        }
        agentShows++
    }

    /// Counts the agents a notification's or a banner's tap went to: the
    /// screen puts its sidebars away, as a tap on one of their rows does.
    var agentShows by mutableIntStateOf(0)
        private set

    /// The chat ends, and the terminal under it shows.
    fun closeChat() {
        terminalEntry = null
        if (chatWith == null) return
        parkChatFiles(chat)
        chatWith = null
        PerformanceHistory.contextChanged()
        onSightChanged?.invoke()
        chat = null
        core.chatClose()
        updateStatsPolling()
        // What the terminal came to meanwhile, drawn as the chat goes (with
        // the next held frame, under the sidebar still).
        core.setTerminalCovered(false)
        chatHolds = false
        frameNeeded.set(true)
        applyHold()
    }

    // MARK: files sent in the chat

    /// A file picked to go with what is said next: on its way to the host's
    /// uploads folder, there (`path`), or not (`error`).
    data class ChatFile(
        val id: ULong,
        val name: String,
        val image: Boolean,
        /// Its size, in bytes.
        val size: Long,
        /// A small picture of it, for a picture.
        val preview: ImageBitmap?,
        val sent: ULong = 0uL,
        val total: ULong = 0uL,
        val path: String? = null,
        val error: String? = null,
        val maybeSent: Boolean = false,
    )

    /// What goes with what is said next.
    val chatFiles = mutableStateListOf<ChatFile>()

    /// The composer and any outstanding receipt keep the same draft when
    /// Codex first names its thread. Claude can carry a draft into an empty
    /// session, but two drafts must never merge text or attachments.
    class ChatDraft {
        var text by mutableStateOf("")
        var maybeSent by mutableStateOf<String?>(null)
    }
    private val chatDrafts = HashMap<String, ChatDraft>()
    var chatDraft by mutableStateOf(ChatDraft())
        private set

    private fun draftKey(view: ChatView?): String {
        val target = requireNotNull(chatWith)
        return "${target.pane}/${target.agent}/${view?.sessionKey ?: view?.binding.orEmpty()}"
    }

    private fun updateDraft(next: ChatView) {
        val previous = chat
        if (previous?.binding == next.binding && previous?.sessionKey == next.sessionKey) return
        val key = draftKey(next)
        val switching = previous?.sessionKey != null && previous.sessionKey != next.sessionKey
        val saved = chatDrafts[key]
        val occupied = !saved?.text.isNullOrEmpty() || saved?.maybeSent != null ||
            !fileDraftKey(next)?.let { draftFiles[it] }.isNullOrEmpty()
        val stays = !next.binding.isNullOrEmpty() &&
            (chatWith?.agent == "claude" && !(switching && occupied) ||
                chatWith?.agent == "codex" && previous?.binding == null)
        if (stays) {
            chatDrafts.remove(draftKey(previous))
            chatDrafts[key] = chatDraft
            if (saved != null && saved !== chatDraft) {
                chatDraft.text = listOf(saved.text, chatDraft.text).filter { it.isNotEmpty() }.joinToString("\n")
                chatDraft.maybeSent = saved.maybeSent ?: chatDraft.maybeSent
            }
        } else {
            if (previous?.sessionKey != next.sessionKey) parkChatFiles(previous)
            chatDraft = chatDrafts.getOrPut(key) { ChatDraft() }
        }
        if (previous?.sessionKey != next.sessionKey) {
            fileDraftKey(next)?.let { chatFiles.addAll(draftFiles.remove(it).orEmpty()) }
        }
    }

    private val draftFiles = HashMap<String, List<ChatFile>>()
    private class ChatSubmission(val id: String, val accepted: () -> Unit, val refused: (Boolean) -> Unit)
    private var pendingChatSubmission: ChatSubmission? = null
    var chatSubmitting by mutableStateOf(false)
        private set

    private fun fileDraftKey(chat: ChatView?): String? =
        chat?.sessionKey?.let { "${chat.pane}/$it" }

    private fun parkChatFiles(chat: ChatView?) {
        fileDraftKey(chat)?.let { key ->
            val ready = chatFiles.filter { it.path != null }
            if (ready.isNotEmpty()) draftFiles[key] = ready
            chatFiles.removeAll(ready.toSet())
        }
        for (file in chatFiles.toList()) chatDetach(file, discard = false)
    }
    private var draftsOf: String? = null

    /// The phone's own copies of the pictures sent, by where they are on
    /// the host: what a tap shows big, and what shows before the host's
    /// small picture comes.
    val chatPictures = mutableStateMapOf<String, File>()

    /// The app's copy of each file picked, by upload, until it is sent.
    private val chatCopies = HashMap<ULong, File>()

    /// The host's small pictures of what was sent, by the key the chat's
    /// rows name them by: each comes once ("chat_picture"). The newest
    /// [CHAT_THUMBS_KEPT] only: a long chat of screenshots does not hold
    /// them all (an older one shows as a place for a picture, which still
    /// opens it).
    val chatThumbs = mutableStateMapOf<String, ImageBitmap>()
    private val chatThumbsKept = ArrayDeque<String>()

    private fun keepThumb(key: String, bitmap: ImageBitmap) {
        chatThumbsKept.remove(key)
        chatThumbsKept.addLast(key)
        chatThumbs[key] = bitmap
        while (chatThumbsKept.size > CHAT_THUMBS_KEPT) chatThumbs.remove(chatThumbsKept.removeFirst())
    }

    /// The files the host showed, by the path they were asked by
    /// ("chat_file"): what the file sheet shows, and a picture shown big.
    /// The last few only: a picture's is large.
    val chatShown = mutableStateMapOf<String, ChatShownFile>()
    private val chatShownKept = ArrayDeque<String>()

    /// Files asked for that did not come in time (an older host's bridge
    /// does not show files).
    val chatShownLate = mutableStateMapOf<String, Boolean>()

    /// The file in the sheet over the chat, by its path.
    var chatFileOpen by mutableStateOf<String?>(null)

    /// Show the file at `path`, as the chat named it: in the sheet, or (a
    /// picture shown big, `sheet` false) only fetched whole. Asked again
    /// each time, for what it holds now; what came before shows meanwhile.
    fun chatOpenFile(path: String, sheet: Boolean = true) {
        if (sheet) chatFileOpen = path
        chatShownLate.remove(path)
        // Each ask its own wait: one from before (the chat closed and
        // opened again since) does not cut a later one short.
        val asked = ++chatFileAsks
        chatFileAsked[path] = asked
        core.chatOpenFileBound(path, chat?.binding)
        main.postDelayed({
            if (chatFileAsked[path] == asked && chatShown[path] == null) chatShownLate[path] = true
        }, CHAT_FILE_WAIT_MS)
    }

    private var chatFileAsks = 0
    /// The latest ask for each file shown, by path.
    private val chatFileAsked = HashMap<String, Int>()

    private fun keepShown(file: ChatShownFile) {
        chatShownKept.remove(file.path)
        chatShownKept.addLast(file.path)
        chatShown[file.path] = file
        chatShownLate.remove(file.path)
        while (chatShownKept.size > CHAT_FILES_KEPT) chatShown.remove(chatShownKept.removeFirst())
    }

    /// Put a file the phone has -- a photo, a file, the clipboard's
    /// picture -- in the host's uploads folder, to go with what is said
    /// next. `write` fills the app's own copy, off the main thread.
    fun chatAttach(name: String, image: Boolean, write: (File) -> Unit) {
        val draft = chatDraft
        val subscription = chatSubscription
        val clean = name.ifEmpty { "file" }.replace('/', '_')
        val id = core.uploadBegin()
        copier.execute {
            ChatFilesFolder.clearOnce(context.cacheDir)
            val folder = File(context.cacheDir, "chat-files/" + UUID.randomUUID())
            val file = File(folder, clean)
            val made = runCatching {
                folder.mkdirs()
                write(file)
                file.exists()
            }.getOrDefault(false)
            val preview = if (made && image) runCatching { pictureOf(file, 360) }.getOrNull() else null
            main.post {
                if (chatWith == null || chatSubscription != subscription || chatDraft !== draft) {
                    folder.deleteRecursively()
                    core.cancelUpload(id)
                } else if (!made) {
                    folder.deleteRecursively()
                    core.cancelUpload(id)
                    note(tr("upload.unread", clean))
                } else {
                    core.uploadChatFile(id, clean, file.path)
                    chatCopies[id] = file
                    chatFiles.add(ChatFile(id, clean, image, file.length(), preview))
                    main.removeCallbacks(pollChatFiles)
                    main.postDelayed(pollChatFiles, 150)
                }
            }
        }
    }

    /// Take a picked file off what goes next; one still on its way is
    /// given up.
    fun chatDetach(file: ChatFile, discard: Boolean = true) {
        // A disappearing chip may refer to a file already sent or parked.
        val current = if (discard) chatFiles.find { it.id == file.id } ?: return else file
        if (discard && chatSubmitting) return
        if (!discard && current.path == null && current.error == null) core.cancelUpload(file.id)
        core.finishChatUpload(file.id, discard && !current.maybeSent)
        chatFiles.removeAll { it.id == file.id }
        chatCopies.remove(file.id)?.parentFile?.deleteRecursively()
    }

    /// A picked file that did not reach the host, sent again from the app's
    /// copy of it; why it failed is said meanwhile.
    fun chatRetryFile(file: ChatFile) {
        val copy = chatCopies.remove(file.id)
        file.error?.let { note("${file.name}: $it") }
        if (copy == null || !copy.exists()) {
            chatFiles.removeAll { it.id == file.id }
            return
        }
        val id = core.uploadBegin()
        core.uploadChatFile(id, file.name, copy.path)
        chatCopies[id] = copy
        val at = chatFiles.indexOfFirst { it.id == file.id }
        val again = file.copy(id = id, sent = 0uL, total = 0uL, path = null, error = null)
        if (at >= 0) chatFiles[at] = again else chatFiles.add(again)
        main.removeCallbacks(pollChatFiles)
        main.postDelayed(pollChatFiles, 150)
    }

    private val pollChatFiles: Runnable = object : Runnable {
        override fun run() {
            var going = false
            for (i in chatFiles.indices) {
                val file = chatFiles[i]
                if (file.path != null || file.error != null) continue
                val status = core.uploadStatus(file.id)
                if (status == null) {
                    chatFiles[i] = file.copy(error = "cancelled")
                    continue
                }
                var next = file.copy(sent = status.sent, total = status.total)
                if (status.done) {
                    // Its path goes with what is said, not into a pane.
                    core.uploadUnpasted(file.id)
                    next = if (status.error.isEmpty()) next.copy(path = status.path) else next.copy(error = status.error)
                } else {
                    going = true
                }
                if (next != file) chatFiles[i] = next
            }
            if (going) main.postDelayed(this, 150)
        }
    }

    /// Say `text`, with the files picked that have reached the host.
    /// A refusal reports whether the message may have reached the host.
    fun chatSend(text: String, binding: String?, refused: (Boolean) -> Unit = {}, accepted: () -> Unit) {
        val ready = chatFiles.filter { it.path != null }
        val attachments = ready.map { ChatAttachment(it.name, it.image, requireNotNull(it.path)) }
        val key = fileDraftKey(chat)
        val ids = ready.mapTo(mutableSetOf()) { it.id }
        submitChat(text, binding, attachments, { maybe ->
            if (maybe) {
                // The receipt can go missing after a switch to another chat.
                for (id in ids) core.finishChatUpload(id, false)
                for (i in chatFiles.indices) {
                    if (chatFiles[i].id in ids) chatFiles[i] = chatFiles[i].copy(maybeSent = true)
                }
                if (key != null) draftFiles[key]?.let { parked ->
                    draftFiles[key] = parked.map { if (it.id in ids) it.copy(maybeSent = true) else it }
                }
            }
            refused(maybe)
        }) {
            for (file in ready) {
                core.finishChatUpload(file.id, false)
                val copy = chatCopies.remove(file.id) ?: continue
                if (file.image) chatPictures[requireNotNull(file.path)] = copy else copy.parentFile?.deleteRecursively()
            }
            chatFiles.removeAll { it.id in ids }
            if (key != null) draftFiles[key]?.let { draftFiles[key] = it.filterNot { file -> file.id in ids } }
            accepted()
        }
    }

    fun chatCommand(text: String, binding: String? = chat?.binding, refused: (Boolean) -> Unit = {}, accepted: () -> Unit = {}) =
        submitChat(text, binding, emptyList(), refused, accepted)

    private fun submitChat(text: String, binding: String?, attachments: List<ChatAttachment>, refused: (Boolean) -> Unit, accepted: () -> Unit) {
        if (binding != chat?.binding) return refused(false)
        if (chatWith?.agent == "codex" || chatWith?.agent == "claude" || (binding != null && chat?.sessionKey != null)) {
            if (pendingChatSubmission != null) return refused(false)
            val request = java.util.UUID.randomUUID().toString()
            pendingChatSubmission = ChatSubmission(request, accepted, refused)
            chatSubmitting = true
            if (!core.chatSubmit(request, chatSubscription.toULong(), binding, text, attachments)) {
                pendingChatSubmission = null
                chatSubmitting = false
                refused(false)
            }
        } else {
            core.chatSendBound(text, attachments, binding)
            accepted()
        }
    }

    fun chatSetModel(model: String, effort: String?, binding: String?) = core.chatSetModelBound(model, effort, binding)
    fun chatAnswer(ask: String, choice: String) = core.chatAnswerBound(ask, choice, chat?.binding)
    fun chatAnswerQuestions(ask: String, answers: List<List<String>>) = core.chatAnswerSelectionsBound(ask, answers, chat?.binding)
    fun chatInterrupt(binding: String?) = core.chatInterruptBound(binding)
    /// Send again what was said as the user row `id` and did not go.
    fun chatResend(id: String, binding: String?) = core.chatResendBound(id, binding)
    /// The chat's background tasks, as their sheet shows them now.
    fun tasksPage(): TasksPage? = ChatTasks.page(core.view("tasks"))
    /// One agent of run `run`, as its own page shows it; null when it is gone.
    fun taskAgentPage(run: String, index: Int): TaskAgentDetail? = ChatTasks.agentPage(core.view("task_agent:$index:$run"))
    fun chatOlder() = core.chatOlder()
    /// The chat's problem's action. Try again with the connection down
    /// dials it again, as the terminal's own Retry does: the chat says it
    /// is reconnecting meanwhile and opens again once it is up. Its channel
    /// alone would only find the connection still gone.
    fun chatAction(action: String) {
        if (action == "retry" && connectionDown) connect() else core.chatAction(action)
    }
    fun chatToggle(row: String) = core.chatToggle(row)

    /// The selected text to the clipboard, and the selection put away.
    fun copySelection() {
        core.selectedText()?.takeIf { it.isNotEmpty() }?.let { copyToClipboard(it) }
        clearSelection()
    }

    fun clearSelection() {
        core.clearSelection()
        selectionMenuAt = null
        onSelectionGone?.invoke()
    }

    fun showCopied() {
        copied = true
        main.postDelayed({ copied = false }, 1200)
    }

    // MARK: the views

    /// Pull every view the screen shows. Called on the main thread after
    /// the core said something changed; a burst of changes is one pull.
    /// Assigned only on a change: a state write redraws the screen, and
    /// the core reports changes as often as output comes.
    fun refreshViews() {
        onScreenChanged?.invoke()
        // The views the core published, read without waiting on it; only
        // what changed since the last read is decoded.
        val last = lastViews
        if (last != null && core.viewsRevision() == last.revision) return
        val views = core.views()
        if (views.revision == last?.revision) return
        PerformanceHistory.refreshed()
        lastViews = views
        if (views.tabs != last?.tabs) {
            val tabs = Views.tabs(views.tabs)
            if (tabs != this.tabs) this.tabs = tabs
        }
        if (views.sidebar != last?.sidebar) {
            val sidebar = Views.sidebar(views.sidebar)
            if (sidebar != this.sidebar) this.sidebar = sidebar
        }
        val threadsChanged = views.threads != last?.threads
        if (threadsChanged) {
            val threads = Views.threads(views.threads)
            if (threads != this.threads) this.threads = threads
        }
        if (views.tree != last?.tree) {
            val tree = Views.tree(views.tree)
            if (tree != this.tree) this.tree = tree
        }
        if (views.navs != last?.navs) {
            val navs = Views.navs(views.navs)
            if (navs != this.navs) this.navs = navs
        }
        if (views.panes != last?.panes) {
            val panes = Views.panes(views.panes)
            if (panes != this.panes) this.panes = panes
        }
        if (last == null || views.connection != last.connection || views.agents != last.agents) {
            val agents = Views.agents(views.agents)?.copy(connection = views.connection)
            if (agents != this.agents) this.agents = agents
        }
        if (views.connection > connectionBefore && threadsChanged) rememberThread()
        resumeEntryIfReady()
        if (views.status != last?.status) {
            val status = Views.status(views.status)
            if (status != this.status) {
                this.status = status
                showToast(status?.toast)
            }
        }
        if (views.layout != last?.layout) {
            val layout = Views.layout(views.layout)
            dividers = layout?.dividers.orEmpty()
            if (layout == null) return
            // Another pane focused takes away the chip opened over the
            // last. Only a change counts: a layout the core published
            // before the right click that focused the chip's own pane
            // still names the pane before it.
            if (layout.focused != layoutFocused) {
                layoutFocused = layout.focused
                if (selectionMenuAt != null && layout.focused.toUInt() != selectionMenuPane) selectionMenuAt = null
            }
            if (layout.cellH > 0) cellHeight = layout.cellH
            if (layout.cellW > 0) cellWidth = layout.cellW
            if (layout.fontPt > 0 && layout.fontPt != fontPt) fontPt = layout.fontPt
            if (layout.scrollAbove != scrollAbove || layout.scrollMax != scrollMax) {
                scrollAbove = layout.scrollAbove
                scrollMax = layout.scrollMax
                scrollShown = true
                main.removeCallbacks(hideScrollbar)
                main.postDelayed(hideScrollbar, 1000)
            }
        }
    }

    private val hideScrollbar = Runnable { scrollShown = false }

    /// The App's connection went down or came back, as the core says it
    /// on screen or off (`onPublished`'s "link"): the views that also say
    /// so are read only while someone looks, and what keeps the connection
    /// up while the app is away goes by it.
    private fun linkIs(down: Boolean) {
        if (reconnecting == down) return
        log(if (down) "link: down" else "link: up")
        reconnecting = down
        PerformanceHistory.hostChanged(this)
        if (!down) resumeEntryIfReady()
        main.removeCallbacks(redialSpoken)
        redialQuiet = down && autoReconnect
        if (redialQuiet) main.postDelayed(redialSpoken, QUIET_REDIAL_MS)
        Sessions.connectionsChanged()
    }

    private fun showToast(toast: Toast?) {
        main.removeCallbacks(expireToast)
        val sticky = toast?.sticky ?: false
        if (toast == null || toast.text.isEmpty()) {
            if (toastText != null) toastText = null
            return
        }
        toastText = toast.text
        toastSticky = sticky
        toastShown = toast.text
        if (!sticky) main.postDelayed(expireToast, 4000)
    }

    private val expireToast = Runnable { if (toastText == toastShown) toastText = null }

    // MARK: uploads

    /// A file on its way to the host, or one that just got there or did
    /// not: shown over the keys until it has said so.
    data class Upload(
        val id: ULong,
        val name: String,
        /// The app's own copy, read as it is sent and removed after.
        val file: File,
        /// The folder of the host's it goes into, one the files page showed;
        /// none for the one that takes the rest, their paths pasted.
        val into: String? = null,
        val sent: ULong = 0uL,
        val total: ULong = 0uL,
        /// Where it is on the host, once it is.
        val path: String? = null,
        val error: String? = null,
        val ended: Long? = null,
    )

    val uploads = mutableStateListOf<Upload>()
    private val copier = Executors.newSingleThreadExecutor()

    /// Leave something the phone has -- a photo, a file, the clipboard's
    /// picture -- in the host's uploads folder and put its path on the
    /// focused pane's command line, as the desktop does with a file dropped
    /// on a remote terminal. `write` fills the app's own copy, off the main
    /// thread, which the upload then reads at its own pace. The pane is the
    /// one focused now, as it is chosen, however long the copy takes. Given
    /// a folder of the host's (`into`), it is left there and pasted nowhere.
    fun upload(name: String, into: UploadFolder? = null, write: (File) -> Unit) {
        val clean = name.ifEmpty { "file" }.replace('/', '_')
        val id = core.uploadBegin()
        copier.execute {
            UploadsFolder.clearOnce(context.cacheDir)
            val folder = File(context.cacheDir, "uploads/" + UUID.randomUUID())
            val file = File(folder, clean)
            val made = runCatching {
                folder.mkdirs()
                write(file)
                file.exists()
            }.getOrDefault(false)
            main.post {
                if (!made) {
                    folder.deleteRecursively()
                    core.cancelUpload(id)
                    // The files page covers where a note shows.
                    if (into == null) note(tr("upload.unread", clean))
                    else show(Upload(id, clean, file, into.path, error = tr("chat.file.failed"), ended = SystemClock.uptimeMillis()))
                } else {
                    startUpload(id, clean, file, into)
                }
            }
        }
    }

    /// Give an upload up: the host keeps nothing of it.
    fun cancelUpload(id: ULong) = core.cancelUpload(id)

    private fun startUpload(id: ULong, name: String, file: File, into: UploadFolder?) {
        if (into == null) core.uploadFile(id, name, file.path)
        else core.uploadFileTo(id, name, file.path, into.path, into.connection)
        show(Upload(id, name, file, into?.path))
    }

    private fun show(upload: Upload) {
        uploads.add(upload)
        main.removeCallbacks(pollUploads)
        main.postDelayed(pollUploads, 150)
    }

    /// How each upload stands, as the core has it; one that is done pastes
    /// its path and stays a moment to say so, one that failed a little
    /// longer to say why, and one given up goes at once.
    private val pollUploads: Runnable = object : Runnable {
        override fun run() {
            for (i in uploads.indices) {
                val upload = uploads[i]
                if (upload.ended != null) continue
                val status = core.uploadStatus(upload.id)
                if (status == null) {
                    upload.file.parentFile?.deleteRecursively()
                    uploads[i] = upload.copy(ended = SystemClock.uptimeMillis())
                    continue
                }
                var next = upload.copy(sent = status.sent, total = status.total)
                if (status.done) {
                    next = next.copy(ended = SystemClock.uptimeMillis())
                    upload.file.parentFile?.deleteRecursively()
                    if (status.error.isEmpty()) {
                        next = next.copy(path = status.path)
                        if (upload.into != null) {
                            files.landed(upload.into)
                        } else if (status.paste.isEmpty()) {
                            // The file is there all the same.
                            core.uploadUnpasted(upload.id)
                            note(tr("upload.untyped", status.path))
                        } else {
                            // Into the pane it was started from, not
                            // whichever has the focus now.
                            onLineDisturbed?.invoke()
                            core.pasteUpload(upload.id, status.paste)
                        }
                    } else {
                        next = next.copy(error = if (upload.into == null) status.error else whyNotThere(status.error))
                    }
                }
                if (next != upload) uploads[i] = next
            }
            val now = SystemClock.uptimeMillis()
            uploads.removeAll { u ->
                val ended = u.ended ?: return@removeAll false
                u.error == "cancelled" || now - ended > (if (u.error == null) 1500 else 5000)
            }
            if (uploads.isNotEmpty()) main.postDelayed(this, 150)
        }
    }

    /// A passing remark of the shell's own, where the App's go.
    fun note(text: String) {
        main.removeCallbacks(expireToast)
        toastText = text
        toastSticky = false
        toastShown = text
        main.postDelayed(expireToast, 4000)
    }

    // MARK: listed with the other hosts

    /// A listed host gets the screen geometry for its handshake. The terminal
    /// view attaches the native window when the user opens that host.
    fun setViewsListed(listed: Boolean) {
        this.listed = listed
        if (listed && inFront) {
            val metrics = context.resources.displayMetrics
            core.listViewsAt(metrics.widthPixels.toUInt(), metrics.heightPixels.toUInt(), metrics.density.toDouble())
            if (!onScreen) {
                changePending.set(true)
                queueListRefresh()
            }
        } else {
            core.setViewsListed(false)
        }
    }

    // MARK: the preferences the App honours

    /// The phone is in its light appearance.
    private val systemLight: Boolean
        get() = (context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) != Configuration.UI_MODE_NIGHT_YES
    /// The appearance the scheme was last chosen for.
    private var schemeForLight: Boolean? = null

    /// The phone may have gone light or dark meanwhile.
    fun appearanceMayHaveChanged() {
        if (schemeForLight != systemLight) applyScheme()
    }

    /// The scheme the user picked; with none picked, the host's own -- and
    /// on a light phone the light default in place of a host's that is no
    /// choice at all, as the desktop decides its own
    /// (`native_settings::resolve_color_scheme`): a scheme the host's
    /// configuration names is kept on either side.
    private fun applyScheme() {
        val name = settings.schemeName
        val json = Schemes.json(name)
        val light = systemLight
        schemeForLight = light
        if (name == Schemes.FOLLOW_DESKTOP || json == null) {
            core.setSetting("terminal-scheme", "\"desktop\"")
            core.setPalette(null)
            val lightScheme = if (light) Schemes.json(Schemes.LIGHT_DEFAULT) else null
            core.setFallbackPalette(lightScheme, lightScheme?.let { Schemes.json(Schemes.DARK_DEFAULT) })
        } else {
            core.setSetting("terminal-scheme", "\"" + name.replace("\"", "\\\"") + "\"")
            core.setPalette(json)
            core.setFallbackPalette(null, null)
        }
    }

    private fun applyScrollMode() {
        core.setSetting("scroll-mode", if (settings.smoothScroll) "\"smooth\"" else "\"stepped\"")
    }

    private fun applyTerminalPrefs() {
        val style = settings.cursorStyle.takeIf { it in listOf("auto", "block", "bar", "underline") } ?: "auto"
        core.setSetting("cursor-style", "\"$style\"")
        core.setSetting("cursor-blink", settings.cursorBlink.toString())
        val contrast = when (settings.contrast) { "3" -> 3.0; "45" -> 4.5; "7" -> 7.0; else -> 0.0 }
        core.setSetting("min-contrast", contrast.toString())
        core.setSetting("resize-mode", if (settings.resizeMode == "release") "\"release\"" else "\"live\"")
        core.setSetting("pane-bars", settings.paneBars.toString())
        // The core's own menus and messages follow the app's language.
        core.setSetting("language", "\"${L10n.currentTag(settings.language)}\"")
    }

    // MARK: the log

    // Pane titles, remote stderr and user@host pass through here; logcat
    // is readable by other apps with the right permission and by anyone
    // with adb, so only a debuggable build writes it there. The in-app
    // log view keeps the lines either way.
    private val debuggable =
        (context.applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) != 0

    fun log(line: String) {
        if (debuggable) Log.i("thinkterm", line)
        logLines.addLast(line)
        while (logLines.size > 60) logLines.removeFirst()
        logText = logLines.joinToString("\n")
    }

    // MARK: what the core tells the shell (core thread)

    private inner class Sink : Notify {
        override fun onFrameNeeded() {
            frameNeeded.set(true)
            wakeForFrame()
        }

        override fun onStatus(status: String) {
            main.post {
                connection = status
                PerformanceHistory.hostChanged(this@TerminalModel)
                resumeEntryIfReady()
                Sessions.connectionsChanged()
                log("status: $status")
                if (status.startsWith("pane ")) {
                    attached = true
                    if (host.id != Host.PROBE_ID) store.touchConnected(host.id)
                }
                // Back on the pane, or stopped: nothing is left to wait for.
                // A plain "disconnected" may be the background's own, landing
                // after the dial back began, so it does not end the wait.
                if (status.startsWith("pane ") || ConnectionPhase.of(status) is ConnectionPhase.Failed) {
                    endCardHold()
                }
                if (status.startsWith("connecting") || status.contains("reconnect") || status.startsWith("disconnected")) {
                    composing = null
                    // The chip stood over a pane of the connection that went.
                    selectionMenuAt = null
                    onDropComposition?.invoke()
                }
                changePending.set(true)
                wakeLoop()
            }
        }

        override fun onLog(line: String) {
            main.post { log("core: $line") }
        }

        override fun onTitle(title: String) {
            main.post { if (this@TerminalModel.title != title) this@TerminalModel.title = title }
        }

        override fun onChange() {
            changePending.set(true)
            wakeLoop()
            // Off screen the frame loop rests; a list may be reading.
            queueListRefresh()
        }

        override fun onClipboard(text: String) {
            main.post { copyToClipboard(text) }
        }

        override fun onFocusInput() {
            main.post { onFocusRequested?.invoke() }
        }

        override fun onImeAnchor(left: Double, top: Double, width: Double, height: Double) {
            main.post {
                cursorLeft = left
                cursorTop = top
                cursorWidth = width
                cursorHeight = height
            }
        }

        override fun onHostKeyChanged(requestId: String, expected: String, fingerprint: String, jump: Boolean) {
            main.post {
                if (activeRequestId != requestId || expected == fingerprint || !HostKeyReview.valid(fingerprint)) return@post
                val asked = (if (jump) requestedJump else requestedHost) ?: return@post
                if (asked.knownHost != expected || asked.id == Host.PROBE_ID) return@post
                val now = store.hosts.firstOrNull { it.sameSshConnection(asked) } ?: return@post
                pendingHostKey = HostKeyChallenge(requestId, now, fingerprint, jump,
                    review = HostKeyReview(now, fingerprint, jump))
            }
        }

        override fun onHostKeyRequired(requestId: String, fingerprint: String, jump: Boolean, address: String) {
            main.post {
                val endpoint = (if (jump) currentJumpEndpoint(requestId) else currentHostKeyEndpoint(requestId)) ?: return@post
                // The old connection stayed usable after its key was forgotten.
                // Drop any folder or picker opened since, even if another session pinned the key.
                files.hostChanged()
                if (endpoint.id != Host.PROBE_ID && pinnedSince(endpoint)) return@post
                pendingHostKey = HostKeyChallenge(requestId, endpoint, fingerprint, jump, address)
                PerformanceHistory.hostChanged(this@TerminalModel)
            }
        }

        override fun onPublished(key: String, value: String) {
            when (key) {
                "bg" -> {
                    val color = parseHex(value) ?: return
                    main.post { if (background != color) background = color }
                }
                "link" -> main.post { linkIs(down = value == "down") }
                "ready" -> main.post {
                    sessionReady = value == "true"
                    PerformanceHistory.hostChanged(this@TerminalModel)
                }
                "chat_closed" -> main.post { if (chatSubscription == value.toLongOrNull()) closeChat() }
                "via" -> main.post { reachedVia = value.ifEmpty { null } }
                "transport" -> main.post { reachedQuic = value == "quic" }
                // Read here, off the screen's thread; the page alone watches it.
                "monitor" -> MonitorViews.snapshot(value)?.let { main.post { serverMonitor.take(it) } }
                "monitor_processes" -> MonitorViews.processes(value)?.let { main.post { serverMonitor.take(it) } }
                "files" -> FilesSaid.read(value)?.let { main.post { files.take(it) } }
                "chat_picture" -> {
                    // Each small picture once, decoded here, off the screen's thread.
                    val picture = runCatching {
                        val o = org.json.JSONObject(value)
                        val bytes = android.util.Base64.decode(o.getString("data"), android.util.Base64.DEFAULT)
                        val bitmap = android.graphics.BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()
                        Triple(o.getInt("pane"), o.getString("key"), bitmap)
                    }.getOrNull()
                    if (picture != null) {
                        val (pane, key, bitmap) = picture
                        if (bitmap != null) main.post { if (chatWith?.pane == pane) keepThumb(key, bitmap) }
                    }
                }
                "draft_cleanup_failed" -> main.post {
                    // A chat covers the terminal's status capsule.
                    if (chatWith == null) note(tr("chat.cleanup_failed"))
                    else {
                        chatCleanupWarning = true
                        main.removeCallbacks(hideCleanupWarning)
                        main.postDelayed(hideCleanupWarning, 4000)
                    }
                }
                "chat_submission" -> {
                    val receipt = org.json.JSONObject(value)
                    main.post {
                        val pending = pendingChatSubmission
                        if (pending != null && pending.id == receipt.getString("request")) {
                            pendingChatSubmission = null
                            chatSubmitting = false
                            if (receipt.getBoolean("accepted")) pending.accepted()
                            else pending.refused(receipt.optBoolean("maybe_sent"))
                        }
                    }
                }
                "chat_file" -> {
                    // Its picture decoded here, off the screen's thread.
                    val shown = ChatViews.file(value)
                    if (shown != null) main.post {
                        if (chatWith?.pane == shown.pane && chat?.binding == shown.binding) keepShown(shown.file)
                    }
                }
                "chat_snapshot" -> {
                    val snapshot = ChatViews.snapshot(value)
                    main.post {
                        if (snapshot == null) {
                            if (snapshotRequested) snapshotRequested = false else requestChatSnapshot()
                            return@post
                        }
                        val parsed = snapshot.value
                        if (snapshot.subscription != chatSubscription || chatWith?.pane != parsed.pane ||
                            snapshot.revision <= chatRevision) return@post
                        snapshotRequested = false
                        if (chat?.binding != parsed.binding) {
                            chatShown.clear()
                            chatShownLate.clear()
                            chatShownKept.clear()
                            chatFileAsked.clear()
                            chatFileOpen = null
                        }
                        updateDraft(parsed)
                        chat = parsed
                        chatRevision = snapshot.revision
                        PerformanceHistory.applied(this@TerminalModel, reply = false)
                    }
                }
                "chat_tasks" -> {
                    val pushed = ChatTasks.published(value)
                    if (pushed != null) main.post {
                        if (pushed.subscription == chatSubscription && chatWith?.pane == pushed.pane) pushedTasks = pushed
                    }
                }
                "chat_reply" -> {
                    val reply = ChatViews.reply(value)
                    main.post {
                        if (reply == null) {
                            requestChatSnapshot()
                            return@post
                        }
                        if (chatWith == null || reply.subscription != chatSubscription || snapshotRequested ||
                            reply.revision <= chatRevision) return@post
                        val next = if (reply.revision == chatRevision + 1) chat?.let(reply.value::applyTo) else null
                        if (next == null) {
                            requestChatSnapshot()
                        } else {
                            chat = next
                            chatRevision = reply.revision
                            PerformanceHistory.applied(this@TerminalModel, reply = true)
                        }
                    }
                }
                "agent_waiting" -> main.post {
                    AgentAlerts.waiting(context, host, value)
                    AgentBanners.post(this@TerminalModel, value, waiting = true)
                }
                "agent_finished" -> main.post { AgentBanners.post(this@TerminalModel, value, waiting = false) }
                "agent_resumed" -> main.post {
                    AgentAlerts.resumed(context, host, value)
                    AgentBanners.resumed(host, value)
                }
                "search" -> main.post { searchIs(value) }
                "host_install" -> main.post { installIs(value) }
                // A program asked for a notification (OSC 9, OSC 777): one
                // while the app is away, a banner while it is in front.
                "program_notice" -> main.post {
                    AgentAlerts.notice(context, host, value)
                    AgentBanners.post(this@TerminalModel, value, waiting = false, notice = true)
                }
            }
        }

        override fun onBell() {
            main.post { if (settings.bell) buzz() }
        }

        // Only whole screens are asked for here, read off this thread.
        override fun onPreview(pane: UInt, rows: String) = screens.answered(pane.toInt(), rows)
    }

    private fun buzz() {
        try {
            val v = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                (context.getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as VibratorManager).defaultVibrator
            } else {
                @Suppress("DEPRECATION")
                context.getSystemService(Context.VIBRATOR_SERVICE) as Vibrator
            }
            v.vibrate(VibrationEffect.createOneShot(20, VibrationEffect.DEFAULT_AMPLITUDE))
        } catch (e: Throwable) {
            // No vibrator, or no permission: the bell is silent.
        }
    }
}

/// The fonts the core shapes with: copied out of the APK once, because
/// the core opens them as files.
object Assets {
    private val faces = listOf(
        "JetBrainsMono-Regular.ttf", "JetBrainsMono-Bold.ttf", "JetBrainsMono-Italic.ttf",
        "JetBrainsMono-BoldItalic.ttf", "SymbolsNerdFontMono-Regular.ttf", "FiraCode-Regular.ttf",
        SYMBOLS_FACE,
    )

    fun install(context: Context) {
        for (name in faces) {
            val out = java.io.File(context.filesDir, name)
            // The APK's copy is the truth: a file of another size is a
            // copy that was cut short (or a font that changed) and is
            // made again. An unknown size settles for a file that exists.
            val wanted = try {
                context.assets.openFd(name).use { it.length }
            } catch (e: Throwable) {
                -1L
            }
            if (out.exists() && out.length() > 0 && (wanted < 0 || out.length() == wanted)) continue
            // Written beside its name and renamed into place, so a copy
            // interrupted half-way never passes for a font.
            val part = java.io.File(context.filesDir, "$name.part")
            try {
                context.assets.open(name).use { input -> part.outputStream().use { input.copyTo(it) } }
                if (wanted >= 0 && part.length() != wanted) throw java.io.IOException("short copy")
                if (!part.renameTo(out)) throw java.io.IOException("rename failed")
            } catch (e: Throwable) {
                part.delete()
                Log.w("thinkterm", "font $name not installed: $e")
            }
        }
    }

    /// The chosen face first, the icons' face after it, then the symbols
    /// none of them nor the phone has (such as U+23F5), then the chosen
    /// face's bold and italic files where it has them: the core knows them
    /// by name, and makes its own for a face without.
    fun fontPaths(context: Context, face: String = "JetBrainsMono-Regular.ttf"): List<String> {
        val family = face.removeSuffix("-Regular.ttf")
        val styles = listOf("Bold", "Italic", "BoldItalic").map { "$family-$it.ttf" }
        return (listOf(face, "SymbolsNerdFontMono-Regular.ttf", SYMBOLS_FACE) + styles)
            .map { java.io.File(context.filesDir, it).absolutePath }
            .filter { java.io.File(it).exists() }
    }
}

/// The uploads folder as a process finds it holds only what one before it
/// left, stopped in the middle of an upload: cleared once, before this
/// one's first upload makes its own copy there.
/// The app's copies of the files picked for a chat, from a run before
/// this one: gone once, before the first is made.
private object ChatFilesFolder {
    private var cleared = false

    @Synchronized
    fun clearOnce(cache: File) {
        if (cleared) return
        File(cache, "chat-files").deleteRecursively()
        cleared = true
    }
}

private object UploadsFolder {
    private var cleared = false

    @Synchronized
    fun clearOnce(cache: File) {
        if (cleared) return
        File(cache, "uploads").deleteRecursively()
        cleared = true
    }
}

/// A link from the terminal, in the app that opens it: the browser, or the
/// mail app for an address to mail. Nothing happens where none does.
fun openLink(context: Context, link: String) {
    runCatching {
        context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(link)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }.onFailure { Log.i("thinkterm", "no app opens the link: ${it.javaClass.simpleName}") }
}
