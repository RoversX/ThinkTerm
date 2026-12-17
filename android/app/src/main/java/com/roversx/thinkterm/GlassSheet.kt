package com.roversx.thinkterm

import android.view.RoundedCorner
import android.view.View
import android.view.ViewGroup
import android.view.ViewTreeObserver
import android.view.WindowManager
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.CornerSize
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.view.WindowCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlin.math.abs
import kotlin.math.roundToInt

/// How dark the page behind a `GlassSheet` is, the sheet in.
private const val SHEET_SCRIM = 0.32f

/// How far a `GlassSheet` at half the screen stands in from the screen's
/// sides and foot, as iOS's half sheets do; drawn up, it comes flush.
private val SHEET_INSET = 6.5.dp

/// A `GlassSheet`'s top corners; its foot's, off the screen's edge, are as
/// round at least.
private val SHEET_CORNER = 36.dp

/// Where a `GlassSheet` stands, and what moves it: a finger, and springs.
/// `close` sends it away.
@Stable
class GlassSheetState internal constructor(private val scope: CoroutineScope) {
    /// Its top, down from the window's, a finger's give past the top
    /// included; NaN until the window is measured.
    internal var top by mutableFloatStateOf(Float.NaN)
        private set

    /// The window's height; where the top stands with the sheet at its
    /// whole height, and at half the screen; how far past the whole it
    /// gives at most; how fast a finger throws it on to the next place; and
    /// how far in from the screen's edges it stands at half. What its size
    /// and shape go by is snapshot state, as `top` is: the sizes derived
    /// from them follow a new window (a turn, a split screen) at rest too.
    private var window by mutableFloatStateOf(0f)
    private var whole by mutableFloatStateOf(0f)
    private var half by mutableFloatStateOf(0f)
    private var give = 0f
    private var throwing = 0f
    private var inset by mutableFloatStateOf(0f)

    /// Where the finger has it, as if it gave nothing past the top, while
    /// one holds it (`held`).
    private var drawn = 0f
    private var held = false

    /// Let go at its whole height last (else at half): where it stays as
    /// the window changes size.
    private var atWhole = false
    private var motion: Job? = null
    private var closing by mutableStateOf(false)

    /// Where its top was as it began to go away: it goes as it was then,
    /// its shape and its glass kept, sliding off whole.
    private var leftAt by mutableFloatStateOf(Float.NaN)

    /// Told it is gone, however it went (`GlassSheet`'s `onGone`).
    internal var gone: () -> Unit = {}

    /// The top its shape and glass go by.
    private fun shapedAt() = if (closing) leftAt else top

    /// How far it is drawn up from half the screen to its whole height:
    /// 0 glass, to 1 opaque.
    internal fun solid(): Float {
        val at = shapedAt()
        if (at.isNaN() || half <= whole) return 0f
        return ((half - at) / (half - whole)).coerceIn(0f, 1f)
    }

    /// `solid`, eased: glass a while as it rises, opaque a while before the
    /// top. How opaque it is, how flush with the screen's edges, and how
    /// little of its glass's rim shows: 0 at half the screen and below, a
    /// card clear of the edges; 1 at the whole height.
    internal fun flush(): Float {
        val p = solid()
        return p * p * (3f - 2f * p)
    }

    /// How far in from the screen's sides and foot it stands: all of its
    /// inset at half the screen and below, none at the whole height.
    internal fun inset(): Float = inset * (1f - flush())

    /// How tall it is, in whole pixels: down to the screen's foot less its
    /// inset there, and stretched drawn past the top; below half the
    /// screen, half's height, sliding -- the same height, so only placed
    /// again, not measured.
    internal fun height(): Int {
        val at = shapedAt()
        if (at.isNaN()) return 0
        val foot = window.roundToInt() - inset().roundToInt()
        return (foot - minOf(at, half).roundToInt()).coerceAtLeast(0)
    }

    /// How far it is drawn past its whole height: what it stretches by, and
    /// its list does not -- what the list shows keeps its place.
    internal fun over(): Float {
        val at = shapedAt()
        return if (at.isNaN()) 0f else (whole - at).coerceAtLeast(0f)
    }

    /// How far in it has come, 0 gone to 1 at half the screen and above:
    /// how dark the page behind is.
    internal fun shown(): Float {
        val at = top
        if (at.isNaN() || window <= half) return 0f
        return ((window - at) / (window - half)).coerceIn(0f, 1f)
    }

    internal fun measure(window: Float, whole: Float, give: Float, throwing: Float, inset: Float) {
        val first = this.window == 0f
        this.window = window
        this.whole = whole
        this.give = give
        this.throwing = throwing
        this.inset = inset
        // Half the screen where that is well short of the whole; else the
        // whole only.
        half = if (window / 2f > whole + 1f) window / 2f else whole
        when {
            first -> {
                top = window
                springTo(half, 0f)
            }
            closing || held -> {}
            else -> springTo(if (atWhole) whole else half, 0f)
        }
    }

    /// In, it goes a little past its place and back, as iOS's sheets do;
    /// away, straight. Past the top it never goes further than it gives:
    /// it is that much taller than it shows.
    private fun springTo(target: Float, velocity: Float, then: (() -> Unit)? = null) {
        motion?.cancel()
        val away = target >= window
        if (!away) atWhole = target <= whole
        motion = scope.launch {
            animate(
                initialValue = top,
                targetValue = target,
                initialVelocity = velocity,
                animationSpec = if (away) spring(dampingRatio = 1f, stiffness = 700f) else spring(dampingRatio = 0.8f, stiffness = 380f),
            ) { value, _ -> top = value.coerceAtLeast(whole - give) }
            then?.invoke()
        }
    }

    /// A finger moved it by `dy`, down positive. It takes the sheet where
    /// it is, springing or not; past the top it gives less and less.
    internal fun drag(dy: Float) {
        if (closing || top.isNaN()) return
        if (!held) {
            motion?.cancel()
            held = true
            drawn = if (top >= whole) top else whole - taken(whole - top)
        }
        drawn = (drawn + dy).coerceAtMost(window)
        top = if (drawn >= whole) drawn else whole - given(whole - drawn)
    }

    /// The finger lifted, going at `velocity` (down positive): on to the
    /// place it was heading for -- the whole height, half, or away. Thrown,
    /// it goes on to the next place that way.
    internal fun let(velocity: Float) {
        if (!held) return
        held = false
        if (closing) return
        val to = when {
            velocity < -throwing -> if (top > half + 1f) half else whole
            velocity > throwing -> if (top < half - 1f) half else window
            else -> listOf(whole, half, window).minBy { abs(it - (top + velocity * 0.2f)) }
        }
        if (to >= window) close() else springTo(to, velocity)
    }

    /// Away, and then `then`, once the sheet's owner is told it is gone.
    /// Asked again on its way (a second row tapped as it goes), the first
    /// ask stands: one tap, one thing done.
    fun close(then: () -> Unit = {}) {
        if (closing) return
        leftAt = top
        closing = true
        held = false
        springTo(window, 0f) {
            gone()
            then()
        }
    }

    /// iOS's rubber band: drawn `x` past the top, it shows this much of
    /// it, never `give`; and back.
    private fun given(x: Float) = if (give <= 0f) 0f else (1f - 1f / (x * 0.55f / give + 1f)) * give
    private fun taken(y: Float) = if (give <= 0f || y >= give) 0f else y / (give - y) * give / 0.55f

    /// What the sheet's list does not take of a finger's move is the
    /// sheet's: up, it rises to its whole height before the list scrolls;
    /// down from the list's top it goes down; past the list's end, up, it
    /// gives. Let go after any of that, it goes where it was heading; the
    /// list flings only what was its own.
    internal val nested = object : NestedScrollConnection {
        override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
            if (source != NestedScrollSource.UserInput || top.isNaN()) return Offset.Zero
            val dy = available.y
            if (dy < 0f && top > whole) {
                val step = maxOf(dy, whole - top)
                drag(step)
                return Offset(0f, step)
            }
            // Down while drawn past the top: it comes back before the list
            // scrolls.
            if (dy > 0f && held && drawn < whole) {
                val step = minOf(dy, whole - drawn)
                drag(step)
                return Offset(0f, step)
            }
            return Offset.Zero
        }

        override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource): Offset {
            if (source != NestedScrollSource.UserInput || available.y == 0f) return Offset.Zero
            drag(available.y)
            return Offset(0f, available.y)
        }

        override suspend fun onPreFling(available: Velocity): Velocity {
            if (!held) return Velocity.Zero
            let(available.y)
            return available
        }
    }
}

@Composable
fun rememberGlassSheetState(): GlassSheetState {
    val scope = rememberCoroutineScope()
    return remember(scope) { GlassSheetState(scope) }
}

/// How round the screen's corners at the foot of `view`'s window are, in
/// pixels (the less round of the two): 0 where they are square, where the
/// window does not reach them (half a split screen), or where the screen
/// does not say.
private fun screenFootCorner(view: View): Int {
    val insets = view.rootWindowInsets ?: return 0
    val left = insets.getRoundedCorner(RoundedCorner.POSITION_BOTTOM_LEFT)?.radius ?: 0
    val right = insets.getRoundedCorner(RoundedCorner.POSITION_BOTTOM_RIGHT)?.radius ?: 0
    return minOf(left, right)
}

/// A sheet from the foot of the screen, as iOS's: it opens to half the
/// screen, a card clear of the screen's sides and foot, glass over the
/// page there (`LocalMenuGlass`, as a menu is), and grows opaque and flush
/// with the screen's edges as it is drawn up to all the screen but its
/// status bar. A finger moves it, and lets it go on to where it was
/// heading -- the whole height, half, or away -- on a spring that goes a
/// little past and back; drawn past the top it gives less and less, and
/// springs back. A tap on the page beside it, or Back, sends it away;
/// `onGone` hears of it gone, however it went. `content` scrolls; menus on
/// it are glass over it.
@Composable
fun GlassSheet(
    state: GlassSheetState,
    dark: Boolean,
    onGone: () -> Unit,
    content: @Composable ColumnScope.() -> Unit,
) {
    SideEffect { state.gone = onGone }
    // What it is glass over: the page's recording, drawn again each time
    // the page's window draws.
    val under = LocalMenuGlass.current
    val host = LocalView.current
    val behind = remember { mutableIntStateOf(0) }
    DisposableEffect(host) {
        val observer = host.viewTreeObserver
        val listener = ViewTreeObserver.OnDrawListener { behind.intValue++ }
        if (observer.isAlive) observer.addOnDrawListener(listener)
        onDispose { if (observer.isAlive) observer.removeOnDrawListener(listener) }
    }
    val density = LocalDensity.current
    // The page's bars, from the page's window: the sheet's own may hear of
    // none.
    val statusTop = WindowInsets.statusBars.getTop(density)
    val navBottom = WindowInsets.navigationBars.getBottom(density)
    val sheetGlass = rememberMenuGlass()
    val opaque = if (dark) Color(0xFF1C1C1E) else Color(0xFFF2F2F7)
    val handle = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.45f)
    // Its foot's corners: off the screen's edge, as round as the screen's
    // own less the inset, so the two nest (and as round as the top's at
    // least); flush with it, no rounder than the screen's, out of sight.
    val inset = with(density) { SHEET_INSET.toPx() }
    val topCorner = CornerSize(SHEET_CORNER)
    val screen = screenFootCorner(host).toFloat()
    val footOff = maxOf(screen - inset, with(density) { SHEET_CORNER.toPx() })
    val footFlush = minOf(footOff, screen)
    val shape = {
        val foot = CornerSize(footFlush + (footOff - footFlush) * (1f - state.flush()))
        RoundedCornerShape(topCorner, topCorner, foot, foot)
    }
    Dialog(
        onDismissRequest = { state.close() },
        properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
    ) {
        // A window over the whole screen, its bars' icons as the page's,
        // with nothing of its own: no dimming and no motion, the sheet's
        // own instead.
        val view = LocalView.current
        DisposableEffect(view, dark) {
            (view.parent as? DialogWindowProvider)?.window?.let { window ->
                window.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
                // This window reaches behind the status bar too. Only the
                // sheet's own scrim should dim the page there.
                @Suppress("DEPRECATION")
                window.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND or WindowManager.LayoutParams.FLAG_TRANSLUCENT_STATUS)
                window.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS)
                WindowCompat.setDecorFitsSystemWindows(window, false)
                @Suppress("DEPRECATION")
                window.statusBarColor = android.graphics.Color.TRANSPARENT
                @Suppress("DEPRECATION")
                window.isStatusBarContrastEnforced = false
                window.setWindowAnimations(0)
                window.attributes = window.attributes.also {
                    it.fitInsetsTypes = 0
                    it.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
                }
                WindowCompat.getInsetsController(window, window.decorView).apply {
                    isAppearanceLightStatusBars = !dark
                    isAppearanceLightNavigationBars = !dark
                }
            }
            onDispose {}
        }
        val whole = statusTop + with(density) { 10.dp.roundToPx() }
        val give = with(density) { 72.dp.roundToPx() }
        var window by remember { mutableIntStateOf(0) }
        // Its size, apart from its place: measured again only as that
        // changes, not as it slides.
        val side by remember(state) { derivedStateOf { state.inset().roundToInt() } }
        val tall by remember(state) { derivedStateOf { state.height() } }
        val over by remember(state) { derivedStateOf { state.over().roundToInt() } }
        Box(
            Modifier
                .fillMaxSize()
                .onSizeChanged {
                    window = it.height
                    state.measure(it.height.toFloat(), whole.toFloat(), give.toFloat(), with(density) { 600.dp.toPx() }, inset)
                },
        ) {
            // The page behind, darkened as the sheet comes in; a tap on it
            // sends the sheet away.
            Box(
                Modifier
                    .fillMaxSize()
                    .drawBehind { drawRect(Color.Black, alpha = SHEET_SCRIM * state.shown()) }
                    .pointerInput(state) { detectTapGestures { state.close() } },
            )
            if (window > 0) {
                Column(
                    Modifier
                        // Where it stands, and how big it is: a card clear of
                        // the screen's sides and foot at half the screen, all
                        // of it in sight; flush with them drawn up, and taller
                        // than the window lets it be drawn past the top, so no
                        // gap opens under it.
                        .layout { measurable, constraints ->
                            val edge = side
                            val card = measurable.measure(
                                Constraints.fixed((constraints.maxWidth - 2 * edge).coerceAtLeast(0), tall),
                            )
                            layout(constraints.maxWidth, constraints.maxHeight) {
                                card.place(edge, state.top.let { if (it.isNaN()) window else it.roundToInt() })
                            }
                        }
                        .nestedScroll(state.nested)
                        .draggable(
                            rememberDraggableState { state.drag(it) },
                            Orientation.Vertical,
                            onDragStopped = { state.let(it) },
                        )
                        .menuGlassSource(sheetGlass)
                        .glassOf(
                            GlassLooks.sheet, under, dark, shape, ground = opaque,
                            moving = {
                                behind.intValue
                                state.top
                            },
                            // Flush and opaque, it is no glass: no rim along
                            // the screen's edges.
                            rim = { 1f - state.flush() },
                        )
                        .drawBehind {
                            val a = state.flush()
                            if (a > 0f) drawRect(opaque, alpha = a)
                        },
                ) {
                    Box(
                        Modifier
                            .align(Alignment.CenterHorizontally)
                            .padding(top = 8.dp, bottom = 10.dp)
                            .size(width = 36.dp, height = 5.dp)
                            .clip(CircleShape)
                            .background(handle)
                            .clearAndSetSemantics {},
                    )
                    CompositionLocalProvider(LocalMenuGlass provides sheetGlass) {
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .weight(1f)
                                // Drawn past the top, the sheet stretches and its
                                // list does not: the list's end stays its end.
                                .layout { measurable, constraints ->
                                    val stretch = over
                                    val list = measurable.measure(
                                        constraints.copy(
                                            minHeight = (constraints.minHeight - stretch).coerceAtLeast(0),
                                            maxHeight = (constraints.maxHeight - stretch).coerceAtLeast(0),
                                        ),
                                    )
                                    layout(constraints.maxWidth, constraints.maxHeight) { list.place(0, 0) }
                                }
                                .verticalScroll(rememberScrollState())
                                // Its end clear of the navigation bar.
                                .padding(bottom = with(density) { navBottom.toDp() } + 28.dp),
                            content = content,
                        )
                    }
                }
            }
        }
    }
}
