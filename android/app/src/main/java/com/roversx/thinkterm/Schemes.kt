package com.roversx.thinkterm

import android.content.Context
import android.util.Log
import android.util.LruCache
import androidx.compose.runtime.Immutable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import org.json.JSONArray
import org.json.JSONObject

/// The colour schemes in assets/schemes.json (the web page's list,
/// straight from the desktop's), by name. Read once, on first use.
object Schemes {
    const val FOLLOW_DESKTOP = "desktop"
    /// What a light interface gets when no scheme is picked, as on the
    /// desktop (`config::MACOS_LIGHT_COLOR_SCHEME`).
    const val LIGHT_DEFAULT = "Apple System Colors (Light)"
    /// What a macOS host fills in when its configuration names no scheme
    /// (`config::MACOS_DEFAULT_COLOR_SCHEME`): no choice of its own.
    const val DARK_DEFAULT = "Apple System Colors"

    /// Every scheme's name, in the file's order (alphabetical).
    var names: List<String> = emptyList()
        private set

    private var byName: Map<String, String> = emptyMap()
    private var backgrounds: Map<String, Color> = emptyMap()
    private var foregrounds: Map<String, Color> = emptyMap()

    fun load(context: Context) {
        if (names.isNotEmpty()) return
        try {
            val text = context.assets.open("schemes.json").bufferedReader().use { it.readText() }
            val list = JSONArray(text)
            val names = ArrayList<String>(list.length())
            val json = HashMap<String, String>()
            val bg = HashMap<String, Color>()
            val fg = HashMap<String, Color>()
            for (i in 0 until list.length()) {
                val entry = list.optJSONObject(i) ?: continue
                val name = entry.optString("name").ifEmpty { continue }
                names.add(name)
                json[name] = entry.toString()
                parseHex(entry.optString("background"))?.let { bg[name] = it }
                parseHex(entry.optString("foreground"))?.let { fg[name] = it }
            }
            this.names = names
            byName = json
            backgrounds = bg
            foregrounds = fg
        } catch (e: Throwable) {
            Log.w("thinkterm", "schemes.json unreadable: $e")
        }
    }

    /// One scheme as the core takes it: its JSON object, unchanged.
    fun json(name: String): String? = byName[name]

    /// The background of a scheme, for the picker's swatches.
    fun background(name: String): Color? = backgrounds[name]

    /// A scheme's own foreground, so "Aa" shows on a light swatch too.
    fun foreground(name: String): Color? = foregrounds[name]

    /// Whether a scheme's ground is dark, for the picker's Dark and Light.
    fun isDark(name: String): Boolean = (backgrounds[name]?.luminance() ?: 0f) < 0.2f

    /// Recently used palettes: scrolling a thousand schemes keeps only these.
    private val palettes = LruCache<String, SchemePalette>(64)

    /// A scheme's colours, parsed when first asked for.
    fun palette(name: String): SchemePalette? =
        palettes.get(name) ?: byName[name]?.let(::parsePalette)?.also { palettes.put(name, it) }

    private fun parsePalette(json: String): SchemePalette? = runCatching {
        val o = JSONObject(json)
        val bg = parseHex(o.optString("background")) ?: return null
        val fg = parseHex(o.optString("foreground")) ?: return null
        fun eight(key: String): List<Color> {
            val list = o.optJSONArray(key)
            return List(8) { i -> list?.optString(i)?.let(::parseHex) ?: fg }
        }
        SchemePalette(
            background = bg,
            foreground = fg,
            cursor = parseHex(o.optString("cursor_bg")) ?: fg,
            ansi = eight("ansi") + eight("brights"),
        )
    }.getOrNull()
}

/// A scheme's background, text, cursor and 16 ANSI colours (normal, then bright).
@Immutable
class SchemePalette(
    val background: Color,
    val foreground: Color,
    val cursor: Color,
    val ansi: List<Color>,
)

/// "#rrggbb", "#rgb" or "#rrggbbaa"; null for anything else.
fun parseHex(value: String): Color? {
    var s = value.trim().removePrefix("#")
    if (s.length == 3) s = s.map { "$it$it" }.joinToString("")
    return try {
        when (s.length) {
            6 -> Color(0xFF000000L or s.toLong(16))
            8 -> Color(s.toLong(16))
            else -> null
        }
    } catch (e: Throwable) {
        null
    }
}
