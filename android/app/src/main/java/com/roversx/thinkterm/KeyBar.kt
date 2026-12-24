package com.roversx.thinkterm

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardReturn
import androidx.compose.material.icons.filled.ContentPaste
import androidx.compose.material.icons.filled.East
import androidx.compose.material.icons.filled.GridView
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardHide
import androidx.compose.material.icons.filled.North
import androidx.compose.material.icons.filled.South
import androidx.compose.material.icons.filled.West
import androidx.compose.material.icons.outlined.Keyboard
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.kyant.backdrop.Backdrop

/// The keys a soft keyboard has not got, with sticky Ctrl and Alt, in
/// pieces of glass under the terminal whether the keyboard is up or not:
/// the keys, at their right end -- fixed, never scrolling away -- the
/// button that opens the extension panel underneath, and on its own the
/// keyboard's. The keys are the user's (Settings' key bar editor), in one
/// row that scrolls along or two that share the width. The panel is the
/// rest of the keys, the snippets, the history and the colours. From ios
/// KeyBar.swift.
@Composable
fun KeyBar(
    model: TerminalModel,
    keyboardUp: Boolean,
    glass: Backdrop?,
    onOpenSettings: () -> Unit,
    onEditKeys: (() -> Unit)? = null,
    columns: Int = 7,
    modifier: Modifier = Modifier,
    /// The device has a keyboard of its own: its keys are not drawn again,
    /// nor the button for the one on screen; the panel and the paperclip
    /// stay.
    hardKeyboard: Boolean = false,
) {
    val context = LocalContext.current
    val history = remember(context) { KeyHistory.get(context) }
    val snippets = remember(context) { SnippetStore.get(context) }
    val tap = rememberKeyTap(model)
    var tab by remember { mutableStateOf(KeyPanelTab.KEYS) }
    val settings = model.settings
    val two = settings.keyBarRows == 2
    val stored = if (two) settings.keyBarTwo else settings.keyBarOne
    // The paste key says it in the app's language.
    val language = AppLanguage.tag
    val rows = remember(stored, two, columns, snippets.items, language) {
        keySlots(KeyBarLayout.decode(stored, two, columns), snippets.items)
    }
    LaunchedEffect(model, rows, hardKeyboard) {
        if (hardKeyboard || rows.none { row -> row.any { it.id == "ctrl" } }) model.ctrlSticky = false
        if (hardKeyboard || rows.none { row -> row.any { it.id == "alt" } }) model.altSticky = false
    }

    // The keyboard coming up takes the panel's place: the two never stack.
    LaunchedEffect(keyboardUp) {
        if (keyboardUp) model.panelOpen = false
    }

    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        KeyBarFrame(
            two = two && !hardKeyboard,
            glass = glass,
            alone = hardKeyboard,
            keys = {
                KeyRows(rows, two) { slot, width ->
                    BarKey(slot.cap, width, held = isHeld(slot.cap, model)) {
                        KeyCaps.send(slot.cap, model, history, tap)
                    }
                }
                if (two && onEditKeys != null) {
                    Box(
                        Modifier.width(38.dp).height(TWO_ROWS_HEIGHT)
                            .clickable(onClickLabel = tr("k.keybar"), onClick = onEditKeys),
                        contentAlignment = Alignment.Center,
                    ) {
                        DesktopIcon("square-pen", size = 18.dp, tint = ink)
                    }
                }
            },
            more = { size ->
                MoreButton(open = model.panelOpen, size = size) {
                    // Opening the panel puts the keyboard away: the panel is
                    // its stand-in, not a shelf on top of it.
                    if (!model.panelOpen) model.onHideKeyboard?.invoke()
                    model.panelOpen = !model.panelOpen
                    tap()
                }
            },
            paste = { size ->
                PasteButton(size) { KeyCaps.send(KeyCap.Paste(tr("paste")), model, history, tap) }
            },
            side = { height ->
                AttachButton(model, glass, height, height, tap)
                // The keyboard, up or away: on its own beside the keys.
                if (!hardKeyboard) SideButton(
                    glass,
                    height,
                    onClick = {
                        if (keyboardUp) {
                            model.onHideKeyboard?.invoke()
                        } else {
                            model.panelOpen = false
                            model.onShowKeyboard?.invoke()
                        }
                        tap()
                    },
                ) {
                    Icon(
                        if (keyboardUp) Icons.Filled.KeyboardHide else Icons.Outlined.Keyboard,
                        contentDescription = tr(if (keyboardUp) "keyboard.hide" else "keyboard.show"),
                        tint = ink,
                        modifier = Modifier.size(20.dp),
                    )
                }
            },
        )
        if (model.panelOpen) {
            Box(Modifier.background(model.background)) {
                KeyPanel(model, tab, { tab = it }, onOpenSettings)
            }
        }
    }
}

/// One place on the bar: a key, a thin line, or -- in the editor, while a
/// key is carried -- the room it would land in.
sealed interface KeySlot {
    val id: String

    data class Key(override val id: String, val cap: KeyCap) : KeySlot

    data class Line(override val id: String) : KeySlot

    /// [width] null: a key's width, in a row whose keys share it.
    data class Gap(val width: Dp?) : KeySlot {
        override val id: String get() = "gap"
    }
}

/// The bar's rows as it draws them: what each id stands for, the ones that
/// stand for nothing left out, and a key met a second time too. A line is
/// known by its place among the lines.
fun keySlots(rows: List<List<String>>, snippets: List<Snippet>): List<List<KeySlot>> {
    var lines = 0
    val seen = HashSet<String>()
    return rows.map { row ->
        row.mapNotNull { id ->
            when {
                id == KeyBarLayout.LINE -> KeySlot.Line("line.${lines++}")
                !seen.add(id) -> null
                else -> KeyCaps.cap(id, snippets)?.let { KeySlot.Key(id, it) }
            }
        }
    }
}

/// The bar's pieces of glass: the keys with the panel's button at their
/// end (and under it, beside two rows, the paste button), then the
/// paperclip and the keyboard -- beside the keys of one row, stacked
/// beside two. [alone]: only the panel's button, as round as the
/// paperclip's (the device has a keyboard of its own).
@Composable
internal fun KeyBarFrame(
    two: Boolean,
    glass: Backdrop?,
    alone: Boolean,
    keys: @Composable RowScope.() -> Unit,
    more: @Composable (size: Dp) -> Unit,
    paste: @Composable (size: Dp) -> Unit,
    side: @Composable (height: Dp) -> Unit,
) {
    val chrome = LocalChrome.current
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (alone) Spacer(Modifier.weight(1f))
        Row(
            (if (alone) Modifier.width(BUTTON_WIDTH) else Modifier.weight(1f))
                .height(if (two) TWO_ROWS_HEIGHT else BAR_HEIGHT)
                .glass(glass, chrome.dark, if (two) TWO_ROWS_SHAPE else CircleShape),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = if (alone) Arrangement.Center else Arrangement.Start,
        ) {
            if (alone) {
                more(END_BUTTON)
            } else {
                keys()
                // At the keys' end, a little in from it: beside two rows the
                // panel's button level with the first, the paste button with
                // the second.
                Box(Modifier.padding(start = 2.dp, end = 5.dp)) {
                    if (two) {
                        Column {
                            Box(Modifier.height(ROW_HEIGHT), contentAlignment = Alignment.Center) { more(END_BUTTON_TWO) }
                            Box(Modifier.height(ROW_HEIGHT), contentAlignment = Alignment.Center) { paste(END_BUTTON_TWO) }
                        }
                    } else {
                        more(END_BUTTON)
                    }
                }
            }
        }
        if (two) {
            Column(verticalArrangement = Arrangement.spacedBy(SIDE_GAP)) { side(SIDE_HEIGHT) }
        } else {
            side(BAR_HEIGHT)
        }
    }
}

/// The bar's keys: one row that scrolls along, or two that share the
/// width, each key as wide as its row allows.
@Composable
private fun RowScope.KeyRows(
    rows: List<List<KeySlot>>,
    two: Boolean,
    face: @Composable (KeySlot.Key, Dp?) -> Unit,
) {
    if (!two) {
        val scroll = rememberScrollState()
        Row(
            Modifier
                .weight(1f)
                .fadeAtEnds(scroll)
                .horizontalScroll(scroll)
                .padding(horizontal = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(KEY_GAP),
        ) {
            for (slot in rows.firstOrNull().orEmpty()) KeySlotView(slot, null, face)
        }
    } else {
        Column(Modifier.weight(1f).padding(vertical = ROWS_PADDING)) {
            for (row in rows.take(2)) {
                val scroll = rememberScrollState()
                BoxWithConstraints(Modifier.fillMaxWidth().height(ROW_HEIGHT)) {
                    val width = keyWidth(row, maxWidth)
                    Row(
                        Modifier
                            .fillMaxSize()
                            .fadeAtEnds(scroll)
                            .horizontalScroll(scroll)
                            .padding(horizontal = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        for (slot in row) KeySlotView(slot, width, face)
                    }
                }
            }
        }
    }
}

@Composable
internal fun KeySlotView(slot: KeySlot, width: Dp?, face: @Composable (KeySlot.Key, Dp?) -> Unit) {
    when (slot) {
        is KeySlot.Key -> key(slot.id) { face(slot, width) }
        is KeySlot.Line -> BarLine()
        is KeySlot.Gap -> Spacer(Modifier.width(slot.width ?: width ?: NARROWEST_KEY))
    }
}

/// A key's width in a row whose keys share it: the room the lines and the
/// ends leave, split among the keys, including on a wide tablet.
internal fun keyWidth(row: List<KeySlot>, rowWidth: Dp): Dp {
    val lines = row.count { it is KeySlot.Line }
    val keys = row.size - lines
    if (keys == 0) return NARROWEST_KEY
    return ((rowWidth - 8.dp - LINE_WIDTH * lines) / keys).coerceAtLeast(NARROWEST_KEY)
}

/// A piece's height: the keys' capsule and the buttons beside it.
internal val BAR_HEIGHT = 46.dp
/// A button's width: as wide as the bar of one row is high, round, as on
/// the iPhone.
internal val BUTTON_WIDTH = BAR_HEIGHT
/// The bar of two rows: each row's height, the room above and below them,
/// and the corners of its glass.
internal val ROW_HEIGHT = 37.dp
internal val ROWS_PADDING = 4.dp
internal val TWO_ROWS_HEIGHT = ROW_HEIGHT * 2 + ROWS_PADDING * 2
internal val TWO_ROWS_SHAPE = RoundedCornerShape(22.dp)
/// The buttons at the keys' end: beside one row, and smaller beside two,
/// where two of them stack with room between.
internal val END_BUTTON = 34.dp
internal val END_BUTTON_TWO = 32.dp
/// The paperclip and the keyboard stacked beside two rows, each as wide
/// as it is high: round, as beside one.
internal val SIDE_GAP = 8.dp
internal val SIDE_HEIGHT = (TWO_ROWS_HEIGHT - SIDE_GAP) / 2
/// Between two keys of a row that scrolls, besides each key's own padding.
internal val KEY_GAP = 2.dp
/// Once the row hits this minimum it scrolls horizontally.
internal val NARROWEST_KEY = 30.dp
/// The thin line between two keys, with the room around it.
internal val LINE_WIDTH = 9.dp
/// How far in from an end the keys fade while more lie past it.
private val KEY_FADE = 28.dp

/// The keys fade out at an end of the bar while more of them lie past
/// it: as strongly as there is left to scroll, up to the fade's width, so
/// it comes in with the scroll and is gone at the end.
internal fun Modifier.fadeAtEnds(scroll: ScrollState): Modifier = this
    .graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }
    .drawWithContent {
        drawContent()
        val fade = KEY_FADE.toPx()
        if (size.width <= fade * 2) return@drawWithContent
        val before = (scroll.value / fade).coerceIn(0f, 1f)
        val after = ((scroll.maxValue - scroll.value) / fade).coerceIn(0f, 1f)
        if (before == 0f && after == 0f) return@drawWithContent
        val inEdge = fade / size.width
        drawRect(
            Brush.horizontalGradient(
                0f to Color.Black.copy(alpha = 1f - before),
                inEdge to Color.Black,
                1f - inEdge to Color.Black,
                1f to Color.Black.copy(alpha = 1f - after),
            ),
            blendMode = BlendMode.DstIn,
        )
    }

/// The thin upright line between two groups of keys.
@Composable
internal fun BarLine(modifier: Modifier = Modifier) {
    Box(
        modifier
            .padding(horizontal = (LINE_WIDTH - 1.dp) / 2)
            .size(width = 1.dp, height = 20.dp)
            .background(ink.copy(alpha = 0.25f)),
    )
}

/// A sticky modifier shows as pressed until the next key spends it.
private fun isHeld(cap: KeyCap, model: TerminalModel): Boolean = when {
    cap !is KeyCap.Sticky -> false
    cap.mod == KeyCap.Mod.CTRL -> model.ctrlSticky
    else -> model.altSticky
}

/// One key of the bar: as wide as its word in a row that scrolls, or
/// [width] wide in a row whose keys share it, the word made smaller to
/// fit. [onClick] null: a key that only shows (the editor's own taps).
@Composable
internal fun BarKey(
    cap: KeyCap,
    width: Dp?,
    held: Boolean,
    modifier: Modifier = Modifier,
    onClick: (() -> Unit)?,
) {
    Box(
        modifier
            .then(if (width != null) Modifier.width(width).padding(horizontal = 1.dp) else Modifier)
            .defaultMinSize(minWidth = if (width != null) 0.dp else 34.dp, minHeight = 34.dp)
            .clip(CircleShape)
            .background(if (held) LeadBlue else Color.Transparent)
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier)
            .padding(horizontal = if (width != null) 2.dp else 7.dp),
        contentAlignment = Alignment.Center,
    ) {
        val arrow = arrowIcon(cap.label)
        val color = if (held) Color.White else ink
        if (arrow != null) {
            Icon(arrow, contentDescription = cap.label, tint = ink, modifier = Modifier.size(18.dp))
        } else if (width != null) {
            BasicText(
                cap.label,
                style = TextStyle(color = color, fontSize = 14.sp, fontFamily = FontFamily.Monospace),
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
                autoSize = TextAutoSize.StepBased(minFontSize = 9.sp, maxFontSize = 14.sp, stepSize = 0.5.sp),
            )
        } else {
            Text(
                cap.label,
                color = color,
                fontSize = 14.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
                // A snippet's words go on as far as a key may.
                modifier = Modifier.widthIn(max = 120.dp),
            )
        }
    }
}

/// An arrow key, or Enter's, drawn as an icon: the monospace font has no
/// arrows, and the fallback's are small beside the letters.
internal fun arrowIcon(label: String): ImageVector? = when (label) {
    "←" -> Icons.Filled.West
    "↑" -> Icons.Filled.North
    "↓" -> Icons.Filled.South
    "→" -> Icons.Filled.East
    "⏎" -> Icons.AutoMirrored.Filled.KeyboardReturn
    else -> null
}

/// The button at the keys' end that opens the panel, [size] across.
/// [onClick] null: one that only shows (the editor's).
@Composable
internal fun MoreButton(open: Boolean, size: Dp, onClick: (() -> Unit)?) {
    Box(
        Modifier
            .size(size)
            .clip(CircleShape)
            .background(if (open) LeadBlue else ink.copy(alpha = 0.12f))
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            if (open) Icons.Filled.KeyboardArrowDown else Icons.Filled.GridView,
            contentDescription = tr("p.panel"),
            tint = if (open) Color.White else ink,
            modifier = Modifier.size(18.dp),
        )
    }
}

/// Beside two rows, under the panel's button: the clipboard, sent as the
/// paste key sends it. Drawn as a key is, bare: it is one, not a switch
/// like the panel's button above it. [onClick] null: one that only shows
/// (the editor's).
@Composable
internal fun PasteButton(size: Dp, onClick: (() -> Unit)?) {
    Box(
        Modifier
            .size(size)
            .clip(CircleShape)
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            Icons.Filled.ContentPaste,
            contentDescription = tr("paste"),
            tint = ink,
            modifier = Modifier.size(18.dp),
        )
    }
}

/// A round piece of glass beside the keys, [size] across: the keyboard's
/// button, or in the editor the paperclip's and the keyboard's as they
/// show. [onClick] null: one that only shows.
@Composable
internal fun SideButton(
    glass: Backdrop?,
    size: Dp,
    onClick: (() -> Unit)?,
    content: @Composable () -> Unit,
) {
    val chrome = LocalChrome.current
    Box(
        Modifier
            .size(size)
            .glass(glass, chrome.dark, CircleShape)
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier),
        contentAlignment = Alignment.Center,
    ) {
        content()
    }
}
