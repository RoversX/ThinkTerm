package com.roversx.thinkterm

import android.os.Build
import android.view.HapticFeedbackConstants
import android.view.View
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.AnimationVector1D
import androidx.compose.animation.core.FastOutLinearInEasing
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.interaction.FocusInteraction
import androidx.compose.foundation.interaction.HoverInteraction
import androidx.compose.foundation.interaction.Interaction
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.Stable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.GraphicsLayerScope
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.util.VelocityTracker
import androidx.compose.ui.input.pointer.util.addPointerInputChange
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.PopupPositionProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sign

/// How an `AppMenu` moves, in one place.
internal object MenuFeel {
    /// It opens from this much of its size, out of the side of it at its
    /// anchor...
    const val GROW_FROM = 0.6f

    /// ...on a spring that runs a little past its size (to about 102%) and
    /// settles in about 0.3 s, fading in faster than it grows, so it is
    /// seen before it springs.
    val open = spring<Float>(dampingRatio = 0.68f, stiffness = 380f)
    val fadeIn = tween<Float>(110)

    /// It closes back into its anchor, quickly and with no bounce.
    val close = tween<Float>(150, easing = FastOutLinearInEasing)
    val fadeOut = tween<Float>(130)

    /// The lit row's wash going to another: its leading edge ahead, its
    /// trailing edge catching up, so it draws out between the two rows and
    /// gathers again on the new one, as a drop would.
    val lead = spring<Float>(dampingRatio = 0.8f, stiffness = 900f)
    val trail = spring<Float>(dampingRatio = 0.82f, stiffness = 480f)

    /// The wash under a finger, and under a pointer or focus.
    const val PRESSED = 0.12f
    const val HOVERED = 0.07f

    /// How far the menu draws out along a finger's way: by 3% of its
    /// height at most, at 1600 dp a second or faster...
    const val FLOW = 0.03f
    const val FLOW_SPEED = 1600f

    /// ...and how far it reaches after a finger gone past its edge: half of
    /// 16 dp with the finger 48 dp out, never all of it.
    val PULL: Dp = 16.dp
    val PULL_HALF: Dp = 48.dp

    /// Following a finger's speed; reaching after it past an edge, at once
    /// and without a wobble; and settling back, with a wobble, once the
    /// finger stops, comes back over the menu or lets go.
    val follow = spring<Float>(dampingRatio = 0.6f, stiffness = 500f)
    val reach = spring<Float>(dampingRatio = 1f, stiffness = 1500f)
    val settle = spring<Float>(dampingRatio = 0.42f, stiffness = 380f)
}

/// The open menu's rows, for its `AppMenuItem`s to join.
internal val LocalMenuRows = staticCompositionLocalOf<MenuRows?> { null }

/// An open menu's rows, and what lights them and moves the menu: the row
/// under a finger, a pointer or focus; the one wash that shows it, flowing
/// from row to row; a tick under the finger as it comes to another row;
/// and how far the menu gives as the finger draws over it. All of it moves
/// in drawing -- read in draw and layer blocks -- so the menu is neither
/// composed nor laid out again for it.
@Stable
internal class MenuRows(
    private val scope: CoroutineScope,
    private val view: View,
    private val density: Density,
    private val scroll: ScrollState,
) {
    /// A row (`AppMenuItem`): where it is, and what choosing it does.
    class Item {
        var coordinates: LayoutCoordinates? = null
        var enabled = true
        var onClick: () -> Unit = {}
    }

    private val items = ArrayList<Item>()

    /// The popup's root, where a finger is followed (`menuGestures`), and
    /// the rows' column, where the wash is drawn (`drawWash`).
    var root: LayoutCoordinates? = null
    var column: LayoutCoordinates? = null

    private var touched: Item? = null
    private var ticked: Item? = null
    private var hovered: Item? = null
    private var focused: Item? = null
    private var lit: Item? = null
    private var litTop = 0f
    private var litBottom = 0f

    private val top = Animatable(0f)
    private val bottom = Animatable(0f)
    private val wash = Animatable(0f)

    private val flow = Animatable(0f)
    private val pullX = Animatable(0f)
    private val pullY = Animatable(0f)
    private var reachX = 0f
    private var reachY = 0f
    private var relax: Job? = null

    /// Whether the menu is longer than it shows: a finger drawn over it
    /// scrolls it then, rather than lighting rows.
    val scrolls: Boolean get() = scroll.maxValue > 0

    fun add(item: Item) {
        items += item
    }

    fun remove(item: Item) {
        items -= item
        if (touched === item) touched = null
        if (hovered === item) hovered = null
        if (focused === item) focused = null
        if (lit === item) light()
    }

    /// A row's pointer and focus coming and going.
    fun interaction(item: Item, interaction: Interaction) {
        when (interaction) {
            is HoverInteraction.Enter -> hovered = item
            is HoverInteraction.Exit -> if (hovered === item) hovered = null else return
            is FocusInteraction.Focus -> focused = item
            is FocusInteraction.Unfocus -> if (focused === item) focused = null else return
            else -> return
        }
        light()
    }

    /// A finger down on the menu: the row under it lit at once.
    fun press(position: Offset) {
        touched = itemAt(position)?.takeIf { it.enabled }
        ticked = touched
        light()
    }

    /// A finger drawn over the menu (`area`: the menu in the root, as laid
    /// out rather than as drawn). The row under it is lit, with a tick as it
    /// comes to another; between rows (a line, a heading) and off the menu
    /// none is, as lifting the finger there chooses none. The menu draws out
    /// along the finger's way, the faster the more, and reaches after it
    /// past an edge.
    fun drag(position: Offset, area: Rect, velocity: Velocity) {
        val next = rowUnder(position, area)
        if (next !== touched) {
            // No tick for coming back to the row just left (over a line).
            if (next != null && next !== ticked) {
                tick()
                ticked = next
            }
            touched = next
            light()
        }
        val pastX = when {
            position.x < area.left -> position.x - area.left
            position.x > area.right -> position.x - area.right
            else -> 0f
        }
        val pastY = when {
            position.y < area.top -> position.y - area.top
            position.y > area.bottom -> position.y - area.bottom
            else -> 0f
        }
        reachX = pull(pullX, reachX, reach(pastX))
        reachY = pull(pullY, reachY, reach(pastY))
        val speed = velocity.y / density.density
        scope.launch { flow.animateTo((speed / MenuFeel.FLOW_SPEED).coerceIn(-1f, 1f) * MenuFeel.FLOW, MenuFeel.follow) }
        // A finger held still sends nothing: the menu settles of itself.
        relax?.cancel()
        relax = scope.launch {
            delay(64)
            flow.animateTo(0f, MenuFeel.settle)
        }
    }

    /// The finger lifted at `position` after drawing over the menu: the row
    /// under it chosen, if it is on one.
    fun choose(position: Offset, area: Rect) {
        rowUnder(position, area)?.onClick?.invoke()
    }

    /// The rows' column placed again (laid out anew, or scrolled): the wash
    /// kept on its row, if that row has moved.
    fun placed() {
        if (lit != null) light()
    }

    /// The finger gone: nothing lit for it, and the menu settling back.
    fun letGo() {
        touched = null
        ticked = null
        light()
        relax?.cancel()
        reachX = 0f
        reachY = 0f
        scope.launch { flow.animateTo(0f, MenuFeel.settle) }
        scope.launch { pullX.animateTo(0f, MenuFeel.settle) }
        scope.launch { pullY.animateTo(0f, MenuFeel.settle) }
    }

    /// The wash, behind the rows in their column: the lit row's height, its
    /// width less 6 dp each side, as round as the menu less those 6 dp (so
    /// the two curves run together at its corners); drawn out between two
    /// rows, a little narrower for it.
    fun drawWash(scope: DrawScope, ink: Color) {
        val alpha = wash.value
        if (alpha <= 0f) return
        val top = top.value
        val height = bottom.value - top
        if (height <= 0f) return
        with(scope) {
            val drawn = (height - (litBottom - litTop)).coerceAtLeast(0f)
            val side = 6.dp.toPx() + min(3.dp.toPx(), drawn * 0.05f)
            drawRoundRect(
                ink.copy(alpha = alpha),
                topLeft = Offset(side, top),
                size = Size(size.width - 2 * side, height),
                cornerRadius = CornerRadius(min(20.dp.toPx(), height / 2)),
            )
        }
    }

    /// The menu as it gives, in its layer: drawn out along its height by
    /// the finger's speed and toward a finger past an edge, the far edge
    /// kept where it is, and a little narrower across for it.
    fun deform(layer: GraphicsLayerScope) {
        val width = layer.size.width
        val height = layer.size.height
        if (width <= 0f || height <= 0f) return
        val alongY = flow.value * height + pullY.value
        val alongX = pullX.value
        val y = abs(alongY) / height
        val x = abs(alongX) / width
        layer.scaleY = 1f + y - 0.3f * x
        layer.scaleX = 1f + x - 0.3f * y
        layer.translationY = alongY / 2
        layer.translationX = alongX / 2
    }

    /// Reads what `deform` goes by, for the menu's glass to be drawn again
    /// as the menu gives (`glassOf`'s `moving`).
    fun moving() {
        flow.value
        pullX.value
        pullY.value
    }

    /// Moves the wash to the row it is for now: under the finger, else
    /// under the pointer, else focused. It slides from where it is if it
    /// shows, and comes up where it goes if not; on the same row, it follows
    /// the row if that has moved.
    private fun light() {
        val next = touched ?: hovered?.takeIf { it.enabled } ?: focused?.takeIf { it.enabled }
        val level = if (next != null && next === touched) MenuFeel.PRESSED else MenuFeel.HOVERED
        val bounds = next?.let { boundsOf(it) }
        if (bounds == null) {
            lit = null
            if (wash.targetValue != 0f) scope.launch { wash.animateTo(0f, tween(160)) }
            return
        }
        if (next === lit && bounds.top == litTop && bounds.bottom == litBottom) {
            if (wash.targetValue != level) scope.launch { wash.animateTo(level, tween(90)) }
            return
        }
        lit = next
        litTop = bounds.top
        litBottom = bounds.bottom
        if (wash.value < 0.02f) {
            scope.launch { top.snapTo(bounds.top) }
            scope.launch { bottom.snapTo(bounds.bottom) }
            scope.launch { wash.animateTo(level, tween(70)) }
        } else {
            val down = bounds.top > top.value
            scope.launch { top.animateTo(bounds.top, if (down) MenuFeel.trail else MenuFeel.lead) }
            scope.launch { bottom.animateTo(bounds.bottom, if (down) MenuFeel.lead else MenuFeel.trail) }
            scope.launch { wash.animateTo(level, tween(120)) }
        }
    }

    /// The row a finger at `position` is on: an enabled one, on the menu.
    private fun rowUnder(position: Offset, area: Rect): Item? =
        if (area.contains(position)) itemAt(position)?.takeIf { it.enabled } else null

    /// The row under `position` in the root, as drawn: what the finger is
    /// on, where the menu gives.
    private fun itemAt(position: Offset): Item? {
        val root = root?.takeIf { it.isAttached } ?: return null
        return items.firstOrNull { item ->
            val at = item.coordinates?.takeIf { it.isAttached } ?: return@firstOrNull false
            root.localBoundingBoxOf(at).contains(position)
        }
    }

    /// A row's bounds in the rows' column.
    private fun boundsOf(item: Item): Rect? {
        val column = column?.takeIf { it.isAttached } ?: return null
        val at = item.coordinates?.takeIf { it.isAttached } ?: return null
        return column.localBoundingBoxOf(at, clipBounds = false)
    }

    /// Moves `axis` toward reaching `to` (from `was`): after the finger, or
    /// back with a wobble once it is over the menu again; nothing while the
    /// finger stays over it. Returns the new aim.
    private fun pull(axis: Animatable<Float, AnimationVector1D>, was: Float, to: Float): Float {
        if (to != was) scope.launch { axis.animateTo(to, if (to == 0f) MenuFeel.settle else MenuFeel.reach) }
        return to
    }

    /// How far the menu reaches after a finger `past` its edge.
    private fun reach(past: Float): Float {
        if (past == 0f) return 0f
        val full = with(density) { MenuFeel.PULL.toPx() }
        val half = with(density) { MenuFeel.PULL_HALF.toPx() }
        return sign(past) * full * abs(past) / (abs(past) + half)
    }

    /// The tick under the finger as it comes to another row, as a list's
    /// held row gives one passing another (`Reorder`).
    private fun tick() {
        view.performHapticFeedback(
            if (Build.VERSION.SDK_INT >= 34) HapticFeedbackConstants.SEGMENT_FREQUENT_TICK else HapticFeedbackConstants.CLOCK_TICK,
        )
    }
}

/// A finger on an open menu, followed from the popup's root -- the menu
/// and `margin` round it. A tap goes to its row as ever. Drawn over the
/// menu, the finger lights the row under it, and lifting it chooses that
/// row (`MenuRows`); where the menu is longer than it shows, it scrolls
/// instead. Down on the margin it is down outside the menu, and dismisses
/// it; on a closing menu it is nothing, so no row is chosen twice.
internal fun Modifier.menuGestures(
    rows: MenuRows,
    margin: Dp,
    closing: () -> Boolean,
    onOutside: () -> Unit,
): Modifier = onPlaced { rows.root = it }.pointerInput(rows) {
    val inset = margin.toPx()
    awaitEachGesture {
        val down = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
        val area = Rect(inset, inset, size.width - inset, size.height - inset)
        if (closing()) {
            down.consume()
            return@awaitEachGesture
        }
        if (!area.contains(down.position)) {
            down.consume()
            onOutside()
            return@awaitEachGesture
        }
        rows.press(down.position)
        val tracker = VelocityTracker()
        tracker.addPointerInputChange(down)
        var drawing = false
        try {
            while (true) {
                val change = awaitPointerEvent(PointerEventPass.Initial).changes.firstOrNull { it.id == down.id } ?: break
                if (!change.pressed) {
                    // Lifted from drawing: the row under it, taken from its
                    // own tap, which this is not -- unless the menu has
                    // begun to close meanwhile.
                    if (drawing) {
                        change.consume()
                        if (!closing()) rows.choose(change.position, area)
                    }
                    break
                }
                tracker.addPointerInputChange(change)
                if (!drawing) {
                    if ((change.position - down.position).getDistance() < viewConfiguration.touchSlop) continue
                    if (rows.scrolls) break
                    drawing = true
                }
                // Taken from the rows (their taps give up) and the scroller.
                change.consume()
                rows.drag(change.position, area, tracker.calculateVelocity())
            }
        } finally {
            rows.letGo()
        }
    }
}

/// Where an `AppMenu` goes, as Material puts its dropdowns: from its
/// anchor's start edge, or its end edge if that keeps it on the window;
/// under the anchor, or over it if it does not fit under, `gap` from it;
/// and off the sides of what of the window is seen by `side`, and off its
/// top and bottom by `end`. The anchor may be other bounds than the
/// popup's own (`around`), the + of the chat's field placing its menu by
/// the field's whole card. The popup is the menu with `margin` round it --
/// room for its shadow, and for it to give -- so it goes that much further
/// out. Where the menu lands gives the point it grows from (`origin`): the
/// side of it at the popup's own anchor.
internal class MenuPlacement(
    private val margin: Int,
    private val side: Int,
    private val end: Int,
    private val gap: Int,
    private val origin: MutableState<TransformOrigin>,
    /// What of the window is seen, in the anchor's coordinates (the
    /// window's): Compose gives only its size, and the status bar takes
    /// the window's top, so a menu by the foot would stand that much too
    /// high. Null: the size alone, from the window's corner.
    private val shown: () -> IntRect?,
    private val around: () -> IntRect?,
) : PopupPositionProvider {
    override fun calculatePosition(
        anchorBounds: IntRect,
        windowSize: IntSize,
        layoutDirection: LayoutDirection,
        popupContentSize: IntSize,
    ): IntOffset {
        val seen = shown() ?: IntRect(0, 0, windowSize.width, windowSize.height)
        val anchor = around() ?: anchorBounds
        val width = popupContentSize.width - 2 * margin
        val height = popupContentSize.height - 2 * margin
        val ltr = layoutDirection == LayoutDirection.Ltr
        val firstX = seen.left + side
        val lastX = seen.right - side - width
        val x = listOf(
            if (ltr) anchor.left else anchor.right - width,
            if (ltr) anchor.right - width else anchor.left,
        ).firstOrNull { it in firstX..lastX } ?: (if (ltr) anchor.left else anchor.right - width).coerceIn(firstX, max(firstX, lastX))
        val firstY = seen.top + end
        val lastY = seen.bottom - end - height
        val y = listOf(anchor.bottom + gap, anchor.top - gap - height, lastY)
            .firstOrNull { it in firstY..lastY } ?: (anchor.bottom + gap).coerceIn(firstY, max(firstY, lastY))
        origin.value = growsFrom(anchorBounds, IntRect(x, y, x + width, y + height))
        return IntOffset(x - margin, y - margin)
    }

    /// The middle of the menu's side along its anchor, as a fraction of
    /// the menu: its top or bottom edge, across from where the two meet.
    private fun growsFrom(anchor: IntRect, menu: IntRect): TransformOrigin {
        val x = when {
            menu.left >= anchor.right -> 0f
            menu.right <= anchor.left -> 1f
            menu.width == 0 -> 0f
            else -> ((max(anchor.left, menu.left) + min(anchor.right, menu.right)) / 2 - menu.left).toFloat() / menu.width
        }
        val y = when {
            menu.top >= anchor.bottom -> 0f
            menu.bottom <= anchor.top -> 1f
            menu.height == 0 -> 0f
            else -> ((max(anchor.top, menu.top) + min(anchor.bottom, menu.bottom)) / 2 - menu.top).toFloat() / menu.height
        }
        return TransformOrigin(x, y)
    }
}
