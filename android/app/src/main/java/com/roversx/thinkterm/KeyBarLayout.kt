package com.roversx.thinkterm

import org.json.JSONArray

/// Where a key sits on the bar: its row (0, or 1 of two) and its place in
/// that row.
data class KeySpot(val row: Int, val index: Int)

/// The key bar's keys by row, as the user arranged them in Settings: ids
/// of [KeyCaps.cap], and [LINE] for a thin line between two. The bar of
/// one row and the bar of two each keep their own. The same ids, defaults
/// and rules as ios/Sources/KeyBarLayout.swift.
object KeyBarLayout {
    /// A thin line between two keys; there may be any number of them.
    const val LINE = "line"

    /// One row, scrolling along: the keys a soft keyboard has not got,
    /// the four a terminal asks for all the time first, a line, the
    /// arrows, then the rest a swipe along the bar away.
    val ONE: List<List<String>> = listOf(
        listOf(
            "esc", "tab", "ctrl", "alt", LINE, "left", "up", "down", "right",
            "home", "end", "pgup", "pgdn", "text:-", "text:/", "text:|", "text:~",
            "^c", "^d", "^l", "^z", "backspace", "paste",
        ),
    )

    /// Two rows, every key in sight: seven to a row, the arrows an
    /// upside-down T at the right.
    val TWO: List<List<String>> = listOf(
        listOf("esc", "ctrl", "alt", "tab", "text:-", "up", "text:/"),
        listOf("^c", "home", "end", "backspace", "left", "down", "right"),
    )

    // Only the unsaved layout adapts. Keep the arrow T together at the right.
    fun columns(width: Int): Int = ((width - 150) / 64).coerceIn(7, 15)

    fun defaults(two: Boolean, columns: Int = 7): List<List<String>> {
        if (!two) return ONE
        val extra = listOf(
            listOf("pgup", "backtab", "text:|", "text:~", "text:[", "text:]", "text:(", "text:)"),
            listOf("pgdn", "delete", "text:_", "text:=", "text:{", "text:}", "text::", "text:;"),
        )
        return TWO.mapIndexed { i, row -> row.take(4) + extra[i].take((columns - 7).coerceAtLeast(0)) + row.drop(4) }
    }

    /// What the preferences hold, in the bar's shape; empty or unreadable,
    /// the keys it comes with.
    fun decode(stored: String, two: Boolean, columns: Int = 7): List<List<String>> {
        if (stored.isEmpty()) return defaults(two, columns)
        val rows = try {
            val outer = JSONArray(stored)
            (0 until outer.length()).map { r ->
                val row = outer.optJSONArray(r) ?: JSONArray()
                (0 until row.length()).map { row.optString(it) }.filter { it.isNotEmpty() }
            }
        } catch (e: Exception) {
            return defaults(two, columns)
        }
        return shaped(rows, two)
    }

    fun encode(rows: List<List<String>>): String = JSONArray(rows.map { JSONArray(it) }).toString()

    /// [rows] as the bar takes them: one row, or two, each key once.
    fun shaped(rows: List<List<String>>, two: Boolean): List<List<String>> {
        val seen = HashSet<String>()
        val once = rows.map { row -> row.filter { it == LINE || seen.add(it) } }
        if (!two) return listOf(once.flatten())
        return when (once.size) {
            0 -> listOf(emptyList(), emptyList())
            1 -> {
                val half = (once[0].size + 1) / 2
                listOf(once[0].take(half), once[0].drop(half))
            }
            else -> listOf(once[0], once.drop(1).flatten())
        }
    }

    /// Only the keys [known] knows: a snippet since deleted, or a key of
    /// a later version, is left out.
    fun known(rows: List<List<String>>, known: (String) -> Boolean): List<List<String>> =
        rows.map { row -> row.filter { it == LINE || known(it) } }

    fun find(id: String, rows: List<List<String>>): KeySpot? {
        rows.forEachIndexed { r, row ->
            val i = row.indexOf(id)
            if (i >= 0) return KeySpot(r, i)
        }
        return null
    }

    fun removing(rows: List<List<String>>, at: KeySpot): List<List<String>> {
        if (at.row !in rows.indices || at.index !in rows[at.row].indices) return rows
        return rows.mapIndexed { r, row -> if (r == at.row) row.filterIndexed { i, _ -> i != at.index } else row }
    }

    /// [id] put in at [at], its place held to the row's ends.
    fun inserting(id: String, rows: List<List<String>>, at: KeySpot): List<List<String>> {
        if (at.row !in rows.indices) return rows
        return rows.mapIndexed { r, row ->
            if (r != at.row) row
            else row.toMutableList().apply { add(at.index.coerceIn(0, row.size), id) }
        }
    }

    /// Put on the bar if it is not, at the end of the shorter row (the
    /// last, of two as long); taken off if it is. A line is always another.
    fun toggling(id: String, rows: List<List<String>>): List<List<String>> {
        if (id != LINE) find(id, rows)?.let { return removing(rows, it) }
        if (rows.isEmpty()) return listOf(listOf(id))
        var row = rows.size - 1
        for (r in rows.indices.reversed()) if (rows[r].size < rows[row].size) row = r
        return inserting(id, rows, KeySpot(row, rows[row].size))
    }

    /// Where a key let go at [x] lands among a row's other items, given
    /// their middles in order: before the first whose middle is past it.
    fun landing(x: Float, middles: List<Float>): Int =
        middles.indexOfFirst { it >= x }.let { if (it < 0) middles.size else it }
}
