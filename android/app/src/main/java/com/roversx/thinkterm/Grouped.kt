package com.roversx.thinkterm

import android.os.Build
import android.view.HapticFeedbackConstants
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.VisibilityThreshold
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.IndicationNodeFactory
import androidx.compose.foundation.interaction.FocusInteraction
import androidx.compose.foundation.interaction.Interaction
import androidx.compose.foundation.interaction.InteractionSource
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.PressInteraction
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.focusable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.drawscope.ContentDrawScope
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.node.DelegatableNode
import androidx.compose.ui.node.DrawModifierNode
import androidx.compose.ui.node.invalidateDraw
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.TextMeasurer
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.isSpecified
import androidx.compose.ui.unit.sp
import com.kyant.backdrop.Backdrop
import com.kyant.backdrop.backdrops.layerBackdrop
import com.kyant.backdrop.backdrops.rememberLayerBackdrop
import com.kyant.shapes.RoundedRectangle
import kotlinx.coroutines.Job
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/// The app's own pages -- the settings, the hosts, a host's editor -- drawn
/// as iOS draws them, not as Material does: a grouped list on the system's
/// grouped ground, rounded cards of rows with hairlines between them, a
/// large title under a glass back button, and iOS's own switches, segments
/// and steppers. From the iOS app's Form pages.

/// The colours of the grouped pages, in the system's lightness. The
/// ground is the threads list's (`listBackdrop`), so going from there to
/// a page keeps the colour behind it; the cards stay a step lighter.
@Immutable
class GroupedColors(val dark: Boolean, ground: Color? = null) {
    val ground = ground ?: listBackdrop(dark)
    val card = if (dark) Color(0xFF1C1C1E) else Color.White
    val hairline = if (dark) Color(0xFF38383A) else Color(0xFFC6C6C8)
    val primary = if (dark) Color.White else Color.Black
    val secondary = if (dark) Color(0x99EBEBF5) else Color(0x993C3C43)
    val tertiary = if (dark) Color(0x4DEBEBF5) else Color(0x4D3C3C43)
    val fill = if (dark) Color(0x3D767680) else Color(0x1F767680)
    val fillHeld = if (dark) Color(0x66767680) else Color(0x3D767680)
    val pressed = if (dark) Color(0xFF3A3A3C) else Color(0xFFD1D1D6)
    val switchOn = if (dark) Color(0xFF30D158) else Color(0xFF34C759)
    val switchOff = if (dark) Color(0xFF39393D) else Color(0xFFE9E9EA)
    val accent = LeadBlue
    val destructive = if (dark) Color(0xFFFF453A) else Color(0xFFFF3B30)
}

val LocalGrouped = staticCompositionLocalOf<GroupedColors?> { null }

/// The page's colours, or outside one (the key panel, a dialog) the
/// theme's lightness.
@Composable
fun groupedColors(): GroupedColors =
    LocalGrouped.current ?: GroupedColors(MaterialTheme.colorScheme.surface.luminance() < 0.5f)

/// What the page's bar of glass shows through: the content scrolling
/// under it.
private val LocalPageGlass = staticCompositionLocalOf<Backdrop?> { null }

/// What glass inside the content (a search field) shows through: the
/// ground behind it. Not the content: glass drawn from a layer that holds
/// it would draw itself without end.
internal val LocalGroundGlass = staticCompositionLocalOf<Backdrop?> { null }

/// iOS 26's grouped-list metrics.
val CARD_INSET = 16.dp
val ROW_INSET = 20.dp
val ROW_MIN_HEIGHT = 52.dp
/// iOS's body and subheadline sizes.
val ROW_TEXT = 17.sp
val ROW_SUBTITLE = 15.sp

/// Footer text that narrows slightly rather than
/// leave a word or two alone on its last line.
@Composable
internal fun NoteText(text: String, color: Color, fontSize: TextUnit, lineHeight: TextUnit, modifier: Modifier = Modifier) {
    val measurer = rememberTextMeasurer()
    val style = LocalTextStyle.current.merge(TextStyle(fontSize = fontSize, lineHeight = lineHeight))
    Text(
        text,
        color = color,
        style = style,
        modifier = modifier.layout { measurable, constraints ->
            val width = if (constraints.hasBoundedWidth) noteWidth(measurer, text, style, constraints.maxWidth) else constraints.maxWidth
            val placeable = measurable.measure(constraints.copy(minWidth = minOf(constraints.minWidth, width), maxWidth = width))
            // Still as wide as asked, the text at its start.
            layout(maxOf(placeable.width, constraints.minWidth), placeable.height) { placeable.placeRelative(0, 0) }
        },
    )
}

/// `max`, or a little less if that fills out a near-empty last line.
private fun noteWidth(measurer: TextMeasurer, text: String, style: TextStyle, max: Int): Int {
    fun laid(width: Int) = measurer.measure(text, style, constraints = Constraints(maxWidth = width))
    fun lastWidth(layout: TextLayoutResult): Float {
        val last = layout.lineCount - 1
        return layout.getLineRight(last) - layout.getLineLeft(last)
    }
    val full = laid(max)
    val enough = max * NOTE_LAST_LINE
    if (full.lineCount < 2 || lastWidth(full) >= enough) return max
    var width = max
    repeat(5) {
        width = (width * 0.96f).toInt()
        val narrower = laid(width)
        if (narrower.lineCount != full.lineCount) return max
        if (lastWidth(narrower) >= enough) return width
    }
    return max
}

/// A last line under this share of the width counts as near-empty.
private const val NOTE_LAST_LINE = 0.15f

internal val SECTION_GAP = 28.dp

internal val ROW_GAP = 10.dp

val TILE_SIZE = 30.dp
internal val TILE_GAP = 14.dp
/// A tiled row's hairline starts at its text.
val TILE_ROW_INSET = ROW_INSET + TILE_SIZE + TILE_GAP
/// Padding after a tile, so that with `ROW_GAP` its text starts `TILE_GAP` past it.
internal val TILE_TRAIL = TILE_GAP - ROW_GAP

/// Continuous corners, as iOS's cards have.
val CARD_RADIUS = 24.dp
val CardShape: Shape = RoundedRectangle(CARD_RADIUS)

/// Scroll at which the large title is under the bar.
private val TITLE_UNDER_BAR = 40.dp

/// Depth of `EdgedList`'s soft top edge.
internal val LIST_EDGE = 16.dp

/// A page: the content runs under a bar of glass buttons (back, Done, a
/// page's own), fading there as the threads list does, with the large
/// title at its head; once the title has scrolled under the bar, the bar
/// carries it small, as iOS's navigation bar does. `scroll` false leaves
/// the scrolling to the content (a lazy list), which then starts under the
/// title. `largeTitle` false has the bar carry the title from the start,
/// for a page whose content heads itself; `ground` is another colour under
/// the page's cards; `readableWidth` the widest its content runs, for a
/// page whose cards go side by side on a wide screen.
@Composable
fun GroupedPage(
    title: String,
    onBack: (() -> Unit)?,
    onDone: (() -> Unit)? = null,
    leading: (@Composable RowScope.() -> Unit)? = null,
    trailing: (@Composable RowScope.() -> Unit)? = null,
    scroll: Boolean = true,
    largeTitle: Boolean = true,
    ground: Color? = null,
    readableWidth: Dp = READABLE_WIDTH,
    content: @Composable ColumnScope.() -> Unit,
) {
    val dark = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    // One instance: a new one through the static local would recompose
    // the whole page.
    val colors = remember(dark, ground) { GroupedColors(dark, ground) }
    val glass = rememberLayerBackdrop()
    val groundGlass = rememberLayerBackdrop()
    val bars = WindowInsets.statusBars.asPaddingValues()
    val foot = WindowInsets.navigationBars.asPaddingValues()
    val scrollState = rememberScrollState()
    val density = LocalDensity.current
    // The large title is under the bar: the bar says it. Derived, so a
    // scroll recomposes the page only when this flips.
    val titled by remember(largeTitle, scroll, density) {
        derivedStateOf { !largeTitle || scroll && scrollState.value > with(density) { TITLE_UNDER_BAR.toPx() } }
    }
    val barHeight = 56.dp
    CompositionLocalProvider(LocalGrouped provides colors, LocalPageGlass provides glass, LocalGroundGlass provides groundGlass) {
        BoxWithConstraints(Modifier.fillMaxSize().background(colors.ground).imePadding()) {
            // On a wide screen the cards keep to a readable width, in the
            // middle, as iOS's grouped lists on an iPad.
            val extra = ((maxWidth - readableWidth) / 2).coerceAtLeast(0.dp)
            Box(Modifier.matchParentSize().layerBackdrop(groundGlass).background(colors.ground))
            Column(
                Modifier
                    .fillMaxSize()
                    .layerBackdrop(glass)
                    .background(colors.ground)
                    .then(if (scroll) Modifier.verticalScroll(scrollState) else Modifier)
                    .padding(top = bars.calculateTopPadding() + barHeight, bottom = if (scroll) 24.dp + foot.calculateBottomPadding() else 0.dp)
                    .padding(horizontal = extra),
            ) {
                if (largeTitle) {
                    // Fades out under the bar: no blurred copy by the back button.
                    Text(
                        title,
                        color = colors.primary,
                        fontSize = 34.sp,
                        fontWeight = FontWeight.Bold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier
                            .padding(start = CARD_INSET, end = CARD_INSET)
                            .graphicsLayer {
                                if (scroll) alpha = 1f - (scrollState.value / TITLE_UNDER_BAR.toPx()).coerceIn(0f, 1f)
                            }
                            .semantics { heading() },
                    )
                }
                if (scroll) {
                    content()
                } else {
                    Column(Modifier.fillMaxWidth().weight(1f)) { content() }
                }
            }
            // The bar, the list blurring and fading under it rather than cut.
            Box(
                Modifier
                    .fillMaxWidth()
                    .progressiveBlur(glass, colors.ground, top = true)
                    .padding(top = bars.calculateTopPadding())
                    .height(barHeight + 16.dp),
            ) {
                Row(
                    Modifier.fillMaxWidth().height(barHeight).padding(horizontal = 14.dp + extra),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    if (onBack != null) GlassIconButton("chevron-left", tr("back"), onBack)
                    leading?.invoke(this)
                    Spacer(Modifier.weight(1f))
                    trailing?.invoke(this)
                    if (onDone != null) GlassTextButton(tr("done"), bold = true, onClick = onDone)
                }
                AnimatedVisibility(
                    titled,
                    enter = fadeIn(),
                    exit = fadeOut(),
                    modifier = Modifier.align(Alignment.TopCenter).height(barHeight).padding(horizontal = 120.dp),
                ) {
                    Box(Modifier.height(barHeight), contentAlignment = Alignment.Center) {
                        Text(title, color = colors.primary, fontSize = 17.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                }
            }
        }
    }
}

/// A lazy list under a fixed header (search, filter): rows blur out under
/// it instead of being cut. Keep `LIST_EDGE` clear above the first row.
@Composable
internal fun EdgedList(
    state: LazyListState,
    modifier: Modifier = Modifier,
    contentPadding: PaddingValues = PaddingValues(),
    content: LazyListScope.() -> Unit,
) {
    val colors = groupedColors()
    val layer = rememberLayerBackdrop()
    Box(modifier) {
        LazyColumn(
            Modifier.fillMaxSize().layerBackdrop(layer).background(colors.ground),
            state = state,
            contentPadding = contentPadding,
            content = content,
        )
        Box(Modifier.fillMaxWidth().height(LIST_EDGE).progressiveBlur(layer, colors.ground, top = true))
    }
}

/// How a page comes and goes, as iOS's navigation stack moves them: one
/// pushed slides in from the right over the one it leaves, which drifts a
/// third of the way left and dims; going back is the same played backward.
fun pushTransition(forward: Boolean, dim: Boolean = true): ContentTransform {
    val spec = tween<IntOffset>(durationMillis = 380, easing = FastOutSlowInEasing)
    val fade = tween<Float>(durationMillis = 380)
    return if (forward) {
        val away = slideOutHorizontally(spec) { -it / 3 }
        val exit = if (dim) away + fadeOut(fade, targetAlpha = 0.6f) else away
        (slideInHorizontally(spec) { it } togetherWith exit)
            .apply { targetContentZIndex = 1f }
    } else {
        val back = slideInHorizontally(spec) { -it / 3 }
        val enter = if (dim) back + fadeIn(fade, initialAlpha = 0.6f) else back
        (enter togetherWith slideOutHorizontally(spec) { it })
            .apply { targetContentZIndex = -1f }
    }
}

/// A sheet's way in and out: up from the bottom over what it covers.
fun sheetTransition(forward: Boolean): ContentTransform {
    val spec = tween<IntOffset>(durationMillis = 360, easing = FastOutSlowInEasing)
    return if (forward) {
        (slideInVertically(spec) { it } togetherWith fadeOut(tween(360), targetAlpha = 0.85f)).apply { targetContentZIndex = 1f }
    } else {
        (fadeIn(tween(360), initialAlpha = 0.85f) togetherWith slideOutVertically(spec) { it }).apply { targetContentZIndex = -1f }
    }
}

/// A round glass button with one of the desktop's icons.
@Composable
fun GlassIconButton(icon: String, label: String, onClick: () -> Unit) {
    val colors = groupedColors()
    Box(
        Modifier.size(44.dp).glass(LocalPageGlass.current, colors.dark, CircleShape)
            .clickable(role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon(icon, tint = colors.primary)
    }
}

/// A glass capsule with words: Done, Save, Cancel.
@Composable
fun GlassTextButton(label: String, bold: Boolean = false, enabled: Boolean = true, onClick: () -> Unit) {
    val colors = groupedColors()
    Box(
        Modifier
            .height(44.dp)
            .glass(LocalPageGlass.current, colors.dark, CircleShape)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 16.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            label,
            color = if (enabled) colors.primary else colors.tertiary,
            fontSize = 16.sp,
            fontWeight = if (bold) FontWeight.SemiBold else FontWeight.Normal,
            maxLines = 1,
        )
    }
}

/// A section: its title, a card of rows with hairlines between them, and
/// what it says under the card. `inset`: where the hairlines start.
@Composable
fun Group(
    title: String? = null,
    footer: String? = null,
    inset: Dp = ROW_INSET,
    content: @Composable ColumnScope.() -> Unit,
) {
    val colors = groupedColors()
    // One pixel at any density, as iOS's.
    val hairline = with(LocalDensity.current) { 1.toDp() }
    Column(Modifier.fillMaxWidth().padding(horizontal = CARD_INSET)) {
        if (title != null) {
            Text(
                title,
                color = colors.primary,
                fontSize = ROW_TEXT,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier
                    .padding(start = ROW_INSET, end = ROW_INSET, top = SECTION_GAP, bottom = 8.dp)
                    .semantics { heading() },
            )
        } else {
            Spacer(Modifier.height(SECTION_GAP))
        }
        // Rows sit 1px apart, the hairlines drawn in those gaps only: a row
        // that fades shows the card under it, not a line's colour.
        val gaps = remember(hairline) { RowGaps(hairline) }
        Column(
            Modifier
                .fillMaxWidth()
                .clip(CardShape)
                .background(colors.card)
                .drawBehind {
                    val from = inset.toPx()
                    val to = ROW_INSET.toPx()
                    val left = if (layoutDirection == LayoutDirection.Ltr) from else to
                    val width = size.width - from - to
                    if (width > 0f) {
                        for (top in gaps.tops) drawRect(colors.hairline, Offset(left, top.toFloat()), Size(width, hairline.toPx()))
                    }
                },
            verticalArrangement = gaps,
            content = content,
        )
        if (footer != null) {
            NoteText(footer, colors.secondary, 13.sp, 18.sp, Modifier.padding(start = ROW_INSET, end = ROW_INSET, top = 8.dp))
        }
    }
}

/// A card's rows, `line` apart, and where each gap between two starts
/// (state, so the card redraws its hairlines when the rows move).
private class RowGaps(private val line: Dp) : Arrangement.Vertical {
    var tops by mutableStateOf(IntArray(0))
        private set

    override val spacing: Dp get() = line

    override fun Density.arrange(totalSize: Int, sizes: IntArray, outPositions: IntArray) {
        val gap = line.roundToPx()
        val found = IntArray((sizes.size - 1).coerceAtLeast(0))
        var y = 0
        for (index in sizes.indices) {
            outPositions[index] = y
            y += sizes[index]
            if (index < found.size) {
                found[index] = y
                y += gap
            }
        }
        if (!found.contentEquals(tops)) tops = found
    }
}

/// One row of a card. Held, it highlights as iOS's cells do; no ripple.
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun GroupRow(onClick: (() -> Unit)? = null, onLongClick: (() -> Unit)? = null, content: @Composable RowScope.() -> Unit) {
    val colors = groupedColors()
    RowFrame(
        if (onClick != null || onLongClick != null) {
            Modifier.combinedClickable(
                interactionSource = null,
                indication = RowHighlight(colors.pressed),
                onClick = onClick ?: {},
                onLongClick = onLongClick,
            )
        } else {
            Modifier
        },
        content,
    )
}

/// A row's ground and padding, with `modifier` (its touch) between them so
/// a highlight fills the whole row.
@Composable
fun RowFrame(modifier: Modifier, content: @Composable RowScope.() -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .background(groupedColors().card)
            .then(modifier)
            .heightIn(min = ROW_MIN_HEIGHT)
            .padding(horizontal = ROW_INSET, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(ROW_GAP),
        content = content,
    )
}

/// A held row's highlight: on at the press, fading on release. A quick tap
/// still flashes it; keyboard focus keeps it.
private data class RowHighlight(val color: Color) : IndicationNodeFactory {
    override fun create(interactionSource: InteractionSource): DelegatableNode = RowHighlightNode(interactionSource, color)
}

private class RowHighlightNode(private val source: InteractionSource, private val color: Color) :
    Modifier.Node(), DrawModifierNode {
    private val shown = Animatable(0f)
    private var fade: Job? = null

    override fun onAttach() {
        coroutineScope.launch {
            val held = mutableListOf<Interaction>()
            source.interactions.collect { interaction ->
                when (interaction) {
                    is PressInteraction.Press, is FocusInteraction.Focus -> held.add(interaction)
                    is PressInteraction.Release -> held.remove(interaction.press)
                    is PressInteraction.Cancel -> held.remove(interaction.press)
                    is FocusInteraction.Unfocus -> held.remove(interaction.focus)
                    else -> return@collect
                }
                fade?.cancel()
                if (held.isNotEmpty()) {
                    // Here, not in a job: a quick tap's press and release
                    // arrive together, and the release would cancel it unrun.
                    shown.snapTo(1f)
                    invalidateDraw()
                } else {
                    fade = launch { shown.animateTo(0f, tween(durationMillis = 280)) { invalidateDraw() } }
                }
            }
        }
    }

    override fun ContentDrawScope.draw() {
        val alpha = shown.value
        if (alpha > 0f) drawRect(color, alpha = alpha)
        drawContent()
    }
}

/// The row's own words, in the system's body size; long ones wrap.
@Composable
fun RowScope.RowTitle(text: String, color: Color? = null, weight: Boolean = true) =
    TitleText(text, color, if (weight) Modifier.weight(1f) else Modifier)

@Composable
private fun TitleText(text: String, color: Color?, modifier: Modifier) {
    Text(
        text,
        color = color ?: groupedColors().primary,
        fontSize = ROW_TEXT,
        lineHeight = 22.sp,
        maxLines = 3,
        overflow = TextOverflow.Ellipsis,
        modifier = modifier,
    )
}

/// What a row says of its value, quiet, at its end.
@Composable
fun RowValue(text: String, modifier: Modifier = Modifier, align: TextAlign? = null) {
    Text(
        text,
        color = groupedColors().secondary,
        fontSize = ROW_TEXT,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
        textAlign = align,
        modifier = modifier,
    )
}

/// A row's title, and its value at the end, as iOS's value cells: both
/// whole when they fit; otherwise the value is cut short before the title
/// wraps, keeping up to two fifths of the room.
@Composable
fun RowScope.RowTitleValue(title: String, value: @Composable RowScope.() -> Unit) {
    Layout(
        contents = listOf(
            { TitleText(title, null, Modifier) },
            { Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(ROW_GAP), content = value) },
        ),
        modifier = Modifier.weight(1f),
    ) { (titles, values), constraints ->
        val room = constraints.maxWidth
        val gap = ROW_GAP.roundToPx()
        val titleWants = titles.first().maxIntrinsicWidth(constraints.maxHeight)
        val valueWants = values.first().maxIntrinsicWidth(constraints.maxHeight)
        val forValue = if (titleWants + gap + valueWants <= room) {
            valueWants
        } else {
            maxOf(room - gap - titleWants, minOf(valueWants, room * 2 / 5))
        }.coerceIn(0, room)
        val value = values.first().measure(Constraints(maxWidth = forValue, maxHeight = constraints.maxHeight))
        val title = titles.first().measure(Constraints(maxWidth = (room - gap - value.width).coerceAtLeast(0), maxHeight = constraints.maxHeight))
        val height = maxOf(title.height, value.height, constraints.minHeight)
        layout(room, height) {
            title.placeRelative(0, (height - title.height) / 2)
            value.placeRelative(room - value.width, (height - value.height) / 2)
        }
    }
}

/// The chevron a row that opens another page ends with.
@Composable
fun RowChevron() {
    DesktopIcon("chevron-right", size = 20.dp, tint = groupedColors().tertiary, stroke = 2.5f)
}

private val SWITCH_WIDTH = 63.dp
private val SWITCH_HEIGHT = 28.dp
private val KNOB_WIDTH = 37.dp

/// iOS 26's switch. `onChange` null: the row toggles it and passes its
/// `interactionSource`, so the knob stretches while held.
@Composable
fun IosSwitch(checked: Boolean, interactionSource: MutableInteractionSource? = null, onChange: ((Boolean) -> Unit)?) {
    val colors = groupedColors()
    val view = LocalView.current
    val source = interactionSource ?: remember { MutableInteractionSource() }
    val held by source.collectIsPressedAsState()
    val track by animateColorAsState(if (checked) colors.switchOn else colors.switchOff, tween(220), label = "track")
    val across by animateFloatAsState(
        if (checked) 1f else 0f,
        spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessMediumLow),
        label = "knob",
    )
    val stretch by animateDpAsState(if (held) 8.dp else 0.dp, spring(stiffness = Spring.StiffnessMedium), label = "stretch")
    // Tick on change, not on first show.
    var ticked by remember { mutableStateOf(checked) }
    LaunchedEffect(checked) {
        if (checked != ticked) {
            ticked = checked
            view.performHapticFeedback(
                when {
                    Build.VERSION.SDK_INT < 34 -> HapticFeedbackConstants.CLOCK_TICK
                    checked -> HapticFeedbackConstants.TOGGLE_ON
                    else -> HapticFeedbackConstants.TOGGLE_OFF
                },
            )
        }
    }
    Box(
        Modifier
            .size(SWITCH_WIDTH, SWITCH_HEIGHT)
            .clip(CircleShape)
            .background(track)
            .then(
                if (onChange != null) {
                    Modifier.toggleable(checked, source, indication = null, role = Role.Switch, onValueChange = onChange)
                } else {
                    Modifier
                },
            ),
    ) {
        val knob = KNOB_WIDTH + stretch
        Box(
            Modifier
                // Read at layout: the slide doesn't recompose.
                .offset { IntOffset((2.dp + (SWITCH_WIDTH - 4.dp - knob) * across).roundToPx(), 2.dp.roundToPx()) }
                .size(knob, SWITCH_HEIGHT - 4.dp)
                .shadow(2.dp, CircleShape)
                .background(Color.White, CircleShape),
        )
    }
}

/// iOS's segmented control: the choices in a quiet capsule, the chosen one
/// raised in a capsule of its own that slides over to the one tapped.
/// Equal widths if every name fits; else widths by name, then smaller text.
/// `families`: each name in a face of its own (the terminal fonts).
@Composable
fun IosSegments(
    options: List<String>,
    selected: Int,
    modifier: Modifier = Modifier,
    families: List<FontFamily>? = null,
    onSelect: (Int) -> Unit,
) {
    val colors = groupedColors()
    val measurer = rememberTextMeasurer()
    val style = LocalTextStyle.current.merge(TextStyle(fontSize = SEGMENT_TEXT))
    val density = LocalDensity.current
    SegmentsFrame(modifier, SEGMENT_HEIGHT) { room ->
        val fit = remember(options, families, style, measurer, density, room) {
            with(density) { fitNames(measurer, options, families, style, room) }
        }
        SegmentsTrack(fit.widths, selected, onSelect = onSelect) { index, on ->
            Text(
                options[index],
                color = colors.primary,
                style = fit.style,
                fontFamily = families?.getOrNull(index),
                fontWeight = if (on) FontWeight.SemiBold else FontWeight.Normal,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(horizontal = SEGMENT_PAD),
            )
        }
    }
}

/// The same with drawn choices (a font, a cursor shape), equal widths.
/// `describe` names each for TalkBack.
@Composable
fun IosSegments(
    count: Int,
    selected: Int,
    modifier: Modifier = Modifier,
    height: Dp = SEGMENT_HEIGHT,
    describe: ((Int) -> String)? = null,
    onSelect: (Int) -> Unit,
    segment: @Composable (index: Int, on: Boolean) -> Unit,
) {
    SegmentsFrame(modifier, height) { room ->
        val each = if (room == null || count < 1) 0.dp else ((room - SEGMENT_GAP * (count - 1)) / count).coerceAtLeast(0.dp)
        SegmentsTrack(List(count) { each }, selected, describe, onSelect, segment)
    }
}

/// The capsule; `content` gets its inner width (null if unbounded).
@Composable
private fun SegmentsFrame(modifier: Modifier, height: Dp, content: @Composable (room: Dp?) -> Unit) {
    BoxWithConstraints(modifier.height(height).clip(CircleShape).background(groupedColors().fill).padding(SEGMENT_INSET)) {
        content(if (constraints.hasBoundedWidth) maxWidth else null)
    }
}

/// The choices and the capsule sliding under the chosen one. The slide is
/// read at layout, so only the label turning bold recomposes.
@Composable
private fun SegmentsTrack(
    widths: List<Dp>,
    selected: Int,
    describe: ((Int) -> String)? = null,
    onSelect: (Int) -> Unit,
    segment: @Composable (index: Int, on: Boolean) -> Unit,
) {
    val colors = groupedColors()
    val view = LocalView.current
    val n = widths.size
    // Each start, then the end (n + 1 entries).
    val starts = remember(widths) { widths.runningFold(0.dp) { at, width -> at + width + SEGMENT_GAP } }
    val chosen = selected in 0 until n
    val motion = spring(stiffness = Spring.StiffnessMediumLow, visibilityThreshold = Dp.VisibilityThreshold)
    val x = animateDpAsState(if (chosen) starts[selected] else 0.dp, motion, label = "segment")
    val width = animateDpAsState(if (chosen) widths[selected] else 0.dp, motion, label = "segment width")
    // Bold once the capsule's middle reaches it.
    val under by remember(starts, chosen) {
        derivedStateOf {
            val middle = x.value + width.value / 2
            if (chosen) (0 until n).lastOrNull { starts[it] - SEGMENT_GAP / 2 <= middle } ?: 0 else -1
        }
    }
    if (chosen) {
        Box(
            Modifier
                .offset { IntOffset(x.value.roundToPx(), 0) }
                .layout { measurable, constraints ->
                    val across = width.value.roundToPx()
                    val placeable = measurable.measure(Constraints.fixed(across, constraints.maxHeight))
                    layout(across, constraints.maxHeight) { placeable.place(0, 0) }
                }
                .shadow(1.dp, CircleShape)
                .background(if (colors.dark) Color(0xFF4A4A4E) else Color.White, CircleShape),
        )
    }
    Row(Modifier.fillMaxSize(), horizontalArrangement = Arrangement.spacedBy(SEGMENT_GAP)) {
        for (index in 0 until n) {
            Box(
                Modifier
                    .width(widths[index])
                    .fillMaxHeight()
                    // No ripple: the sliding capsule is the feedback.
                    .selectable(index == selected, interactionSource = null, indication = null, role = Role.Tab) {
                        if (index != selected) {
                            view.performHapticFeedback(
                                if (Build.VERSION.SDK_INT >= 34) HapticFeedbackConstants.SEGMENT_TICK else HapticFeedbackConstants.CLOCK_TICK,
                            )
                        }
                        onSelect(index)
                    }
                    .then(if (describe != null) Modifier.semantics { contentDescription = describe(index) } else Modifier),
                contentAlignment = Alignment.Center,
            ) {
                segment(index, index == under)
            }
        }
    }
}

/// Segment widths and the (maybe shrunk) label style.
private class SegmentFit(val widths: List<Dp>, val style: TextStyle)

private fun Density.fitNames(
    measurer: TextMeasurer,
    names: List<String>,
    families: List<FontFamily>?,
    style: TextStyle,
    room: Dp?,
): SegmentFit {
    // Measured bold (the widest), each in its face, plus padding and 1dp
    // for rounding.
    fun needs(at: TextStyle) = names.mapIndexed { index, name ->
        val bold = at.copy(fontWeight = FontWeight.SemiBold, fontFamily = families?.getOrNull(index) ?: at.fontFamily)
        measurer.measure(name, bold, softWrap = false, maxLines = 1).size.width.toDp() + SEGMENT_PAD * 2 + 1.dp
    }
    val full = needs(style)
    val n = names.size
    if (room == null || n == 0) return SegmentFit(full, style)
    val space = (room - SEGMENT_GAP * (n - 1)).coerceAtLeast(0.dp)
    if (full.all { it <= space / n }) return SegmentFit(List(n) { space / n }, style)
    if (full.total() <= space) return SegmentFit(shared(full, space), style)
    // Still too wide: shrink all labels alike, down to the floor.
    val padding = (SEGMENT_PAD * 2 + 1.dp) * n
    val floor = (SEGMENT_TEXT_FLOOR.toPx() / style.fontSize.toPx()).coerceAtMost(1f)
    var scale = ((space - padding) / (full.total() - padding)).coerceIn(floor, 1f)
    var shrunk = style.scaled(scale)
    var widths = needs(shrunk)
    // Glyph widths don't scale exactly: step down until it fits.
    while (widths.total() > space && scale > floor) {
        scale = (scale - 0.02f).coerceAtLeast(floor)
        shrunk = style.scaled(scale)
        widths = needs(shrunk)
    }
    // Too wide even at the floor: widths by need, the names cut short.
    val total = widths.total()
    return SegmentFit(if (total <= space) shared(widths, space) else widths.map { space * (it / total) }, shrunk)
}

/// Each need plus an equal share of the spare room.
private fun shared(needs: List<Dp>, space: Dp): List<Dp> {
    val spare = (space - needs.total()) / needs.size
    return needs.map { it + spare }
}

private fun List<Dp>.total(): Dp = fold(0.dp) { sum, width -> sum + width }

/// Scales the font size and letter spacing.
private fun TextStyle.scaled(scale: Float): TextStyle =
    if (scale == 1f) {
        this
    } else {
        copy(fontSize = fontSize * scale, letterSpacing = if (letterSpacing.isSpecified) letterSpacing * scale else letterSpacing)
    }

private val SEGMENT_HEIGHT = 32.dp
private val SEGMENT_INSET = 2.dp
private val SEGMENT_GAP = 2.dp
private val SEGMENT_PAD = 6.dp
private val SEGMENT_TEXT = 13.sp

/// Smallest label size (iOS's smallest text), at any font scale.
private val SEGMENT_TEXT_FLOOR = 11.dp

/// iOS's stepper: minus and plus in one quiet capsule, split by a line.
/// Holding repeats; a side greys out at its limit.
@Composable
fun IosStepper(onMinus: () -> Unit, onPlus: () -> Unit, canMinus: Boolean = true, canPlus: Boolean = true) {
    val colors = groupedColors()
    Row(
        Modifier.height(32.dp).clip(CircleShape).background(colors.fill),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        StepperSide("minus", tr("step.down"), canMinus, onMinus)
        Box(Modifier.width(with(LocalDensity.current) { 1.toDp() }).height(16.dp).background(colors.tertiary))
        StepperSide("plus", tr("step.up"), canPlus, onPlus)
    }
}

/// One side of the stepper. Steps on release or after 120 ms held (so a
/// scroll doesn't step), then repeats while held; lit as it steps, so a
/// tap flashes it. Enter, Space or the D-pad's centre steps it too.
@Composable
private fun StepperSide(icon: String, label: String, enabled: Boolean, onStep: () -> Unit) {
    val colors = groupedColors()
    val step by rememberUpdatedState(onStep)
    val can by rememberUpdatedState(enabled)
    val lit = remember { Animatable(0f) }
    val fades = rememberCoroutineScope()
    val focus = remember { MutableInteractionSource() }
    val focused by focus.collectIsFocusedAsState()
    Box(
        Modifier
            .width(46.dp)
            .fillMaxHeight()
            .drawBehind {
                val alpha = if (focused) 1f else lit.value
                if (enabled && alpha > 0f) drawRect(colors.fillHeld, alpha = alpha)
            }
            .onKeyEvent { event ->
                val activates = event.key == Key.Enter || event.key == Key.NumPadEnter ||
                    event.key == Key.Spacebar || event.key == Key.DirectionCenter
                // Held down, the key's own repeat steps again.
                if (activates && can && event.type == KeyEventType.KeyDown) step()
                activates
            }
            .focusable(enabled, focus)
            // Not keyed on `enabled`: reaching the limit mid-hold must not
            // restart the gesture and leave the side looking held.
            .pointerInput(Unit) {
                coroutineScope {
                    detectTapGestures(onPress = {
                        if (!can) return@detectTapGestures
                        // Lifted (true), taken by a scroll (false), or still down (null).
                        val lifted = withTimeoutOrNull(120) { tryAwaitRelease() }
                        if (lifted == false) return@detectTapGestures
                        lit.snapTo(1f)
                        try {
                            step()
                            if (lifted == null) {
                                val again = launch {
                                    delay(380)
                                    while (can) {
                                        step()
                                        delay(100)
                                    }
                                }
                                try {
                                    tryAwaitRelease()
                                } finally {
                                    again.cancel()
                                }
                            }
                        } finally {
                            // Not in the gesture's scope: it must outlive a cancelled one.
                            fades.launch { lit.animateTo(0f, tween(durationMillis = 200)) }
                        }
                    })
                }
            }
            .semantics {
                role = Role.Button
                contentDescription = label
                if (enabled) onClick { step(); true } else disabled()
            },
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon(icon, size = 18.dp, tint = if (enabled) colors.primary else colors.tertiary, stroke = 2.25f)
    }
}

/// A row with a label and the field it names, as a Form's text field row.
@Composable
fun FieldRow(
    label: String,
    value: String,
    onChange: (String) -> Unit,
    placeholder: String = "",
    keyboard: KeyboardType = KeyboardType.Text,
    secret: Boolean = false,
    monospace: Boolean = false,
    singleLine: Boolean = true,
    minLines: Int = 1,
    enabled: Boolean = true,
) {
    val colors = groupedColors()
    GroupRow {
        if (label.isNotEmpty()) {
            Text(label, color = colors.primary, fontSize = ROW_TEXT, maxLines = 1, modifier = Modifier.widthIn(min = 96.dp, max = 140.dp))
        }
        Box(Modifier.weight(1f).padding(vertical = 6.dp)) {
            if (value.isEmpty()) {
                Text(placeholder, color = colors.tertiary, fontSize = ROW_TEXT, maxLines = if (singleLine) 1 else 4)
            }
            BasicTextField(
                value = value,
                onValueChange = onChange,
                enabled = enabled,
                singleLine = singleLine,
                minLines = minLines,
                textStyle = TextStyle(
                    color = colors.primary,
                    fontSize = if (monospace) 13.sp else ROW_TEXT,
                    fontFamily = if (monospace) FontFamily.Monospace else FontFamily.Default,
                ),
                cursorBrush = SolidColor(colors.accent),
                // Nothing here is prose: no capitals of its own, no autocorrect.
                keyboardOptions = KeyboardOptions(
                    keyboardType = keyboard,
                    capitalization = androidx.compose.ui.text.input.KeyboardCapitalization.None,
                    autoCorrectEnabled = false,
                ),
                visualTransformation = if (secret) androidx.compose.ui.text.input.PasswordVisualTransformation() else VisualTransformation.None,
                modifier = Modifier.fillMaxWidth(),
            )
        }
    }
}

/// A search field in glass over the page's ground.
@Composable
fun GlassSearchField(query: String, placeholder: String, modifier: Modifier = Modifier, onChange: (String) -> Unit) {
    val colors = groupedColors()
    Row(
        modifier
            .fillMaxWidth()
            .height(40.dp)
            .glass(LocalGroundGlass.current, colors.dark, CircleShape)
            .padding(horizontal = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        DesktopIcon("search", size = 18.dp, tint = colors.secondary)
        Spacer(Modifier.width(8.dp))
        Box(Modifier.weight(1f)) {
            if (query.isEmpty()) Text(placeholder, color = colors.tertiary, fontSize = 16.sp, maxLines = 1)
            BasicTextField(
                value = query,
                onValueChange = onChange,
                singleLine = true,
                textStyle = TextStyle(color = colors.primary, fontSize = 16.sp),
                cursorBrush = SolidColor(colors.accent),
                keyboardOptions = KeyboardOptions(autoCorrectEnabled = false),
                modifier = Modifier.fillMaxWidth(),
            )
        }
    }
}

/// A field in a dialog: a quiet rounded box, no Material outline.
@Composable
fun DialogField(value: String, onChange: (String) -> Unit, placeholder: String, monospace: Boolean = false, singleLine: Boolean = true) {
    val colors = groupedColors()
    Box(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .background(colors.fill)
            .padding(horizontal = 12.dp, vertical = 10.dp)
    ) {
        val family = if (monospace) FontFamily.Monospace else FontFamily.Default
        if (value.isEmpty()) Text(placeholder, color = colors.tertiary, fontSize = 15.sp, fontFamily = family, maxLines = 1)
        BasicTextField(
            value = value,
            onValueChange = onChange,
            singleLine = singleLine,
            maxLines = if (singleLine) 1 else 6,
            textStyle = TextStyle(color = colors.primary, fontSize = 15.sp, fontFamily = family),
            cursorBrush = SolidColor(colors.accent),
            keyboardOptions = KeyboardOptions(
                capitalization = androidx.compose.ui.text.input.KeyboardCapitalization.None,
                autoCorrectEnabled = false,
            ),
            modifier = Modifier.fillMaxWidth(),
        )
    }
}

/// A dialog's field for one line to edit, as `DialogField` draws it, with
/// the keys on it as it shows: what `value` selects stays selected, so a
/// name given to start from is replaced by the first key typed.
@Composable
fun DialogField(value: TextFieldValue, onChange: (TextFieldValue) -> Unit, placeholder: String) {
    val colors = groupedColors()
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    Box(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .background(colors.fill)
            .padding(horizontal = 12.dp, vertical = 10.dp)
    ) {
        if (value.text.isEmpty()) Text(placeholder, color = colors.tertiary, fontSize = 15.sp, maxLines = 1)
        BasicTextField(
            value = value,
            onValueChange = onChange,
            singleLine = true,
            textStyle = TextStyle(color = colors.primary, fontSize = 15.sp),
            cursorBrush = SolidColor(colors.accent),
            keyboardOptions = KeyboardOptions(
                capitalization = androidx.compose.ui.text.input.KeyboardCapitalization.None,
                autoCorrectEnabled = false,
            ),
            modifier = Modifier.fillMaxWidth().focusRequester(focus),
        )
    }
}

/// A capsule button: the blue one that leads, or a quiet one in `ink`.
@Composable
fun CapsuleButton(label: String, lead: Boolean, ink: Color, enabled: Boolean = true, onClick: () -> Unit) {
    Box(
        Modifier
            .height(40.dp)
            .clip(CircleShape)
            .background(if (lead) LeadBlue else ink.copy(alpha = 0.12f))
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 18.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = if (lead) Color.White else ink, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, maxLines = 1)
    }
}
