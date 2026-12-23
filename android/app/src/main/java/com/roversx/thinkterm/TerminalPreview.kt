package com.roversx.thinkterm

import android.content.Context
import android.graphics.Typeface
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.kyant.shapes.RoundedRectangle
import kotlin.math.cbrt
import kotlin.math.pow
import kotlinx.coroutines.delay

/// The terminal's faces in the assets, as Compose draws text in them: for
/// the preview, and for each face's name on its own segment.
object TerminalFonts {
    private val families = HashMap<String, FontFamily>()

    fun family(context: Context, face: String): FontFamily = synchronized(families) {
        families.getOrPut(face) {
            val assets = context.applicationContext.assets
            when (face) {
                // Only its regular weight ships; bold is drawn heavier.
                "Fira Code" -> FontFamily(Font("FiraCode-Regular.ttf", assets))
                else -> FontFamily(
                    Font("JetBrainsMono-Regular.ttf", assets),
                    Font("JetBrainsMono-Bold.ttf", assets, FontWeight.Bold),
                )
            }
        }
    }

    /// The Nerd Font's symbols, which the terminal falls back to for a
    /// prompt's marks.
    fun symbols(context: Context): FontFamily = synchronized(families) {
        families.getOrPut("symbols") { FontFamily(Font("SymbolsNerdFontMono-Regular.ttf", context.applicationContext.assets)) }
    }

    private val typefaces = HashMap<String, Typeface>()

    /// The same face for a canvas, with what it lacks taken from where the
    /// core takes it: the icons' face, the app's symbols, then the phone's
    /// own faces -- so a screen's picture draws a character as the terminal
    /// does.
    fun typeface(context: Context, face: String): Typeface = synchronized(typefaces) {
        typefaces.getOrPut(face) {
            val assets = context.applicationContext.assets
            fun faces(file: String) =
                android.graphics.fonts.FontFamily.Builder(android.graphics.fonts.Font.Builder(assets, file).build()).build()
            Typeface.CustomFallbackBuilder(faces(if (face == "Fira Code") "FiraCode-Regular.ttf" else "JetBrainsMono-Regular.ttf"))
                .addCustomFallback(faces("SymbolsNerdFontMono-Regular.ttf"))
                .addCustomFallback(faces(SYMBOLS_FACE))
                .setSystemFallback("monospace")
                .build()
        }
    }
}

/// A few lines of a terminal as the settings would show them: the scheme's
/// colours, the text lifted to the contrast floor as the terminal lifts
/// it, the face and the size, and the cursor's shape and blink. Text on a
/// ground, no terminal behind it, so every change redraws it at once.
/// Following the host, it shows the colours a host without a scheme of its
/// own gets (`Schemes.DARK_DEFAULT`, or the light one on a light screen).
/// `largest` caps the size, where the preview is a glance (the scheme
/// picker's head).
@Composable
fun TerminalPreview(settings: AppSettings, modifier: Modifier = Modifier, largest: Double? = null) {
    val context = LocalContext.current
    val colors = groupedColors()
    val name = when (settings.schemeName) {
        Schemes.FOLLOW_DESKTOP -> if (colors.dark) Schemes.DARK_DEFAULT else Schemes.LIGHT_DEFAULT
        else -> settings.schemeName
    }
    val palette = remember(name) { Schemes.palette(name) } ?: return
    val floor = when (settings.contrast) {
        "3" -> 3f
        "45" -> 4.5f
        "7" -> 7f
        else -> 0f
    }
    val symbols = remember { TerminalFonts.symbols(context) }
    val sample = remember(palette, floor, symbols) { previewLines(palette, floor, symbols) }
    val face = remember(settings.fontFamily) { TerminalFonts.family(context, settings.fontFamily) }
    // A terminal point is a dp here (the core draws at 72 dpi a dp), and the
    // terminal's text does not follow the system's text size.
    val points = settings.fontSize.let { if (largest != null) it.coerceAtMost(largest) else it }.toFloat()
    val textSize = with(LocalDensity.current) { points.dp.toSp() }
    val style = TextStyle(
        color = liftContrast(palette.foreground, palette.background, floor),
        fontFamily = face,
        fontSize = textSize,
    )

    // The cursor blinks as the terminal's does, twice a second; only its
    // drawing reads this, so a blink redraws it and nothing else.
    var lit by remember { mutableStateOf(true) }
    LaunchedEffect(settings.cursorBlink) {
        lit = true
        if (!settings.cursorBlink) return@LaunchedEffect
        while (true) {
            delay(530)
            lit = !lit
        }
    }
    var laid by remember { mutableStateOf<TextLayoutResult?>(null) }
    val shape = remember { RoundedRectangle(18.dp) }
    val hairline = with(LocalDensity.current) { 1.toDp() }
    Box(
        modifier
            .fillMaxWidth()
            .background(palette.background, shape)
            .border(hairline, colors.hairline, shape)
            .padding(horizontal = 14.dp, vertical = 12.dp)
            // Its lines say nothing to TalkBack: they are a picture.
            .clearAndSetSemantics {},
    ) {
        Text(
            sample,
            style = style,
            softWrap = false,
            maxLines = PREVIEW_LINES,
            overflow = TextOverflow.Clip,
            onTextLayout = { laid = it },
            modifier = Modifier.drawWithContent {
                drawContent()
                val layout = laid ?: return@drawWithContent
                if (!lit || sample.isEmpty()) return@drawWithContent
                // After the last line's prompt, a cell wide: as wide as its "$".
                val end = sample.length
                val cell = layout.getBoundingBox(end - 2).width
                val line = layout.getLineForOffset(end)
                val top = layout.getLineTop(line)
                val bottom = layout.getLineBottom(line)
                val x = layout.getHorizontalPosition(end, usePrimaryDirection = true)
                val thin = maxOf(1.dp.toPx(), textSize.toPx() * 0.09f)
                val (at, extent) = when (settings.cursorStyle) {
                    "bar" -> Offset(x, top) to Size(thin, bottom - top)
                    "underline" -> Offset(x, bottom - thin) to Size(cell, thin)
                    else -> Offset(x, top) to Size(cell, bottom - top)
                }
                drawRect(palette.cursor, at, extent)
            },
        )
    }
}

private const val PREVIEW_LINES = 5

/// The preview's lines: a prompt with its path and git branch (the
/// branch mark from the Nerd Font, as a prompt has it), a test run's
/// lines in the scheme's green, red, yellow and dim grey, and a prompt
/// waiting. Every colour against the ground lifted to `floor`.
private fun previewLines(palette: SchemePalette, floor: Float, symbols: FontFamily): AnnotatedString {
    val ground = palette.background
    fun ansi(index: Int) = liftContrast(palette.ansi[index], ground, floor)
    val text = liftContrast(palette.foreground, ground, floor)
    return buildAnnotatedString {
        withStyle(SpanStyle(color = ansi(4))) { append("~/app") }
        append(" ")
        withStyle(SpanStyle(color = ansi(5), fontFamily = symbols)) { append("\uE0A0") }
        withStyle(SpanStyle(color = ansi(5))) { append(" main") }
        withStyle(SpanStyle(color = text)) { append(" $ make test\n") }
        withStyle(SpanStyle(color = ansi(2), fontWeight = FontWeight.Bold)) { append("ok") }
        withStyle(SpanStyle(color = text)) { append("   parser   ") }
        withStyle(SpanStyle(color = ansi(8))) { append("(0.4s)\n") }
        withStyle(SpanStyle(color = ansi(1), fontWeight = FontWeight.Bold)) { append("FAIL") }
        withStyle(SpanStyle(color = text)) { append(" render   1 of 12\n") }
        withStyle(SpanStyle(color = ansi(3), fontWeight = FontWeight.Bold)) { append("warning:") }
        withStyle(SpanStyle(color = text)) { append(" 2 unused imports\n$ ") }
    }
}

/// A scheme in a row of the picker: "Aa" in its text colour on its
/// ground, in the terminal's face.
@Composable
fun SchemeChip(palette: SchemePalette, face: FontFamily, modifier: Modifier = Modifier) {
    val colors = groupedColors()
    val shape = remember { RoundedRectangle(8.dp) }
    val hairline = with(LocalDensity.current) { 1.toDp() }
    Box(
        modifier
            .size(SCHEME_CHIP_WIDTH, 28.dp)
            .background(palette.background, shape)
            .border(hairline, colors.hairline, shape),
        contentAlignment = Alignment.Center,
    ) {
        Text("Aa", color = palette.foreground, fontSize = 14.sp, fontWeight = FontWeight.Bold, fontFamily = face, maxLines = 1)
    }
}

val SCHEME_CHIP_WIDTH = 40.dp

/// A scheme's six colours, red to cyan, as dots under its name.
@Composable
fun SchemeDots(palette: SchemePalette) {
    Row(horizontalArrangement = Arrangement.spacedBy(5.dp)) {
        for (index in 1..6) {
            Box(Modifier.size(9.dp).background(palette.ansi[index], CircleShape))
        }
    }
}

// MARK: the contrast floor, as the core keeps it

/// `fg` lifted until it reads at `floor` against `bg`: the core's own walk
/// (color-types' `LinearRgba::ensure_contrast_ratio`), so the preview shows
/// what the terminal will. Its OkLab lightness moves away from the ground
/// -- across it only when away cannot get there -- in eight halvings to
/// the nearest colour that reads; if neither way gets there, as far as
/// one does. Unchanged when it already reads, or is the ground itself.
private fun liftContrast(fg: Color, bg: Color, floor: Float): Color {
    if (floor <= 0f || fg == bg) return fg
    val f = floatArrayOf(linear(fg.red), linear(fg.green), linear(fg.blue))
    val b = floatArrayOf(linear(bg.red), linear(bg.green), linear(bg.blue))
    val fgLum = luminance(f)
    val bgLum = luminance(b)
    val now = ratio(fgLum, bgLum)
    if (now >= floor) return fg
    val lab = oklab(f)
    fun candidate(l: Float): FloatArray = fromOklab(l, lab[1], lab[2]).also { c -> for (i in 0..2) c[i] = c[i].coerceIn(0f, 1f) }
    val away = if (fgLum >= bgLum) 1f else 0f
    val awayColor = candidate(away)
    val awayRatio = ratio(luminance(awayColor), bgLum)
    val acrossColor = candidate(1f - away)
    val acrossRatio = ratio(luminance(acrossColor), bgLum)
    val end = when {
        awayRatio >= floor -> away
        acrossRatio >= floor -> 1f - away
        else -> null
    }
    if (end != null) {
        var lo = lab[0]
        var hi: Float = end
        repeat(8) {
            val mid = (lo + hi) * 0.5f
            if (ratio(luminance(candidate(mid)), bgLum) >= floor) hi = mid else lo = mid
        }
        return srgb(candidate(hi), fg.alpha)
    }
    val (best, bestRatio) = if (awayRatio >= acrossRatio) awayColor to awayRatio else acrossColor to acrossRatio
    return if (bestRatio > now) srgb(best, fg.alpha) else fg
}

private fun linear(c: Float): Float = if (c <= 0.04045f) c / 12.92f else ((c + 0.055f) / 1.055f).pow(2.4f)

private fun gamma(c: Float): Float = if (c <= 0.0031308f) c * 12.92f else 1.055f * c.pow(1f / 2.4f) - 0.055f

private fun srgb(c: FloatArray, alpha: Float) =
    Color(gamma(c[0]).coerceIn(0f, 1f), gamma(c[1]).coerceIn(0f, 1f), gamma(c[2]).coerceIn(0f, 1f), alpha)

private fun luminance(c: FloatArray): Float = 0.2126f * c[0] + 0.7152f * c[1] + 0.0722f * c[2]

private fun ratio(a: Float, b: Float): Float {
    val x = a + 0.05f
    val y = b + 0.05f
    return if (x > y) x / y else y / x
}

private fun oklab(c: FloatArray): FloatArray {
    val l = cbrt(0.4122214708f * c[0] + 0.5363325363f * c[1] + 0.0514459929f * c[2])
    val m = cbrt(0.2119034982f * c[0] + 0.6806995451f * c[1] + 0.1073969566f * c[2])
    val s = cbrt(0.0883024619f * c[0] + 0.2817188376f * c[1] + 0.6299787005f * c[2])
    return floatArrayOf(
        0.2104542553f * l + 0.7936177850f * m - 0.0040720468f * s,
        1.9779984951f * l - 2.4285922050f * m + 0.4505937099f * s,
        0.0259040371f * l + 0.7827717662f * m - 0.8086757660f * s,
    )
}

private fun fromOklab(l: Float, a: Float, b: Float): FloatArray {
    val l3 = (l + 0.3963377774f * a + 0.2158037573f * b).let { it * it * it }
    val m3 = (l - 0.1055613458f * a - 0.0638541728f * b).let { it * it * it }
    val s3 = (l - 0.0894841775f * a - 1.2914855480f * b).let { it * it * it }
    return floatArrayOf(
        4.0767416621f * l3 - 3.3077115913f * m3 + 0.2309699292f * s3,
        -1.2684380046f * l3 + 2.6097574011f * m3 - 0.3413193965f * s3,
        -0.0041960863f * l3 - 0.7034186147f * m3 + 1.7076147010f * s3,
    )
}
