package com.roversx.thinkterm

import android.os.SystemClock
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.calculateEndPadding
import androidx.compose.foundation.layout.calculateStartPadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.wrapContentSize
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.geometry.lerp
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.GraphicsLayerScope
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.drawscope.ContentDrawScope
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.layer.GraphicsLayer
import androidx.compose.ui.graphics.layer.drawLayer
import androidx.compose.ui.input.pointer.PointerInputScope
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.kyant.backdrop.backdrops.layerBackdrop
import com.kyant.backdrop.backdrops.rememberLayerBackdrop
import com.kyant.shapes.RoundedRectangle
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlin.math.roundToInt

/// The ways in and out, without a bounce: iOS's 0.45 s and 0.4 s springs.
private val WAY_IN = spring(dampingRatio = 1f, stiffness = 195f, visibilityThreshold = 0.001f)
private val WAY_OUT = spring(dampingRatio = 1f, stiffness = 246f, visibilityThreshold = 0.001f)
/// How long the terminal, in its card, waits for the card's own picture.
private const val PICTURE_WAIT_MS = 1_500L
/// How long a tapped card's picture waits for the terminal to show its thread.
private const val SWITCH_WAIT_MS = 1_500L
/// The cards' screens are asked for again this often.
private const val SCREENS_MS = 1_500L

/// The overview over the terminal's page, and what flies between the two.
/// On the way in the terminal itself, as it is drawn, goes into its thread's
/// card; on the way back it comes out of it again, or another thread's
/// picture out of the card tapped. One number drives the way (`way`: 0 the
/// terminal, 1 the cards), so a way in can turn back wherever it is. The
/// page under the overview keeps its layout throughout: the terminal is
/// never sized anew, only drawn in the air (`air`) instead of in its place.
@Stable
class Overview(
    private val model: TerminalModel,
    private val scope: CoroutineScope,
    private val air: GraphicsLayer,
    /// A cell of the terminal's, in pixels.
    private val cell: () -> Size,
) {
    /// Up: from the tap that opens it until it has gone.
    var shown by mutableStateOf(false)
        private set
    /// On its way back to the terminal; it takes no more taps.
    var closing by mutableStateOf(false)
        private set
    /// Its cards are in the layout: once nothing lies over the terminal.
    var laidOut by mutableStateOf(false)
        private set
    /// The thread in the air: its card is empty meanwhile. Null: none is.
    var flying by mutableStateOf<String?>(null)
        private set
    /// What flies for it, its card's picture; null, the terminal itself.
    var picture by mutableStateOf<ImageBitmap?>(null)
        private set
    /// It has arrived, and fades off what is under it.
    private var arrived by mutableStateOf(false)

    private val way = Animatable(0f)
    private val fade = Animatable(1f)
    private var job: Job? = null

    /// The backdrop over the terminal's page, whole by the middle of the way.
    fun veil(): Float = (way.value / 0.5f).coerceIn(0f, 1f)

    /// The cards, once the terminal has left them the room.
    fun cards(): Float = ((way.value - 0.2f) / 0.6f).coerceIn(0f, 1f)

    /// The terminal's page, not drawn at all while the overview hides it.
    fun page(): Float = if (way.value >= 1f) 0f else 1f

    /// The screen is the overview's more than the terminal's: the system's
    /// bars are drawn for it.
    val covers by derivedStateOf { way.value > 0.25f }

    /// Nobody sees the terminal: its frames can wait.
    val rests by derivedStateOf { laidOut && !closing && flying == null && way.value >= 1f }

    /// The overview takes the touches, until the terminal is all but back.
    val takesTouches by derivedStateOf { laidOut && !(closing && way.value < 0.02f) }

    // MARK: places

    /// Where a card's picture is.
    class Spot(val thread: String) {
        var at: LayoutCoordinates? = null
    }

    private var stage: LayoutCoordinates? = null
    private val spots = HashMap<String, Spot>()
    private var terminal: LayoutCoordinates? = null

    /// Where the terminal is on the stage: every card's picture has its shape.
    var home by mutableStateOf<Rect?>(null)
        private set
    /// Where the card of the thread in the air is.
    private var card by mutableStateOf<Rect?>(null)

    /// `at` on the stage, scrolled out of sight or not (`whole`), or only
    /// what is in sight of it. Null when that is nothing: no picture is ever
    /// scaled from, or to, a size of zero.
    private fun place(at: LayoutCoordinates?, whole: Boolean = true): Rect? {
        val stage = stage?.takeIf { it.isAttached } ?: return null
        if (at == null || !at.isAttached) return null
        return stage.localBoundingBoxOf(at, clipBounds = !whole).takeIf { it.width >= 1f && it.height >= 1f }
    }

    /// The page and the overview both lie on the stage.
    fun stagePlaced(at: LayoutCoordinates) {
        stage = at
        home = place(terminal)
    }

    fun terminalPlaced(at: LayoutCoordinates) {
        terminal = at
        home = place(at)
    }

    fun add(spot: Spot) {
        spots[spot.thread] = spot
    }

    /// Unless its thread has another card by now.
    fun remove(spot: Spot) {
        spots.remove(spot.thread, spot)
    }

    /// The cards' pictures are `size` pixels large: each the terminal made
    /// that much smaller, or, of another size, `clear` of its corners.
    fun sized(size: IntSize, clear: Float) {
        val home = home ?: return
        model.screens.resize(ScreenPictures.Shape(size, cell() * (size.width / home.width), clear))
    }

    fun moved(spot: Spot, at: LayoutCoordinates) {
        spot.at = at
        if (flying == spot.thread && spots[spot.thread] === spot) place(at)?.let { card = it }
    }

    // MARK: drawing

    /// The terminal, with all that lies on it: in its place, or into the air
    /// for `InTheAir` to draw. Drawn there even while another thread's
    /// picture flies and its place stays empty: a terminal not drawn takes
    /// no frames, and the core would wait for it.
    fun terminal(scope: ContentDrawScope) = with(scope) {
        if (flying == null || arrived) drawContent() else air.record { this@with.drawContent() }
    }

    /// Whether `thread`'s card shows its picture, or left it to the air.
    fun hasLeft(thread: String): Boolean = flying == thread && !arrived

    /// The terminal as `terminal` last had it.
    fun drawAir(scope: DrawScope) = scope.drawLayer(air)

    /// What flies, laid out as large as the terminal, on its way.
    fun fly(layer: GraphicsLayerScope, corner: Float) {
        val home = home
        val card = card
        if (home == null || card == null) {
            layer.alpha = 0f
            return
        }
        val at = lerp(home, card, way.value)
        val scale = at.width / home.width
        layer.transformOrigin = TransformOrigin(0f, 0f)
        layer.scaleX = scale
        layer.scaleY = scale
        layer.translationX = at.left
        layer.translationY = at.top
        layer.alpha = fade.value
        layer.shape = RoundedCornerShape(corner * way.value / scale)
        layer.clip = true
    }

    // MARK: the ways

    private fun go(steps: suspend CoroutineScope.() -> Unit) {
        job?.cancel()
        job = scope.launch(block = steps)
    }

    /// `thread` off its place, `picture` flying for it or the terminal
    /// itself. False, and nothing flies, when a place is missing.
    private suspend fun lift(thread: String, picture: ImageBitmap?): Boolean {
        val card = place(spots[thread]?.at) ?: return false
        if (home == null) return false
        fade.snapTo(1f)
        this.card = card
        this.picture = picture
        arrived = false
        flying = thread
        return true
    }

    /// Into the overview, once what lies over the terminal has gone
    /// (`uncovered` returns).
    fun open(uncovered: suspend () -> Unit) {
        if (shown) return
        shown = true
        go {
            uncovered()
            model.refreshViews()
            model.screens.keep()
            laidOut = true
            val thread = model.threads?.current?.takeIf { it.live }
            if (thread != null && placed(thread.id)) lift(thread.id, null)
            way.animateTo(1f, WAY_IN)
            val pane = thread?.shownTab?.target
            if (flying != null) {
                // One that never comes (the host could not say) leaves the
                // card its ground.
                withTimeoutOrNull(PICTURE_WAIT_MS) { snapshotFlow { pane in model.screens.pictures }.first { it } }
                arrived = true
                fade.animateTo(0f, tween(200))
                flying = null
            }
        }
    }

    /// Waits for `thread`'s card to be laid out; false if it is not soon.
    private suspend fun placed(thread: String): Boolean {
        repeat(30) {
            withFrameNanos {}
            if (place(spots[thread]?.at) != null) return true
        }
        return false
    }

    /// Back to the terminal. It comes out of its card, if that is in sight;
    /// else the overview fades off it.
    fun close() {
        if (!shown || closing) return
        if (!laidOut) {
            // Not there yet: it does not come.
            job?.cancel()
            return gone()
        }
        closing = true
        val thread = model.threads?.current?.id
        // Still on its way in, it turns back.
        val turns = flying != null && !arrived
        go {
            if (!turns) {
                flying = null
                if (thread != null && place(spots[thread]?.at, whole = false) != null) lift(thread, null)
            }
            way.animateTo(0f, WAY_OUT)
            gone()
        }
    }

    /// A card tapped. The thread on show comes back as `close` has it;
    /// another's picture leaves its card and grows over the terminal's
    /// place, and fades off the terminal once that shows its thread.
    fun pick(thread: ThreadView) {
        if (closing || !laidOut) return
        if (model.threads?.current?.id == thread.id) return close()
        model.sideClick("thread", thread.id)
        enter(thread) { it == thread.id }
    }

    /// The sidebar was asked for a thread, `id`, for a new one, or for the
    /// chat of one: it is the one the overview closes into. The thread on
    /// show merely ending, it stays up.
    fun follow(id: String?) {
        if (!shown || closing) return
        val threads = model.threads
        val was = threads?.current?.id
        if (!laidOut || (id != null && id == was)) return close()
        enter(threads?.threads?.firstOrNull { it.id == id }) { if (id != null) it == id else it != was }
    }

    /// Into `thread`, or into one with no card here; the terminal has come
    /// to it when it shows one that is `there`.
    private fun enter(thread: ThreadView?, there: (String?) -> Boolean) {
        closing = true
        val until = SystemClock.uptimeMillis() + SWITCH_WAIT_MS
        go {
            val pane = thread?.shownTab?.target
            val small = pane?.let { model.screens.pictures[it] }?.image
            flying = null
            if (thread != null && pane != null && small != null && lift(thread.id, small)) {
                way.snapTo(1f)
                home?.let { home ->
                    // Drawn again as large as it gets, for when it is there.
                    model.screens.draw(pane, IntSize(home.width.roundToInt(), home.height.roundToInt())) {
                        if (flying == thread.id && !arrived) picture = it
                    }
                }
                way.animateTo(0f, WAY_OUT)
                shows(there, until)
                arrived = true
                fade.animateTo(0f, tween(150))
            } else {
                shows(there, until)
                way.animateTo(0f, WAY_OUT)
            }
            gone()
        }
    }

    /// Waits for the terminal to show a thread that is `there`, no longer
    /// than `until`.
    private suspend fun shows(there: (String?) -> Boolean, until: Long) {
        withTimeoutOrNull(until - SystemClock.uptimeMillis()) {
            snapshotFlow { model.threads?.current?.id }.first(there)
            // Its first frame.
            repeat(2) { withFrameNanos {} }
        }
    }

    private fun gone() {
        shown = false
        closing = false
        laidOut = false
        flying = null
        picture = null
        arrived = false
        card = null
        model.screens.letGo()
    }

    /// The terminal's screen goes, the overview with it.
    fun leave() {
        job?.cancel()
        gone()
    }
}

// MARK: the page

private val BACKDROP = Color(0xFF0F0F0F)
private val CARD_GROUND = Color(0xFF212121)
private val QUIET = Color(0x99EBEBF5)
/// Over what a card's menu is glass over: its words are light, and so are
/// the cards of a light terminal.
private val MENU_SHADE = Color.Black.copy(alpha = 0.6f)
private val CARD_SHAPE = RoundedRectangle(16.dp)
private val PICTURE_CORNER = 10.dp
private val PICTURE_SHAPE = RoundedCornerShape(PICTURE_CORNER)
/// Where a letter in a picture is clear of its corners.
private val PICTURE_CLEAR = 4.dp
private val PAGE_MARGIN = 14.dp
/// Between two cards, and round a card's picture.
private val GAP = 12.dp
private val INSET = 6.dp
/// A card's heading, near enough to scroll to one before it is laid out.
private val HEADING = 36.dp

/// A card's width in dp: at least the first, at most the second, as on the
/// desktop. Below the third, a column goes sooner than a lone card in the
/// last row. Two cards of the last still go side by side on a narrow phone.
private const val MIN_CARD = 160f
private const val MAX_CARD = 640f
private const val COMFORT_CARD = 240f
private const val NARROW_CARD = 132f

/// The desktop's columns (`shared_grid_columns`): as many as fit at the
/// least width, up to four, never more than there are cards; one fewer when
/// that leaves no lone card under a full row and the cards are narrow
/// anyway.
private fun columnsFor(width: Float, count: Int): Int {
    val gap = GAP.value
    val fit = ((width + gap) / (MIN_CARD + gap)).toInt().coerceIn(if (width >= 2 * NARROW_CARD + gap) 2 else 1, 4)
    val columns = fit.coerceAtMost(count).coerceAtLeast(1)
    fun lone(columns: Int) = count > columns && count % columns == 1
    val narrow = cardWidthFor(width, columns) < COMFORT_CARD
    return if (columns > 2 && narrow && lone(columns) && !lone(columns - 1)) columns - 1 else columns
}

private fun cardWidthFor(width: Float, columns: Int): Float =
    ((width - GAP.value * (columns - 1)) / columns).coerceIn(1f, MAX_CARD)

/// The desktop's Live Overview: a card for each thread running in the Space
/// on show, as many to a row as the width takes, each in the terminal's own
/// shape with its whole screen in it -- the host's rows, in the terminal's
/// face and colours, fetched again while the overview is up. It lies over
/// the terminal's page and takes its touches. Dark whatever the terminal's
/// colours, as on iOS.
@Composable
fun OverviewLayer(
    overview: Overview,
    model: TerminalModel,
    /// The system's bars and the camera's cutout, where they reach the page.
    clear: WindowInsets,
    /// No sidebar is up to ask for the name a card's menu wants.
    asksNames: Boolean,
    /// No other page lies over it.
    inSight: () -> Boolean,
    onSidebar: () -> Unit,
) {
    if (!overview.laidOut) return
    val under = LocalMenuGlass.current
    val menus = remember(under) { under?.shaded(MENU_SHADE) }
    TerminalChrome(BACKDROP) {
        val ground = rememberLayerBackdrop()
        Box(
            Modifier
                .fillMaxSize()
                .then(
                    if (overview.takesTouches) {
                        Modifier.stopsTouches().pointerInput(overview) { awaitPinchOut { overview.close() } }
                    } else {
                        Modifier
                    }
                ),
        ) {
            Box(Modifier.matchParentSize().graphicsLayer { alpha = overview.veil() }.layerBackdrop(ground).background(BACKDROP))
            Column(Modifier.fillMaxSize()) {
                Row(
                    Modifier
                        .graphicsLayer { alpha = overview.veil() }
                        .windowInsetsPadding(clear.only(WindowInsetsSides.Top + WindowInsetsSides.Horizontal))
                        .fillMaxWidth()
                        .height(TERMINAL_BAR)
                        .padding(horizontal = BAR_EDGE),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    BarCircle("panel-left", ground, label = tr("sidebar"), onClick = onSidebar)
                    Text(
                        tr("overview"),
                        color = Color.White,
                        fontWeight = FontWeight.SemiBold,
                        fontSize = 17.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f).padding(start = 4.dp),
                    )
                    BarCircle("x", ground, label = tr("done"), onClick = { overview.close() })
                }
                Box(Modifier.weight(1f).fillMaxWidth().graphicsLayer { alpha = overview.cards() }) {
                    CompositionLocalProvider(LocalMenuGlass provides menus) { Cards(overview, model, clear, inSight) }
                }
            }
            InTheAir(overview, model)
            // On the way back, a card gone from sight opens nothing.
            if (overview.closing && overview.takesTouches) Box(Modifier.matchParentSize().stopsTouches())
        }
        if (asksNames) NameAsk(model)
    }
}

/// The Space's name over its cards, row by row, each row in the middle as
/// the desktop's are.
@Composable
private fun Cards(overview: Overview, model: TerminalModel, clear: WindowInsets, inSight: () -> Boolean) {
    // Running threads only, as on the desktop: one that runs nothing has no
    // screen to show.
    val threads = model.threads?.threads.orEmpty().filter { it.live }
    val density = LocalDensity.current
    val direction = LocalLayoutDirection.current
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val insets = clear.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom).asPaddingValues()
        val start = insets.calculateStartPadding(direction) + PAGE_MARGIN
        val end = insets.calculateEndPadding(direction) + PAGE_MARGIN
        val inner = (maxWidth - start - end).value
        val columns = columnsFor(inner, threads.size)
        // In whole pixels, rounded down: every card of a row has the same
        // then, and every picture the same size.
        val width = with(density) {
            val room = constraints.maxWidth - start.roundToPx() - end.roundToPx() - GAP.roundToPx() * (columns - 1)
            (room / columns).coerceIn(1, MAX_CARD.dp.roundToPx()).toDp()
        }
        // The terminal's shape, a phone's before it is measured.
        val shape = overview.home?.let { it.width / it.height } ?: 0.6f
        // The thread on show in the middle to begin with: the terminal goes
        // into its card.
        val first = remember {
            val row = threads.indexOfFirst { it.current } / columns
            val height = HEADING + (width - INSET * 2) / shape + INSET
            if (row <= 0) 0 to 0 else row + 1 to with(density) { -((maxHeight - height) / 2).coerceAtLeast(0.dp).roundToPx() }
        }
        val list = rememberLazyListState(first.first, first.second)
        KeepScreens(model, list, threads, columns, inSight)
        val rows = remember(threads, columns) { threads.chunked(columns) }
        LazyColumn(
            Modifier.fillMaxSize(),
            state = list,
            contentPadding = PaddingValues(start = start, end = end, top = 4.dp, bottom = insets.calculateBottomPadding() + 24.dp),
        ) {
            item(key = "space") { Heading(model.threads?.space.orEmpty(), threads.size) }
            if (threads.isEmpty()) item(key = "none") {
                Text(
                    tr("overview.empty"),
                    color = QUIET,
                    fontSize = 16.sp,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.fillMaxWidth().padding(top = 60.dp),
                )
            }
            itemsIndexed(rows, key = { at, _ -> at }, contentType = { _, _ -> "cards" }) { at, row ->
                Row(
                    Modifier.fillMaxWidth().padding(top = if (at == 0) 10.dp else GAP),
                    horizontalArrangement = Arrangement.spacedBy(GAP, Alignment.CenterHorizontally),
                ) {
                    for (thread in row) key(thread.id) { ThreadCard(overview, model, thread, shape, Modifier.width(width)) }
                }
            }
        }
        // What scrolls out under the bar fades into it.
        Box(
            Modifier
                .fillMaxWidth()
                .height(FADE)
                .graphicsLayer {
                    alpha = if (list.firstVisibleItemIndex > 0) 1f else (list.firstVisibleItemScrollOffset / FADE.toPx()).coerceIn(0f, 1f)
                }
                .background(Brush.verticalGradient(listOf(BACKDROP, BACKDROP.copy(alpha = 0f)))),
        )
    }
}

private val FADE = 14.dp

/// The screens of the cards in sight, asked for again and again while the
/// app is in front and no other page over them.
@Composable
private fun KeepScreens(model: TerminalModel, list: LazyListState, threads: List<ThreadView>, columns: Int, inSight: () -> Boolean) {
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val shown by rememberUpdatedState(threads.chunked(columns))
    val seen by rememberUpdatedState(inSight)
    LaunchedEffect(lifecycle, list) {
        fun ask() {
            for (row in list.layoutInfo.visibleItemsInfo) {
                for (thread in shown.getOrNull(row.key as? Int ?: continue).orEmpty()) {
                    thread.shownTab?.let { model.screens.ask(it.target) }
                }
            }
        }
        // A card asks for its first screen itself.
        var back = false
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            snapshotFlow { seen() }.collectLatest { now ->
                if (now && back) ask()
                back = true
                while (now) {
                    delay(SCREENS_MS)
                    ask()
                }
            }
        }
    }
}

/// The Space and how many of its threads run.
@Composable
private fun Heading(space: String, count: Int) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(space, color = QUIET, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Box(Modifier.weight(1f).height(1.dp).background(Color.White.copy(alpha = 0.1f)))
        Text("$count", color = QUIET, fontSize = 13.sp)
    }
}

@Composable
private fun ThreadCard(overview: Overview, model: TerminalModel, thread: ThreadView, shape: Float, modifier: Modifier) {
    val pane = thread.shownTab?.target
    val shot = pane?.let { model.screens.pictures[it] }
    var menu by remember { mutableStateOf(false) }
    val touches = remember { MutableInteractionSource() }
    val held by touches.collectIsPressedAsState()
    val size by animateFloatAsState(if (held) 0.97f else 1f, label = "held")
    val clear = with(LocalDensity.current) { PICTURE_CLEAR.toPx() }
    val spot = remember { Overview.Spot(thread.id) }
    DisposableEffect(spot) {
        overview.add(spot)
        onDispose { overview.remove(spot) }
    }
    // Come into sight: its screen as it is now, not at the next turn.
    LaunchedEffect(pane) { if (pane != null) model.screens.ask(pane) }
    Column(
        modifier
            .graphicsLayer {
                scaleX = size
                scaleY = size
            }
            .background(CARD_GROUND, CARD_SHAPE)
            .then(if (thread.current) Modifier.border(2.dp, MaterialTheme.colorScheme.primary, CARD_SHAPE) else Modifier)
            .semantics { selected = thread.current }
            .combinedClickable(
                interactionSource = touches,
                indication = null,
                role = Role.Button,
                onLongClick = { menu = true },
                onClick = { overview.pick(thread) },
            ),
    ) {
        // Its menu under its heading, whatever the height of the picture.
        Box {
            CardHeading(thread)
            AppContextMenu(model, "thread", thread.id, expanded = menu, onDismiss = { menu = false })
        }
        Box(
            Modifier
                .padding(start = INSET, end = INSET, bottom = INSET)
                .fillMaxWidth()
                .aspectRatio(shape)
                .onSizeChanged { overview.sized(it, clear) }
                .onGloballyPositioned { overview.moved(spot, it) }
                .clip(PICTURE_SHAPE)
                .background(if (thread.current) model.background else shot?.ground ?: model.background),
        ) {
            if (shot != null) {
                Image(
                    shot.image,
                    contentDescription = null,
                    contentScale = ContentScale.FillBounds,
                    modifier = Modifier.fillMaxSize().graphicsLayer { alpha = if (overview.hasLeft(thread.id)) 0f else 1f },
                )
            }
        }
    }
}

/// A card's top: the thread's mark, its project and name as the desktop
/// titles a card, and what its tab runs, which gives way first.
@Composable
private fun CardHeading(thread: ThreadView) {
    Row(
        Modifier.fillMaxWidth().padding(start = 10.dp, end = 10.dp, top = 9.dp, bottom = 7.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        ThreadMark(thread.markStatus, thread.dot, thread.live, 7.dp, dark = true)
        Text(
            if (thread.project.isEmpty() || thread.project == thread.name) thread.name else "${thread.project} · ${thread.name}",
            color = Color.White,
            fontSize = 15.sp,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        Text(
            thread.shownTab?.title.orEmpty(),
            color = QUIET,
            fontSize = 11.sp,
            fontFamily = FontFamily.Monospace,
            textAlign = TextAlign.End,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f).orNothing(48.dp),
        )
    }
}

/// Not drawn where there is less room for it than it needs, and less than
/// `least`: a word cut down to its first letters says nothing.
private fun Modifier.orNothing(least: Dp) = layout { measurable, constraints ->
    val fits = constraints.maxWidth >= minOf(measurable.maxIntrinsicWidth(constraints.maxHeight), least.roundToPx())
    val placeable = measurable.measure(constraints)
    layout(placeable.width, placeable.height) { if (fits) placeable.place(0, 0) }
}

/// What is on its way between the terminal's place and a card's, over all.
@Composable
private fun InTheAir(overview: Overview, model: TerminalModel) {
    if (overview.flying == null) return
    val home = overview.home ?: return
    val size = with(LocalDensity.current) { home.width.toDp() to home.height.toDp() }
    val corner = with(LocalDensity.current) { PICTURE_CORNER.toPx() }
    Box(
        Modifier
            .wrapContentSize(Alignment.TopStart, unbounded = true)
            .requiredSize(size.first, size.second)
            .graphicsLayer { overview.fly(this, corner) },
    ) {
        val picture = overview.picture
        if (picture != null) {
            Image(picture, contentDescription = null, contentScale = ContentScale.FillBounds, modifier = Modifier.fillMaxSize())
        } else {
            Spacer(Modifier.fillMaxSize().background(model.background).drawBehind { overview.drawAir(this) })
        }
    }
}

/// Two fingers spreading, the zoom multiplied over the gesture. One finger
/// is left alone, so the list under it still scrolls.
private suspend fun PointerInputScope.awaitPinchOut(onPinchOut: () -> Unit) {
    awaitEachGesture {
        awaitFirstDown(requireUnconsumed = false)
        var zoom = 1f
        var fired = false
        do {
            val event = awaitPointerEvent()
            if (event.changes.size >= 2) {
                zoom *= event.calculateZoom()
                if (!fired && zoom > 1.25f) {
                    fired = true
                    onPinchOut()
                }
            }
        } while (event.changes.any { it.pressed })
    }
}
