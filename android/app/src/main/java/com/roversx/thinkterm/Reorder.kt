package com.roversx.thinkterm

import android.os.Build
import android.view.HapticFeedbackConstants
import android.view.View
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollDispatcher
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.input.pointer.PointerInputScope
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.findRootCoordinates
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/// A row picked up, and the siblings it moves among: a project among its
/// Space's ("p:" + the Space), a thread among its project's unpinned
/// threads ("t:" + the project).
internal data class Carried(val kind: String, val id: String, val group: String)

/// A Space's rows put in another order by hand, as on the desktop's
/// sidebar. A long press is still the row's menu, which opens as ever;
/// moving on from there, the menu goes and the row comes up under the
/// finger, the others making room as it passes them; let go, it stays
/// where it landed and the server is told. Before the long press a move is
/// a scroll. A row moves only among its siblings: let go past the first or
/// the last, it is first or last.
///
/// One per Space's list: the rows say where they are (`row`), the list
/// says which are siblings (`siblings`) and draws them in `ordered`'s
/// order, the picked-up one as a gap, and `Ghost` over them.
internal class Reorder(
    private val model: TerminalModel,
    private val scope: CoroutineScope,
    private val view: View,
) {
    /// A row a press can pick up: where the row is, and for a project the
    /// whole of it with its threads, which is what makes room as one.
    private class Placed(val kind: String, val id: String, val group: String) {
        var row: LayoutCoordinates? = null
        var block: LayoutCoordinates? = null
    }

    /// The siblings of a row as the list shows them, in order, and every
    /// one of them, shown or not; null for a row that does not move. Set
    /// by the list as it is drawn.
    var siblings: (kind: String, id: String) -> Pair<List<String>, List<String>>? = { _, _ -> null }

    /// The edges where the list scrolls on its own under a held row: the
    /// bars over it, top and bottom, from the window's edges, and how far
    /// in from them it starts, in px; and how fast it goes at most, px a
    /// second.
    var edges = Edges(0f, 0f, 0f, 0f)

    internal data class Edges(val top: Float, val bottom: Float, val zone: Float, val speed: Float)

    private val placed = HashMap<String, Placed>()
    /// The list's rows, all in one place, under the finger.
    private var area: LayoutCoordinates? = null

    /// What the hand holds now.
    var carried by mutableStateOf<Carried?>(null)
        private set

    /// Its siblings as they stand now, the held one where it would land.
    private var draft by mutableStateOf<List<String>>(emptyList())

    /// Where the held row is drawn, in the list's coordinates, and its size.
    var ghost by mutableStateOf(Rect.Zero)
        private set
    private var ghostTop by mutableFloatStateOf(0f)
    val ghostY: Float get() = ghostTop

    /// Let go, the order kept on show until the list's own says the server
    /// took it -- or refused it, after a while.
    private data class Held(val group: String, val order: List<String>, val before: List<String>)

    private var held by mutableStateOf<Held?>(null)

    // The drag, apart from what is drawn.
    private var picked: List<String> = emptyList()
    private var every: List<String> = emptyList()
    private var heights: Map<String, Float> = emptyMap()
    private var spanTop = 0f
    private var grab = 0f
    private var fingerY = 0f
    private var scrolling: Job? = null

    val dispatcher = NestedScrollDispatcher()
    private val noScroll = object : NestedScrollConnection {}

    /// The list's rows: under the finger, and scrolled while a row is held
    /// near an edge.
    fun area(): Modifier = Modifier
        .onPlaced { area = it }
        .nestedScroll(noScroll, dispatcher)
        .pointerInput(this) { track() }

    /// A row that can be picked up: where it is, and a gap while it is
    /// held.
    fun row(kind: String, id: String, group: String): Modifier = Modifier
        .onPlaced { at(kind, id, group).row = it }
        .graphicsLayer { alpha = if (carried?.let { it.kind == kind && it.id == id } == true) 0f else 1f }

    /// A row's moves up and down for a screen reader, on the row's own
    /// node (`HomeRow`'s `rowModifier`), the one it lands on.
    fun moves(kind: String, id: String, group: String): Modifier = Modifier
        .semantics {
            val (shown) = siblings(kind, id) ?: return@semantics
            val n = shown.indexOf(id)
            if (n < 0 || shown.size < 2) return@semantics
            customActions = listOfNotNull(
                if (n > 0) CustomAccessibilityAction(tr("move.up")) { step(kind, id, group, -1) } else null,
                if (n < shown.size - 1) CustomAccessibilityAction(tr("move.down")) { step(kind, id, group, 1) } else null,
            )
        }

    /// A project's row and its threads, which make room as one.
    fun block(id: String, group: String): Modifier = Modifier.onPlaced { at("project", id, group).block = it }

    fun forget(kind: String, id: String) {
        placed.remove("$kind:$id")
    }

    fun isCarried(kind: String, id: String) = carried?.let { it.kind == kind && it.id == id } == true

    private fun at(kind: String, id: String, group: String): Placed =
        placed["$kind:$id"]?.takeIf { it.group == group } ?: Placed(kind, id, group).also { placed["$kind:$id"] = it }

    /// `items` in the order on show: as the hand has them while one is
    /// held, as it left them until the server says, as they are otherwise.
    /// Only the siblings in play change places, in the places they hold.
    fun <T> ordered(group: String, items: List<T>, id: (T) -> String): List<T> {
        val now = held
        val order = when {
            carried?.group == group -> draft
            now != null && now.group == group && items.map(id).filter { it in now.order } == now.before -> now.order
            else -> return items
        }
        val byId = items.associateBy(id)
        val members = order.filter { it in byId }
        val inPlay = members.toSet()
        val next = members.iterator()
        return items.map { if (id(it) in inPlay) byId.getValue(next.next()) else it }
    }

    // MARK: the hand

    private suspend fun PointerInputScope.track() = awaitEachGesture {
        val down = awaitFirstDown(requireUnconsumed = false)
        val row = pickAt(down.position) ?: return@awaitEachGesture
        // Held still as long as a long press: the row's own long press
        // has opened its menu. Moved before that, it was a scroll.
        var at = down.position
        val ended = withTimeoutOrNull(viewConfiguration.longPressTimeoutMillis) {
            var over = false
            while (!over) {
                val change = awaitPointerEvent().changes.firstOrNull { it.id == down.id }
                over = change == null || !change.pressed || (change.position - down.position).getDistance() > viewConfiguration.touchSlop
                if (change != null) at = change.position
            }
            true
        }
        if (ended != null) return@awaitEachGesture
        // Let go where it is, the menu stays; moved on, the row comes up.
        while (true) {
            val change = awaitPointerEvent().changes.firstOrNull { it.id == down.id } ?: return@awaitEachGesture
            if (!change.pressed) return@awaitEachGesture
            change.consume()
            if ((change.position - at).getDistance() > viewConfiguration.touchSlop) {
                at = change.position
                break
            }
        }
        if (!begin(row, at)) return@awaitEachGesture
        try {
            while (true) {
                val change = awaitPointerEvent().changes.firstOrNull { it.id == down.id } ?: break
                if (!change.pressed) {
                    drop()
                    break
                }
                change.consume()
                fingerY = change.position.y
                follow()
            }
        } finally {
            // Taken away (the list gone, the touch cancelled): back as it was.
            if (carried != null) cancel()
        }
    }

    /// The row under a press: a thread before the project it is in.
    private fun pickAt(point: Offset): Placed? {
        val area = area?.takeIf { it.isAttached } ?: return null
        fun under(p: Placed): Boolean {
            val row = p.row?.takeIf { it.isAttached } ?: return false
            return area.localBoundingBoxOf(row, clipBounds = false).contains(point)
        }
        return placed.values.firstOrNull { it.kind == "thread" && under(it) }
            ?: placed.values.firstOrNull { it.kind == "project" && under(it) }
    }

    private fun begin(row: Placed, at: Offset): Boolean {
        val area = area?.takeIf { it.isAttached } ?: return false
        val (shown, all) = siblings(row.kind, row.id) ?: return false
        if (shown.size < 2 || row.id !in shown) return false
        val rowCoords = row.row?.takeIf { it.isAttached } ?: return false
        val box = area.localBoundingBoxOf(rowCoords, clipBounds = false)
        // Each sibling's height, a held project's its row's alone: its
        // threads fold away while it is carried.
        val tops = HashMap<String, Float>()
        heights = shown.associateWith { id ->
            val p = placed["${row.kind}:$id"]
            val coords = (if (row.kind == "project" && id != row.id) p?.block else p?.row)?.takeIf { it.isAttached }
            if (coords == null) {
                0f
            } else {
                val r = area.localBoundingBoxOf(coords, clipBounds = false)
                tops[id] = r.top
                r.height
            }
        }
        // A project's own block starts at its row.
        tops[row.id] = box.top
        spanTop = tops.values.minOrNull() ?: box.top
        picked = shown
        every = all
        grab = at.y - box.top
        fingerY = at.y
        ghost = box
        ghostTop = box.top
        draft = shown
        held = null
        carried = Carried(row.kind, row.id, row.group)
        view.performHapticFeedback(HapticFeedbackConstants.GESTURE_START)
        scrolling = scope.launch { scrollNearEdges() }
        return true
    }

    /// The held row under the finger, kept among its siblings, and they
    /// making room as its middle passes theirs.
    private fun follow() {
        val held = carried ?: return
        val own = heights[held.id] ?: return
        val total = draft.sumOf { (heights[it] ?: 0f).toDouble() }.toFloat()
        // Drawn kept among them; landing where the finger is, so past the
        // first or the last it is first or last.
        val want = fingerY - grab
        ghostTop = want.coerceIn(spanTop, (spanTop + total - own).coerceAtLeast(spanTop))
        val middle = want + own / 2
        var y = spanTop
        var landing = 0
        for (id in draft) {
            val h = heights[id] ?: 0f
            if (id != held.id && y + h / 2 < middle) landing++
            y += h
        }
        val next = draft.filter { it != held.id }.toMutableList().apply { add(landing, held.id) }
        if (next != draft) {
            draft = next
            view.performHapticFeedback(
                if (Build.VERSION.SDK_INT >= 34) HapticFeedbackConstants.SEGMENT_FREQUENT_TICK else HapticFeedbackConstants.CLOCK_TICK,
            )
        }
    }

    /// Near the bars, the list scrolls on under the held row, faster the
    /// closer it is to them.
    private suspend fun scrollNearEdges() {
        var last = withFrameNanos { it }
        while (scope.isActive && carried != null) {
            val now = withFrameNanos { it }
            val seconds = (now - last) / 1e9f
            last = now
            val area = area?.takeIf { it.isAttached } ?: continue
            val y = area.localToRoot(Offset(0f, fingerY)).y
            val height = area.findRootCoordinates().size.height
            val (top, bottom, zone, speed) = edges
            val pull = when {
                y < top + zone -> -((top + zone - y) / zone).coerceAtMost(1f)
                y > height - bottom - zone -> ((y - (height - bottom - zone)) / zone).coerceAtMost(1f)
                else -> 0f
            }
            if (pull == 0f || zone <= 0f) continue
            // As a finger's drag would: up to see what is below.
            val used = dispatcher.dispatchPostScroll(Offset.Zero, Offset(0f, -pull * speed * seconds), NestedScrollSource.UserInput)
            if (used.y != 0f) {
                fingerY -= used.y
                follow()
            }
        }
    }

    private fun drop() {
        val held = carried ?: return
        val order = draft
        end()
        if (order != picked) {
            send(held, order, picked, every)
            view.performHapticFeedback(HapticFeedbackConstants.GESTURE_END)
        }
    }

    private fun cancel() {
        end()
    }

    private fun end() {
        scrolling?.cancel()
        scrolling = null
        carried = null
        draft = emptyList()
    }

    /// One place up or down, for a screen reader.
    private fun step(kind: String, id: String, group: String, by: Int): Boolean {
        if (carried != null) return false
        val (shown, all) = siblings(kind, id) ?: return false
        val n = shown.indexOf(id)
        val to = n + by
        if (n < 0 || to !in shown.indices) return false
        val order = shown.toMutableList().apply { add(to, removeAt(n)) }
        send(Carried(kind, id, group), order, shown, all)
        return true
    }

    /// Tell the server, as the desktop does: before the sibling after it
    /// on show, or -- last on show -- straight after the one before it,
    /// so the ones not on show keep their places.
    private fun send(row: Carried, order: List<String>, before: List<String>, all: List<String>) {
        val n = order.indexOf(row.id)
        val anchor = if (n < order.size - 1) {
            order[n + 1]
        } else {
            val after = all.indexOf(order[n - 1])
            all.drop(after + 1).firstOrNull { it != row.id }
        }
        val kept = Held(row.group, order, before)
        held = kept
        model.moveRow(row.kind, row.id, anchor)
        scope.launch {
            delay(HELD_FOR_MS)
            if (held === kept) held = null
        }
    }

    private companion object {
        /// How long a dropped order shows with no word from the server.
        const val HELD_FOR_MS = 4000L
    }
}
