package com.roversx.thinkterm

import androidx.activity.compose.LocalActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.PredictiveBackHandler
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.AnimationVector1D
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.imeAnimationSource
import androidx.compose.foundation.layout.imeAnimationTarget
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.absoluteOffset
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemGestures
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material.icons.outlined.PowerOff
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.AbsoluteAlignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.BlurEffect
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.Shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.TileMode
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.rememberGraphicsLayer
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.util.VelocityTracker
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.offset
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.zIndex
import kotlin.math.abs
import kotlin.math.exp
import kotlin.math.max
import kotlin.math.min
import com.kyant.backdrop.Backdrop
import com.kyant.backdrop.backdrops.layerBackdrop
import com.kyant.backdrop.backdrops.rememberLayerBackdrop
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.coroutines.launch
import kotlinx.coroutines.delay

/// One host: its terminal, the two strips (threads over the current
/// thread's tabs), the bars over the panes, the key bar with the soft
/// keyboard, and the tree, overview, settings and menus over it. Every
/// piece of chrome takes the terminal's own background, as on iOS.
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun TerminalScreen(
    host: Host,
    store: HostStore,
    /// Come with the sidebar out: it brought the terminal here, a Space of
    /// this host picked in another's.
    panelOut: Boolean = false,
    /// The whole page is sliding back to its parent, sidebar and all.
    leaving: Boolean = false,
    /// Another host's terminal in this one's place (`panel`: its sidebar out).
    onHost: (Host, Boolean) -> Unit,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    // The connection is the host's, not the screen's: it lives in
    // `Sessions` and is picked up again on the way back.
    val model = remember(host.id) { Sessions.get(context, store, host) }
    val settings = model.settings
    // A notification's agent on this host, shown once there is a pane to
    // go to: at once on a terminal already up, after the dial on one not.
    val link = AgentLinks.pending
    LaunchedEffect(link, model.attached) {
        val wanted = link ?: return@LaunchedEffect
        if (wanted.hostId != host.id || !model.attached) return@LaunchedEffect
        AgentLinks.pending = null
        model.onHideKeyboard?.invoke()
        model.showAgent(wanted)
    }
    val density = LocalDensity.current
    val scope = rememberCoroutineScope()
    val lang = AppLanguage.tag

    var showTree by remember { mutableStateOf(panelOut) }
    // The lists show this host's Space from now on.
    LaunchedEffect(host.id) { AppSettings.get(context).spaceHost = host.id }
    var showSettings by remember { mutableStateOf(false) }
    var editingKeys by remember { mutableStateOf(false) }
    fun openSettings(keys: Boolean = false) {
        editingKeys = keys
        showSettings = true
    }
    var showHosts by remember { mutableStateOf(false) }
    // A computer's Server Status, from the sidebar's row: a page over the
    // whole display, as the settings are.
    var serverHost by remember { mutableStateOf<Host?>(null) }
    val showLog = remember { mutableStateOf(false) }
    var editingHost by remember { mutableStateOf<Host?>(null) }
    var hostView by remember { mutableStateOf<TerminalHostView?>(null) }
    // What the glass over the terminal shows through: the terminal alone,
    // not the overlays, the glass among them.
    val glass = rememberLayerBackdrop()
    // What the glass under the terminal shows through: the page's ground.
    val pageGlass = rememberLayerBackdrop()
    /// The split of the tab on show is up as a map (`PaneMap`).
    var showPanes by remember { mutableStateOf(false) }
    // No room for a split's panes side by side: one at a time.
    val configuration = LocalConfiguration.current
    val wide = configuration.screenWidthDp >= 700
    // The column follows the user between hosts. A drawer belongs to its
    // screen. With its files on show either stays as the device is turned
    // (`turned`), what is open or on its way with it.
    var turned by remember(wide) { mutableStateOf(model.files.shown) }
    var showRight by remember(wide) { mutableStateOf(turned || (wide && settings.agentsPinned)) }
    // A keyboard of the device's own, open (desktop mode, a tablet's case).
    val hardKeyboard = configuration.keyboard == android.content.res.Configuration.KEYBOARD_QWERTY &&
        configuration.hardKeyboardHidden == android.content.res.Configuration.HARDKEYBOARDHIDDEN_NO
    LaunchedEffect(model, wide) {
        model.setOnePane(!wide)
        // Wide, the sidebar is a column: the drawer has no place.
        if (wide) showTree = false
    }
    // On a phone held upright the sidebar covers the whole screen
    // (`AppSettings.sidebarCover`), as on iOS: the screen blurs away under
    // it, and a swipe to the left, or back, takes it back. A tablet keeps
    // the drawer.
    val cover = !wide && settings.sidebarCover && configuration.smallestScreenWidthDp < PHONE_WIDTH_DP
    val rightCover = !wide && configuration.smallestScreenWidthDp < PHONE_WIDTH_DP
    val rightColumn = wide && showRight
    // Each edge has its own spring so grabbing one never moves the other.
    val leftSlide = remember { Animatable(if (panelOut && cover) 1f else 0f) }
    val rightSlide = remember { Animatable(0f) }
    var coverTarget by remember { mutableStateOf<Float?>(null) }
    var releaseSpeed by remember { mutableStateOf(0f) }
    val tracking by remember { derivedStateOf { coverTarget != null } }
    var rightTarget by remember { mutableStateOf<Float?>(null) }
    var rightSpeed by remember { mutableStateOf(0f) }
    val rightTracking by remember { derivedStateOf { rightTarget != null } }
    LaunchedEffect(showTree, cover, tracking) {
        // One writer for the entire motion. A new grab cancels the spring
        // at its displayed position, including during a close.
        leftSlide.updateBounds(lowerBound = if (cover) 0f else null)
        if (cover && tracking) {
            leftSlide.trackCover { coverTarget }
        } else {
            val speed = releaseSpeed
            releaseSpeed = 0f
            leftSlide.animateTo(
                if (showTree) 1f else 0f,
                if (cover) COVER_SPRING else spring(dampingRatio = 0.86f, stiffness = 420f),
                initialVelocity = if (cover) speed else leftSlide.velocity,
            )
        }
    }
    LaunchedEffect(wide, showRight, rightTracking) {
        rightSlide.updateBounds(lowerBound = 0f)
        if (wide) {
            // One that stayed was not put there to be there every time.
            turned = turned && showRight
            if (!turned) settings.agentsPinned = showRight
            rightSlide.snapTo(0f)
        } else if (rightTracking) {
            rightSlide.trackCover { rightTarget }
        } else {
            val speed = rightSpeed
            rightSpeed = 0f
            rightSlide.animateTo(if (showRight) 1f else 0f, COVER_SPRING, initialVelocity = speed)
        }
    }
    LaunchedEffect(model.chatWith?.pane) {
        if (!wide && model.chatWith != null) showRight = false
    }
    // The overview over the terminal's page, and the terminal's way into
    // its card and back out of it.
    val air = rememberGraphicsLayer()
    val overview = remember(model, air, density) {
        Overview(model, scope, air) { Size(model.cellWidth.toFloat(), model.cellHeight.toFloat()) * density.density }
    }
    DisposableEffect(overview) { onDispose { overview.leave() } }
    // Settled over the screen, the sidebar holds the terminal under it to
    // a frame a second, as the chat does: blurred away, it shows nothing a
    // frame at the display's rate would add. Pushed by a finger, springing
    // back, or going, the terminal draws at once again. The same under the
    // overview, which hides it.
    fun sidebarOver() =
        (cover && showTree && !tracking && !leftSlide.isRunning && leftSlide.value >= 1f) ||
            (!wide && showRight && !rightTracking && !rightSlide.isRunning && rightSlide.value >= 1f)
    LaunchedEffect(model, cover, wide, overview) {
        snapshotFlow { sidebarOver() || overview.rests }.collect { model.holdUnderCover(it) }
    }
    // Nothing typed reaches the terminal under what lies over it, from the
    // tap that brings that to the one that takes it away: the keyboard on
    // the screen is put away then, one of the device's own is not.
    LaunchedEffect(model, wide, overview) {
        snapshotFlow {
            val page = showSettings || showHosts || editingHost != null || serverHost != null
            page || overview.shown || (!wide && (showTree || showRight)) || connectionCovers(model)
        }.collect { model.coverTerminal(it) }
    }
    DisposableEffect(model) {
        onDispose {
            model.holdUnderCover(false)
            model.coverTerminal(false)
        }
    }
    val coverProgress = remember { { leftSlide.value } }
    val rightProgress = remember { { rightSlide.value } }
    // The terminal's scheme follows the phone's side when none is picked.
    val systemDark = isSystemInDarkTheme()
    LaunchedEffect(model, systemDark) { model.appearanceMayHaveChanged() }

    val keyboardUp = WindowInsets.ime.getBottom(density) > 0
    // The keyboard as it is, and where its slide began and ends (the
    // same, at rest): the terminal is sized once a slide.
    val keyboardNow = WindowInsets.ime
    @OptIn(ExperimentalLayoutApi::class)
    val keyboardFrom = WindowInsets.imeAnimationSource
    @OptIn(ExperimentalLayoutApi::class)
    val keyboardTo = WindowInsets.imeAnimationTarget
    val keyboardHold = remember { KeyboardHold() }

    // The connection does not wait for the surface: the core attaches to
    // a pane when both have arrived, in whichever order they come.
    // One lost and not redialing by itself (auto-reconnect off) is dialled
    // again: coming to it -- the host page's Connect, a thread of it -- is
    // the tap that asks for it.
    fun connectOnOpen() {
        if (!model.isConnected || (model.reconnecting && !model.autoReconnect)) model.connect()
    }
    LaunchedEffect(model, showTree, showRight, wide) { model.setSidebarOpen(!wide && (showTree || showRight)) }
    LaunchedEffect(model) {
        model.enterScreen()
        connectOnOpen()
    }
    // Leaving takes the picture, not the connection: the frame loop
    // rests, the surface goes with the view, the socket stays.
    DisposableEffect(model) {
        onDispose {
            model.leaveScreen()
            // A chat ends with the screen it was over: kept a while by the
            // core, it comes back at once when opened again.
            model.closeChat()
        }
    }

    // The open terminal follows the preferences as they change.
    LaunchedEffect(model) {
        snapshotFlow { model.followedSettings() }.drop(1).collect { model.settingsChanged() }
    }
    val showStats = showLog.value || settings.devMode
    DisposableEffect(model, showStats) {
        model.wantsStats = showStats
        onDispose { model.wantsStats = false }
    }


    // A banner's agent shown: whatever covers the terminal goes -- the
    // sidebars and the map, as a tap on one of their rows puts them away,
    // and the overview.
    var agentShows by remember { mutableIntStateOf(model.agentShows) }
    LaunchedEffect(model.agentShows) {
        if (model.agentShows == agentShows) return@LaunchedEffect
        agentShows = model.agentShows
        showTree = false
        if (!wide) showRight = false
        showPanes = false
        showHosts = false
        serverHost = null
        overview.close()
    }

    // A thread picked in the sidebar, or made there, while the overview is
    // up, or a chat opened: that one is wanted now, not its card.
    var threadShows by remember { mutableIntStateOf(model.threadShows.count) }
    LaunchedEffect(model.threadShows) {
        if (model.threadShows.count == threadShows) return@LaunchedEffect
        threadShows = model.threadShows.count
        overview.follow(model.threadShows.thread)
    }
    LaunchedEffect(model.chatWith) { model.chatWith?.let { overview.follow(it.thread) } }

    /// The overview, once the sidebar and the keyboard are out of the
    /// terminal's way: it goes into its card from where it shows.
    fun openOverview() {
        if (overview.shown) return
        model.onHideKeyboard?.invoke()
        model.panelOpen = false
        showPanes = false
        overview.open {
            withTimeoutOrNull(1_000) {
                snapshotFlow { leftSlide.value < 0.05f && keyboardNow.getBottom(density) == 0 }.first { it }
            }
        }
    }

    /// A computer's Server Status over the terminal, the keyboard put away.
    fun openServerStatus(to: Host) {
        model.onHideKeyboard?.invoke()
        serverHost = to
    }
    // Under Server Status the terminal is out of sight a while: once the
    // page has slid over it its frame loop rests, as on the way back to
    // Threads, and it runs again as the page goes.
    var resting by remember { mutableStateOf(false) }
    LaunchedEffect(serverHost != null) {
        if (serverHost != null && !resting) {
            delay(400)
            model.leaveScreen()
            resting = true
        } else if (serverHost == null && resting) {
            model.enterScreen()
            resting = false
        }
    }

    // On the way back the whole sidebar and the page under it leave as
    // one. Replaying the live blur and every glass lens as the window
    // clips them can cost the last frames of the slide. Keep one frame
    // of the app's own page for the exit, released with this screen.
    val page = LocalMenuGlass.current?.layer?.graphicsLayer
    var leavingFrame by remember { mutableStateOf<ImageBitmap?>(null) }
    var takingFrame by remember { mutableStateOf(false) }
    fun leaveSidebar() {
        if (takingFrame || leaving) return
        if (!cover || page == null || leftSlide.value < 1f) return onBack()
        takingFrame = true
        scope.launch {
            // A missing or slow frame must never prevent going back.
            val frame = runCatching { withTimeoutOrNull(200) { page.toImageBitmap() } }.getOrNull()
            coroutineContext.ensureActive()
            takingFrame = false
            if (!showTree || showHosts || showSettings || serverHost != null || editingHost != null) return@launch
            leavingFrame = frame
            onBack()
        }
    }
    LaunchedEffect(leaving) { if (!leaving) leavingFrame = null }

    BackHandler {
        when {
            // What is over everything goes first: the sidebar waits under
            // the settings, the host's editor and Server Status.
            serverHost != null -> serverHost = null
            showHosts -> showHosts = false
            showSettings -> showSettings = false
            editingHost != null -> editingHost = null
            // Brought out over a chat, back goes on up from the sidebar to
            // Threads: chat, sidebar, Threads, as the chat's back leads.
            showTree && model.chatWith != null -> leaveSidebar()
            showTree -> showTree = false
            showRight -> showRight = false
            showPanes -> showPanes = false
            overview.shown -> overview.close()
            // The find bar goes before the page it is on, but only once
            // nothing covers it: a page over it takes the back first.
            model.finding && model.chatWith == null -> model.endFind()
            // The chat is the thread's view as the terminal is: back from it
            // is its sidebar, from which Threads is a tap away. Wide, the
            // sidebar is a column: brought back, or, there already, Threads.
            model.chatWith != null -> {
                model.onHideKeyboard?.invoke()
                when {
                    !wide -> showTree = true
                    settings.sidebarPinned -> onBack()
                    else -> settings.sidebarPinned = true
                }
            }
            // The session stays, as the bar's back button leaves it: the
            // threads list shows its threads.
            else -> onBack()
        }
    }

    // The pages over the terminal (settings, the host's editor) are the
    // app's, in the system's lightness; the rest takes the terminal's.
    val appScheme = MaterialTheme.colorScheme
    val pageOpen = showSettings || showHosts || editingHost != null || serverHost != null
    RecordPage {
        when {
            showSettings && editingKeys -> PerformancePage.SETTINGS
            pageOpen -> null
            model.pendingHostKey != null -> PerformancePage.HOST_APPROVAL
            !wide && showTree -> PerformancePage.SIDEBAR
            !wide && showRight -> PerformancePage.RIGHT_PANEL
            model.chatWith != null -> PerformancePage.CHAT
            overview.shown -> PerformancePage.OVERVIEW
            showPanes -> PerformancePage.PANE_MAP
            connectionCovers(model) -> PerformancePage.CONNECTION
            model.panelOpen -> PerformancePage.KEYBOARD_PANEL
            else -> PerformancePage.TERMINAL
        }
    }
    SystemBars(
        dark = when {
            pageOpen -> isSystemInDarkTheme()
            overview.covers -> true
            else -> Chrome.of(model.background).dark
        },
    )

    TerminalChrome(model.background) {
        val chrome = LocalChrome.current
        BoxWithConstraints(Modifier.fillMaxSize().drawWithContent {
            val frame = leavingFrame
            if (leaving && frame != null && frame.width == size.width.toInt() && frame.height == size.height.toInt()) {
                drawImage(frame)
            } else drawContent()
        }.background(listBackdrop(chrome.dark))) {
            val drawerWidth = minOf(320.dp, maxWidth * 0.84f)
            val drawerPx = with(density) { drawerWidth.toPx() }
            val roomForBoth = maxWidth >= settings.sidebarWidth.dp + 1.dp + settings.agentsWidth.dp + MIN_TERMINAL
            val pinned = wide && settings.sidebarPinned && (!rightColumn || roomForBoth)
            val available = maxWidth - MIN_TERMINAL - (if (pinned) 1.dp else 0.dp)
            val leftDrag = remember(model, maxWidth, pinned, rightColumn) { mutableStateOf<Dp?>(null) }
            val rightDrag = remember(model, maxWidth, pinned, rightColumn) { mutableStateOf<Dp?>(null) }
            val leftWidth = if (pinned) minOf(leftDrag.value ?: settings.sidebarWidth.dp, available - (if (rightColumn) 240.dp else 0.dp)) else 0.dp
            val agentsSize = if (rightColumn) minOf(rightDrag.value ?: settings.agentsWidth.dp, available - leftWidth) else 0.dp
            val resizingColumns = leftDrag.value != null || rightDrag.value != null
            val keyColumns = if (wide) KeyBarLayout.columns((maxWidth - leftWidth - agentsSize - (if (pinned) 1.dp else 0.dp)).value.toInt()) else 7
            val rightWidth = if (rightColumn) agentsSize else minOf(RIGHT_COLUMN, drawerWidth)
            val fromChat = model.chatWith != null
            // The chat covers the terminal's Find bar, pane map and overview.
            val canPullEdge = !showTree && !showRight && !pageOpen && !leaving &&
                (fromChat || (!showPanes && !overview.shown && !model.finding &&
                    model.selectionMenuAt == null && model.install == null && !connectionCovers(model)))
            val canPull = cover && canPullEdge
            val gestures = WindowInsets.systemGestures
            val layoutDirection = LocalLayoutDirection.current
            val systemLeft = gestures.getLeft(density, layoutDirection)
            val systemRight = gestures.getRight(density, layoutDirection)
            val width = constraints.maxWidth.toFloat().coerceAtLeast(1f)
            fun openCover() {
                model.onHideKeyboard?.invoke()
                showTree = true
            }
            /// A bar's sidebar button: a column on a wide screen, shown or
            /// hidden, or in the right one's place where there is no room for
            /// both; the drawer on a narrow one.
            fun toggleSidebar() {
                if (rightColumn && !roomForBoth) {
                    showRight = false
                    settings.sidebarPinned = true
                } else if (wide) {
                    settings.sidebarPinned = !settings.sidebarPinned
                } else openCover()
            }
            val focusManager = LocalFocusManager.current
            fun openRight() {
                if (!wide) {
                    if (model.chatWith != null) focusManager.clearFocus(force = true)
                    model.onHideKeyboard?.invoke()
                }
                showRight = true
            }
            val toggleRight = { if (showRight) showRight = false else openRight() }
            // Android owns the very edge. In a chat, Back already opens
            // this sidebar, so follow that gesture too. Keep the terminal's
            // system Back destination unchanged.
            val chatTravel = width / 2f
            val pixelsPerDp = density.density
            val textMenus = (LocalActivity.current as? MainActivity)?.textMenus
            PredictiveBackHandler(enabled = canPull && fromChat) { events ->
                // Text selected, its bar up: Back puts the bar away and pulls
                // no sidebar. A selection's handle near the edge is in reach
                // of Back's gesture.
                if (textMenus?.shown == true) {
                    events.collect {}
                    textMenus.dismiss()
                    return@PredictiveBackHandler
                }
                var start: Float? = null
                val origin = leftSlide.value
                try {
                    events.collect { event ->
                        val x = event.touchX
                        val first = start ?: x.also { start = it }
                        coverTarget = (origin + abs(x - first) / chatTravel).coerceIn(0f, 1f)
                    }
                    openCover()
                } finally {
                    coverTarget = null
                }
            }
            fun swipe(
                opening: Boolean,
                pass: PointerEventPass = PointerEventPass.Main,
                right: Boolean = false,
                chat: Boolean = fromChat,
            ) = Modifier.pointerInput(opening, pass, right, systemLeft, systemRight, width, chat, wide, rightCover, rightWidth) {
                val distancePerPage = when {
                    right && !rightCover -> with(density) { rightWidth.toPx() }
                    chat -> chatTravel
                    else -> width
                }
                val direction = if (right) -1f else 1f
                fun track(value: Float?) {
                    if (right) {
                        if (!wide) rightTarget = value
                    } else coverTarget = value
                }
                awaitEachGesture {
                    // A handle drag can hide the text menu in the child's
                    // Main pass. Give the selection the entire touch.
                    val openingChatPanel = chat && opening
                    val downPass = if (openingChatPanel) PointerEventPass.Initial else pass
                    val down = awaitFirstDown(requireUnconsumed = false, pass = downPass)
                    if (openingChatPanel && textMenus?.shown == true) return@awaitEachGesture
                    if (downPass != pass) awaitPointerEvent(pass)
                    // Leave both system Back edges alone. Measure the chat
                    // regions against the full transcript width.
                    val end = if (right) size.width.toFloat() else width
                    if (down.position.x < systemLeft || down.position.x >= end - systemRight) return@awaitEachGesture
                    if (opening) {
                        val x = down.position.x
                        if (right) {
                            val edge = if (chat && rightCover) end * 0.75f else end - systemRight - 24.dp.toPx()
                            if (x < edge || leftSlide.value > 0f) return@awaitEachGesture
                        } else {
                            val edge = if (chat) chatTravel else systemLeft + 24.dp.toPx()
                            if (x >= edge || rightSlide.value > 0f) return@awaitEachGesture
                        }
                    }
                    if (opening && !chat && model.holdsSelection()) return@awaitEachGesture
                    val slide = if (right) rightSlide else leftSlide
                    val origin = if (right && wide) (if (opening) 0f else 1f) else slide.value
                    val shown = if (right) showRight else showTree
                    val catching = !opening && (!shown || slide.isRunning || origin < 1f)
                    if (catching) track(origin)
                    val velocity = VelocityTracker()
                    velocity.addPosition(down.uptimeMillis, down.position)
                    var dragging = false
                    try {
                        while (true) {
                            val event = awaitPointerEvent(pass)
                            if (openingChatPanel && textMenus?.shown == true) break
                            val change = event.changes.singleOrNull { it.id == down.id } ?: break
                            if (event.changes.size != 1 || change.isConsumed) break
                            val moved = change.position - down.position
                            velocity.addPosition(change.uptimeMillis, change.position)
                            if (!change.pressed) {
                                // Android can coalesce a whole pull into down and up.
                                // A full-distance pull of the agent panel still counts
                                // after the flick window, but never after a long press.
                                val elapsed = change.uptimeMillis - down.uptimeMillis
                                val toward = direction * (if (opening) moved.x else -moved.x)
                                val releasedSwipe = chat && elapsed in 1L until viewConfiguration.longPressTimeoutMillis &&
                                    abs(moved.x) >= 1.75f * abs(moved.y) &&
                                    ((elapsed < 150 && toward >= 24.dp.toPx()) ||
                                        (right && commitCover(toward / pixelsPerDp, 0f)))
                                if (dragging || releasedSwipe) {
                                    val speed = direction * (if (dragging) velocity.calculateVelocity().x else moved.x * 1000f / elapsed)
                                    val dx = direction * moved.x / pixelsPerDp
                                    val dpSpeed = speed / pixelsPerDp
                                    val projected = dx + (dpSpeed * 0.1f).coerceIn(-80f, 80f)
                                    val open = when {
                                        origin <= 0f -> commitCover(dx, dpSpeed)
                                        origin >= 1f -> !commitCover(-dx, -dpSpeed)
                                        else -> origin + projected * pixelsPerDp / distancePerPage >= 0.5f
                                    }
                                    val carry = (speed / distancePerPage).coerceIn(-8f, 8f)
                                    val release = when {
                                        !(if (right) rightTracking else tracking) && shown == open -> 0f
                                        open -> maxOf(0f, carry)
                                        else -> minOf(0f, carry)
                                    }
                                    if (right) {
                                        rightSpeed = if (wide) 0f else release
                                        if (open) openRight() else showRight = false
                                    } else {
                                        releaseSpeed = release
                                        if (open) openCover() else showTree = false
                                    }
                                    change.consume()
                                }
                                break
                            }
                            if (!dragging) {
                                if (change.uptimeMillis - down.uptimeMillis >= viewConfiguration.longPressTimeoutMillis) break
                                if (moved.getDistance() < viewConfiguration.touchSlop) continue
                                if (abs(moved.x) < abs(moved.y) * 1.5f) break
                                val dx = direction * moved.x
                                if ((opening && dx <= 0f) || (!opening && !catching && dx >= 0f)) break
                                dragging = true
                            }
                            change.consume()
                            val distance = (origin * distancePerPage + direction * moved.x).coerceAtLeast(0f)
                            val extra = distance - distancePerPage
                            val limit = 24.dp.toPx()
                            track(if (chat && extra > 0f) {
                                1f + limit * extra / (limit + extra) / distancePerPage
                            } else minOf(distance / distancePerPage, 1f))
                        }
                    } finally {
                        if (catching || dragging) track(null)
                    }
                }
            }
            // Going, it keeps the touches that land on it: one meant for the
            // terminal coming back opens no row of the sidebar going.
            val keepsTouches = Modifier.pointerInput(Unit) {
                awaitEachGesture {
                    do {
                        val event = awaitPointerEvent(PointerEventPass.Initial)
                        event.changes.forEach { it.consume() }
                    } while (event.changes.any { it.pressed })
                }
            }
            // Record the blurred page only while the sidebar's glass needs it.
            val sidebarVisible by remember {
                derivedStateOf { showTree || leftSlide.value > 0f }
            }
            val rightVisible by remember(wide) { derivedStateOf { showRight || rightSlide.value > 0f } }
            val coveredPage = if (cover && sidebarVisible) rememberLayerBackdrop() else null
            val rightPage = if (rightCover && rightVisible) rememberLayerBackdrop() else null
            val frost = rightPage ?: coveredPage
            if (sidebarVisible) {
                Box(
                    if (cover) {
                        // The glass stays edge to edge. Only the list and
                        // its buttons move inside it, as in iOS's CoverIn.
                        Modifier
                            .zIndex(2.5f)
                            .fillMaxSize()
                            .then(swipe(opening = false, pass = PointerEventPass.Initial))
                            .graphicsLayer { alpha = leftSlide.value.coerceIn(0f, 1f) }
                    } else {
                        Modifier.width(drawerWidth).fillMaxHeight().align(Alignment.TopStart)
                    }
                ) {
                    SidebarPanel(
                        model = model,
                        store = store,
                        done = { showTree = false },
                        // Over the sidebar, which waits under them, as iOS's
                        // stack pushes a page over the drawer it came from.
                        onEditHost = { editingHost = model.host },
                        onSettings = { openSettings() },
                        onHosts = if (cover) ({ showHosts = true }) else null,
                        // Under no chat: the overview is the terminal's.
                        onOverview = { showTree = false; model.closeChat(); if (overview.shown) overview.close() else openOverview() },
                        onServerStatus = { openServerStatus(it) },
                        // The whole page goes, the sidebar with it: one move.
                        onLeave = ::leaveSidebar,
                        onHost = onHost,
                        overviewOn = overview.shown,
                        drawerOpen = showTree,
                        coveredPage = coveredPage,
                        coverProgress = coverProgress,
                    )
                    val shielding by remember { derivedStateOf { !showTree || tracking || leftSlide.value < 0.99f } }
                    if (cover && shielding) Box(Modifier.matchParentSize().then(keepsTouches))
                }
            }
            if (rightColumn || (!wide && rightVisible)) {
                // A row can switch to a terminal before the closing slide
                // finishes. Keep the same travel if the user grabs it again.
                val openedFromChat = remember(model) { fromChat }
                if (!wide && !rightCover) {
                    // A tablet in a narrow window keeps a strip of terminal
                    // visible beside the panel, as the left drawer does.
                    Box(
                        Modifier.fillMaxSize().zIndex(2.4f)
                            .graphicsLayer { alpha = rightSlide.value.coerceIn(0f, 1f) }
                            .background(Color.Black.copy(alpha = 0.22f))
                            .clickable(interactionSource = null, indication = null) { showRight = false }
                    )
                }
                val panel = when {
                    rightCover -> Modifier.fillMaxWidth()
                    else -> Modifier.width(rightWidth)
                }
                Box(
                    panel.fillMaxHeight().align(Alignment.TopEnd).zIndex(2.5f)
                        .then(swipe(opening = false, pass = PointerEventPass.Initial, right = true, chat = openedFromChat))
                        .graphicsLayer { alpha = if (wide) 1f else rightSlide.value.coerceIn(0f, 1f) }
                ) {
                    RightPanel(model, store, onHost, rightPage, if (wide) null else rightProgress, openedFromChat) {
                        showRight = false
                    }
                    val shielding by remember { derivedStateOf { !showRight || rightTracking || rightSlide.value < 0.99f } }
                    if (!wide && shielding) Box(Modifier.matchParentSize().then(keepsTouches))
                }
            }
            val moved = !cover && leftSlide.value > 0f
            // The terminal's page is clear of the system's bars and the
            // camera's cutout: at its start, the pinned sidebar is, and the
            // terminal starts right beside it.
            val clear = if (pinned) {
                WindowInsets.safeDrawing.only(WindowInsetsSides.Top + WindowInsetsSides.End + WindowInsetsSides.Bottom)
            } else {
                WindowInsets.safeDrawing
            }
            // The screen, the whole height of the display: it slides off a
            // sidebar with its corners rounded and a shadow under it.
            Box(
                Modifier
                    .fillMaxSize()
                    .padding(end = agentsSize)
                    .then(if (frost != null) Modifier.layerBackdrop(frost) else Modifier)
                    .graphicsLayer {
                        // The sidebar over it does not move it.
                        val left = if (cover) 0f else leftSlide.value
                        translationX = left * drawerPx
                        if (left > 0f) {
                            shape = RoundedCornerShape(28.dp)
                            clip = true
                            shadowElevation = 24.dp.toPx()
                        }
                        if (frost != null) {
                            val p = (if (rightPage != null) rightSlide.value else leftSlide.value).coerceIn(0f, 1f)
                            val blur = 16.dp.toPx() * p * (2f - p)
                            renderEffect = if (blur > 0.1f) BlurEffect(blur, blur, TileMode.Clamp) else null
                        }
                    }
            ) {
                // On a wide screen the sidebar stays beside the terminal, a
                // column the bar's button shows and hides; on a narrow one
                // it is the drawer the screen slides off.
                Row(Modifier.fillMaxSize()) {
                    if (pinned) {
                        Box(Modifier.width(leftWidth).fillMaxHeight()) {
                            SidebarPanel(
                                model = model,
                                store = store,
                                done = {},
                                onEditHost = { editingHost = model.host },
                                onSettings = { openSettings() },
                                onOverview = { model.closeChat(); if (overview.shown) overview.close() else openOverview() },
                                onServerStatus = { openServerStatus(it) },
                                onLeave = { onBack() },
                                onHost = onHost,
                                overviewOn = overview.shown,
                                drawerOpen = model.chatWith != null,
                            )
                        }
                        Box(Modifier.width(1.dp).fillMaxHeight().background(ink.copy(alpha = 0.08f)))
                    }
                    Box(
                        Modifier
                            .weight(1f)
                            .fillMaxHeight()
                            .then(if (fromChat) Modifier.clearAndSetSemantics { } else Modifier)
                            .graphicsLayer { alpha = overview.page() }
                            .background(model.background)
                            .windowInsetsPadding(clear)
                    ) {
                        Box(
                            Modifier
                                .matchParentSize()
                                .layerBackdrop(pageGlass)
                                .background(model.background)
                        )
                        Column(Modifier.fillMaxSize().zIndex(1f).imePadding()) {
                            TopBar(
                                model = model,
                                glass = pageGlass,
                                wide = wide,
                                onTree = ::toggleSidebar,
                                onRight = toggleRight,
                            )

                            // What the keyboard's slide lets overhang is cut off.
                            Box(
                                Modifier
                                    .fillMaxWidth()
                                    .weight(1f)
                                    .onGloballyPositioned { overview.terminalPlaced(it) }
                                    .clipToBounds()
                                    .drawWithContent { overview.terminal(this) }
                                    .background(model.background)
                            ) {
                                AndroidView(
                                    factory = { TerminalHostView(it, model).also { v -> hostView = v } },
                                    update = { view ->
                                        view.resizingColumns = resizingColumns
                                        // A hardware keyboard must not find the terminal through a chat.
                                        if (view.input.isFocusable == fromChat) {
                                            view.input.isFocusableInTouchMode = !fromChat
                                            view.input.isFocusable = !fromChat
                                            if (!fromChat) view.input.requestFocus()
                                        }
                                    },
                                    modifier = Modifier
                                        .holdThroughKeyboard(keyboardHold, keyboardNow, keyboardFrom, keyboardTo) { model.panelOpen }
                                        .fillMaxSize()
                                        // Only the terminal needs first refusal, before
                                        // its native view. Leave the key and tab strips alone.
                                        .then(if (canPull && model.chatWith == null) swipe(true, PointerEventPass.Initial) else Modifier)
                                        .then(if (canPullEdge && !fromChat && !sidebarVisible) swipe(true, PointerEventPass.Initial, right = true) else Modifier)
                                        .layerBackdrop(glass),
                                )
                                CompositionLocalProvider(LocalGlass provides glass) {
                                    TerminalOverlays(model, showLog.value, wide)
                                    // Over the terminal's top: in the layout it
                                    // would resize the terminal as it comes and goes.
                                    StatusCapsule(model, Modifier.align(Alignment.TopCenter).padding(top = 8.dp, start = 16.dp, end = 16.dp))
                                }
                            }

                            // Under the terminal whether the keyboard is up or not,
                            // so the terminal is sized once as it comes and goes:
                            // the tab's panes, then the keys.
                            // Out of sight while the connection page covers the
                            // terminal, but still in the layout: the terminal keeps
                            // its size, and the pane is not resized twice a dial.
                            val covered = connectionCovers(model)
                            // The first moments of a dial back from the
                            // background: dimmed, and not taking a touch,
                            // the connection not being live yet.
                            val held = model.cardHeld &&
                                ConnectionPhase.of(model.connection).let { it != null && it !is ConnectionPhase.Failed }
                            val keysAlpha by androidx.compose.animation.core.animateFloatAsState(
                                if (covered) 0f else if (held) 0.4f else 1f, tween(200), label = "keys",
                            )
                            Box {
                                Column(
                                    // With the keyboard up it sits on the keyboard; down,
                                    // clear of the screen's edge, as on iOS.
                                    Modifier
                                        .fillMaxWidth()
                                        .graphicsLayer { alpha = keysAlpha }
                                        .keysPadding(keyboardNow),
                                    verticalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    UploadStrip(model, pageGlass)
                                    // A wide screen shows the split's panes side by
                                    // side, each stack in its bar: the switcher only
                                    // where no bars are drawn (turned off, or one
                                    // frame alone, perhaps with panes stacked in it).
                                    if (!wide || !(settings.paneBars && model.navs.size > 1)) {
                                        PaneSwitcher(model, pageGlass) { model.onHideKeyboard?.invoke(); showPanes = true }
                                    }
                                    KeyBar(
                                        model = model,
                                        keyboardUp = keyboardUp,
                                        glass = pageGlass,
                                        onOpenSettings = { openSettings() },
                                        columns = keyColumns,
                                        onEditKeys = if (wide) ({
                                            model.onHideKeyboard?.invoke()
                                            openSettings(keys = true)
                                        }) else null,
                                        hardKeyboard = hardKeyboard,
                                    )
                                }
                                if (covered || held) {
                                    Box(
                                        Modifier.matchParentSize().pointerInput(Unit) {
                                            awaitPointerEventScope {
                                                while (true) awaitPointerEvent().changes.forEach { it.consume() }
                                            }
                                        },
                                    )
                                }
                            }
                        }

                        // Over the whole page too, under the pane map.
                        Box(Modifier.fillMaxSize().zIndex(2.6f)) {
                            ConnectionPage(model, overview.shown, onEditHost = { editingHost = model.host }, onBack = { model.disconnect(); onBack() })
                        }
                        if (showPanes) {
                            // Over the whole page, the bars at its foot included.
                            Box(Modifier.fillMaxSize().zIndex(2.7f)) {
                                PaneMap(model, glass) { showPanes = false }
                            }
                        }
                    }
                }
                // The overview over the terminal's page, beside the sidebar's
                // column on a wide screen as the chat is.
                Box(
                    Modifier
                        .fillMaxSize()
                        .padding(start = if (pinned) leftWidth + 1.dp else 0.dp)
                        .onGloballyPositioned { overview.stagePlaced(it) }
                ) {
                    OverviewLayer(
                        overview, model, clear,
                        asksNames = !pinned && !sidebarVisible,
                        inSight = { !pageOpen && !sidebarOver() },
                        onSidebar = ::toggleSidebar,
                    )
                }
                if (model.chatWith != null) {
                    // The chat with an agent, over the whole screen and its
                    // pane's terminal: the sidebar comes out over it as over
                    // the terminal, and the terminal is a tap away.
                    // Beside the sidebar's column on a wide screen, as the
                    // terminal is; the button shows and hides it, as the
                    // terminal's does.
                    Box(Modifier.fillMaxSize().padding(start = if (pinned) leftWidth + 1.dp else 0.dp)) {
                        ChatPage(
                            model,
                            sidebarSwipe = (if (canPull) swipe(opening = true) else Modifier)
                                .then(if (canPullEdge) swipe(opening = true, right = true) else Modifier),
                            onSidebar = {
                                if (wide) model.onHideKeyboard?.invoke()
                                toggleSidebar()
                            },
                            onTerminal = { model.closeChat() },
                            onAgents = if (wide) toggleRight else null,
                            agentsOpen = rightColumn,
                        )
                    }
                }
                if (moved) {
                    // What shows of the screen takes it back; fainter on a
                    // light page, where the dark one's shade reads as a veil.
                    // It darkens as far as the screen has slid off a sidebar,
                    // the slide's spring and a finger's drag alike.
                    Box(
                        Modifier
                            .matchParentSize()
                            .graphicsLayer { alpha = leftSlide.value.coerceIn(0f, 1f) }
                            .background(Color.Black.copy(alpha = if (chrome.dark) 0.35f else 0.08f))
                            .clickable(interactionSource = null, indication = null) {
                                showTree = false
                            }
                    )
                }
                if (frost != null) {
                    // Dimmed a little as the sidebar comes over it: little
                    // enough that it still shows through the sidebar.
                    Box(
                        Modifier
                            .matchParentSize()
                            .graphicsLayer { alpha = (if (rightPage != null) rightSlide.value else leftSlide.value).coerceIn(0f, 1f) }
                            .background(Color.Black.copy(alpha = if (chrome.dark) 0.15f else 0.05f))
                    )
                }
            }
            if (pinned) ColumnGrip(settings.sidebarWidth.dp, leftDrag, available - agentsSize, trailing = false) { settings.sidebarWidth = it }
            if (rightColumn) ColumnGrip(settings.agentsWidth.dp, rightDrag, available - leftWidth, trailing = true) { settings.agentsWidth = it }
            // Over the whole display, not the screen that slides off the
            // sidebar: the settings pushed in from the right, the host's
            // editor up from the bottom as a sheet.
            AnimatedVisibility(
                showSettings,
                enter = slideInHorizontally(tween(380, easing = FastOutSlowInEasing)) { it },
                exit = slideOutHorizontally(tween(340, easing = FastOutSlowInEasing)) { it },
                modifier = Modifier.zIndex(3f),
            ) {
                MaterialTheme(colorScheme = appScheme) {
                    Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
                        if (editingKeys) KeyBarEditor(model, keyColumns) { showSettings = false }
                        else SettingsScreen(model = model, showLog = showLog, keyColumns = keyColumns, onDone = { showSettings = false })
                    }
                }
            }
            AnimatedVisibility(
                showHosts,
                enter = slideInHorizontally(tween(380, easing = FastOutSlowInEasing)) { it },
                exit = slideOutHorizontally(tween(340, easing = FastOutSlowInEasing)) { it },
                modifier = Modifier.zIndex(3f),
            ) {
                var hostPage by remember { mutableStateOf<String?>(null) }
                MaterialTheme(colorScheme = appScheme) {
                    HostsScreen(
                        store = store,
                        showProbe = false,
                        onBack = { showHosts = false },
                        hostPage = hostPage,
                        onHostPage = { hostPage = it },
                        onDeleted = { if (it.id == host.id) onBack() },
                        onOpen = { to ->
                            if (to.id == host.id) {
                                showHosts = false
                                showTree = false
                                model.closeChat()
                                connectOnOpen()
                            } else {
                                onHost(to, false)
                            }
                        },
                    )
                }
            }
            // The computer shown while its page slides away.
            var lastServer by remember { mutableStateOf<Host?>(null) }
            serverHost?.let { lastServer = it }
            AnimatedVisibility(
                serverHost != null,
                enter = slideInHorizontally(tween(380, easing = FastOutSlowInEasing)) { it },
                exit = slideOutHorizontally(tween(340, easing = FastOutSlowInEasing)) { it },
                modifier = Modifier.zIndex(3f),
            ) {
                val h = lastServer ?: return@AnimatedVisibility
                MaterialTheme(colorScheme = appScheme) {
                    ServerStatusScreen(h) { serverHost = null }
                }
            }
            // The host shown while the editor slides away.
            var lastEdited by remember { mutableStateOf<Host?>(null) }
            editingHost?.let { lastEdited = it }
            AnimatedVisibility(
                editingHost != null,
                enter = slideInVertically(tween(360)) { it },
                exit = slideOutVertically(tween(320)) { it },
                modifier = Modifier.zIndex(3f),
            ) {
                val h = lastEdited ?: return@AnimatedVisibility
                MaterialTheme(colorScheme = appScheme) {
                    Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
                        HostEditScreen(
                            store = store,
                            host = h,
                            onSave = { edited, secret, passphrase ->
                                // As stored: a new address drops the old pin.
                                val before = store.hosts.firstOrNull { it.id == edited.id }
                                val saved = store.saveEdit(edited, secret, passphrase)
                                val credentialsChanged = secret.isNotEmpty() || passphrase != null
                                model.applyHostEdit(saved, credentialsChanged, connectOnSave = true)
                                jumpHostKept(store, before, saved, credentialsChanged)
                                editingHost = null
                            },
                            onCancel = { editingHost = null },
                        )
                    }
                }
            }
        }
    }
}

/// The terminal's heights a keyboard slide goes by: the one it had at
/// rest last, and the one it had with the keyboard down, at that width.
private class KeyboardHold {
    var last = 0
    var down = 0
    var downWidth = 0
}

/// The terminal's size while the keyboard slides. The keyboard moves a
/// frame at a time; a terminal sized every frame is resized every frame,
/// the program told each time and the picture stretched until the next
/// comes, and it twitches. Sized once a slide instead, as on iOS: coming
/// up, it keeps the size it had, the keyboard covering its foot as it
/// rises, and takes the new one once the keyboard is up; going down, it
/// takes the size it will have at once, drawn ahead and uncovered as the
/// keyboard goes. Not when the key panel takes the keyboard's place: then
/// the size it ends at is the panel's, and it waits for the end. Laid out
/// at the top of the place it is given, which clips what overhangs.
private fun Modifier.holdThroughKeyboard(
    hold: KeyboardHold,
    now: WindowInsets,
    from: WindowInsets,
    to: WindowInsets,
    panelOpen: () -> Boolean,
): Modifier = layout { measurable, constraints ->
    if (!constraints.hasBoundedHeight || !constraints.hasBoundedWidth) {
        val free = measurable.measure(constraints)
        return@layout layout(free.width, free.height) { free.place(0, 0) }
    }
    val slot = constraints.maxHeight
    val at = now.getBottom(this)
    val start = from.getBottom(this)
    val end = to.getBottom(this)
    val sliding = start != end || at != end
    // Which way, by the slide's ends while it has them: its last frame
    // may be at its end already.
    val goingDown = if (start != end) end < start else end < at
    if (!sliding) {
        hold.last = slot
        if (end == 0) {
            hold.down = slot
            hold.downWidth = constraints.maxWidth
        }
    }
    val height = when {
        !sliding || hold.last == 0 -> slot
        goingDown && !panelOpen() && hold.down > 0 && hold.downWidth == constraints.maxWidth -> hold.down
        else -> hold.last
    }
    val terminal = measurable.measure(Constraints.fixed(constraints.maxWidth, height))
    layout(constraints.maxWidth, slot) { terminal.place(0, 0) }
}

/// The keys' room over and under them: under them 6 dp on the keyboard,
/// 20 dp clear of the screen's edge without it. Read as they are laid
/// out, as the keyboard's inset is, so both change in one frame: the
/// keyboard's slide ends in the middle of one, and the terminal over the
/// keys would be sized again a frame after it settled.
private fun Modifier.keysPadding(keyboard: WindowInsets): Modifier = layout { measurable, constraints ->
    val top = 6.dp.roundToPx()
    val bottom = (if (keyboard.getBottom(this) > 0) 6.dp else 20.dp).roundToPx()
    val keys = measurable.measure(constraints.offset(vertical = -(top + bottom)))
    val height = (keys.height + top + bottom).coerceIn(constraints.minHeight, constraints.maxHeight)
    layout(keys.width, height) { keys.place(0, top) }
}

/// The live width moves the column and grip together. Only release saves it.
@Composable
private fun BoxScope.ColumnGrip(saved: Dp, preview: MutableState<Dp?>, limit: Dp, trailing: Boolean, save: (Int) -> Unit) {
    val sign = if (trailing) -1f else 1f
    // offset is layout-relative, but pointer deltas are physical.
    val dragSign = if (LocalLayoutDirection.current == LayoutDirection.Rtl) -sign else sign
    val anchor = if (trailing) Alignment.CenterEnd else Alignment.CenterStart
    val low = if (trailing) 240.dp else 220.dp
    val high = minOf(480.dp, limit).coerceAtLeast(low)
    val label = tr(if (trailing) "panel.agents" else "sidebar")
    val start = saved.coerceIn(low, high)
    var drag by preview
    val width = drag ?: start
    val ink = MaterialTheme.colorScheme.onSurface
    Box(
        Modifier.align(anchor).zIndex(2.8f).offset(x = (width - 13.dp) * sign).width(26.dp).height(96.dp)
            .semantics {
                contentDescription = label
                stateDescription = width.value.toInt().toString()
                progressBarRangeInfo = ProgressBarRangeInfo(width.value, low.value..high.value)
                setProgress { requested ->
                    val next = requested.coerceIn(low.value, high.value).toInt()
                    if (next != width.value.toInt()) save(next)
                    next != width.value.toInt()
                }
            }
            .pointerInput(preview, start, high, dragSign) {
                try {
                    detectHorizontalDragGestures(
                        onDragStart = { drag = start },
                        onDragEnd = { drag?.let { save(it.value.toInt()) }; drag = null },
                        onDragCancel = { drag = null },
                    ) { change, dx ->
                        change.consume()
                        drag = ((drag ?: start) + dx.toDp() * dragSign).coerceIn(low, high)
                    }
                } finally {
                    drag = null
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Box(Modifier.width(4.dp).height(if (drag == null) 36.dp else 88.dp)
            .background(if (drag == null) ink.copy(alpha = 0.52f) else LeadBlue, CircleShape))
    }
}

/// The sidebar's width as a column beside the terminal, as iOS's.
private val MIN_TERMINAL = 360.dp
private val RIGHT_COLUMN = 300.dp

/// Narrower than this at its narrowest, the device is a phone: its sidebar
/// may cover the screen (`AppSettings.sidebarCover`). A tablet keeps the
/// drawer.
internal const val PHONE_WIDTH_DP = 600

/// Match the 0.27 s release on iOS, with a small rebound.
private val COVER_SPRING = spring<Float>(dampingRatio = 0.82f, stiffness = 540f, visibilityThreshold = 0.002f)

/// A critically damped 0.10 s spring. Sample the latest drag once a frame
/// and stop requesting frames when the finger rests.
private suspend fun Animatable<Float, AnimationVector1D>.trackCover(target: () -> Float?) {
    var last = 0L
    var speed = 0f
    while (true) {
        val goal = target() ?: return
        if (abs(value - goal) < 0.002f && abs(speed) < 0.05f) {
            snapTo(goal)
            snapshotFlow { target() }.first { it != goal }
            last = 0L
            speed = 0f
            continue
        }
        val now = withFrameNanos { it }
        val dt = if (last == 0L) 1f / 60f else ((now - last) / 1e9f).coerceIn(0f, 0.05f)
        last = now
        val aim = target() ?: return
        val offset = value - aim
        val slope = speed + 63f * offset
        val decay = exp(-63f * dt)
        speed = (speed - 63f * slope * dt) * decay
        snapTo(aim + (offset + slope * dt) * decay)
    }
}

/// Like CoverMotion.commits on iOS, in dp and dp/s.
private fun commitCover(distance: Float, velocity: Float): Boolean =
    distance + (velocity * 0.1f).coerceIn(-80f, 60f) >= 80f

// MARK: the bar

/// One row, as iOS has it: the sidebar's button, the thread's tabs as
/// glass capsules -- the card of what each runs, then its name -- with a
/// new tab's button after them, and the right sidebar's button; on a wide
/// screen, where a split's panes stand side by side, the splits' button
/// before it. The threads are the sidebar's.
@Composable
private fun TopBar(
    model: TerminalModel,
    glass: com.kyant.backdrop.Backdrop,
    wide: Boolean,
    onTree: () -> Unit,
    onRight: () -> Unit,
) {
    // The tabs have the whole row, scrolling under the round buttons at its
    // ends, as iOS's do: the shadows of their glass are whole, not cut off
    // square where a strip between the buttons would end.
    Box(Modifier.fillMaxWidth().height(TERMINAL_BAR)) {
        val inset = BAR_EDGE + BAR_CIRCLE + 8.dp
        // Zoom removes the pane bars. Keep the way back in the tab strip.
        val panes = model.panes
        val showZoom = wide && panes != null && (panes.zoomed != null || (panes.panes.size > 1 && model.navs.size < 2))
        TabStrip(
            model, glass, inset = inset,
            endInset = inset + (BAR_CIRCLE + 8.dp) * (if (showZoom) 2 else if (wide) 1 else 0),
            modifier = Modifier.fillMaxSize(),
        )
        Row(
            Modifier.fillMaxSize().padding(horizontal = BAR_EDGE),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            BarCircle("panel-left", glass, onClick = onTree)
            Spacer(Modifier.weight(1f))
            if (showZoom) {
                val label = tr("zoom")
                Box(Modifier.semantics(mergeDescendants = true) { contentDescription = label }) {
                    BarCircle(if (panes.zoomed == null) "maximize-2" else "minimize-2", glass) {
                        model.chromeClick("zoom", pane = panes.zoomed)
                    }
                }
                Spacer(Modifier.width(8.dp))
            }
            if (wide) {
                SplitCircle(model, glass)
                Spacer(Modifier.width(8.dp))
            }
            BarCircle("panel-right", glass, onClick = onRight)
        }
    }
}

/// The bar's height, its round buttons, and their room from the screen's
/// edge.
internal val TERMINAL_BAR = 54.dp
private val BAR_CIRCLE = 42.dp
internal val BAR_EDGE = 10.dp
/// How far tabs fade before a round button they scroll under.
private val TAB_FADE = 24.dp

/// A round glass button of the bar's; `label` is what a screen reader calls
/// it.
@Composable
internal fun BarCircle(icon: String, glass: com.kyant.backdrop.Backdrop, label: String? = null, onClick: () -> Unit) {
    Box(
        Modifier
            .size(BAR_CIRCLE)
            .glass(glass, LocalChrome.current.dark, CircleShape)
            .then(if (label != null) Modifier.semantics { contentDescription = label } else Modifier)
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon(icon, size = 20.dp, tint = ink)
    }
}

/// The splits in a round button of their own; a tap opens them.
@Composable
private fun SplitCircle(model: TerminalModel, glass: com.kyant.backdrop.Backdrop) {
    var menu by remember { mutableStateOf(false) }
    Box {
        Box(
            Modifier
                .size(BAR_CIRCLE)
                .glass(glass, LocalChrome.current.dark, CircleShape)
                .clickable(onClickLabel = tr("split")) { menu = true },
            contentAlignment = Alignment.Center,
        ) {
            DesktopIcon("square-split-horizontal", size = 20.dp, tint = ink)
        }
        AppMenu(expanded = menu, onDismissRequest = { menu = false }) {
            AppMenuItem(text = { Text(tr("split.right")) }, leadingIcon = { MenuIcon("square-split-horizontal") }, onClick = { model.chromeClick("split-right"); menu = false })
            AppMenuItem(text = { Text(tr("split.below")) }, leadingIcon = { MenuIcon("square-split-vertical") }, onClick = { model.chromeClick("split-below"); menu = false })
        }
    }
}

/// The thread's tabs, scrolling sideways across the whole bar, `inset` from
/// its start and `endInset` from its end at rest -- clear of its round
/// buttons, which they scroll under. Past a button they fade into the bar
/// before they reach it.
@Composable
private fun TabStrip(model: TerminalModel, glass: com.kyant.backdrop.Backdrop, inset: Dp, endInset: Dp, modifier: Modifier) {
    val scroll = rememberScrollState()
    val tabs = model.tabs?.tabs.orEmpty()
    val current = tabs.indexOfFirst { it.current }
    val gap = 8.dp
    ScrollToCurrent(scroll, tabs.getOrNull(current)?.tab, current, model.settings.windowTabWidth.dp, gap)
    val ground = model.background
    // The fades are as high as the bar; the tabs keep to its middle, on
    // the line of the round buttons either side.
    Box(modifier, contentAlignment = Alignment.CenterStart) {
        Row(
            Modifier.horizontalScroll(scroll).padding(start = inset, end = endInset),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(gap),
        ) {
            for (tab in tabs) TabPill(model, tab, glass)
            NewTabCircle(model, glass)
        }
        // At an end with tabs scrolled past it: the bar's ground under its
        // round button, then a fade into the tabs -- as strong as they have
        // gone past, up to the fade's width, so it comes in with the scroll.
        val solid = inset / (inset + TAB_FADE)
        val endSolid = endInset / (endInset + TAB_FADE)
        Box(
            Modifier.align(Alignment.CenterStart).width(inset + TAB_FADE).fillMaxHeight()
                .graphicsLayer { alpha = (scroll.value / TAB_FADE.toPx()).coerceIn(0f, 1f) }
                .background(Brush.horizontalGradient(0f to ground, solid to ground, 1f to ground.copy(alpha = 0f)))
        )
        Box(
            Modifier.align(Alignment.CenterEnd).width(endInset + TAB_FADE).fillMaxHeight()
                .graphicsLayer { alpha = ((scroll.maxValue - scroll.value) / TAB_FADE.toPx()).coerceIn(0f, 1f) }
                .background(Brush.horizontalGradient(0f to ground.copy(alpha = 0f), 1f - endSolid to ground, 1f to ground))
        )
    }
}

/// Like the desktop, use the whole slot and fade only titles that overflow.
@Composable
private fun TabTitle(title: String, current: Boolean, color: Color, modifier: Modifier) {
    var overflow by remember { mutableStateOf(false) }
    val fade = if (!overflow) Modifier else Modifier
        .graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }
        .drawWithCache {
            val rtl = layoutDirection == LayoutDirection.Rtl
            val width = 14.dp.toPx()
            val mask = Brush.horizontalGradient(
                listOf(Color.Black, Color.Transparent),
                startX = if (rtl) width else size.width - width,
                endX = if (rtl) 0f else size.width,
            )
            onDrawWithContent {
                drawContent()
                drawRect(mask, blendMode = BlendMode.DstIn)
            }
        }
    Text(
        title, color = color, fontSize = 14.sp,
        fontWeight = if (current) FontWeight.SemiBold else FontWeight.Normal,
        maxLines = 1, softWrap = false, overflow = TextOverflow.Clip,
        onTextLayout = { overflow = it.didOverflowWidth },
        modifier = modifier.then(fade),
    )
}

/// A tab as the desktop's capsule: the card of what it runs at the left,
/// round within the capsule's round end, then its name; the one on show
/// lit, with the × the desktop's tabs carry.
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun TabPill(model: TerminalModel, tab: TabEntry, glass: com.kyant.backdrop.Backdrop) {
    val chrome = LocalChrome.current
    var menu by remember(tab.tab) { mutableStateOf(false) }
    // A window tab wears the terminal's card, as on the desktop; what each
    // pane runs is on its capsule.
    val compact = model.settings.windowTabWidth <= 120
    Box {
        Row(
            Modifier
                .height(42.dp)
                .width(model.settings.windowTabWidth.dp)
                .glass(glass, chrome.dark, CircleShape, tint = if (tab.current) chrome.ink.copy(alpha = 0.18f) else null)
                .combinedClickable(onClick = { model.chromeClick("pane", pane = tab.target) }, onLongClick = { menu = true })
                .padding(start = 6.dp, end = if (!tab.current) 14.dp else if (compact) 2.dp else 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            PaneCard(model, model.tabs?.icon, 30.dp, busy = false, dark = chrome.dark)
            TabTitle(
                tab.label.ifEmpty { tr("tab.num", tab.tab) },
                current = tab.current,
                color = if (tab.current) chrome.ink else chrome.ink.copy(alpha = 0.62f),
                modifier = Modifier.weight(1f).padding(start = if (compact) 2.dp else 8.dp),
            )
            if (tab.current) CloseX { model.chromeClick("close-tab", tab = tab.tab) }
        }
        AppContextMenu(model, "tab", tab.tab.toString(), expanded = menu, onDismiss = { menu = false })
    }
}

/// "+" opens a tab; held, it offers the splits too.
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun NewTabCircle(model: TerminalModel, glass: com.kyant.backdrop.Backdrop) {
    var menu by remember { mutableStateOf(false) }
    Box {
        Box(
            Modifier
                .size(42.dp)
                .glass(glass, LocalChrome.current.dark, CircleShape)
                .combinedClickable(onClick = { model.chromeClick("new-tab") }, onLongClick = { menu = true }),
            contentAlignment = Alignment.Center,
        ) {
            DesktopIcon("plus", size = 20.dp, tint = ink)
        }
        AppMenu(expanded = menu, onDismissRequest = { menu = false }) {
            AppMenuItem(text = { Text(tr("newtab")) }, leadingIcon = { MenuIcon("square-terminal") }, onClick = { model.chromeClick("new-tab"); menu = false })
            AppMenuItem(text = { Text(tr("split.right")) }, leadingIcon = { MenuIcon("square-split-horizontal") }, onClick = { model.chromeClick("split-right"); menu = false })
            AppMenuItem(text = { Text(tr("split.below")) }, leadingIcon = { MenuIcon("square-split-vertical") }, onClick = { model.chromeClick("split-below"); menu = false })
        }
    }
}

/// The × at the end of the current pill: what the desktop's tabs carry.
@Composable
private fun CloseX(onClick: () -> Unit) {
    Box(Modifier.size(30.dp).clip(CircleShape).clickable(onClick = onClick), contentAlignment = Alignment.Center) {
        DesktopIcon("x", size = 13.dp, tint = ink.copy(alpha = 0.7f))
    }
}

/// What the ⋯ menu used to hold about the host: reconnect or disconnect,
/// and the host's editor.
@Composable
fun ConnectionMenu(model: TerminalModel, expanded: Boolean, onDismiss: () -> Unit, onEditHost: () -> Unit) {
    AppMenu(expanded = expanded, onDismissRequest = onDismiss) {
        val connected = model.isConnected
        Text(
            model.host.display,
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(horizontal = 18.dp, vertical = 6.dp),
        )
        AppMenuItem(
            text = { Text(if (connected) tr("disconnect") else tr("reconnect")) },
            leadingIcon = { MenuIcon(if (connected) "power" else "rotate-ccw") },
            onClick = { if (connected) model.disconnect() else model.connect(); onDismiss() },
        )
        if (model.host.id != Host.PROBE_ID) {
            AppMenuItem(text = { Text(tr("edithost")) }, leadingIcon = { MenuIcon("pencil") }, onClick = { onDismiss(); onEditHost() })
        }
    }
}

/// Row and horizontalScroll both start at the right in RTL. Count the
/// fixed-width slots from that same edge, rounding each width as Row does.
@Composable
private fun ScrollToCurrent(scroll: androidx.compose.foundation.ScrollState, key: Int?, index: Int, width: Dp, gap: Dp) {
    val viewport = scroll.viewportSize
    val density = LocalDensity.current
    val pill = with(density) { width.roundToPx() }
    val stride = pill + with(density) { gap.roundToPx() }
    LaunchedEffect(key, index, pill, stride, viewport) {
        if (index < 0 || viewport <= 0) return@LaunchedEffect
        // Leave a third of the strip before the tab if its close button still fits.
        val before = minOf(viewport / 3, viewport - pill)
        scroll.animateScrollTo((index * stride - before).coerceIn(0, scroll.maxValue))
    }
}

fun statusColor(model: TerminalModel): Color = SessionState.of(model).dot ?: Color(0xFFFF453A)

// MARK: over the terminal

/// One of the copy and paste chip's two: its icon and its word, greyed and
/// not to be pressed while it has nothing to act on.
@Composable
private fun ClipChoice(icon: String, label: String, enabled: Boolean = true, onClick: () -> Unit) {
    val tint = if (enabled) ink else ink.copy(alpha = 0.35f)
    Row(
        Modifier
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 7.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        DesktopIcon(icon, size = 15.dp, tint = tint)
        Text(label, color = tint, fontSize = 13.sp, modifier = Modifier.padding(start = 6.dp))
    }
}

/// The search bar: what to look for in the scrollback of the pane in
/// front, how many matches there are and which is in hand, and the way to
/// the one above it and the one below, as the desktop's bar has them. Its
/// keyboard's Search goes up, as the desktop's Enter does.
@Composable
private fun BoxScope.FindBar(model: TerminalModel) {
    val focus = remember { androidx.compose.ui.focus.FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    // Back ends it from the screen's own handler, after what covers it.
    Row(
        Modifier
            .align(Alignment.BottomCenter)
            .padding(horizontal = 12.dp, vertical = 10.dp)
            .widthIn(max = 520.dp)
            .fillMaxWidth()
            .height(44.dp)
            .glass(LocalGlass.current, LocalChrome.current.dark, CircleShape)
            .padding(start = 14.dp, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        DesktopIcon("search", size = 17.dp, tint = ink.copy(alpha = 0.6f))
        Spacer(Modifier.width(8.dp))
        Box(Modifier.weight(1f)) {
            if (model.findText.isEmpty()) {
                Text(tr("term.find"), color = ink.copy(alpha = 0.45f), fontSize = 16.sp, maxLines = 1)
            }
            androidx.compose.foundation.text.BasicTextField(
                value = model.findText,
                onValueChange = { model.find(it.replace("\n", " ")) },
                singleLine = true,
                textStyle = androidx.compose.ui.text.TextStyle(color = ink, fontSize = 16.sp),
                cursorBrush = androidx.compose.ui.graphics.SolidColor(ink),
                keyboardOptions = androidx.compose.foundation.text.KeyboardOptions(
                    capitalization = androidx.compose.ui.text.input.KeyboardCapitalization.None,
                    autoCorrectEnabled = false,
                    imeAction = androidx.compose.ui.text.input.ImeAction.Search,
                ),
                keyboardActions = androidx.compose.foundation.text.KeyboardActions(onSearch = { model.findSubmit() }),
                modifier = Modifier.fillMaxWidth().focusRequester(focus),
            )
        }
        val said = when {
            model.findText.isEmpty() -> ""
            model.findCount == 0 && model.findSearching -> "…"
            model.findCount == 0 -> tr("term.find.none")
            else -> "${model.findCurrent}/${model.findCount}" + if (model.findSearching) "+" else ""
        }
        Text(said, color = ink.copy(alpha = 0.6f), fontSize = 13.sp, maxLines = 1, modifier = Modifier.padding(horizontal = 6.dp))
        FindButton("arrow-up", tr("term.find.older"), enabled = model.findCount > 0) { model.findStep(older = true) }
        FindButton("arrow-down", tr("term.find.newer"), enabled = model.findCount > 0) { model.findStep(older = false) }
        FindButton("x", tr("close")) { model.endFind() }
    }
}

@Composable
private fun FindButton(icon: String, label: String, enabled: Boolean = true, onClick: () -> Unit) {
    Box(
        Modifier
            .size(36.dp)
            .clip(CircleShape)
            .clickable(enabled = enabled, onClickLabel = label, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon(icon, size = 17.dp, tint = if (enabled) ink else ink.copy(alpha = 0.3f))
    }
}

/// The bars over split panes, the scrollbar, the stats, the composition,
/// the take-over card, the log, the selection's copy chip, and the card
/// while there is no terminal to show.
@Composable
private fun BoxScope.TerminalOverlays(model: TerminalModel, showLog: Boolean, wide: Boolean) {
    val settings = model.settings
    if (wide) PaneChrome(model)
    if (settings.scrollbar && model.scrollMax > 0 && model.scrollShown) {
        Scrollbar(model)
    }
    if (settings.devMode) {
        Text(
            model.stats,
            fontSize = 8.sp,
            fontFamily = FontFamily.Monospace,
            color = Color.White.copy(alpha = 0.7f),
            modifier = Modifier.align(Alignment.BottomStart).background(Color.Black.copy(alpha = 0.5f)).padding(4.dp),
        )
    }
    if (GlassProbe.on) {
        Text(
            "Glass",
            color = ink,
            fontSize = 15.sp,
            fontWeight = FontWeight.SemiBold,
            textAlign = TextAlign.Center,
            modifier = Modifier
                .align(Alignment.BottomEnd)
                .padding(16.dp)
                .glass(LocalGlass.current, LocalChrome.current.dark, CircleShape)
                .width(132.dp)
                .padding(vertical = 13.dp),
        )
    }
    model.composing?.let { composing ->
        Text(
            composing,
            fontSize = 14.sp,
            fontFamily = FontFamily.Monospace,
            color = Color.Black,
            modifier = Modifier
                .padding(8.dp)
                .clip(RoundedCornerShape(4.dp))
                .background(Color(0xE6FFEB3B))
                .padding(4.dp),
        )
    }
    model.selectionMenuAt?.let { (x, y) ->
        // The chip sits over the head cell, a row above it when it fits,
        // and stays inside the terminal at its right edge.
        val top = (y - 40).coerceAtLeast(0.0)
        Row(
            Modifier
                .layout { measurable, constraints ->
                    val chip = measurable.measure(constraints.copy(minWidth = 0, minHeight = 0))
                    val most = (constraints.maxWidth - chip.width).coerceAtLeast(0)
                    layout(chip.width, chip.height) {
                        chip.place(x.dp.roundToPx().coerceIn(0, most), top.dp.roundToPx())
                    }
                }
                // A capsule, its ends half circles, as iOS's edit menu.
                .glass(LocalGlass.current, LocalChrome.current.dark, CircleShape),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            ClipChoice("copy", tr("copy"), enabled = model.selectionMenuCopies) { model.copyFromMenu() }
            ClipChoice("clipboard-paste", tr("paste")) { model.pasteFromMenu() }
            if (model.selectionMenuLink != null) {
                ClipChoice("arrow-up-right", tr("term.open")) { model.openLinkFromMenu() }
            }
            ClipChoice("search", tr("term.find")) { model.findFromMenu() }
        }
    }
    if (model.finding && model.chatWith == null) FindBar(model)
    model.status?.card?.let { card ->
        TakeOverBanner(model, card, Modifier.align(Alignment.BottomCenter))
    }
    if (showLog) {
        Text(
            model.logText + "\n" + model.stats,
            fontSize = 9.sp,
            fontFamily = FontFamily.Monospace,
            color = Color.White,
            modifier = Modifier
                .align(Alignment.BottomStart)
                .fillMaxWidth()
                .heightIn(max = 220.dp)
                .background(Color.Black.copy(alpha = 0.8f))
                .verticalScroll(rememberScrollState())
                .padding(6.dp),
        )
    }
    model.pendingHostKey?.let { challenge ->
        val review = challenge.review ?: remember(challenge) {
            HostKeyReview(challenge.endpoint, challenge.fingerprint, challenge.jump).takeIf {
                challenge.endpoint.id != Host.PROBE_ID && it.matching(challenge.fingerprint, model.store.hosts) != null
            }
        }
        if (review != null) {
            HostKeyReviewDialog(model.store, review, onClose = { model.disconnect() },
                isCurrent = { model.pendingHostKey?.requestId == challenge.requestId })
            return@let
        }
        androidx.compose.material3.AlertDialog(
            onDismissRequest = { model.disconnect() },
            title = { Text(tr(if (challenge.jump) "hostkey.approve.jumptitle" else "hostkey.approve.title")) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(16.dp), modifier = Modifier.verticalScroll(rememberScrollState())) {
                    if (challenge.jump) Text(tr("hostkey.approve.jumpwho", challenge.endpoint.display))
                    Text("${challenge.endpoint.hostname}:${challenge.endpoint.port}")
                    // Shown by another of the host's addresses: one the
                    // person should know is this host before taking it.
                    if (challenge.shownAt.isNotEmpty()) {
                        Text(tr("hostkey.approve.shownat", challenge.shownAt), color = Color(0xFFFF9F0A))
                    }
                    androidx.compose.foundation.text.selection.SelectionContainer {
                        Text(challenge.fingerprint, fontFamily = FontFamily.Monospace)
                    }
                    Text(tr("hostkey.approve.body"))
                }
            },
            confirmButton = { TextButton(onClick = { model.approveHostKey(challenge) }) { Text(tr("hostkey.approve.accept")) } },
            dismissButton = { TextButton(onClick = { model.disconnect() }) { Text(tr("cancel")) } },
        )
    }
    val phase = ConnectionPhase.of(model.connection)
    // Back from the background, the first moments of the dial back show the
    // last frame and a line over it (`StatusCapsule`). It is not live yet,
    // so it is dimmed, and a touch on it goes nowhere, as the card would
    // have it.
    if (model.cardHeld && phase != null && phase !is ConnectionPhase.Failed) {
        Box(
            Modifier
                .fillMaxSize()
                .background(Color.Black.copy(alpha = 0.3f))
                .pointerInput(Unit) {
                    awaitPointerEventScope {
                        while (true) awaitPointerEvent().changes.forEach { it.consume() }
                    }
                },
        )
    }
}

/// Another device holds the terminal, or none does: a card of glass at the
/// terminal's foot, out of the way of what it shows -- what holds it and
/// what a tap does, then the button that takes it, the card's width. While
/// the server is asked the button waits; refused, the card says so and
/// offers to try again. The iOS app draws the same.
@Composable
private fun TakeOverBanner(model: TerminalModel, card: Card, modifier: Modifier) {
    val chrome = LocalChrome.current
    val taking = card.state == "taking"
    Column(
        modifier
            .padding(12.dp)
            .widthIn(max = 520.dp)
            .fillMaxWidth()
            .glass(LocalGlass.current, chrome.dark, RoundedCornerShape(26.dp))
            .padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Box(
                Modifier.size(40.dp).clip(CircleShape).background(chrome.ink.copy(alpha = 0.1f)),
                contentAlignment = Alignment.Center,
            ) {
                when (card.state) {
                    "taking" -> CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp, color = LeadBlue)
                    "refused" -> DesktopIcon("triangle-alert", size = 20.dp, tint = Color(0xFFFF9F0A))
                    "free" -> DesktopIcon("hand", size = 20.dp, tint = chrome.ink)
                    else -> DesktopIcon("monitor-smartphone", size = 20.dp, tint = chrome.ink)
                }
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(card.title, color = chrome.ink, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, maxLines = 2, overflow = TextOverflow.Ellipsis)
                Text(card.hint, color = chrome.ink.copy(alpha = 0.62f), fontSize = 13.sp, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
        }
        Box(
            Modifier
                .fillMaxWidth()
                .height(44.dp)
                .clip(CircleShape)
                .background(if (taking) LeadBlue.copy(alpha = 0.45f) else LeadBlue)
                .clickable(enabled = !taking) { model.takeOver() },
            contentAlignment = Alignment.Center,
        ) {
            Text(card.action, color = Color.White, fontSize = 16.sp, fontWeight = FontWeight.SemiBold, maxLines = 1)
        }
    }
}

/// Split coordinates are physical offsets from the terminal surface, even
/// when the surrounding columns are laid out right-to-left.
@Composable
private fun BoxScope.PaneChrome(model: TerminalModel) {
    BoxWithConstraints(Modifier.matchParentSize().clipToBounds()) {
        if (model.settings.paneBars && model.navs.size > 1) {
            for (nav in model.navs) key(nav.rect.pane) {
                val r = nav.rect
                // The old layout can still be wider while a column is opening.
                val width = minOf(r.width.dp, maxWidth - r.left.dp)
                if (r.height > 0 && width > 0.dp) {
                    PaneBar(model, nav, Modifier.align(AbsoluteAlignment.TopLeft)
                        .absoluteOffset(x = r.left.dp, y = r.top.dp)
                        .width(width).height(r.height.dp).clipToBounds(), width)
                }
            }
        }
        if (model.panes?.zoomed == null && !model.reconnecting) {
            model.dividers.forEachIndexed { index, gap ->
                key(gap.tab, index, gap.vertical) { PaneSplitHandle(model, gap) }
            }
        }
    }
}

@Composable
private fun BoxScope.PaneSplitHandle(model: TerminalModel, gap: PaneDivider) {
    val latest by rememberUpdatedState(gap)
    val vertical = gap.vertical
    val length = (gap.length.dp - 4.dp).coerceAtLeast(1.dp)
    val grip = minOf(length, 38.dp)
    val w = if (vertical) 18.dp else length
    val h = if (vertical) length else 18.dp
    var held by remember { mutableStateOf(false) }
    Box(
        Modifier.align(AbsoluteAlignment.TopLeft)
            .absoluteOffset(gap.x.dp - w / 2, gap.y.dp - h / 2)
            .requiredSize(w, h)
            .pointerInput(model) {
                // Keep the original gap and accumulate deltas even as it moves.
                var x = 0.0
                var y = 0.0
                fun release() {
                    if (held) model.pointer("up", x, y)
                    held = false
                }
                try {
                    detectDragGestures(
                        onDragStart = {
                            x = latest.x
                            y = latest.y
                            held = true
                            model.pointer("down", x, y)
                        },
                        onDrag = { change, delta ->
                            change.consume()
                            if (vertical) x += delta.x / density else y += delta.y / density
                            model.pointer("move", x, y)
                        },
                        onDragEnd = { release() },
                        onDragCancel = { release() },
                    )
                } finally {
                    release()
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Box(Modifier.size(if (vertical) 1.dp else length, if (vertical) length else 1.dp)
            .background(ink.copy(alpha = 0.24f)))
        Box(Modifier.size(if (vertical) 4.dp else grip, if (vertical) grip else 4.dp)
            .background(if (held) LeadBlue else ink.copy(alpha = 0.64f), CircleShape))
    }
}

/// The stack scrolls independently of the pane's actions.
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun PaneBar(model: TerminalModel, nav: NavView, modifier: Modifier, width: Dp) {
    val chrome = LocalChrome.current
    val r = nav.rect
    val size = (r.height.dp - 2.dp).coerceIn(1.dp, 34.dp)
    val scroll = rememberScrollState()
    val current = nav.members.indexOfFirst { it.current }
    val tabWidth = model.settings.paneTabWidth.dp
    val gap = 4.dp
    ScrollToCurrent(scroll, nav.members.getOrNull(current)?.pane, current, tabWidth, gap)
    var menu by remember(r.pane) { mutableStateOf(false) }
    val showAdd = width >= 176.dp
    val add = { menu = false; model.chromeClick("new-pane", pane = r.pane) }
    val line = chrome.ink.copy(alpha = 0.14f)
    val glass = LocalGlass.current
    Box(
        modifier
            .background(model.background)
            .drawBehind {
                val h = 1.dp.toPx()
                drawRect(line, topLeft = Offset(0f, this.size.height - h), size = Size(this.size.width, h))
            }
            .combinedClickable(onClick = {}, onLongClick = { menu = true })
            .padding(start = 4.dp, end = 2.dp),
    ) {
        Row(Modifier.fillMaxSize(), verticalAlignment = Alignment.CenterVertically) {
            val buttons = if (nav.focused) chrome.ink.copy(alpha = 0.8f) else chrome.ink.copy(alpha = 0.45f)
            Row(
                Modifier.weight(1f).horizontalScroll(scroll),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(gap),
            ) {
                for (member in nav.members) {
                    val lit = member.current
                    val tint = if (lit && nav.focused) chrome.ink else chrome.ink.copy(alpha = 0.55f)
                    Row(
                        Modifier
                            .width(tabWidth).height(size)
                            .glass(glass, chrome.dark, CircleShape, tint = if (lit) chrome.ink.copy(alpha = if (nav.focused) 0.18f else 0.08f) else null)
                            .clickable { model.chromeClick("pane", pane = member.pane) }
                            .padding(start = 3.dp, end = if (lit) 2.dp else 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        PaneCard(model, member.icon ?: model.tabs?.icon, 22.dp, busy = member.busy, dark = chrome.dark)
                        TabTitle(
                            member.title.ifEmpty { "shell" },
                            current = lit,
                            color = tint,
                            modifier = Modifier.weight(1f).padding(start = 6.dp, end = if (lit) 2.dp else 0.dp),
                        )
                        if (lit) {
                            Box(
                                Modifier.size(30.dp).clip(CircleShape).clickable { model.chromeClick("close-pane", pane = member.pane) },
                                contentAlignment = Alignment.Center,
                            ) {
                                DesktopIcon("x", size = 14.dp, tint = tint.copy(alpha = tint.alpha * 0.8f))
                            }
                        }
                    }
                }
            }
            if (showAdd) {
                PaneBarCircle("plus", buttons, glass, size, tr("pane.new.tab"), onClick = add)
                Spacer(Modifier.width(4.dp))
            }
            PaneBarCircle("maximize-2", buttons, glass, size, tr("zoom")) { model.chromeClick("zoom", pane = r.pane) }
            Box(Modifier.padding(start = 4.dp)) {
                PaneBarCircle("ellipsis", buttons, glass, size) { menu = true }
                AppContextMenu(model, "pane", r.pane.toString(), expanded = menu, onDismiss = { menu = false },
                    extra = if (showAdd) null else ({
                        AppMenuItem(text = { Text(tr("pane.new.tab")) }, leadingIcon = { MenuIcon("plus") }, onClick = add)
                    }),
                )
            }
        }
    }
}

/// One of a pane bar's round buttons, in glass as the tabs are.
@Composable
private fun PaneBarCircle(icon: String, tint: Color, glass: com.kyant.backdrop.Backdrop?, size: Dp, label: String? = null, onClick: () -> Unit) {
    Box(
        Modifier
            .size(size)
            .glass(glass, LocalChrome.current.dark, CircleShape)
            .clickable(onClick = onClick)
            .semantics { if (label != null) contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon(icon, size = 17.dp, tint = tint)
    }
}

/// A thin bar at the right: where the view is in the scrollback.
@Composable
private fun BoxScope.Scrollbar(model: TerminalModel) {
    var height by remember { mutableStateOf(0f) }
    val density = LocalDensity.current
    Box(
        Modifier
            .fillMaxSize()
            .onGloballyPositioned { height = it.size.height / density.density }
    ) {
        val rowsVisible = height / max(model.cellHeight, 1.0).toFloat()
        val total = model.scrollMax + rowsVisible
        val thumb = max(height * rowsVisible / max(total, 1f), 24f)
        val track = height - thumb
        val y = track * (1f - model.scrollAbove.toFloat() / max(model.scrollMax, 1).toFloat())
        Box(
            Modifier
                .align(Alignment.TopEnd)
                .offset(x = (-3).dp, y = y.dp)
                .size(3.dp, thumb.dp)
                .clip(RoundedCornerShape(2.dp))
                .background(ink.copy(alpha = 0.35f))
        )
    }
}

/// The App's remark, "copied", or the first moments of a dial back from the
/// background: a capsule of glass over the terminal's top, so the terminal
/// keeps its size as it comes and goes. It turns while the connection is on
/// its way back. Where the connection card is up, the card says how the
/// connection is going: the App's sticky word on it is left to the card,
/// and only passing remarks show here.
@Composable
private fun StatusCapsule(model: TerminalModel, modifier: Modifier = Modifier) {
    val phase = ConnectionPhase.of(model.connection)
    val held = model.cardHeld && phase != null && phase !is ConnectionPhase.Failed
    val carded = !held && (phase != null || (model.reconnecting && !model.autoReconnect))
    val text = when {
        model.copied -> tr("copied")
        held -> tr("card.reconnecting", model.host.display)
        carded && model.toastSticky -> ""
        else -> model.toastText ?: ""
    }
    // A redial back within a moment says nothing (`redialQuiet`).
    val showing = text.isNotEmpty() && (model.copied || held || !model.redialQuiet)
    // It turns while the connection is on its way back by itself; over a
    // card, what it says is a remark, not the connection.
    val redialing = model.reconnecting && model.autoReconnect && !carded
    val turning = !model.copied && (held || redialing)
    // What it said last stays on it while it goes.
    var said by remember { mutableStateOf(Pair("", false)) }
    if (showing) said = Pair(text, turning)
    val chrome = LocalChrome.current
    AnimatedVisibility(
        visible = showing,
        modifier = modifier,
        enter = fadeIn(tween(200)) + slideInVertically(tween(200)) { -it / 2 },
        exit = fadeOut(tween(200)) + slideOutVertically(tween(200)) { -it / 2 },
    ) {
        val (words, spinning) = said
        Row(
            Modifier
                .glass(LocalGlass.current, chrome.dark, RoundedCornerShape(20.dp))
                .padding(horizontal = 14.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            when {
                model.copied -> DesktopIcon("check", size = 15.dp, tint = chrome.ink)
                spinning -> CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp, color = chrome.ink)
            }
            Text(words, color = chrome.ink, fontSize = 13.sp, lineHeight = 17.sp, maxLines = 2, overflow = TextOverflow.Ellipsis)
        }
    }
}

// MARK: the connection card

/// Where a connection is, read off the core's status line.
sealed class ConnectionPhase {
    data class Connecting(val target: String) : ConnectionPhase()
    object Attaching : ConnectionPhase()
    object Reconnecting : ConnectionPhase()
    data class Failed(val reason: String) : ConnectionPhase()
    object Disconnected : ConnectionPhase()

    companion object {
        fun of(status: String): ConnectionPhase? = when {
            status.startsWith("pane ") -> null
            status.startsWith("connecting") -> Connecting(status.removePrefix("connecting to ").removePrefix("connecting"))
            status.startsWith("connected") -> Attaching
            status.contains("reconnect") -> Reconnecting
            status.startsWith("failed: ") -> Failed(status.removePrefix("failed: "))
            status.startsWith("attach failed: ") -> Failed(status.removePrefix("attach failed: "))
            status.startsWith("disconnected: ") -> Failed(status.removePrefix("disconnected: "))
            status.startsWith("disconnected") -> Disconnected
            // "idle", or nothing yet: the connection is about to start.
            else -> Connecting("")
        }
    }
}

/// No touch on it goes on to what lies under it. None is consumed here: a
/// button in it would lose its tap to that as soon as the finger moved at
/// all, and a list its slow scroll.
internal fun Modifier.stopsTouches(): Modifier = pointerInput(Unit) {}

enum class CardAction { Retry, Edit, Back, Install, Update }

/// The connection page, over the whole screen, the bars included: the star
/// sky, and on it how the connection is going (`ConnectionCard`).
@Composable
private fun BoxScope.ConnectionPage(model: TerminalModel, overviewOpen: Boolean, onEditHost: () -> Unit, onBack: () -> Unit) {
    val phase = ConnectionPhase.of(model.connection)
    // The night the connection page sits on, from the moment it covers the
    // terminal. When the page goes because the pane is there, it streaks
    // past to show it, as the app comes out from behind the launch's;
    // otherwise it fades.
    // The overview's cards are what the screen shows then: the page waits
    // until it closes, as the card it replaced did.
    val covered = !overviewOpen && connectionCovers(model)
    var skyUp by remember { mutableStateOf(covered) }
    var skyRushing by remember { mutableStateOf(false) }
    var skyKey by remember { mutableIntStateOf(0) }
    LaunchedEffect(covered) {
        if (covered) {
            // Each page its own sky: one still rushing off, or fading out
            // after the rush, has already cleared.
            skyKey++
            skyRushing = false
            skyUp = true
            // Nothing typed reaches the terminal under the page, and the
            // keyboard would cover the page's buttons.
            model.onHideKeyboard?.invoke()
        } else if (skyUp && model.connection.startsWith("pane ")) {
            skyRushing = true
            delay((LaunchSky.AFTER_RUSH * 1000).toLong())
            skyUp = false
            skyRushing = false
        } else {
            skyUp = false
        }
    }
    // The sky's recording, for the glass of the page's buttons
    // (`pageGlass`): the terminal's, the glass's ground elsewhere on this
    // screen, lies hidden under the sky. A new sky, a new recording.
    val sky = key(skyKey) { rememberLayerBackdrop() }
    AnimatedVisibility(skyUp, enter = EnterTransition.None, exit = fadeOut(tween(250))) {
        key(skyKey) { ConnectionSky(rushing = skyRushing, glass = sky) }
    }
    CompositionLocalProvider(LocalGlass provides sky) { ConnectionCards(model, phase, covered, onEditHost, onBack) }
}

/// What the connection page says over its sky: the install's card, or the
/// connection's.
@Composable
private fun BoxScope.ConnectionCards(model: TerminalModel, phase: ConnectionPhase?, covered: Boolean, onEditHost: () -> Unit, onBack: () -> Unit) {
    val install = model.install
    if (covered && install != null) {
        // ThinkTerm going onto the host from here, in the card's place.
        InstallCard(model, install, model.host.display, endpointOf(model.host))
    } else if (covered && phase == null) {
        // Asked not to redial: the card offers it instead.
        ConnectionCard(
            ConnectionPhase.Disconnected, model.host.display, endpointOf(model.host),
            canEdit = model.host.id != Host.PROBE_ID,
        ) { action ->
            when (action) {
                CardAction.Back -> onBack()
                else -> model.connect()
            }
        }
    }
    if (covered && phase != null && install == null) {
        ConnectionCard(
            phase, model.host.display, endpointOf(model.host),
            canEdit = model.host.id != Host.PROBE_ID,
        ) { action ->
            when (action) {
                CardAction.Retry -> model.connect()
                CardAction.Edit -> onEditHost()
                CardAction.Back -> onBack()
                CardAction.Install -> model.installStart(update = false)
                CardAction.Update -> model.installStart(update = true)
            }
        }
    }
}

/// What a connection on its way says over the star sky (`ConnectionSky`,
/// under it in `ConnectionPage`): the host, how far the connection has
/// got, or what stopped it and what to do about it, with the buttons at the
/// foot where a thumb is. The sky is night whatever the terminal's colours,
/// so the words are white. The iOS app draws the same.
@Composable
private fun BoxScope.ConnectionCard(
    phase: ConnectionPhase,
    hostName: String,
    endpoint: String,
    canEdit: Boolean,
    act: (CardAction) -> Unit,
) {
    val shownEndpoint = if (endpoint.isEmpty() && phase is ConnectionPhase.Connecting) phase.target else endpoint
    // Where the connection is, over the host's name: the words of the
    // card's sentence without the name ("Connecting to"), so the name can
    // stand large under them.
    val label = when (phase) {
        is ConnectionPhase.Connecting -> tr("conn.connecting")
        ConnectionPhase.Attaching -> tr("conn.attaching")
        ConnectionPhase.Reconnecting -> tr("conn.reconnecting")
        is ConnectionPhase.Failed -> tr("conn.failed")
        ConnectionPhase.Disconnected -> tr("conn.disconnected")
    }
    // Stars pass behind the words: a soft shadow keeps them clear.
    val clear = TextStyle(shadow = Shadow(Color.Black.copy(alpha = 0.6f), blurRadius = 16f))
    BoxWithConstraints(
        Modifier
            .fillMaxSize()
            // Every touch is the page's: none reaches the terminal under it.
            .stopsTouches()
            // The sky runs under the system's bars and the keyboard; the
            // words and the buttons stay clear of them.
            .safeDrawingPadding()
            .padding(horizontal = 28.dp),
        contentAlignment = Alignment.TopCenter,
    ) {
        // Upright there is room to spare and the page spreads out over the
        // screen's height; on its side a phone has not the height for all
        // of it, and the page scrolls rather than push its buttons off.
        Column(
            Modifier
                .widthIn(max = 520.dp)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .heightIn(min = maxHeight),
        ) {
            Spacer(Modifier.height(24.dp))
            Spacer(Modifier.weight(1f))
            Column(verticalArrangement = Arrangement.spacedBy(22.dp)) {
                // On the way the sky is the picture; stopped, a mark says why.
                when (phase) {
                    is ConnectionPhase.Failed -> Icon(Icons.Default.Warning, contentDescription = null, tint = Amber, modifier = Modifier.size(40.dp))
                    ConnectionPhase.Disconnected -> Icon(Icons.Outlined.PowerOff, contentDescription = null, tint = Color.White.copy(alpha = 0.75f), modifier = Modifier.size(38.dp))
                    else -> {}
                }
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(
                        label,
                        color = if (phase is ConnectionPhase.Failed) Amber else Color.White.copy(alpha = 0.7f),
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                        style = clear,
                    )
                    // One line, a long name made smaller rather than broken at
                    // a hyphen.
                    BasicText(
                        hostName,
                        style = clear.copy(color = Color.White, fontWeight = FontWeight.Bold),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        autoSize = TextAutoSize.StepBased(minFontSize = 18.sp, maxFontSize = 34.sp),
                    )
                    if (shownEndpoint.isNotEmpty()) {
                        Text(
                            shownEndpoint,
                            color = Color.White.copy(alpha = 0.55f),
                            fontSize = 15.sp,
                            fontFamily = FontFamily.Monospace,
                            maxLines = 1,
                            overflow = TextOverflow.MiddleEllipsis,
                            style = clear,
                        )
                    }
                }
                when (phase) {
                    is ConnectionPhase.Connecting, ConnectionPhase.Reconnecting -> ConnectionSteps(current = 0)
                    ConnectionPhase.Attaching -> ConnectionSteps(current = 1)
                    is ConnectionPhase.Failed -> Column(verticalArrangement = Arrangement.spacedBy(14.dp)) {
                        hintFor(phase.reason)?.let {
                            Text(it, color = Color.White.copy(alpha = 0.85f), fontSize = 17.sp, lineHeight = 23.sp, style = clear)
                        }
                        androidx.compose.foundation.text.selection.SelectionContainer {
                            Text(
                                phase.reason,
                                color = Color.White.copy(alpha = 0.6f),
                                fontSize = 13.sp,
                                lineHeight = 18.sp,
                                fontFamily = FontFamily.Monospace,
                                maxLines = 4,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(12.dp))
                                    .background(Color.White.copy(alpha = 0.08f))
                                    .padding(horizontal = 14.dp, vertical = 11.dp),
                            )
                        }
                    }
                    ConnectionPhase.Disconnected -> {}
                }
            }
            // A little above the middle: more room under it than over it.
            Spacer(Modifier.height(28.dp))
            Spacer(Modifier.weight(2f))
            Column(
                Modifier.fillMaxWidth().padding(bottom = 20.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                when (phase) {
                    is ConnectionPhase.Failed -> {
                        // A host with no ThinkTerm, or an older one: put
                        // this app's release there, as the desktop offers to.
                        val offer = HostInstall.offerFor(phase.reason)
                        if (offer != null) {
                            val update = offer == "update"
                            PageButton(tr(if (update) "install.offer.update" else "install.offer"), lead = true) {
                                act(if (update) CardAction.Update else CardAction.Install)
                            }
                        }
                        PageButton(tr("retry"), lead = offer == null) { act(CardAction.Retry) }
                        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                            if (canEdit) PageButton(tr("edithost"), lead = false, Modifier.weight(1f)) { act(CardAction.Edit) }
                            PageButton(tr("back"), lead = false, Modifier.weight(1f)) { act(CardAction.Back) }
                        }
                    }
                    ConnectionPhase.Disconnected -> {
                        PageButton(tr("reconnect"), lead = true) { act(CardAction.Retry) }
                        PageButton(tr("back"), lead = false) { act(CardAction.Back) }
                    }
                    else -> PageButton(tr("back"), lead = false) { act(CardAction.Back) }
                }
            }
        }
    }
}

/// The two steps of a connection, one under the other: done, on its way
/// (turning), or still to come.
@Composable
private fun ConnectionSteps(current: Int) {
    Column(Modifier.padding(top = 4.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
        ConnectionStep(tr("conn.step1"), if (current > 0) 2 else 1)
        ConnectionStep(tr("conn.step2"), if (current > 1) 2 else if (current == 1) 1 else 0)
    }
}

/// `state`: 0 still to come, 1 on its way, 2 done.
@Composable
private fun ConnectionStep(label: String, state: Int) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Box(Modifier.size(22.dp), contentAlignment = Alignment.Center) {
            when (state) {
                2 -> Icon(Icons.Default.CheckCircle, contentDescription = null, tint = Color(0xFF34C759), modifier = Modifier.size(22.dp))
                1 -> CircularProgressIndicator(Modifier.size(18.dp), color = Color.White, strokeWidth = 2.dp)
                else -> Box(Modifier.size(18.dp).border(1.5.dp, Color.White.copy(alpha = 0.35f), CircleShape))
            }
        }
        Text(
            label,
            color = Color.White.copy(alpha = when (state) { 0 -> 0.4f; 1 -> 1f; else -> 0.7f }),
            fontSize = 17.sp,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/// Glass over the connection page's sky (`LocalGlass` there): clear, so
/// the stars bend at its rim, as on the launch's pages; the lead one
/// washed in the desktop's blue. iOS's are glass too.
private fun Modifier.pageGlass(sky: Backdrop?, lead: Boolean): Modifier =
    if (lead) glass(sky, dark = true, CircleShape, tint = LeadBlue)
    else glassOf(GlassLooks.sky, sky, dark = true, CircleShape)

/// A button at the page's foot (`pageGlass`).
@Composable
private fun PageButton(label: String, lead: Boolean, modifier: Modifier = Modifier.fillMaxWidth(), onClick: () -> Unit) {
    Box(
        modifier
            .height(if (lead) 54.dp else 50.dp)
            .pageGlass(LocalGlass.current, lead)
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            label,
            color = Color.White,
            fontSize = 17.sp,
            fontWeight = if (lead) FontWeight.SemiBold else FontWeight.Medium,
            maxLines = 1,
        )
    }
}

/// The amber of a stop, as the desktop's and iOS's.
private val Amber = Color(0xFFFF9F0A)

/// Where a host is dialled, as the connection page names it under the
/// host: the user, the address, and the port when it is not 22.
private fun endpointOf(host: Host): String {
    if (host.hostname.isEmpty()) return ""
    val user = if (host.user.isEmpty()) "" else host.user + "@"
    val port = if (host.port == 22) "" else ":${host.port}"
    return user + host.hostname + port
}

/// The connection page covers the terminal (`ConnectionCard`): the keys
/// under it have nothing to type into.
private fun connectionCovers(model: TerminalModel): Boolean {
    if (model.pausedForBackground) return false
    val phase = ConnectionPhase.of(model.connection)
    return if (phase != null) !model.cardHeld || phase is ConnectionPhase.Failed
    else model.reconnecting && !model.autoReconnect
}

/// What the reason usually means, in plain words.
private fun hintFor(reason: String): String? {
    val r = reason.lowercase()
    return when {
        // A machine of the tailnet's, sent by the phone's own network for
        // the Tailscale app to carry, that did not answer there.
        r.contains("through the tailscale app") -> tr("hint.tailscaleapp")
        // Before "auth": the host refused nothing, the key never signed.
        r.contains("security key") && r.contains("cancelled") -> tr("hint.sk.cancelled")
        r.contains("security key") -> tr("hint.sk.failed")
        r.contains("refused the login") || r.contains("auth") -> tr("hint.auth")
        r.contains("key changed") -> tr("hint.keychanged")
        r.contains("timed out") || r.contains("connection refused") || r.contains("unreachable") || r.contains("no route") -> tr("hint.unreachable")
        // A host nothing can be installed on from here, as a Windows
        // computer: what to do there is said, before the lines for one with
        // no ThinkTerm and with another version.
        r.contains("no thinkterm answers") -> tr("hint.noanswer")
        r.contains("no session server is running") -> tr("hint.noserver")
        r.contains("is an older version") -> tr("hint.updatethere")
        r.contains("not found") || r.contains("exit 127") || r.contains("no such file") || r.contains("no thinkterm") -> tr("hint.notfound")
        r.contains("older thinkterm") || r.contains("newer thinkterm") -> tr("hint.version")
        r.contains("codec") || r.contains("version") -> tr("hint.version")
        else -> null
    }
}

// MARK: ThinkTerm onto the host

/// ThinkTerm's install on the host, or its update to this app's release,
/// over the star sky in the connection card's place: the desktop's
/// question first -- what goes where, from which download source, the
/// sessions kept -- then what the host prints as it goes, and how it
/// ended. The iOS app draws the same.
@Composable
private fun BoxScope.InstallCard(model: TerminalModel, install: HostInstall, hostName: String, endpoint: String) {
    val settings = model.settings
    val clear = TextStyle(shadow = Shadow(Color.Black.copy(alpha = 0.6f), blurRadius = 16f))
    // Back closes it while that stops it; once the host is being changed,
    // it goes on to its end.
    BackHandler { if (install.mayStop) model.installClose() }
    BoxWithConstraints(
        Modifier
            .fillMaxSize()
            .stopsTouches()
            .safeDrawingPadding()
            .padding(horizontal = 28.dp),
        contentAlignment = Alignment.TopCenter,
    ) {
        Column(
            Modifier
                .widthIn(max = 520.dp)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .heightIn(min = maxHeight),
        ) {
            Spacer(Modifier.height(24.dp))
            Spacer(Modifier.weight(1f))
            Column(verticalArrangement = Arrangement.spacedBy(18.dp)) {
                when {
                    install.stopped -> Icon(Icons.Default.Warning, contentDescription = null, tint = Amber, modifier = Modifier.size(40.dp))
                    install.reconnects -> Icon(Icons.Default.CheckCircle, contentDescription = null, tint = Color(0xFF30D158), modifier = Modifier.size(40.dp))
                    else -> {}
                }
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(
                        tr(if (install.update) "install.title.update" else "install.title", install.version),
                        color = if (install.stopped) Amber else Color.White.copy(alpha = 0.7f),
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                        style = clear,
                    )
                    BasicText(
                        hostName,
                        style = clear.copy(color = Color.White, fontWeight = FontWeight.Bold),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        autoSize = TextAutoSize.StepBased(minFontSize = 18.sp, maxFontSize = 34.sp),
                    )
                    if (endpoint.isNotEmpty()) {
                        Text(endpoint, color = Color.White.copy(alpha = 0.55f), fontSize = 15.sp, fontFamily = FontFamily.Monospace, maxLines = 1, overflow = TextOverflow.MiddleEllipsis, style = clear)
                    }
                }
                val said = Color.White.copy(alpha = 0.85f)
                when {
                    install.phase == "asking" -> {
                        Text(tr(if (install.update) "install.body.update" else "install.body"), color = said, fontSize = 16.sp, lineHeight = 22.sp, style = clear)
                        when (install.packageNote) {
                            "updated" -> Text(tr("install.package.updated"), color = said, fontSize = 15.sp, lineHeight = 21.sp, style = clear)
                            "left_behind" -> Text(tr("install.package.left", install.packageReason), color = Amber, fontSize = 15.sp, lineHeight = 21.sp, style = clear)
                        }
                        val chosen = install.chosenSource(settings.downloadSource)
                        InstallSources(install, chosen) { settings.downloadSource = it }
                        if (install.update) {
                            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                                    Text(tr("install.keep"), color = Color.White, fontSize = 16.sp, fontWeight = FontWeight.Medium)
                                    Text(tr("install.keep.note"), color = Color.White.copy(alpha = 0.6f), fontSize = 13.sp, lineHeight = 18.sp)
                                }
                                IosSwitch(settings.keepSessionsOnUpdate) { settings.keepSessionsOnUpdate = it }
                            }
                        }
                        install.commands[chosen]?.let { command ->
                            InstallCommand(command) { model.copyQuietly(command) }
                        }
                    }
                    install.phase == "asking_restart" -> {
                        Text(tr("install.restart.title"), color = Color.White, fontSize = 19.sp, fontWeight = FontWeight.SemiBold, style = clear)
                        Text(tr("install.restart.body"), color = said, fontSize = 16.sp, lineHeight = 22.sp, style = clear)
                    }
                    install.outcome != null -> Text(install.outcome!!, color = said, fontSize = 17.sp, lineHeight = 23.sp, style = clear)
                    else -> install.working?.let { working ->
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                            CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp, color = Color.White)
                            Text(working, color = said, fontSize = 17.sp, style = clear)
                        }
                    }
                }
                if (install.lines.isNotEmpty()) InstallLog(install.lines)
            }
            Spacer(Modifier.height(28.dp))
            Spacer(Modifier.weight(2f))
            Column(
                Modifier.fillMaxWidth().padding(bottom = 20.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                when {
                    install.phase == "asking" -> {
                        PageButton(tr(if (install.update) "install.go.update" else "install.go"), lead = true) { model.installAnswer(go = true) }
                        PageButton(tr("cancel"), lead = false) { model.installClose() }
                    }
                    install.phase == "asking_restart" -> {
                        PageButton(tr("install.leave"), lead = true) { model.installRestart(false) }
                        PageButton(tr("install.restart"), lead = false) { model.installRestart(true) }
                    }
                    install.done.isNotEmpty() && !install.reconnects -> {
                        if (install.retries) {
                            PageButton(tr("retry"), lead = true) { model.installStart(install.update) }
                        }
                        PageButton(tr("close"), lead = !install.retries) { model.installClose() }
                    }
                    install.done.isEmpty() && install.mayStop -> PageButton(tr("cancel"), lead = false) { model.installClose() }
                }
            }
        }
    }
}

/// Where the host downloads the release from, as the desktop's Settings
/// has it: one row with the choice, a menu of the others (the chosen one
/// kept for next time), and what the choice does in plain words.
@Composable
private fun InstallSources(install: HostInstall, chosen: String, choose: (String) -> Unit) {
    var picking by remember { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Text(tr("install.source"), color = Color.White, fontSize = 16.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
            Box {
                Row(
                    Modifier
                        .pageGlass(LocalGlass.current, lead = false)
                        .clickable { picking = true }
                        .padding(start = 14.dp, end = 10.dp, top = 8.dp, bottom = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(HostInstall.sourceLabel(chosen), color = Color.White, fontSize = 15.sp, fontWeight = FontWeight.Medium, maxLines = 1)
                    DesktopIcon("chevrons-up-down", size = 16.dp, tint = Color.White.copy(alpha = 0.7f))
                }
                AppMenu(expanded = picking, onDismissRequest = { picking = false }) {
                    val (mirrors, others) = install.sources.partition(HostInstall::isMirror)
                    val row: @Composable (String) -> Unit = { source ->
                        AppMenuItem(
                            text = { Text(HostInstall.sourceLabel(source)) },
                            selected = source == chosen,
                            onClick = {
                                picking = false
                                choose(source)
                            },
                        )
                    }
                    others.forEach { row(it) }
                    if (mirrors.isNotEmpty()) {
                        AppMenuDivider()
                        Text(
                            tr("install.source.mirrors"),
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            fontSize = 13.sp,
                            modifier = Modifier.padding(horizontal = 18.dp, vertical = 6.dp),
                        )
                        mirrors.forEach { row(it) }
                    }
                }
            }
        }
        Text(
            HostInstall.sourceNote(chosen) + "\n" + tr("install.source.check"),
            color = Color.White.copy(alpha = 0.6f),
            fontSize = 13.sp,
            lineHeight = 18.sp,
        )
    }
}

/// The command that does the same by hand, on the host; a tap copies it.
@Composable
private fun InstallCommand(command: String, copy: () -> Unit) {
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1500)
            copied = false
        }
    }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(tr("install.manual"), color = Color.White.copy(alpha = 0.7f), fontSize = 13.sp, modifier = Modifier.weight(1f))
            Text(tr(if (copied) "copied" else "copy"), color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
        }
        Text(
            command,
            color = Color.White.copy(alpha = 0.75f),
            fontSize = 11.sp,
            lineHeight = 15.sp,
            fontFamily = FontFamily.Monospace,
            maxLines = 3,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(12.dp))
                .background(Color.White.copy(alpha = 0.08f))
                .clickable {
                    copy()
                    copied = true
                }
                .padding(horizontal = 12.dp, vertical = 10.dp),
        )
    }
}

/// What the install has said, and the host's output, the newest in view.
@Composable
private fun InstallLog(lines: List<String>) {
    val scroll = rememberScrollState()
    LaunchedEffect(lines.size, lines.lastOrNull()) { scroll.animateScrollTo(scroll.maxValue) }
    androidx.compose.foundation.text.selection.SelectionContainer {
        Text(
            lines.joinToString("\n"),
            color = Color.White.copy(alpha = 0.7f),
            fontSize = 11.sp,
            lineHeight = 15.sp,
            fontFamily = FontFamily.Monospace,
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(max = 240.dp)
                .clip(RoundedCornerShape(12.dp))
                .background(Color.Black.copy(alpha = 0.35f))
                .verticalScroll(scroll)
                .padding(horizontal = 12.dp, vertical = 10.dp),
        )
    }
}
