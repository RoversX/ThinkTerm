package com.roversx.thinkterm

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Typeface
import android.icu.text.BreakIterator
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.unit.IntSize
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import kotlin.math.abs

/// How long an ask of the host is waited for before it is asked again.
private const val ASK_AGAIN_MS = 5_000L
/// Pictures kept at once, the longest unasked for going first: more than a
/// screen shows, so a card scrolled back a little still has its own.
private const val PICTURES_KEPT = 24

/// A card's picture, and the ground its screen is on.
class ScreenPicture(val image: ImageBitmap, val ground: Color)

/// The whole screens of the overview's cards: asked of the host (`request`)
/// while the overview is up, read and drawn off the main thread, and let go
/// when it closes. Everything here is the main thread's but `answered`, and
/// what the painting thread keeps for itself.
class ScreenPictures(
    private val context: Context,
    private val face: () -> String,
    private val request: (Int) -> Unit,
) {
    /// By pane; one comes as soon as it is drawn.
    val pictures = mutableStateMapOf<Int, ScreenPicture>()

    /// How large a picture is drawn, a cell of the terminal's in it, and
    /// how far in from its edges its rounded corners let a letter show, in
    /// pixels.
    data class Shape(val size: IntSize, val cell: Size, val clear: Float)

    private var kept = false
    /// Every card's picture has it; none is known yet. Set on the main
    /// thread only.
    @Volatile private var shape: Shape? = null
    /// Panes asked about and not answered yet, and when they were.
    private val asks = HashMap<Int, Long>()
    /// The panes with a picture, or asked for one, longest ago first.
    private val recent = LinkedHashSet<Int>()

    /// Moves when the screens are let go: what was under way for them then
    /// finds nobody waiting.
    @Volatile private var turn = 0

    private val main = Handler(Looper.getMainLooper())
    /// One thread, there while it has work and a little after.
    private val painter = ThreadPoolExecutor(1, 1, 5, TimeUnit.SECONDS, LinkedBlockingQueue()) { Thread(it, "screen-pictures") }
        .apply { allowCoreThreadTimeOut(true) }

    /// A screen as it was answered last. The painting thread's alone.
    private class Held(val json: String, val tab: TabPreview, val shape: Shape?)

    private val held = HashMap<Int, Held>()

    /// The overview opened: its screens are kept until `letGo`.
    fun keep() {
        kept = true
    }

    /// The overview closed: its screens and pictures go.
    fun letGo() {
        kept = false
        turn++
        shape = null
        asks.clear()
        recent.clear()
        pictures.clear()
        painter.queue.clear()
        painter.execute { held.clear() }
    }

    /// The whole tab `pane` is in, as it is now; `pictures` has it soon.
    fun ask(pane: Int) {
        if (!kept) return
        recent.remove(pane)
        recent.add(pane)
        if (recent.size > PICTURES_KEPT) drop(recent.first())
        val now = SystemClock.uptimeMillis()
        val asked = asks[pane]
        if (asked != null && now - asked < ASK_AGAIN_MS) return
        asks[pane] = now
        request(pane)
    }

    private fun drop(pane: Int) {
        recent.remove(pane)
        pictures.remove(pane)
        painter.execute { held.remove(pane) }
    }

    /// The cards' pictures are drawn `to` from now on.
    fun resize(to: Shape) {
        if (!kept || to == shape || to.size.width <= 0 || to.size.height <= 0) return
        shape = to
        val turn = turn
        painter.execute {
            for ((pane, had) in held.entries.toList()) {
                // Another size since: they are all drawn once more for it.
                if (shape != to) return@execute
                draw(pane, had.json, had.tab, to, turn)
            }
        }
    }

    /// The host's answer for `pane`, from any thread.
    fun answered(pane: Int, json: String) {
        main.post {
            asks.remove(pane)
            if (!kept || pane !in recent) return@post
            val (shape, turn) = shape to turn
            painter.execute {
                val had = held[pane]
                // One as it was is neither read nor drawn again.
                val same = had?.json == json
                if (same && had?.shape == shape) return@execute
                val tab = (if (same) had?.tab else Views.tabPreview(json)) ?: return@execute
                draw(pane, json, tab, shape, turn)
            }
        }
    }

    /// On the painting thread.
    private fun draw(pane: Int, json: String, tab: TabPreview, shape: Shape?, turn: Int) {
        if (turn != this.turn) return
        held[pane] = Held(json, tab, shape)
        val image = shape?.let { picture(tab, it) } ?: return
        val shot = ScreenPicture(image, Color(tab.background))
        main.post { if (turn == this.turn && pane in recent) pictures[pane] = shot }
    }

    /// `pane`'s card's picture drawn once more, `size` pixels large, before
    /// anything else waiting to be drawn: `done` has it, unless the screens
    /// were let go meanwhile. It is not kept.
    fun draw(pane: Int, size: IntSize, done: (ImageBitmap) -> Unit) {
        val card = shape ?: return
        val by = size.width.toFloat() / card.size.width
        val shape = Shape(size, card.cell * by, card.clear * by)
        val turn = turn
        painter.queue.clear()
        painter.execute {
            val image = held[pane]?.let { picture(it.tab, shape) } ?: return@execute
            main.post { if (turn == this.turn) done(image) }
        }
    }

    private fun picture(tab: TabPreview, shape: Shape): ImageBitmap? = try {
        ScreenPainter.paint(tab, shape, TerminalFonts.typeface(context, face()))?.apply { prepareToDraw() }?.asImageBitmap()
    } catch (e: OutOfMemoryError) {
        // A card without its picture shows its ground.
        Log.w("thinkterm", "no memory for a card's picture")
        null
    }
}

/// Draws a tab as a picture, split as it is: every pane's runs at their own
/// columns where the pane lies, in the terminal's face and colours, the
/// cells as large as the picture lets the tab's columns and rows fit, from
/// the top left. As iOS's (`ScreenPainter` in Overview.swift), and with the
/// terminal's own margins and cells: one of a tab as large as the terminal
/// is the terminal made smaller, and the one is swapped for the other
/// without a jump.
object ScreenPainter {
    fun paint(tab: TabPreview, shape: ScreenPictures.Shape, face: Typeface): Bitmap? {
        val (width, height) = shape.size.width to shape.size.height
        if (width <= 0 || height <= 0 || tab.cols <= 0 || tab.rows <= 0) return null
        val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
        bitmap.setHasAlpha(false)
        val canvas = Canvas(bitmap)
        canvas.drawColor(tab.background)

        val ink = Paint(Paint.ANTI_ALIAS_FLAG or Paint.SUBPIXEL_TEXT_FLAG or Paint.LINEAR_TEXT_FLAG)
        ink.typeface = face
        ink.textSize = 100f
        val advance = (ink.measureText("M") / 100f).coerceAtLeast(0.3f)
        val metrics = ink.fontMetrics
        // How many times as high as wide a cell is: the terminal's, or the
        // face's before the terminal has said.
        val own = shape.cell
        val tall = if (own.width > 0f && own.height > 0f) own.height / own.width
            else (metrics.descent - metrics.ascent + metrics.leading).coerceAtLeast(100f) / 100f / advance
        // A cell's width: the tab's columns across, a cell clear on either
        // side, or its rows down, whichever runs out first. No larger than
        // the terminal would have it.
        var cell = minOf(width / (tab.cols + 2f), height / (tab.rows * tall), if (own.width > 0f) own.width else Float.MAX_VALUE)
        var side = cell
        // The terminal's rows end with the screen: what no row fits into is
        // above them.
        var above = (height - tab.rows * cell * tall).coerceAtLeast(0f)
        if (cell < own.width * 0.99f || above >= cell * tall) {
            // Of another size than the terminal, it starts at the top, clear
            // of the picture's corners.
            side = maxOf(cell, shape.clear)
            cell = minOf((width - 2 * side) / tab.cols, (height - 2 * side) / (tab.rows * tall), cell)
            above = maxOf(cell * tall / 2, shape.clear)
        }
        val rowHeight = cell * tall
        ink.textSize = cell / advance
        val ascent = -ink.fontMetrics.ascent
        val fill = Paint()

        for (pane in tab.panes) {
            val left = side + pane.left * cell
            val top = above + pane.top * rowHeight
            val right = left + pane.cols * cell
            val bottom = top + pane.rows * rowHeight
            if (pane.background != tab.background) {
                // Out to the picture's edge, or halfway to the next pane.
                fill.color = pane.background
                canvas.drawRect(
                    if (pane.left == 0) 0f else left - cell / 2,
                    if (pane.top == 0) 0f else top - rowHeight / 2,
                    if (pane.left + pane.cols >= tab.cols) width.toFloat() else right + cell / 2,
                    if (pane.top + pane.rows >= tab.rows) height.toFloat() else bottom + rowHeight / 2,
                    fill,
                )
            }
            // Nothing of a pane past its own place: a line longer than it,
            // or one wider since its place was listed, stops at its edge.
            canvas.save()
            canvas.clipRect(left, top, right, bottom)
            for ((row, runs) in pane.lines.withIndex()) {
                val y = top + row * rowHeight
                if (y >= height) break
                for (run in runs) {
                    val x = left + run.col * cell
                    if (run.ground != 0) {
                        fill.color = run.ground
                        canvas.drawRect(x, y, x + run.width * cell, y + rowHeight, fill)
                    }
                    if (run.text.isBlank()) continue
                    ink.color = run.ink
                    draw(run, canvas, x, y + ascent, cell, ink)
                }
            }
            canvas.restore()
        }
        canvas.translate(side, above)
        dividers(tab, canvas, cell, rowHeight, fill)
        return bitmap
    }

    /// The splits: a hairline down or across the middle of the cells between
    /// one pane and the next, as the terminal draws them.
    private fun dividers(tab: TabPreview, canvas: Canvas, cell: Float, rowHeight: Float, fill: Paint) {
        if (tab.panes.size < 2) return
        fill.color = tab.foreground
        fill.alpha = 77
        val thickness = (cell / 8).coerceAtLeast(1f)
        for (pane in tab.panes) {
            if (pane.left + pane.cols < tab.cols) {
                val x = (pane.left + pane.cols + 0.5f) * cell - thickness / 2
                canvas.drawRect(x, pane.top * rowHeight, x + thickness, (pane.top + pane.rows) * rowHeight, fill)
            }
            if (pane.top + pane.rows < tab.rows) {
                val y = (pane.top + pane.rows + 0.5f) * rowHeight - thickness / 2
                canvas.drawRect(pane.left * cell, y, (pane.left + pane.cols) * cell, y + thickness, fill)
            }
        }
    }

    /// A run from its baseline at `x`, `y`: whole when its characters are a
    /// cell wide each, or it is one wide character; else each character at
    /// its own cell, so one another face draws (an icon, a box's line) at
    /// its own width moves none of the rest off its column.
    private fun draw(run: ScreenRun, canvas: Canvas, x: Float, y: Float, cell: Float, ink: Paint) {
        val text = run.text
        if (abs(ink.measureText(text) - run.width * cell) < cell / 4) return drawText(canvas, text, 0, text.length, x, y, ink)
        // The characters as the terminal has them, a cell's each: a letter
        // and its marks, a flag's two halves.
        val characters = BreakIterator.getCharacterInstance()
        characters.setText(text)
        val ends = generateSequence { characters.next().takeIf { it != BreakIterator.DONE } }.toList()
        if (ends.size != run.width) return drawText(canvas, text, 0, text.length, x, y, ink)
        var start = 0
        for ((at, end) in ends.withIndex()) {
            drawText(canvas, text, start, end, x + at * cell, y, ink)
            start = end
        }
    }

    /// From left to right as the terminal's cells go, whatever the script.
    private fun drawText(canvas: Canvas, text: String, start: Int, end: Int, x: Float, y: Float, ink: Paint) =
        canvas.drawTextRun(text, start, end, start, end, x, y, false, ink)
}
