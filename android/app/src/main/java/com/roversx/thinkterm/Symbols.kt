package com.roversx.thinkterm

import android.content.Context
import android.graphics.Paint
import androidx.compose.runtime.Composable
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily

/// The app's own face for symbols: ThinkTerm Symbols, cut from Noto Sans
/// Symbols 2 by ci/make-symbols-font.py. It is the terminal's last face,
/// and in the chat the face of just the characters the phone has no glyph
/// for. The arrows agents draw in their status lines, such as U+23F5, are
/// among them on a stock Android: without this the phone draws an empty
/// box.
const val SYMBOLS_FACE = "ThinkTermSymbols-Regular.ttf"

/// The characters the phone's own fonts cannot draw, asked of Android once
/// each. Only the blocks the face was cut from are asked about; everything
/// else is the phone's, as it always was -- the face is not put ahead of
/// the phone's, which would change how every line of text is laid out.
object PhoneGlyphs {
    private val paint = Paint()
    private val known = HashMap<Char, Boolean>()
    @Volatile private var family: FontFamily? = null

    /// Arrows, Miscellaneous Technical, Geometric Shapes, Miscellaneous
    /// Symbols and Dingbats: what the face holds, less the emoji.
    private fun inFace(c: Char): Boolean =
        c in '\u2190'..'\u21FF' || c in '\u2300'..'\u23FF' || c in '\u25A0'..'\u27BF'

    fun lacks(c: Char): Boolean {
        if (!inFace(c)) return false
        return synchronized(known) { known.getOrPut(c) { !paint.hasGlyph(c.toString()) } }
    }

    /// Null when the face is not in the APK: the text is then left as is.
    fun family(context: Context): FontFamily? = family ?: synchronized(this) {
        family ?: runCatching { FontFamily(Font(SYMBOLS_FACE, context.applicationContext.assets)) }
            .getOrNull()
            ?.also { family = it }
    }
}

/// `text`, with the characters the phone cannot draw set in the app's
/// symbols face, and everything else as it was.
fun AnnotatedString.withSymbols(family: FontFamily?): AnnotatedString {
    if (family == null) return this
    var runs: MutableList<IntRange>? = null
    var at = 0
    while (at < text.length) {
        if (!PhoneGlyphs.lacks(text[at])) {
            at++
            continue
        }
        var end = at + 1
        while (end < text.length && PhoneGlyphs.lacks(text[end])) end++
        (runs ?: mutableListOf<IntRange>().also { runs = it }).add(at until end)
        at = end
    }
    val found = runs ?: return this
    // Added after the text's own styles, so it wins over an inline code
    // span's monospace face for these characters only.
    return AnnotatedString.Builder(this).apply {
        for (run in found) addStyle(SpanStyle(fontFamily = family), run.first, run.last + 1)
    }.toAnnotatedString()
}

/// What an agent or a person wrote, as the chat shows it: see
/// [withSymbols].
@Composable
fun symbolsFilled(text: String): AnnotatedString =
    AnnotatedString(text).withSymbols(PhoneGlyphs.family(LocalContext.current))

@Composable
fun symbolsFilled(text: AnnotatedString): AnnotatedString =
    text.withSymbols(PhoneGlyphs.family(LocalContext.current))
