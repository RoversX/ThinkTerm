package com.roversx.thinkterm

import android.graphics.RenderEffect
import androidx.compose.foundation.background
import androidx.compose.foundation.shape.CornerBasedShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.RectangleShape
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.runtime.remember
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.GraphicsLayerScope
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.graphics.layer.drawLayer
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionOnScreen
import androidx.compose.ui.unit.Density
import com.kyant.backdrop.backdrops.LayerBackdrop
import com.kyant.backdrop.backdrops.layerBackdrop
import com.kyant.backdrop.backdrops.rememberLayerBackdrop
import com.kyant.backdrop.Backdrop
import com.kyant.backdrop.drawBackdrop
import com.kyant.backdrop.drawPlainBackdrop
import com.kyant.backdrop.effects.effect
import com.kyant.backdrop.effects.blur
import com.kyant.backdrop.effects.lens
import com.kyant.backdrop.effects.vibrancy
import com.kyant.backdrop.highlight.Highlight

/// One kind of glass: the wash laid over what shows through it, on a dark
/// page and on a light one; how far what shows is blurred; how far in from
/// the rim it bends and by how much; the plain fill where there is nothing
/// to show through; and, for a glass that is a window of its own (a menu),
/// how high that window stands, for the shadow under it.
class GlassLook(
    val darkWash: Color,
    val lightWash: Color,
    val blur: Dp,
    val refractionHeight: Dp,
    val refractionAmount: Dp,
    val darkFill: Color,
    val lightFill: Color,
    val elevation: Dp = 0.dp,
) {
    fun wash(dark: Boolean) = if (dark) darkWash else lightWash
    fun fill(dark: Boolean) = if (dark) darkFill else lightFill
}

/// Every glass in the app, by what it is, in one place: a look changed
/// here changes every piece of its kind.
object GlassLooks {
    /// Buttons, bars, tabs, banners: enough wash that what passes under
    /// never reads through a label.
    val chrome = GlassLook(
        darkWash = Color.Black.copy(alpha = 0.38f),
        lightWash = Color.White.copy(alpha = 0.6f),
        blur = 8.dp,
        refractionHeight = 12.dp,
        refractionAmount = 24.dp,
        darkFill = Color(0xF02C2C2E),
        lightFill = Color(0xF0E5E5EA),
    )

    /// Menus: clear enough that what is under them shows through, blurred
    /// so its lines no longer cross the rows' words.
    val menu = GlassLook(
        darkWash = Color(0xFF1C1C1E).copy(alpha = 0.1f),
        lightWash = Color.White.copy(alpha = 0.12f),
        blur = 10.dp,
        refractionHeight = 16.dp,
        refractionAmount = 32.dp,
        darkFill = Color(0xF2262628),
        lightFill = Color(0xF5F9F9F9),
        // Enough shadow that a clear menu stands off a page as light as its
        // glass; more would show through the glass and grey it.
        elevation = 12.dp,
    )

    /// A sheet at half the screen (the view sheet on Threads home): what is
    /// under it shows through well blurred, as under iOS's half sheets.
    /// Drawn up, it grows opaque over this, to its fill.
    val sheet = GlassLook(
        darkWash = Color(0xFF1C1C1E).copy(alpha = 0.18f),
        lightWash = Color(0xFFF2F2F7).copy(alpha = 0.24f),
        blur = 14.dp,
        refractionHeight = 20.dp,
        refractionAmount = 40.dp,
        darkFill = Color(0xFF1C1C1E),
        lightFill = Color(0xFFF2F2F7),
    )

    /// Onboarding's buttons over the sky: clear, so the stars bend at their
    /// rims. The sky is dark in either mode.
    val sky = GlassLook(
        darkWash = Color.White.copy(alpha = 0.07f),
        lightWash = Color.White.copy(alpha = 0.07f),
        blur = 2.dp,
        refractionHeight = 16.dp,
        refractionAmount = 32.dp,
        darkFill = Color.White.copy(alpha = 0.12f),
        lightFill = Color.White.copy(alpha = 0.12f),
    )

    /// The sky's lead button, a little brighter than the rest.
    val skyLead = GlassLook(
        darkWash = Color.White.copy(alpha = 0.16f),
        lightWash = Color.White.copy(alpha = 0.16f),
        blur = 2.dp,
        refractionHeight = 16.dp,
        refractionAmount = 32.dp,
        darkFill = Color.White.copy(alpha = 0.2f),
        lightFill = Color.White.copy(alpha = 0.2f),
    )

    /// The soft edge under a bar (`progressiveBlur`): how far what passes
    /// is blurred there, and how much of the ground covers it at the
    /// screen's edge.
    val edgeBlur = 8.dp
    const val EDGE_COVER = 0.8f
}

/// `look`'s glass in `shape`, over `backdrop`, washed in `wash` (the look's
/// own by default); its plain fill with nothing to show through. `moving`
/// reads what moves the glass (a layer over it, scaled or shifted as it
/// animates, or the window under it drawing), so that what shows through
/// is drawn again as it moves -- `MenuGlass` keeps that still under a
/// moving menu. `ground` goes under what shows through, for wherever the
/// backdrop recorded nothing: a menu over more than its recording.
fun Modifier.glassOf(
    look: GlassLook,
    backdrop: Backdrop?,
    dark: Boolean,
    shape: CornerBasedShape,
    wash: Color = look.wash(dark),
    fill: Color = look.fill(dark),
    moving: (() -> Unit)? = null,
    ground: Color? = null,
): Modifier {
    if (backdrop == null) return clip(shape).background(fill)
    return drawGlass(look, backdrop, { shape }, wash, moving, ground).clip(shape)
}

/// `glassOf` in a shape read each time it is drawn, for a glass whose
/// corners change as it moves: a sheet's foot, round off the screen's edge
/// and flush with it drawn up. `rim`, read as it draws, is how much of the
/// light along its rim shows, 0 to 1.
fun Modifier.glassOf(
    look: GlassLook,
    backdrop: Backdrop?,
    dark: Boolean,
    shape: () -> CornerBasedShape,
    wash: Color = look.wash(dark),
    fill: Color = look.fill(dark),
    moving: (() -> Unit)? = null,
    ground: Color? = null,
    rim: () -> Float = { 1f },
): Modifier {
    if (backdrop == null) return clipTo(shape).background(fill)
    return drawGlass(look, backdrop, shape, wash, moving, ground) {
        val a = rim()
        if (a <= 0f) null else Highlight.Default.let { it.copy(alpha = it.alpha * a.coerceAtMost(1f)) }
    }.clipTo(shape)
}

private fun Modifier.clipTo(shape: () -> Shape): Modifier = graphicsLayer {
    this.shape = shape()
    clip = true
}

private fun Modifier.drawGlass(
    look: GlassLook,
    backdrop: Backdrop,
    shape: () -> CornerBasedShape,
    wash: Color,
    moving: (() -> Unit)?,
    ground: Color?,
    highlight: () -> Highlight? = { Highlight.Default },
): Modifier =
    drawBackdrop(
        backdrop = backdrop,
        shape = shape,
        highlight = highlight,
        effects = {
            vibrancy()
            blur(look.blur.toPx())
            lens(look.refractionHeight.toPx(), look.refractionAmount.toPx())
        },
        onDrawBackdrop = { draw ->
            moving?.invoke()
            // Well past the glass's edges, as its lens reads beyond them.
            if (ground != null) drawRect(ground, Offset(-size.width, -size.height), size * 3f)
            draw()
        },
        onDrawSurface = { drawRect(wash) },
    )

/// Liquid glass, from the Backdrop library: what the terminal draws shows
/// through every glass surface over it, blurred a little and bent at the
/// edges, as the iOS app's glass does. The terminal's view records itself
/// into this backdrop; null where there is no terminal under the chrome.
val LocalGlass = staticCompositionLocalOf<Backdrop?> { null }

/// What a list's lit row (the sidebar's thread on show) is glass over: the
/// list's ground, a layer of its own behind the list. Null for a plain fill.
val LocalRowGlass = staticCompositionLocalOf<Backdrop?> { null }

/// What an `AppMenu` is glass over: the nearest recording of what lies
/// under it -- every page (`MainActivity`), or a sheet's own content, as a
/// sheet is a window over the page and a menu on it would else show the
/// page through the sheet. Null for a plain fill.
val LocalMenuGlass = staticCompositionLocalOf<MenuGlass?> { null }

/// A recording of what a menu may lie over, that knows where on the
/// screen it is. A menu is a window of its own, and the backdrop's own
/// reckoning, within one window, would put what shows through it in the
/// wrong place (the page's top corner); this one goes by the screen.
class MenuGlass private constructor(val layer: LayerBackdrop, private val of: MenuGlass?, private val shade: Color) : Backdrop {
    constructor(layer: LayerBackdrop) : this(layer, null, Color.Transparent)

    /// Where the recorded content lies (`menuGlassSource`).
    internal var coordinates: LayoutCoordinates? = null
        get() = if (of != null) of.coordinates else field

    /// This glass with `shade` over what shows through it: for a menu whose
    /// words are light over content that may be, too (the overview's cards).
    fun shaded(shade: Color) = MenuGlass(layer, this, shade)

    override val isCoordinatesDependent: Boolean get() = true

    override fun DrawScope.drawBackdrop(
        density: Density,
        coordinates: LayoutCoordinates?,
        layerBlock: (GraphicsLayerScope.() -> Unit)?,
    ) {
        val glass = coordinates?.takeIf { it.isAttached } ?: return
        val recorded = this@MenuGlass.coordinates?.takeIf { it.isAttached } ?: return
        // A menu grows as it opens and gives under a finger, so its glass is
        // drawn scaled and shifted on the screen; what shows through it is
        // drawn at the page's own size and place, so the page under it stays
        // still. (`layerBlock`, a glass the library itself draws scaled, is
        // not undone here: no menu glass is drawn so, `glassOf` passes none.)
        val origin = glass.localToScreen(Offset.Zero)
        val far = glass.localToScreen(Offset(glass.size.width.toFloat(), glass.size.height.toFloat()))
        val scaleX = if (glass.size.width > 0) (far.x - origin.x) / glass.size.width else 1f
        val scaleY = if (glass.size.height > 0) (far.y - origin.y) / glass.size.height else 1f
        if (scaleX <= 0f || scaleY <= 0f) return
        val offset = origin - recorded.positionOnScreen()
        scale(1f / scaleX, 1f / scaleY, pivot = Offset.Zero) {
            translate(-offset.x, -offset.y) { drawLayer(layer.graphicsLayer) }
        }
        // Well past the glass's edges, as its lens reads beyond them.
        if (shade.alpha > 0f) drawRect(shade, Offset(-size.width, -size.height), size * 3f)
    }
}

@Composable
fun rememberMenuGlass(): MenuGlass {
    val layer = rememberLayerBackdrop()
    return remember(layer) { MenuGlass(layer) }
}

/// Records what this draws for the menus over it, and where it lies.
fun Modifier.menuGlassSource(glass: MenuGlass): Modifier =
    onGloballyPositioned { glass.coordinates = it }.layerBackdrop(glass.layer)

/// A menu's glass, as iOS's menus are (`GlassLooks.menu`), as it moves
/// (`glassOf`'s `moving`). Where it lies over more than its backdrop
/// recorded (a sheet's menu over the sheet's edge), it is its plain fill
/// there, not clear.
fun Modifier.menuGlass(backdrop: Backdrop?, dark: Boolean, shape: CornerBasedShape, moving: (() -> Unit)? = null): Modifier =
    glassOf(GlassLooks.menu, backdrop, dark, shape, moving = moving, ground = GlassLooks.menu.fill(dark))

/// A glass surface in `shape`. Its wash follows the lightness of what it
/// sits on, so its ink stays readable over a busy terminal; `tint` washes
/// it in a colour instead, for the one button that leads. With nothing to
/// sample it is a plain fill.
fun Modifier.glass(backdrop: Backdrop?, dark: Boolean, shape: CornerBasedShape, tint: Color? = null): Modifier {
    // A tint already see-through is a lit piece's (a tab on show), laid
    // over the usual wash; an opaque one leads (New Thread).
    val look = GlassLooks.chrome
    val base = look.wash(dark)
    val wash = when {
        tint == null -> base
        tint.alpha < 1f -> tint.compositeOver(base)
        else -> tint.copy(alpha = 0.92f)
    }
    return glassOf(look, backdrop, dark, shape, wash = wash, fill = tint ?: look.fill(dark))
}

/// iOS's soft scroll edge: what passes under a bar blurs, and fades into
/// the ground, the more the nearer it comes to the screen's edge -- `top`
/// for a bar at the top, else at the bottom. Drawn from `backdrop`, the
/// list that scrolls under it, which must not hold the bar itself.
/// `solid`, from the screen's edge, stays as the edge is: for a bar whose
/// words reach far into it (two lines), which nothing may read through.
/// `cover`: how much of the ground is over what passes, at the edge.
fun Modifier.progressiveBlur(backdrop: Backdrop, ground: Color, top: Boolean, solid: Dp = 0.dp, cover: Float = GlassLooks.EDGE_COVER): Modifier = drawPlainBackdrop(
    backdrop = backdrop,
    shape = { RectangleShape },
    effects = {
        blur(GlassLooks.edgeBlur.toPx())
        val shader = obtainRuntimeShader(if (top) "SoftEdgeTop" else "SoftEdgeBottom", softEdge(top)).apply {
            setFloatUniform("size", size.width, size.height)
            setFloatUniform("solid", solid.toPx().coerceAtMost(size.height - 1f).coerceAtLeast(0f))
            setColorUniform("tint", ground.toArgb())
            setFloatUniform("cover", cover)
        }
        effect(RenderEffect.createRuntimeShaderEffect(shader, "content"))
    },
)

/// The edge's mask: the blur whole near the screen's edge and gone at the
/// bar's far side; over it the ground, strongest at the edge. Up to
/// `solid` from the edge, all is as at the edge.
private fun softEdge(top: Boolean): String = """
uniform shader content;
uniform float2 size;
uniform float solid;
uniform float cover;
layout(color) uniform half4 tint;

half4 main(float2 coord) {
    float d = ${if (top) "coord.y" else "size.y - coord.y"};
    float t = clamp((d - solid) / (size.y - solid), 0.0, 1.0);
    float blurAlpha = 1.0 - smoothstep(0.5, 1.0, t);
    float tintAlpha = (1.0 - smoothstep(0.0, 0.85, t)) * cover;
    half4 blurred = content.eval(coord) * blurAlpha;
    return mix(blurred, tint * blurAlpha, tintAlpha);
}"""

/// A debug build's glass capsule kept over the terminal, to see the glass
/// and time its frames: `am start ... --ez glass_probe true`. Release
/// builds never read the flag.
object GlassProbe {
    var on = false
}

/// Room to add under something drawn `bottom` above the screen's lower edge
/// and `side` in from its sides, its corners rounded by `radius`, so they
/// clear the screen's own rounded corners: on a screen with large ones,
/// what sits close to the bottom is cut off there. Nothing on a screen that
/// tells of no rounded corners.
@Composable
internal fun cornerClearance(side: Dp, radius: Dp, bottom: Dp): Dp {
    val insets = LocalView.current.rootWindowInsets ?: return 0.dp
    val corner = listOfNotNull(
        insets.getRoundedCorner(android.view.RoundedCorner.POSITION_BOTTOM_LEFT),
        insets.getRoundedCorner(android.view.RoundedCorner.POSITION_BOTTOM_RIGHT),
    ).maxOfOrNull { it.radius } ?: return 0.dp
    val screen = with(LocalDensity.current) { corner.toDp() }.value
    // The thing's corner lies inside the screen's when its centre is no
    // farther from the screen corner's centre than the two radii differ.
    val across = screen - side.value - radius.value
    val room = screen - radius.value
    if (across <= 0f || room <= 0f) return 0.dp
    val need = room - kotlin.math.sqrt(room * room - across * across) + 2f
    return (need - bottom.value).coerceAtLeast(0f).dp
}
