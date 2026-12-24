package com.roversx.thinkterm

import android.os.Build
import android.view.HapticFeedbackConstants
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.AnimationVector2D
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.VectorConverter
import androidx.compose.animation.core.spring
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Keyboard
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.composed
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.layout.positionInParent
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.round
import androidx.compose.ui.unit.sp
import androidx.compose.ui.unit.toSize
import com.kyant.backdrop.backdrops.layerBackdrop
import com.kyant.backdrop.backdrops.rememberLayerBackdrop
import kotlin.math.abs
import kotlinx.coroutines.launch

/// The key bar as the user wants it, in Settings: one row or two, and the
/// bar itself on the terminal's colour to arrange by hand -- a key held
/// and dragged to its place, or off the bar to take it away, or tapped and
/// stepped along -- with every key there is below it, a tap putting one on
/// the bar or taking it off, a hold carrying it to its place. Each change
/// is the bar's at once. As ios/Sources/KeyBarEditor.swift.
@Composable
internal fun KeyBarEditor(model: TerminalModel?, columns: Int? = null, onBack: () -> Unit) {
    val context = LocalContext.current
    val view = LocalView.current
    val density = LocalDensity.current
    val settings = AppSettings.get(context)
    val store = remember(context) { SnippetStore.get(context) }
    val snippets = store.items
    // Reading the tag subscribes the page: a language change relabels it.
    AppLanguage.tag
    val two = settings.keyBarRows == 2
    val count = columns ?: KeyBarLayout.columns(androidx.compose.ui.platform.LocalConfiguration.current.screenWidthDp)
    val rows = KeyBarLayout.known(settings.keyBar(two, count)) { KeyCaps.cap(it, snippets) != null }
    val carry = remember { KeyCarry() }
    val scrolls = remember { listOf(ScrollState(0), ScrollState(0)) }
    var picked by remember { mutableStateOf<KeySpot?>(null) }
    var asksReset by remember { mutableStateOf(false) }
    var origin by remember { mutableStateOf(Offset.Zero) }
    // The bar drawn as it is under a terminal: on the one open, else on
    // the chosen scheme's background.
    val background = model?.background ?: Schemes.background(settings.schemeName) ?: Color(0xFF1C1C1C)

    // What the hand reads as it moves: the bar as it stands now.
    val current by rememberUpdatedState(rows)
    val currentTwo by rememberUpdatedState(two)
    val currentSnippets by rememberUpdatedState(snippets)

    LaunchedEffect(two) {
        picked = null
        scrolls.forEach { it.scrollTo(0) }
    }

    fun keep(next: List<List<String>>) {
        if (next == current) return
        if (next.flatten().any { it.startsWith("snippet:") }) store.keep()
        settings.setKeyBar(currentTwo, next)
    }

    /// The rows without the key in the hand, where it is taken from.
    fun without(c: KeyCarry.Carried?): List<List<String>> =
        c?.from?.let { KeyBarLayout.removing(current, it) } ?: current

    /// Where the key in the hand would land with the finger at [at]: among
    /// the keys of the row it is over, or nowhere, off the bar.
    fun target(at: Offset, base: List<List<String>>): KeySpot? {
        val bar = carry.bar
        if (bar.isEmpty) return null
        val (mx, my) = with(density) { 24.dp.toPx() to 40.dp.toPx() }
        if (at.x < bar.left - mx || at.x > bar.right + mx || at.y < bar.top - my || at.y > bar.bottom + my) return null
        val r = if (currentTwo && abs(at.y - carry.rows[1].center.y) < abs(at.y - carry.rows[0].center.y)) 1 else 0
        val middles = keySlots(base, currentSnippets).getOrNull(r).orEmpty().map { carry.keys[it.id]?.center?.x ?: Float.MAX_VALUE }
        return KeySpot(r, KeyBarLayout.landing(at.x, middles))
    }

    fun lift(at: Offset): Boolean {
        val bar = current
        // Only where the row shows its keys: one scrolled out of sight lies
        // under the buttons beside the bar, or off the screen.
        val slop = with(density) { 6.dp.toPx() }
        keySlots(bar, currentSnippets).forEachIndexed { r, row ->
            if (!carry.rows[r].contains(at)) return@forEachIndexed
            row.forEachIndexed { i, slot ->
                val rect = carry.keys[slot.id]
                // A line is thinner than a finger.
                if (rect != null && (if (slot is KeySlot.Line) rect.inflate(slop) else rect).contains(at)) {
                    val gap = if (currentTwo) null else with(density) { rect.width.toDp() }
                    carry.carried = KeyCarry.Carried(bar[r][i], KeySpot(r, i), true, KeySpot(r, i), at, at - rect.center, rect.size, gap)
                    return true
                }
            }
        }
        if (!carry.listArea.contains(at)) return false
        for ((id, rect) in carry.list) {
            if (!rect.contains(at)) continue
            // Only what the list shows: a key on the bar is not in it.
            if (id != KeyBarLayout.LINE && KeyBarLayout.find(id, bar) != null) continue
            val gap = if (currentTwo) null else naturalWidth(id, currentSnippets)
            // It leaves its line as a key, under the finger.
            val size = with(density) { Size(naturalWidth(id, currentSnippets).coerceAtLeast(40.dp).toPx(), 38.dp.toPx()) }
            val lifted = KeyCarry.Carried(id, null, false, null, at, Offset.Zero, size, gap)
            carry.carried = lifted.copy(to = target(at, without(lifted)))
            return true
        }
        return false
    }

    fun move(at: Offset) {
        val c = carry.carried ?: return
        val to = target(at, without(c))
        if (to != c.to) {
            view.performHapticFeedback(
                if (Build.VERSION.SDK_INT >= 34) HapticFeedbackConstants.SEGMENT_FREQUENT_TICK else HapticFeedbackConstants.CLOCK_TICK,
            )
        }
        carry.carried = c.copy(at = at, to = to)
    }

    fun drop() {
        val c = carry.carried ?: return
        carry.carried = null
        val base = without(c)
        val to = c.to
        when {
            to != null -> keep(KeyBarLayout.inserting(c.id, base, to))
            // Off the bar: one lifted from it comes off; one from the list
            // goes back.
            c.fromBar -> keep(base)
        }
        view.performHapticFeedback(HapticFeedbackConstants.GESTURE_END)
    }

    // Near an end of a row that has more past it, the row scrolls on under
    // the key in the hand, faster the nearer the finger is to the end.
    LaunchedEffect(carry.carried != null) {
        val edge = with(density) { 40.dp.toPx() }
        val fastest = with(density) { 10.dp.toPx() }
        while (carry.carried != null) {
            withFrameNanos { }
            val c = carry.carried ?: break
            val r = c.to?.row ?: continue
            val area = carry.rows[r]
            val scroll = scrolls[r]
            val pull = when {
                c.at.x < area.left + edge && scroll.value > 0 -> -(area.left + edge - c.at.x) / edge
                c.at.x > area.right - edge && scroll.value < scroll.maxValue -> (c.at.x - area.right + edge) / edge
                else -> 0f
            }
            if (pull != 0f) {
                scroll.dispatchRawDelta(pull.coerceIn(-1f, 1f) * fastest)
                move(c.at)
            }
        }
    }

    fun step(spot: KeySpot, to: KeySpot?) {
        val id = current.getOrNull(spot.row)?.getOrNull(spot.index) ?: return
        val base = KeyBarLayout.removing(current, spot)
        if (to == null) {
            keep(base)
            picked = null
        } else {
            val next = KeyBarLayout.inserting(id, base, to)
            keep(next)
            picked = KeyBarLayout.find(id, next)?.takeIf { id != KeyBarLayout.LINE } ?: to.copy(index = to.index.coerceIn(0, next[to.row].size - 1))
        }
    }

    /// A key from the list put on the bar, at the end of the shorter row;
    /// one already there (a second tap while the first one's tile goes)
    /// stays as it is.
    fun add(id: String) {
        if (id != KeyBarLayout.LINE && KeyBarLayout.find(id, current) != null) return
        keep(KeyBarLayout.toggling(id, current))
        picked = null
    }

    val colors = groupedColors()
    GroupedPage(tr("k.keybar"), onBack = onBack, scroll = false, largeTitle = false) {
        Box(
            Modifier
                .fillMaxSize()
                .onGloballyPositioned { origin = it.positionInWindow() }
                .pointerInput(Unit) {
                    // A hold lifts the key under it, from the bar or the list;
                    // from then the finger is the key's alone -- nothing under
                    // it scrolls or is tapped -- until it lets go.
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
                        val held = withTimeoutOrNull(viewConfiguration.longPressTimeoutMillis) {
                            while (true) {
                                val change = awaitPointerEvent(PointerEventPass.Initial).changes.firstOrNull { it.id == down.id }
                                if (change == null || !change.pressed) break
                                if ((change.position - down.position).getDistance() > viewConfiguration.touchSlop) break
                            }
                            false
                        } ?: true
                        if (!held || !lift(down.position + origin)) return@awaitEachGesture
                        picked = null
                        view.performHapticFeedback(HapticFeedbackConstants.GESTURE_START)
                        try {
                            while (true) {
                                val change = awaitPointerEvent(PointerEventPass.Initial).changes.firstOrNull { it.id == down.id }
                                if (change == null || !change.pressed) {
                                    change?.consume()
                                    drop()
                                    break
                                }
                                change.consume()
                                move(change.position + origin)
                            }
                        } finally {
                            // Taken away mid-drag (the page left): nothing moves.
                            carry.carried = null
                        }
                    }
                },
        ) {
            val carried = carry.carried
            val base = without(carried)
            val shown = keySlots(base, snippets).let { slots ->
                val to = carried?.to ?: return@let slots
                slots.mapIndexed { r, row ->
                    if (r != to.row) row
                    else row.toMutableList().apply { add(to.index.coerceIn(0, size), KeySlot.Gap(carried.gap)) }
                }
            }
            Column(Modifier.fillMaxSize()) {
                IosSegments(
                    listOf(tr("k.rows.one"), tr("k.rows.two")),
                    if (two) 1 else 0,
                    Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp),
                ) { settings.keyBarRows = it + 1 }

                EditBar(shown, two, if (carried == null) picked else null, background, carry, scrolls) { spot ->
                    picked = if (picked == spot) null else spot
                    view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                }

                val pickedId = picked?.let { rows.getOrNull(it.row)?.getOrNull(it.index) }
                PickedBar(
                    pickedId?.let { label(it, snippets) },
                    picked.takeIf { pickedId != null },
                    two,
                    picked?.let { rows.getOrNull(it.row)?.size } ?: 0,
                    onLeft = { picked?.let { step(it, it.copy(index = it.index - 1)) } },
                    onRight = { picked?.let { step(it, it.copy(index = it.index + 1)) } },
                    onOtherRow = {
                        picked?.let { step(it, KeySpot(1 - it.row, it.index.coerceAtMost(rows[1 - it.row].size))) }
                    },
                    onRemove = { picked?.let { step(it, null) } },
                )

                Column(
                    Modifier
                        .fillMaxWidth()
                        .weight(1f)
                        .onGloballyPositioned { carry.listArea = it.windowRect() }
                        .verticalScroll(rememberScrollState())
                        .padding(bottom = 32.dp),
                ) {
                    val lifted = carried?.takeIf { !it.fromBar }?.id
                    Text(
                        tr("k.bar.add"),
                        color = colors.primary,
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                        modifier = Modifier.padding(start = 32.dp, end = 32.dp, top = 18.dp),
                    )
                    Text(
                        tr("k.bar.add.foot"),
                        color = colors.secondary,
                        fontSize = 13.sp,
                        modifier = Modifier.padding(start = 32.dp, end = 32.dp, top = 4.dp),
                    )
                    for ((title, ids) in addable(rows, snippets)) {
                        Group(title = title) {
                            for (id in ids) {
                                Choice(id, label(id, snippets), id == lifted, carry) { add(id) }
                            }
                        }
                    }
                    Group(footer = tr("k.keybar.foot")) {
                        GroupRow(onClick = { asksReset = true }) {
                            RowTitle(tr("k.bar.reset"), color = colors.destructive)
                        }
                    }
                }
            }

            // The key in the hand, over everything, where the finger has it.
            if (carried != null) {
                val off = carried.to == null
                val goes = off && carried.fromBar
                val size = with(density) { carried.size.width.toDp() to carried.size.height.toDp() }
                Box(
                    Modifier
                        .offset {
                            (carried.at - carried.grip - origin - Offset(carried.size.width / 2, carried.size.height / 2)).round()
                        }
                        .size(size.first, size.second)
                        .graphicsLayer {
                            scaleX = 1.12f
                            scaleY = 1.12f
                            shadowElevation = 10.dp.toPx()
                            shape = RoundedCornerShape(12.dp)
                            clip = true
                            alpha = if (off && !goes) 0.75f else 1f
                        }
                        .background(if (goes) colors.destructive else background),
                    contentAlignment = Alignment.Center,
                ) {
                    val ink = if (goes) Color.White else Chrome.of(background).ink
                    val arrow = arrowIcon(label(carried.id, snippets))
                    if (carried.id == KeyBarLayout.LINE) {
                        Box(Modifier.size(1.5.dp, 20.dp).background(ink.copy(alpha = 0.6f)))
                    } else if (arrow != null) {
                        Icon(arrow, contentDescription = null, tint = ink, modifier = Modifier.size(18.dp))
                    } else {
                        BasicText(
                            label(carried.id, snippets),
                            style = TextStyle(color = ink, fontSize = 14.sp, fontFamily = FontFamily.Monospace),
                            maxLines = 1,
                            softWrap = false,
                            overflow = TextOverflow.Ellipsis,
                            autoSize = TextAutoSize.StepBased(minFontSize = 9.sp, maxFontSize = 14.sp, stepSize = 0.5.sp),
                            modifier = Modifier.padding(horizontal = 4.dp),
                        )
                    }
                }
            }
        }
    }

    if (asksReset) {
        AlertDialog(
            onDismissRequest = { asksReset = false },
            title = { Text(tr("k.bar.reset.ask")) },
            confirmButton = {
                TextButton(onClick = {
                    settings.setKeyBar(two, null)
                    picked = null
                    asksReset = false
                }) { Text(tr("k.bar.reset"), color = colors.destructive) }
            },
            dismissButton = {
                TextButton(onClick = { asksReset = false }) { Text(tr("cancel")) }
            },
        )
    }
}

/// The key in the hand, and where everything it may land on or be lifted
/// from is, in the window, as last laid out: read as the finger moves.
@Stable
internal class KeyCarry {
    data class Carried(
        val id: String,
        /// Where it stands on the bar, if it does: out of its place while it
        /// is carried.
        val from: KeySpot?,
        /// Lifted from the bar, not the list: let go off the bar, it comes off.
        val fromBar: Boolean,
        /// Where it would land if let go now; null, off the bar.
        val to: KeySpot?,
        /// The finger, and how far from the key's middle it holds it.
        val at: Offset,
        val grip: Offset,
        val size: Size,
        /// The room it takes in a row that scrolls; null, a key's share.
        val gap: Dp?,
    )

    var carried by mutableStateOf<Carried?>(null)
    val keys = HashMap<String, Rect>()
    val list = HashMap<String, Rect>()
    var listArea = Rect.Zero
    val rows = arrayOf(Rect.Zero, Rect.Zero)
    var bar = Rect.Zero
}

private fun LayoutCoordinates.windowRect(): Rect = Rect(positionInWindow(), size.toSize())

/// The groups of keys the bar has not got yet, the line always among them
/// (there may be any number of lines); a group with none left is not
/// shown. A key on the bar comes back here when it is taken off.
private fun addable(rows: List<List<String>>, snippets: List<Snippet>): List<Pair<String, List<String>>> {
    val onBar = rows.flatten().toSet()
    return KeyCaps.barGroups(snippets).mapNotNull { (title, ids) ->
        ids.filter { it == KeyBarLayout.LINE || it !in onBar }.takeIf { it.isNotEmpty() }?.let { title to it }
    }
}

/// What a key says, in the editor's words: a line by its name.
private fun label(id: String, snippets: List<Snippet>): String =
    if (id == KeyBarLayout.LINE) tr("k.line") else KeyCaps.cap(id, snippets)?.label ?: id

/// About as wide as the bar draws a key of one row: its word in the
/// monospace face, and its padding.
private fun naturalWidth(id: String, snippets: List<Snippet>): Dp {
    if (id == KeyBarLayout.LINE) return LINE_WIDTH
    val label = KeyCaps.cap(id, snippets)?.label ?: return 34.dp
    if (label in setOf("←", "↑", "↓", "→")) return 34.dp
    return (8.4.dp * label.length.coerceAtMost(14) + 14.dp).coerceAtLeast(34.dp)
}

/// The bar as the terminal draws it, on the terminal's colour, its keys
/// laid out to be picked and carried: the glass, the keys, the panel's
/// button and the two beside it, which only show.
@Composable
private fun EditBar(
    shown: List<List<KeySlot>>,
    two: Boolean,
    picked: KeySpot?,
    background: Color,
    carry: KeyCarry,
    scrolls: List<ScrollState>,
    onTap: (KeySpot) -> Unit,
) {
    val chrome = Chrome.of(background)
    CompositionLocalProvider(LocalChrome provides chrome) {
        val glass = rememberLayerBackdrop()
        Box(Modifier.fillMaxWidth().background(background)) {
            Box(Modifier.matchParentSize().layerBackdrop(glass).background(background))
            Box(Modifier.padding(vertical = 14.dp)) {
                KeyBarFrame(
                    two = two,
                    glass = glass,
                    alone = false,
                    keys = { EditRows(shown, two, picked, carry, scrolls, onTap) },
                    more = { MoreButton(open = false, size = it, onClick = null) },
                    paste = { PasteButton(it, onClick = null) },
                    side = { height ->
                        SideButton(glass, height, onClick = null) { DesktopIcon("paperclip", size = 19.dp, tint = chrome.ink) }
                        SideButton(glass, height, onClick = null) {
                            Icon(Icons.Outlined.Keyboard, contentDescription = null, tint = chrome.ink, modifier = Modifier.size(20.dp))
                        }
                    },
                )
            }
        }
    }
}

@Composable
private fun RowScope.EditRows(
    shown: List<List<KeySlot>>,
    two: Boolean,
    picked: KeySpot?,
    carry: KeyCarry,
    scrolls: List<ScrollState>,
    onTap: (KeySpot) -> Unit,
) {
    if (!two) {
        Row(
            Modifier
                .weight(1f)
                .fillMaxHeight()
                .onGloballyPositioned {
                    carry.bar = it.windowRect()
                    carry.rows[0] = it.windowRect()
                }
                .fadeAtEnds(scrolls[0])
                .horizontalScroll(scrolls[0])
                .padding(horizontal = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(KEY_GAP),
        ) {
            shown.firstOrNull().orEmpty().forEachIndexed { i, slot ->
                EditSlot(slot, null, KeySpot(0, i), picked, carry, onTap)
            }
        }
    } else {
        Column(
            Modifier
                .weight(1f)
                .onGloballyPositioned { carry.bar = it.windowRect() }
                .padding(vertical = ROWS_PADDING),
        ) {
            for (r in 0..1) {
                val row = shown.getOrNull(r).orEmpty()
                BoxWithConstraints(
                    Modifier
                        .fillMaxWidth()
                        .height(ROW_HEIGHT)
                        .onGloballyPositioned { carry.rows[r] = it.windowRect() },
                ) {
                    val width = keyWidth(row, maxWidth)
                    Row(
                        Modifier
                            .fillMaxSize()
                            .fadeAtEnds(scrolls[r])
                            .horizontalScroll(scrolls[r])
                            .padding(horizontal = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        row.forEachIndexed { i, slot ->
                            EditSlot(slot, width, KeySpot(r, i), picked, carry, onTap)
                        }
                    }
                }
            }
        }
    }
}

/// One place of the bar in the editor: a key or a line that says where it
/// is and slides to where it goes, or the room for the one in the hand.
@Composable
private fun EditSlot(
    slot: KeySlot,
    width: Dp?,
    spot: KeySpot,
    picked: KeySpot?,
    carry: KeyCarry,
    onTap: (KeySpot) -> Unit,
) {
    if (slot is KeySlot.Gap) {
        Spacer(Modifier.width(slot.width ?: width ?: NARROWEST_KEY))
        return
    }
    key(slot.id) {
        DisposableEffect(slot.id) { onDispose { carry.keys.remove(slot.id) } }
        val ring = if (spot == picked) Modifier.border(1.5.dp, LeadBlue, CircleShape) else Modifier
        val place = Modifier
            .onGloballyPositioned { carry.keys[slot.id] = it.windowRect() }
            .animatePlacement()
        when (slot) {
            is KeySlot.Key -> BarKey(
                slot.cap,
                width,
                held = false,
                modifier = place.then(ring).semantics { selected = spot == picked },
                onClick = { onTap(spot) },
            )
            is KeySlot.Line -> Box(
                place
                    .then(ring)
                    .clip(CircleShape)
                    .clickable { onTap(spot) }
                    .semantics { contentDescription = tr("k.line") },
            ) { BarLine() }
            is KeySlot.Gap -> Unit
        }
    }
}

/// The bar's step buttons for the key a tap picked, or what the page is
/// for while none is.
@Composable
private fun PickedBar(
    label: String?,
    spot: KeySpot?,
    two: Boolean,
    rowSize: Int,
    onLeft: () -> Unit,
    onRight: () -> Unit,
    onOtherRow: () -> Unit,
    onRemove: () -> Unit,
) {
    val colors = groupedColors()
    Row(
        Modifier.fillMaxWidth().heightIn(min = 60.dp).padding(horizontal = 16.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (label == null || spot == null) {
            Text(tr("k.bar.hint"), color = colors.secondary, fontSize = 13.sp, lineHeight = 17.sp)
        } else {
            Text(
                label,
                color = colors.primary,
                fontSize = 15.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            StepButton("chevron-left", tr("k.bar.left"), spot.index > 0, colors.primary, onLeft)
            StepButton("chevron-right", tr("k.bar.right"), spot.index < rowSize - 1, colors.primary, onRight)
            if (two) StepButton("chevrons-up-down", tr("k.bar.otherrow"), true, colors.primary, onOtherRow)
            StepButton("trash-2", tr("k.bar.remove"), true, colors.destructive, onRemove)
        }
    }
}

@Composable
private fun StepButton(icon: String, label: String, enabled: Boolean, tint: Color, onClick: () -> Unit) {
    val colors = groupedColors()
    Box(
        Modifier
            .size(44.dp)
            .clip(CircleShape)
            .background(colors.fill)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon(icon, size = 20.dp, tint = if (enabled) tint else colors.tertiary)
    }
}

/// A key the bar has not got, on a line of the list under the bar of its
/// own: what it says on the bar -- an arrow as its icon, a snippet by its
/// words -- and a tap puts it there. Faint while a hold carries it.
@Composable
private fun Choice(id: String, label: String, lifted: Boolean, carry: KeyCarry, onClick: () -> Unit) {
    val colors = groupedColors()
    DisposableEffect(id) { onDispose { carry.list.remove(id) } }
    Box(
        Modifier
            .onGloballyPositioned { carry.list[id] = it.windowRect() }
            .graphicsLayer { alpha = if (lifted) 0.35f else 1f },
    ) {
        GroupRow(onClick = onClick) {
            val arrow = arrowIcon(label)
            if (id == KeyBarLayout.LINE) {
                // By its name: drawn as it shows, it looks like the "|" key.
                Text(label, color = colors.primary, fontSize = 15.sp, maxLines = 1, modifier = Modifier.weight(1f))
            } else if (arrow != null) {
                Icon(arrow, contentDescription = label, tint = colors.primary, modifier = Modifier.size(18.dp))
                Spacer(Modifier.weight(1f))
            } else {
                Text(
                    label,
                    color = colors.primary,
                    fontSize = 15.sp,
                    fontFamily = FontFamily.Monospace,
                    maxLines = 1,
                    overflow = TextOverflow.MiddleEllipsis,
                    modifier = Modifier.weight(1f),
                )
            }
            DesktopIcon("plus", size = 18.dp, tint = colors.secondary)
        }
    }
}

/// Slides to where it is laid out rather than jumping there: the bar's
/// keys stepping aside for the one in the hand.
private fun Modifier.animatePlacement(): Modifier = composed {
    val scope = rememberCoroutineScope()
    var target by remember { mutableStateOf(IntOffset.Zero) }
    var anim by remember { mutableStateOf<Animatable<IntOffset, AnimationVector2D>?>(null) }
    this
        .onPlaced { target = it.positionInParent().round() }
        .offset {
            val a = anim ?: Animatable(target, IntOffset.VectorConverter).also { anim = it }
            if (a.targetValue != target) {
                scope.launch { a.animateTo(target, spring(stiffness = Spring.StiffnessMediumLow)) }
            }
            a.value - target
        }
}
