package com.roversx.thinkterm

import android.content.res.Configuration
import android.graphics.BitmapFactory
import android.util.Base64
import android.view.HapticFeedbackConstants
import android.view.KeyEvent as AndroidKeyEvent
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.MutatePriority
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.togetherWith
import androidx.compose.animation.Crossfade
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.SizeTransform
import androidx.compose.animation.EnterExitState
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.add
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.wrapContentSize
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.CornerSize
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.minimumInteractiveComponentSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.MotionDurationScale
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.Measurable
import androidx.compose.ui.layout.MeasureResult
import androidx.compose.ui.layout.MeasureScope
import androidx.compose.ui.layout.layoutId
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.input.key.KeyEvent
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.round
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import com.kyant.backdrop.Backdrop
import com.kyant.backdrop.backdrops.layerBackdrop
import com.kyant.backdrop.backdrops.rememberLayerBackdrop
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import java.io.File
import org.json.JSONArray
import org.json.JSONObject
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.stopScroll
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.ui.input.pointer.positionChanged
import kotlinx.coroutines.Job
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import kotlin.math.abs
import androidx.compose.ui.graphics.BlurEffect
import androidx.compose.ui.graphics.TileMode
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.spring
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.withFrameMillis
import androidx.compose.runtime.withFrameNanos
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Paint
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.text.TextLayoutResult
import kotlin.math.floor
import kotlin.math.roundToInt
import androidx.compose.foundation.layout.imeAnimationTarget
import androidx.compose.foundation.layout.imeAnimationSource
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.navigationBars

// MARK: the chat as the core makes it (thinkterm_agent_chat::view::ChatView)

data class ChatView(
    val binding: String? = null,
    val sessionKey: String? = null,
    /// The pane the chat is with: a view of a chat shown before is told
    /// from one of the chat on show by it.
    val pane: Int,
    val agent: String,
    val title: String,
    /// "connecting", "working", "idle", "blocked" or "problem".
    val state: String,
    val stateLabel: String,
    val since: Long?,
    val busy: String?,
    /// While it works: words said one after another instead of `busy`.
    val busyWords: List<String> = emptyList(),
    val guessed: String?,
    val rows: List<ChatRow>,
    val more: Boolean,
    val moreLabel: String,
    val loadingOlder: Boolean,
    val ask: ChatAsk?,
    val problem: ChatProblem?,
    val notice: ChatNotice?,
    val placeholder: String,
    val canSend: Boolean,
    val canStop: Boolean,
    /// Files and pictures can be sent along.
    val canAttach: Boolean,
    /// The model in use and the others; null when the agent does not say.
    val model: ChatModelMenu?,
    /// What a `/` (or `$`) typed in the field offers.
    val commands: List<ChatCommand>,
    /// How full the model's context is: the ring in the bar and its sheet;
    /// null when the agent does not say.
    val context: ChatContext?,
    /// The agent runs an older ThinkTerm extension than the one in its
    /// folder: said over the field, with the button that loads the new one.
    val outdated: ChatOutdated?,
    /// The replies still being written, by row id.
    val writing: Set<String> = emptySet(),
    /// The line that opens the background tasks; null while there are none.
    val tasks: ChatTasksLine? = null,
)

data class ChatOutdated(val text: String, val action: ChatAction)

/// How full the context is (`fill` 0 to 1, null while not known; `level`
/// "ok", "high" or "full"), what fills it, and the session's totals.
data class ChatContext(
    val fill: Float?,
    val level: String,
    val percent: String,
    val heading: String,
    val amount: String,
    val parts: List<ChatContextPart>,
    val breakdown: String,
    val compactsAt: String?,
    val note: String?,
    val totalsHeading: String,
    val totals: List<Pair<String, String>>,
    /// The plan's usage limits: a window, and how much of it is used.
    val limitsHeading: String,
    val limits: List<ChatLimit>,
    val compact: String?,
)

/// One of the plan's usage limits: as said, how much is used (`fill` 0 to
/// 1), and `level` "ok", "high" or "full" for the bar's colour.
data class ChatLimit(val label: String, val value: String, val fill: Float, val level: String)

/// One part of the context: what it is ("system", "user", ... "free"),
/// as said, how much, and its share of the window.
data class ChatContextPart(val kind: String, val label: String, val amount: String, val share: Float, val percent: String)

/// A command the field offers: as typed (`/compact`), what it does, what
/// may follow it (a pick then puts it in the field rather than run it),
/// `here` for one the app does itself ("model": the model menu), what it
/// is ("skill", "command", "prompt") and the heading of its group.
data class ChatCommand(
    val name: String,
    val description: String,
    val args: String?,
    val here: String?,
    val kind: String = "command",
    val group: String = "",
)

/// The model button: what it says, and what it opens on -- the models,
/// each opening on how hard it can think.
data class ChatModelMenu(
    val label: String,
    val modelsHeading: String,
    val models: List<ChatModelChoice>,
    val effortsHeading: String,
)

/// A model; `efforts` empty for one picked as it is.
/// `description`: what it is for, in the agent's words; empty when it
/// does not say.
data class ChatModelChoice(val id: String, val label: String, val current: Boolean, val efforts: List<ChatOption>, val description: String = "")

data class ChatOption(val id: String, val label: String, val current: Boolean)

/// A picture or file sent with what was said: the key of its small
/// picture (`TerminalModel.chatThumbs`) when the host made one, and where
/// it is on the host.
data class ChatSent(val name: String, val image: Boolean, val picture: String?, val path: String?)

sealed class ChatRow {
    abstract val id: String

    /// `sending`: "sending" until the agent takes it, shown faded, or
    /// "failed", with `failed` under it and a tap sending it again. `note`:
    /// said while the agent worked, whether it joined the turn under way.
    data class User(
        override val id: String,
        val text: String,
        val attachments: List<ChatSent>,
        val sending: String? = null,
        val failed: String? = null,
        val note: String? = null,
    ) : ChatRow()
    /// `copy`: the words as written, for the last reply of a turn.
    data class Text(override val id: String, val blocks: List<MdBlock>, val copy: String? = null) : ChatRow()
    data class Fold(
        override val id: String,
        /// "think", "look", "run", "edit", "tool".
        val icon: String,
        val label: String,
        /// "running", "done", "failed", "declined", "stopped".
        val state: String,
        val badge: String?,
        val added: Int?,
        val removed: Int?,
        val open: Boolean,
        /// There is something to show when it opens; `body` is that,
        /// sent only while it is open.
        val canOpen: Boolean,
        val body: FoldBody?,
        /// The pictures it looked at, under its line.
        val pictures: List<ChatSent> = emptyList(),
    ) : ChatRow()

    /// What the agent did between two things said, as one line ("Ran 3
    /// commands") that opens on its folds; `rows` only while open.
    data class Group(
        override val id: String,
        val icon: String,
        val label: String,
        /// "running", "stopped", "done"; for one thing done, its own
        /// ("failed", "declined").
        val state: String,
        val badge: String?,
        /// For one change done, the lines it added and took out.
        val added: Int?,
        val removed: Int?,
        val open: Boolean,
        val rows: List<Fold>,
        /// Its folds' pictures, under its line while it is closed.
        val pictures: List<ChatSent> = emptyList(),
    ) : ChatRow()
    /// `aside`: said at the side, small, as the end of a turn is; `done`:
    /// when that turn was done (unix seconds), where known.
    data class Note(override val id: String, val text: String, val aside: Boolean = false, val done: Long? = null) : ChatRow()
}

sealed class FoldBody {
    data class Blocks(val blocks: List<MdBlock>) : FoldBody()
    data class Output(val text: String) : FoldBody()
    /// `paths`: the file each line opens, empty for one that opens none.
    data class Listing(val lines: List<String>, val paths: List<String> = emptyList()) : FoldBody()
    data class Diff(val files: List<DiffFile>) : FoldBody()
}

data class DiffFile(val path: String, val lines: List<DiffLine>)

/// A file the host showed (`TerminalModel.chatOpenFile`): code in lines of
/// coloured runs, Markdown laid out, a picture, or why it is not shown.
data class ChatShownFile(
    val path: String,
    val name: String,
    val size: String,
    /// "code", "markdown", "picture" or "none".
    val kind: String,
    val lines: List<List<ChatCodeRun>>,
    val blocks: List<MdBlock>,
    val picture: ImageBitmap?,
    /// Why it is not shown, or that only its start is.
    val note: String?,
)

/// A run of code in one colour; `kind` what it is ("keyword", "string",
/// "comment" ...), none for plain.
data class ChatCodeRun(val text: String, val kind: String?)
/// `t`: "add", "del", "ctx" or "hunk".
data class DiffLine(val t: String, val s: String)

sealed class MdBlock {
    data class Para(val spans: List<MdSpan>) : MdBlock()
    data class Heading(val level: Int, val spans: List<MdSpan>) : MdBlock()
    data class Item(val depth: Int, val mark: String, val spans: List<MdSpan>) : MdBlock()
    data class Quote(val spans: List<MdSpan>) : MdBlock()
    data class Code(val lang: String, val text: String) : MdBlock()
    object Rule : MdBlock()
    /// How each column lines up ("left", "center", "right", "none"), the
    /// header's cells, then the rows'.
    data class Table(val align: List<String>, val head: List<List<MdSpan>>, val rows: List<List<List<MdSpan>>>) : MdBlock()
}

data class MdSpan(val text: String, val bold: Boolean, val italic: Boolean, val code: Boolean, val strike: Boolean, val link: String?)

data class ChatAsk(
    val id: String,
    val label: String,
    val question: String,
    val body: String,
    val reason: String?,
    val place: String?,
    val choices: List<ChatChoice>,
    /// With no choices: the label of the way to the terminal, where the
    /// agent takes its answer.
    val terminal: String?,
    /// What a question asks; picks are sent with `chatAnswerQuestions`.
    val questions: List<ChatQuestion> = emptyList(),
)

/// `multi`: several of its options may be picked.
data class ChatQuestion(val question: String, val header: String, val multi: Boolean, val options: List<ChatQuestionOption>)
data class ChatQuestionOption(val label: String, val description: String)

data class ChatChoice(val id: String, val label: String, val lead: Boolean)
data class ChatProblem(val text: String, val detail: String, val action: ChatAction?)
data class ChatAction(val id: String, val label: String)
/// `kept`: what was typed and not sent, back in the field to be put right.
data class ChatNotice(val seq: Long, val text: String, val kept: String? = null)

internal data class ChatPublication<T>(val subscription: Long, val revision: Long, val value: T)
internal data class ChatReply(val row: ChatRow.Text, val writing: Boolean, val limits: List<ChatLimit>?) {
    fun applyTo(chat: ChatView): ChatView? {
        val last = chat.rows.lastOrNull() as? ChatRow.Text ?: return null
        if (last.id != row.id) return null
        val rows = chat.rows.toMutableList()
        rows[rows.lastIndex] = row
        val active = when {
            writing == (row.id in chat.writing) -> chat.writing
            writing -> chat.writing + row.id
            else -> chat.writing - row.id
        }
        return chat.copy(rows = rows, writing = active,
            context = if (limits == null) chat.context else chat.context?.copy(limits = limits))
    }
}

object ChatViews {
    private fun <T> publication(json: String, read: (JSONObject) -> T): ChatPublication<T>? = runCatching {
        val o = JSONObject(json)
        ChatPublication(o.getLong("subscription"), o.getLong("revision"), read(o.getJSONObject("value")))
    }.getOrNull()

    internal fun snapshot(json: String) = publication(json, ::view)

    internal fun reply(json: String) = publication(json) { value ->
        val text = row(value.getJSONObject("row")) as? ChatRow.Text ?: error("expected a reply")
        ChatReply(text, value.getBoolean("writing"), value.optJSONArray("limits")?.let(::limits))
    }

    private fun limits(array: JSONArray?): List<ChatLimit> = array.objects().map {
        ChatLimit(it.optString("label"), it.optString("value"), it.optDouble("fill", 0.0).toFloat().coerceIn(0f, 1f), it.optString("level"))
    }

    private fun view(o: JSONObject): ChatView =
        ChatView(
            binding = o.optStringOrNull("binding"),
            sessionKey = o.optStringOrNull("session_key"),
            pane = o.optInt("pane", -1),
            agent = o.optString("agent"),
            title = o.optString("title"),
            state = o.optString("state"),
            stateLabel = o.optString("state_label"),
            since = o.optLongOrNull("since"),
            busy = o.optStringOrNull("busy"),
            busyWords = o.optJSONArray("busy_words").strings(),
            tasks = ChatTasks.line(o.optJSONObject("tasks")),
            guessed = o.optStringOrNull("guessed"),
            rows = o.optJSONArray("rows").objects().mapNotNull(::row),
            more = o.optBoolean("more"),
            moreLabel = o.optString("more_label"),
            loadingOlder = o.optBoolean("loading_older"),
            ask = o.optJSONObject("ask")?.let { a ->
                ChatAsk(
                    id = a.optString("id"),
                    label = a.optString("label"),
                    question = a.optString("question"),
                    body = a.optString("body"),
                    reason = a.optStringOrNull("reason"),
                    place = a.optStringOrNull("place"),
                    choices = a.optJSONArray("choices").objects().map {
                        ChatChoice(it.optString("id"), it.optString("label"), it.optBoolean("lead"))
                    },
                    terminal = a.optStringOrNull("terminal"),
                    questions = a.optJSONArray("questions").objects().map { q ->
                        ChatQuestion(
                            question = q.optString("question"),
                            header = q.optString("header"),
                            multi = q.optBoolean("multi"),
                            options = q.optJSONArray("options").objects().map {
                                ChatQuestionOption(it.optString("label"), it.optString("description"))
                            },
                        )
                    },
                )
            },
            problem = o.optJSONObject("problem")?.let { p ->
                ChatProblem(
                    text = p.optString("text"),
                    detail = p.optString("detail"),
                    action = p.optJSONObject("action")?.let { ChatAction(it.optString("id"), it.optString("label")) },
                )
            },
            notice = o.optJSONObject("notice")?.let { ChatNotice(it.optLong("seq"), it.optString("text"), it.optStringOrNull("kept")) },
            placeholder = o.optString("placeholder"),
            canSend = o.optBoolean("can_send"),
            canStop = o.optBoolean("can_stop"),
            canAttach = o.optBoolean("can_attach"),
            model = o.optJSONObject("model")?.let { m ->
                ChatModelMenu(
                    label = m.optString("label"),
                    modelsHeading = m.optString("models_heading"),
                    models = m.optJSONArray("models").objects().map { c ->
                        ChatModelChoice(
                            c.optString("id"),
                            c.optString("label"),
                            c.optBoolean("current"),
                            c.optJSONArray("efforts").objects().map {
                                ChatOption(it.optString("id"), it.optString("label"), it.optBoolean("current"))
                            },
                            c.optString("description"),
                        )
                    },
                    effortsHeading = m.optString("efforts_heading"),
                )
            },
            commands = o.optJSONArray("commands").objects().map {
                ChatCommand(
                    it.optString("name"),
                    it.optString("description"),
                    it.optStringOrNull("args"),
                    it.optStringOrNull("here"),
                    // An older core says no kind: the name tells a skill.
                    it.optStringOrNull("kind") ?: if (it.optString("name").let { n -> n.startsWith("$") || n.startsWith("/skill:") }) "skill" else "command",
                    it.optString("group"),
                )
            },
            outdated = o.optJSONObject("outdated")?.let { u ->
                u.optJSONObject("action")?.let { a -> ChatOutdated(u.optString("text"), ChatAction(a.optString("id"), a.optString("label"))) }
            },
            writing = o.optJSONArray("writing").strings().toSet(),
            context = o.optJSONObject("context")?.let { c ->
                ChatContext(
                    fill = if (c.has("fill") && !c.isNull("fill")) c.optDouble("fill").toFloat() else null,
                    level = c.optString("level"),
                    percent = c.optString("percent"),
                    heading = c.optString("heading"),
                    amount = c.optString("amount"),
                    parts = c.optJSONArray("parts").objects().map {
                        ChatContextPart(it.optString("kind"), it.optString("label"), it.optString("amount"), it.optDouble("share").toFloat(), it.optString("percent"))
                    },
                    breakdown = c.optString("breakdown"),
                    compactsAt = c.optStringOrNull("compacts_at"),
                    note = c.optStringOrNull("note"),
                    totalsHeading = c.optString("totals_heading"),
                    totals = c.optJSONArray("totals").objects().map { it.optString("label") to it.optString("value") },
                    limitsHeading = c.optString("limits_heading"),
                    limits = limits(c.optJSONArray("limits")),
                    compact = c.optStringOrNull("compact"),
                )
            },
        )

    private fun row(r: JSONObject): ChatRow? {
        val id = r.optString("id")
        return when (r.optString("kind")) {
            "user" -> ChatRow.User(
                id,
                r.optString("text"),
                sent(r.optJSONArray("attachments")),
                r.optStringOrNull("sending"),
                r.optStringOrNull("failed"),
                r.optStringOrNull("note"),
            )
            "text" -> ChatRow.Text(id, blocks(r.optJSONArray("blocks")), r.optStringOrNull("copy"))
            "fold" -> ChatRow.Fold(
                id = id,
                icon = r.optString("icon"),
                label = r.optString("label"),
                state = r.optString("state"),
                badge = r.optStringOrNull("badge"),
                added = r.optIntOrNull("added"),
                removed = r.optIntOrNull("removed"),
                open = r.optBoolean("open"),
                canOpen = r.optBoolean("can_open"),
                body = r.optJSONObject("body")?.let(::body),
                pictures = sent(r.optJSONArray("pictures")),
            )
            "note" -> ChatRow.Note(id, r.optString("text"), r.optBoolean("aside"), r.optLongOrNull("done"))
            "group" -> ChatRow.Group(
                id = id,
                icon = r.optString("icon"),
                label = r.optString("label"),
                state = r.optString("state"),
                badge = r.optStringOrNull("badge"),
                added = r.optIntOrNull("added"),
                removed = r.optIntOrNull("removed"),
                open = r.optBoolean("open"),
                rows = r.optJSONArray("rows").objects().mapNotNull { row(it) as? ChatRow.Fold },
                pictures = sent(r.optJSONArray("pictures")),
            )
            else -> null
        }
    }

    private fun sent(array: JSONArray?): List<ChatSent> = array.objects().map {
        ChatSent(it.optString("name"), it.optBoolean("image"), it.optStringOrNull("picture"), it.optStringOrNull("path"))
    }

    /// A file the host showed ("chat_file"): the pane it is for, and the
    /// file, its picture decoded (off the screen's thread).
    data class FileReply(val pane: Int, val binding: String?, val file: ChatShownFile)

    fun file(json: String): FileReply? = runCatching {
        val o = JSONObject(json)
        FileReply(o.getInt("pane"), o.optStringOrNull("binding"), shown(o.getJSONObject("file")))
    }.getOrNull()

    /// The file itself, as the files page has it too (`FilesSaid`).
    fun shown(f: JSONObject): ChatShownFile {
        val picture = f.optStringOrNull("picture")?.let { data ->
            val bytes = android.util.Base64.decode(data, android.util.Base64.DEFAULT)
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()
        }
        return ChatShownFile(
            path = f.optString("path"),
            name = f.optString("name"),
            size = f.optString("size"),
            kind = f.optString("kind"),
            lines = f.optJSONArray("lines").let { lines ->
                if (lines == null) emptyList() else (0 until lines.length()).map { n ->
                    lines.optJSONArray(n).objects().map { ChatCodeRun(it.optString("t"), it.optStringOrNull("k")) }
                }
            },
            blocks = blocks(f.optJSONArray("blocks")),
            picture = picture,
            note = f.optStringOrNull("note"),
        )
    }

    private fun body(b: JSONObject): FoldBody? = when (b.optString("t")) {
        "text" -> FoldBody.Blocks(blocks(b.optJSONArray("blocks")))
        "output" -> FoldBody.Output(b.optString("text"))
        "list" -> FoldBody.Listing(b.optJSONArray("lines").strings(), b.optJSONArray("paths").strings())
        "diff" -> FoldBody.Diff(
            b.optJSONArray("files").objects().map { f ->
                DiffFile(f.optString("path"), f.optJSONArray("lines").objects().map { DiffLine(it.optString("t"), it.optString("s")) })
            }
        )
        else -> null
    }

    fun blocks(array: JSONArray?): List<MdBlock> = array.objects().mapNotNull { b ->
        val spans = { spans(b.optJSONArray("spans")) }
        when (b.optString("t")) {
            "para" -> MdBlock.Para(spans())
            "heading" -> MdBlock.Heading(b.optInt("level", 1), spans())
            "item" -> MdBlock.Item(b.optInt("depth"), b.optString("mark"), spans())
            "quote" -> MdBlock.Quote(spans())
            "code" -> MdBlock.Code(b.optString("lang"), b.optString("text"))
            "rule" -> MdBlock.Rule
            "table" -> MdBlock.Table(
                align = b.optJSONArray("align").strings(),
                head = cells(b.optJSONArray("head")),
                rows = (0 until (b.optJSONArray("rows")?.length() ?: 0)).map { cells(b.optJSONArray("rows")?.optJSONArray(it)) },
            )
            else -> null
        }
    }

    private fun cells(array: JSONArray?): List<List<MdSpan>> =
        if (array == null) emptyList() else (0 until array.length()).map { spans(array.optJSONArray(it)) }

    private fun spans(array: JSONArray?): List<MdSpan> = array.objects().map {
        MdSpan(
            text = it.optString("text"),
            bold = it.optBoolean("bold"),
            italic = it.optBoolean("italic"),
            code = it.optBoolean("code"),
            strike = it.optBoolean("strike"),
            link = it.optStringOrNull("link"),
        )
    }

    private fun JSONArray?.objects(): List<JSONObject> =
        if (this == null) emptyList() else (0 until length()).mapNotNull { optJSONObject(it) }

    private fun JSONArray?.strings(): List<String> =
        if (this == null) emptyList() else (0 until length()).map { optString(it) }

    private fun JSONObject.optStringOrNull(key: String): String? =
        if (has(key) && !isNull(key)) optString(key) else null

    private fun JSONObject.optLongOrNull(key: String): Long? =
        if (has(key) && !isNull(key)) optLong(key) else null

    private fun JSONObject.optIntOrNull(key: String): Int? =
        if (has(key) && !isNull(key)) optInt(key) else null
}

// MARK: the page

/// `base`, its text `scale` times as large: sp converted here still goes
/// through `base`'s own conversion, which grows a large system font size
/// less than in proportion, as the rest of the app does. At the standard
/// size `base` is used as it is.
private class ScaledText(private val base: Density, private val scale: Float) : Density by base {
    // Text laid out from the scale itself (as Compose's paragraphs are)
    // grows by it too.
    override val fontScale: Float get() = base.fontScale * scale

    override fun TextUnit.toDp(): Dp = if (isSp) with(base) { (value * scale).sp.toDp() } else with(base) { this@toDp.toDp() }

    override fun TextUnit.toPx(): Float = if (isSp) with(base) { (value * scale).sp.toPx() } else with(base) { this@toPx.toPx() }

    override fun Dp.toSp(): TextUnit = with(base) { (this@toSp.toSp().value / scale).sp }

    override fun Float.toSp(): TextUnit = with(base) { (this@toSp.toSp().value / scale).sp }
}

/// How large the chat's text is drawn, as its setting says.
internal fun chatTextScale(setting: String): Float = when (setting) {
    "s" -> 0.9f
    "l" -> 1.12f
    "xl" -> 1.25f
    else -> 1f
}

/// Further into the last row than any row is tall: a scroll to it ends at
/// the end of the list.
private const val TO_THE_END = 1 shl 20

private val Working = Color(0xFF34C759)
private val Waiting = Color(0xFFFF9F0A)
private val Resting = Color(0xFF8E8E93)
private val Added = Color(0xFF30D158)
private val Removed = Color(0xFFFF6961)

/// A state's dot: working, waiting on you, or at rest.
private fun stateDot(state: String?): Color = when (state) {
    "working" -> Working
    "blocked" -> Waiting
    else -> Resting
}

/// The agents a chat can be had with in the thread of the one on show,
/// that one among them, in the Agents panel's order; none when the
/// thread is not known.
private fun chatSiblings(model: TerminalModel, target: TerminalModel.ChatTarget): List<AgentRow> {
    val rows = model.agents?.rows ?: return emptyList()
    val thread = rows.firstOrNull { it.pane == target.pane }?.thread ?: return emptyList()
    return rows.filter { it.chat && it.thread == thread }
}

/// The chat with the agent of a pane, over that pane's terminal: what it
/// said and did, what it asks, and a field to say something. It is the
/// thread's view as its terminal is: the button at its top left brings out
/// the sidebar over it (`onSidebar`), as the terminal's does, and the one
/// at its right shows the terminal (`onTerminal`).
@OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)
@Composable
fun ChatPage(
    model: TerminalModel, sidebarSwipe: Modifier, onSidebar: () -> Unit, onTerminal: () -> Unit,
    onAgents: (() -> Unit)? = null, agentsOpen: Boolean = false,
) {
    val target = model.chatWith ?: return
    val chat = model.chat
    val chrome = LocalChrome.current
    val dark = chrome.dark
    val ground = listBackdrop(dark)
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val backdrop = rememberLayerBackdrop()
    val bars = WindowInsets.statusBars.asPaddingValues()
    val density = LocalDensity.current
    var footPx by remember { mutableIntStateOf(0) }
    val nav = WindowInsets.navigationBars
    val clearance = cornerClearance(side = 10.dp, radius = 24.dp, bottom = 8.dp + nav.asPaddingValues().calculateBottomPadding())
    // Follow the moving keyboard until the bottom corners need the room.
    // Switching margins on IME visibility jumps on the last frame.
    val floor = nav.add(WindowInsets(bottom = clearance + 6.dp))
    val footInsets = WindowInsets.ime.union(floor)
    // Like the card changing rows, the list takes its final room once.
    val listBottom = footPx + WindowInsets.imeAnimationTarget.union(floor).getBottom(density)
    // The bar's row (back, and whom the chat is with), as tall as the
    // system's text size makes it.
    var barRow by remember { mutableIntStateOf(with(density) { 38.dp.roundToPx() }) }
    // The page's height and its bar's: the room the field comes out into
    // (`FieldOut`).
    var pagePx by remember { mutableIntStateOf(0) }
    var headerPx by remember { mutableIntStateOf(0) }
    // A new subscription may have the same number of rows and the same
    // last message. Its initial scroll must still run for this list.
    val list = key(model.chatSubscription, chat?.binding) { rememberLazyListState() }
    DisposableEffect(list) {
        onDispose { PerformanceHistory.scroll(list, false) }
    }
    val scope = rememberCoroutineScope()
    // The context's sheet, risen from the bottom.
    var showContext by remember(target.pane) { mutableStateOf(false) }
    // The sub-tasks' sheet and the background tasks': kept here, not in the
    // lines that open them, which the list lets go of as new rows push
    // them on.
    var showSubtasks by remember(target.pane) { mutableStateOf(false) }
    var showTasks by remember(target.pane) { mutableStateOf(false) }

    // A reply on its way shows as it is written, a whole line at a time,
    // each fading in as the reply grows to hold it; or, set to blocks, only
    // once written whole.
    val streaming = model.settings.chatReveal != "blocks"
    val still = rememberReducedMotion()
    val reveal = remember(list) { Reveal() }
    // Opened at the end, and kept there while the person reads the end:
    // what comes next is in view as it comes.
    val rows = chat?.rows.orEmpty().let { all ->
        if (streaming) all else all.filter { it !is ChatRow.Text || it.id !in chat?.writing.orEmpty() }
    }
    val last = rows.lastOrNull()
    // The line the agent's sub-tasks fold into, the list's last item while
    // there are any; it comes and goes with no row of the chat's changing.
    val subtasks = chat?.let { shown -> model.agents?.rows?.firstOrNull { it.pane == shown.pane } }
        ?.subtasksSummary.orEmpty()
    val plainLoading = chat == null || (chat.state == "connecting" && rows.isEmpty() &&
        !chat.more && chat.guessed == null && chat.busy == null && subtasks.isEmpty())
    // Whether there is a background tasks' line, the list's last item: read
    // on its own, as what it says changes every second while a run works,
    // and the page is not drawn again for that.
    val hasTasks by remember(model) { derivedStateOf { model.chatTasks != null } }
    // Past the last row: the busy line, the sub-tasks' line, and the
    // background tasks' line.
    val after = (if (chat?.busy != null) 1 else 0) + (if (chat != null && subtasks.isNotEmpty()) 1 else 0) +
        (if (chat != null && hasTasks) 1 else 0)
    var opened by remember(list) { mutableStateOf(false) }
    // Just said something: what comes of it is shown, wherever the person was.
    var follow by remember(list) { mutableStateOf(false) }
    // The field out over the page for a long message, and how far out it
    // is: it springs out, a little past and back, and settles in again
    // without passing. The list keeps the room it had under the field
    // meanwhile, and what stands over the field waits for it to be back.
    var fieldOut by remember(target.pane) { mutableStateOf(false) }
    val fieldOutness = animateFloatAsState(
        if (fieldOut) 1f else 0f,
        if (fieldOut) spring(dampingRatio = 0.8f, stiffness = 400f) else spring(dampingRatio = 1f, stiffness = 500f),
        label = "field out",
    )
    val fieldMoving by remember(target.pane) { derivedStateOf { fieldOut || fieldOutness.value > 0f } }
    // All out, the field is opaque: nothing need blur under it.
    val fieldSettled by remember(target.pane) { derivedStateOf { fieldOut && fieldOutness.value >= 0.995f } }
    var footRaw by remember { mutableIntStateOf(0) }
    // Back in, the cards over the field come back after it: the list keeps
    // the room it had until they fill it again (or, one gone while the
    // field was out, a moment later), not dropping and rising as they do.
    var footHeld by remember(target.pane) { mutableStateOf(false) }
    // The field changing rows (`FieldOut.ahead`): how much more its card
    // has to grow (less, to shrink) on the way. The list takes the room it
    // will have at once and keeps it as the card goes, not laid out again
    // at each step; anything else down here (the keyboard's margin) counts
    // as it comes.
    var footAhead by remember(target.pane) { mutableStateOf<(() -> Int)?>(null) }
    LaunchedEffect(fieldMoving) {
        if (fieldMoving) {
            footHeld = true
            return@LaunchedEffect
        }
        // As long as their way in (`Appearing`), at the phone's pace.
        val pace = coroutineContext[MotionDurationScale]?.scaleFactor ?: 1f
        withTimeoutOrNull((450 * pace).toLong()) { snapshotFlow { footRaw >= footPx }.first { it } }
        footHeld = false
        // Changing rows, the room it will have.
        footPx = footRaw + (footAhead?.invoke() ?: 0)
    }
    // The row on top when older ones were asked for: it stays in its place.
    var keep by remember(list) { mutableStateOf<String?>(null) }
    // Whether the person reads the end: as their last scroll (or the last
    // one made here) left the list. What comes in below does not change
    // it: rows that came in a burst once read as a scroll away from it.
    var reading by remember(list) { mutableStateOf(true) }
    // Gliding to the end for the button: once there, the end is read, even
    // if more came in on the way and it stopped short of it.
    var jumping by remember(list) { mutableStateOf(false) }
    LaunchedEffect(list) {
        // The first layout, before the initial scroll, is not a user scroll.
        snapshotFlow { list.isScrollInProgress }.drop(1).collect { scrolling ->
            PerformanceHistory.scroll(list, scrolling)
            if (!scrolling && !jumping) reading = !list.canScrollForward
        }
    }
    // A docked column can reflow the last reply without changing its text.
    var transcriptWidth by remember { mutableIntStateOf(0) }
    LaunchedEffect(list, rows.size, last, chat?.busy, chat?.loadingOlder, listBottom, transcriptWidth, subtasks.isNotEmpty(), hasTasks) {
        if (rows.isEmpty()) return@LaunchedEffect
        // The list's items as composed below: what goes before the rows,
        // the rows, and the line after them.
        val before = (if (chat?.more == true) 1 else 0) + (if (chat?.guessed != null) 1 else 0)
        keep?.let { id ->
            val at = rows.indexOfFirst { it.id == id }
            if (at > 0) {
                keep = null
                opened = true
                list.scrollToItem(before + at)
                return@LaunchedEffect
            }
            if (chat?.loadingOlder != true) keep = null
        }
        // A scroll on its way (a fling up from the end) is the person's: what
        // comes in meanwhile does not pull the list back.
        val atEnd = !opened || follow || (reading && !list.isScrollInProgress)
        try {
            if (atEnd && last != null) {
                follow = false
                // To the end of the last row, however much taller than the
                // screen it is: the list stops where its content does.
                list.scrollToItem(before + rows.size - 1 + after, TO_THE_END)
            }
        } finally {
            // Shown from here on: it opens at its end, not at its start for
            // a frame before going there -- and shown all the same when a
            // finger on the list took the scroll from this one.
            opened = true
        }
    }
    // The rows on show when the chat opened come as they are; later ones
    // come in.
    LaunchedEffect(list, rows.isNotEmpty()) {
        if (rows.isNotEmpty()) reveal.prime(rows)
    }
    // What the core let go of (past what it keeps, another session) is
    // let go here too.
    LaunchedEffect(list, rows) { reveal.prune(rows.mapTo(HashSet()) { it.id }) }
    // Replies on their way catch up with the whole lines come of them, a
    // little each frame, the list following the end as they grow when the
    // person reads there. It rests a few frames after all have caught up
    // (what just came is laid out a frame later), until more comes.
    val texts = rows.filterIsInstance<ChatRow.Text>()
    val wanted = texts.sumOf { reveal.lengthOf(it) }
    val writingNow by rememberUpdatedState(chat?.writing.orEmpty())
    val textsNow by rememberUpdatedState(texts)
    val toEnd by rememberUpdatedState(suspend {
        if (reading && !list.isScrollInProgress && rows.isNotEmpty()) {
            val before = (if (chat?.more == true) 1 else 0) + (if (chat?.guessed != null) 1 else 0)
            list.scrollToItem(before + rows.size - 1 + after, TO_THE_END)
        }
    })
    LaunchedEffect(list, wanted, chat?.writing, reveal.wakes, streaming, still) {
        if (!streaming || still) return@LaunchedEffect
        var spare = REVEAL_SPARE
        while (spare > 0) {
            val moved = withFrameNanos { now -> reveal.step(textsNow, writingNow, now) }
            if (moved) {
                spare = REVEAL_SPARE
                toEnd()
            } else {
                spare--
            }
        }
        reveal.rest()
    }

    Box(Modifier.fillMaxSize().background(ground).onSizeChanged { pagePx = it.height }) {
        // The bars sample a uniform ground while only the loading indicator is shown.
        // Its animation stays in the list and does not invalidate the blur source.
        if (plainLoading) Spacer(Modifier.matchParentSize().layerBackdrop(backdrop).background(ground))
        // Whatever no part of the page takes stays here: under the page is
        // the terminal, which a tap would focus and raise its keyboard for.
        Box(
            Modifier.matchParentSize().pointerInput(Unit) {
                awaitPointerEventScope {
                    while (true) awaitPointerEvent().changes.forEach { it.consume() }
                }
            }
        )
        // The chat's text as large as its setting makes it: what was said,
        // and what was done; the bars keep theirs.
        val textScale = chatTextScale(model.settings.chatText)
        val scaled = remember(density, textScale) { if (textScale == 1f) density else ScaledText(density, textScale) }
        CompositionLocalProvider(LocalDensity provides scaled) {
        LazyColumn(
            state = list,
            modifier = Modifier
                .fillMaxSize()
                .onSizeChanged { transcriptWidth = it.width }
                // On the main pass, scrollable code and tables get the drag first.
                .then(sidebarSwipe)
                .graphicsLayer { alpha = if (opened || rows.isEmpty()) 1f else 0f }
                .then(if (plainLoading) Modifier else Modifier.layerBackdrop(backdrop))
                .background(ground),
            contentPadding = PaddingValues(
                start = 16.dp,
                end = 16.dp,
                top = bars.calculateTopPadding() + 24.dp + with(density) { barRow.toDp() },
                bottom = with(density) { listBottom.toDp() } + 16.dp,
            ),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (chat?.more == true) {
                item(key = "tt:more") {
                    Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                        if (chat.loadingOlder) {
                            CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp, color = secondary)
                        } else {
                            // Not glass: the list is the backdrop, and glass in
                            // it would draw itself inside itself without end.
                            Text(
                                chat.moreLabel,
                                fontSize = 13.sp,
                                color = secondary,
                                modifier = Modifier
                                    .clip(CircleShape)
                                    .background(if (dark) Color(0xFF2C2C2E) else Color(0xFFE9E9EB))
                                    .clickable {
                                        keep = rows.firstOrNull()?.id
                                        model.chatOlder()
                                    }
                                    .padding(horizontal = 14.dp, vertical = 7.dp),
                            )
                        }
                    }
                }
            }
            chat?.guessed?.let { text ->
                item(key = "tt:guessed") {
                    Text(text, fontSize = 12.5.sp, color = secondary, textAlign = TextAlign.Center, modifier = Modifier.fillMaxWidth())
                }
            }
            if (chat == null || (rows.isEmpty() && chat.state == "connecting")) {
                item(key = "tt:connecting") {
                    // And what it waits for, when the agent is being had to
                    // take ThinkTerm in.
                    Column(
                        Modifier.fillMaxWidth().padding(top = 80.dp, start = 32.dp, end = 32.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        CircularProgressIndicator(Modifier.size(22.dp), strokeWidth = 2.dp, color = secondary)
                        chat?.stateLabel?.takeIf { it.isNotEmpty() }?.let { label ->
                            Text(label, fontSize = 13.sp, color = secondary, textAlign = TextAlign.Center)
                        }
                    }
                }
            }
            // Nothing said yet: whom the chat is with, where the words will be.
            if (chat != null && rows.isEmpty() && chat.state != "connecting" && chat.problem == null && !chat.more) {
                item(key = "tt:empty") {
                    Column(
                        Modifier.fillParentMaxWidth().fillParentMaxHeight(0.5f).animateItem(fadeInSpec = tween(300), fadeOutSpec = null),
                        verticalArrangement = Arrangement.Bottom,
                        horizontalAlignment = Alignment.CenterHorizontally,
                    ) {
                        Box(
                            Modifier.size(52.dp).clip(CircleShape).background(chrome.ink.copy(alpha = 0.06f)),
                            contentAlignment = Alignment.Center,
                        ) {
                            DesktopIcon("message-circle", size = 24.dp, tint = secondary)
                        }
                        Spacer(Modifier.height(12.dp))
                        Text(chat.agent.ifEmpty { target.agent }, fontSize = 18.sp, fontWeight = FontWeight.SemiBold, color = chrome.ink)
                        Text(target.place, fontSize = 13.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                }
            }
            // Rows come in fading. None slides as the one above it grows (a
            // reply being written): the list stays still under the words.
            // One that goes is gone at once (a fading one was left behind
            // on screen).
            items(rows, key = { it.id }) { row ->
                val fresh = reveal.fresh(row.id, rows)
                Entering(fresh && !still) {
                    ChatRowView(row, model, dark, reveal.takeIf { streaming && !still }) { writingNow }
                }
            }
            chat?.busy?.let { busy ->
                item(key = "tt:busy") {
                    Box(Modifier.animateItem(fadeInSpec = tween(220), placementSpec = null, fadeOutSpec = null)) {
                        Busy(busy, chat.busyWords, chat.since, secondary, dark)
                    }
                }
            }
            // Only while there are sub-tasks: an empty item would still
            // take a gap of the list's spacing.
            if (chat != null && subtasks.isNotEmpty()) {
                item(key = "tt:subtasks") { SubtasksLine(subtasks, secondary) { showSubtasks = true } }
            }
            if (chat != null && hasTasks) {
                item(key = "tt:tasks") {
                    // Its words and spinner alone: the revision beside them
                    // changes every second while a run works.
                    val line by remember { derivedStateOf { model.chatTasks?.let { it.label to it.running } } }
                    line?.let { (label, running) -> TasksLine(label, running, secondary) { showTasks = true } }
                }
            }
        }
        }

        // The bar: back, and whom the chat is with. Its two lines reach
        // far down it: what scrolls under them is covered, and fades in
        // only below them, where the list begins -- however tall the
        // system's text size makes them.
        Box(
            Modifier
                .fillMaxWidth()
                .onSizeChanged { headerPx = it.height }
                // Nearly all ground under its words: no line passing under
                // them reads as a smudge beside them.
                .progressiveBlur(backdrop, ground, top = true, solid = bars.calculateTopPadding() + 6.dp + with(density) { barRow.toDp() }, cover = 0.94f)
                .padding(start = 12.dp, end = 12.dp, top = 6.dp + bars.calculateTopPadding(), bottom = 18.dp),
        ) {
            Row(
                Modifier.onSizeChanged { barRow = it.height },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                val sidebar = tr("sidebar")
                Box(
                    Modifier
                        .size(40.dp)
                        .glass(backdrop, dark, CircleShape)
                        .clickable(role = Role.Button, onClick = onSidebar)
                        .semantics { contentDescription = sidebar },
                    contentAlignment = Alignment.Center,
                ) {
                    DesktopIcon("panel-left", size = 20.dp, tint = chrome.ink)
                }
                // The other agents of its thread a chat can be had with: the
                // title then switches between them.
                val others = chatSiblings(model, target)
                var picking by remember(target.pane) { mutableStateOf(false) }
                Column(
                    Modifier
                        .weight(1f)
                        .then(if (others.size > 1) Modifier.clickable(role = Role.Button) { picking = true } else Modifier),
                    verticalArrangement = Arrangement.spacedBy(1.dp),
                ) {
                    // The conversation's own name when the agent gives one,
                    // with where it is under it; else where it is.
                    val named = chat?.title?.takeIf { it.isNotEmpty() }
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                        // Smaller as it grows longer, to a point; past that, cut.
                        BasicText(
                            named ?: target.place,
                            style = TextStyle(fontSize = 16.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold, color = chrome.ink),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            autoSize = TextAutoSize.StepBased(minFontSize = 11.sp, maxFontSize = 16.sp, stepSize = 0.5.sp),
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        if (others.size > 1) DesktopIcon("chevrons-up-down", size = 14.dp, tint = secondary)
                    }
                    AppMenu(expanded = picking, onDismissRequest = { picking = false }) {
                        for (row in others) {
                            val shown = row.pane == target.pane && row.agentId == target.agent
                            AppMenuItem(
                                text = {
                                    Column {
                                        Text(row.name)
                                        Text(
                                            listOf(row.stateLabel, row.title).filter { it.isNotEmpty() }.joinToString(" · "),
                                            fontSize = 12.sp,
                                            color = secondary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                },
                                leadingIcon = {
                                    Box(Modifier.size(8.dp).clip(CircleShape).background(stateDot(row.state)))
                                },
                                selected = shown,
                                onClick = {
                                    picking = false
                                    if (!shown) model.openChat(row)
                                },
                            )
                        }
                    }
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Box(Modifier.size(7.dp).clip(CircleShape).background(stateDot(chat?.state)))
                        val who = chat?.agent?.takeIf { it.isNotEmpty() } ?: target.agent
                        val said = listOfNotNull(who, chat?.stateLabel?.takeIf { it.isNotEmpty() }, named?.let { target.place.takeIf { it.isNotEmpty() } })
                        Text(said.joinToString(" · "), fontSize = 12.5.sp, lineHeight = 16.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                }
                chat?.context?.let { context -> ContextRing(context, backdrop, dark) { showContext = true } }
                val terminal = tr("chat.terminal")
                Box(
                    Modifier
                        .size(40.dp)
                        .glass(backdrop, dark, CircleShape)
                        .clickable(role = Role.Button, onClick = onTerminal)
                        .semantics { contentDescription = terminal },
                    contentAlignment = Alignment.Center,
                ) {
                    DesktopIcon("square-terminal", size = 19.dp, tint = chrome.ink)
                }
                if (onAgents != null) {
                    val agents = tr("panel.agents")
                    Box(
                        Modifier.size(40.dp).glass(backdrop, dark, CircleShape)
                            .clickable(role = Role.Button, onClick = onAgents)
                            .semantics { contentDescription = agents; selected = agentsOpen },
                        contentAlignment = Alignment.Center,
                    ) {
                        DesktopIcon("panel-right", size = 19.dp, tint = chrome.ink)
                    }
                }
            }
        }

        // Scrolled up to read: a way back down to what comes now.
        Box(
            Modifier
                .align(Alignment.BottomCenter)
                .windowInsetsPadding(footInsets)
                .padding(bottom = with(density) { footPx.toDp() } + 10.dp),
        ) {
            val down = tr("chat.latest")
            AnimatedVisibility(
                // Not while the end is read: a reply growing there would
                // have it come and go as the list catches up.
                visible = rows.isNotEmpty() && !reading && list.canScrollForward,
                enter = fadeIn(tween(160)) + scaleIn(tween(160), initialScale = 0.8f),
                exit = fadeOut(tween(120)) + scaleOut(tween(120), targetScale = 0.8f),
            ) {
                Box(
                    Modifier
                        .size(40.dp)
                        .glass(backdrop, dark, CircleShape)
                        .clickable(role = Role.Button) {
                            scope.launch {
                                jumping = true
                                try {
                                    list.stopScroll(MutatePriority.PreventUserInput)
                                    list.animateScrollToItem((list.layoutInfo.totalItemsCount - 1).coerceAtLeast(0), TO_THE_END)
                                    // What came in on the way: there too, at once.
                                    list.scrollToItem((list.layoutInfo.totalItemsCount - 1).coerceAtLeast(0), TO_THE_END)
                                    reading = true
                                } finally {
                                    jumping = false
                                }
                            }
                        }
                        .semantics { contentDescription = down },
                    contentAlignment = Alignment.Center,
                ) {
                    DesktopIcon("arrow-down", size = 18.dp, tint = chrome.ink)
                }
            }
        }

        val context = chat?.context
        if (showContext && context != null) {
            ContextSheet(context, dark, onDismiss = { showContext = false }) { model.chatCommand("/compact") }
        }
        if (showSubtasks) {
            SubtasksSheet(model, target.pane, subtasks, dark, secondary) { showSubtasks = false }
        }
        if (showTasks && chat != null) {
            TasksSheet(model, dark, secondary) { showTasks = false }
        }
        model.chatFileOpen?.let { path -> ChatFileSheet(path, model, dark) { model.chatFileOpen = null } }

        val keyboardUp = WindowInsets.isImeVisible
        // What it asks, or what is wrong, over the field to answer in.
        // What scrolls under them blurs and fades into the ground toward
        // the screen's edge, as under iOS's bars: never read through them.
        Column(
            Modifier
                .align(Alignment.BottomCenter)
                .fillMaxWidth()
                .then(if (fieldSettled) Modifier else Modifier.progressiveBlur(backdrop, ground, top = false, cover = 0.94f))
                // The field coming out takes the ground with it: nothing of
                // the chat shows beside it, all out.
                .drawBehind {
                    val t = fieldOutness.value.coerceIn(0f, 1f)
                    if (t > 0f) drawRect(ground.copy(alpha = t))
                }
                .windowInsetsPadding(footInsets)
                .onSizeChanged {
                    footRaw = it.height
                    if (!fieldMoving && !footHeld) footPx = it.height + (footAhead?.invoke() ?: 0)
                }
                .padding(start = 10.dp, end = 10.dp, top = 14.dp, bottom = 8.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // A chat's notices are numbered from one again: the count of
            // the ones shown is the chat's own.
            key(target.pane) { Notice(chat?.notice, backdrop, dark, hidden = fieldMoving) }
            // Cards over the field rise in and drop away, keeping what they
            // said while they go -- and while the field is out over the page,
            // where it is all there is down here.
            Appearing(target.pane, chat?.problem?.takeUnless { fieldMoving }) { ProblemCard(it, model, backdrop, dark) }
            Appearing(target.pane, chat?.outdated?.takeUnless { fieldMoving }) { OutdatedCard(it, model, backdrop, dark) }
            // The field keeps its room first; an ask scrolls in what is left.
            Appearing(target.pane, chat?.ask?.takeUnless { fieldMoving }, Modifier.weight(1f, fill = false)) {
                AskCard(it, model, backdrop, dark, onTerminal = { model.closeChat() })
            }
            // Out, the field reaches up to the bar's row, over its fading
            // foot, from over the keyboard or the screen's foot: the page
            // less this column's own margins.
            val insets by rememberUpdatedState(footInsets)
            val keyboardShown by rememberUpdatedState(keyboardUp)
            val view = LocalView.current
            val out = remember(target.pane, view) {
                FieldOut(
                    out = { fieldOut },
                    moving = { fieldMoving },
                    outness = { fieldOutness.value },
                    room = { pagePx - headerPx - insets.getBottom(this) - (14.dp + 8.dp - 18.dp).roundToPx() },
                    set = { fieldOut = it },
                    // As last composed, and as the window has it now: the
                    // first still says shown as the keyboard ends its way down.
                    keyboardShown = {
                        keyboardShown && ViewCompat.getRootWindowInsets(view)?.isVisible(WindowInsetsCompat.Type.ime()) != false
                    },
                    ahead = { left ->
                        // Held as the cards over it come back, the list
                        // keeps their room, and the card's rows change it.
                        if (left != null && footHeld && !fieldMoving) footPx += left()
                        footAhead = left
                        if (!fieldMoving && !footHeld) footPx = footRaw + (left?.invoke() ?: 0)
                    },
                )
            }
            key(target.pane, model.chatDraft) {
                ChatField(chat, target, model, backdrop, dark, out, onSend = { follow = true })
            }
        }
        // Keep this above the composer even when the editor is expanded.
        if (model.chatCleanupWarning) {
            Text(
                tr("chat.cleanup_failed"),
                color = MaterialTheme.colorScheme.onErrorContainer,
                textAlign = TextAlign.Center,
                fontSize = 14.sp,
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = with(density) { headerPx.toDp() }, start = 12.dp, end = 12.dp)
                    .background(MaterialTheme.colorScheme.errorContainer, RoundedCornerShape(18.dp))
                    .padding(horizontal = 14.dp, vertical = 10.dp),
            )
        }
    }
}

@Composable
private fun ChatRowView(row: ChatRow, model: TerminalModel, dark: Boolean, reveal: Reveal? = null, writing: () -> Set<String> = { emptySet() }) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    when (row) {
        is ChatRow.User -> Column(
            Modifier
                .fillMaxWidth()
                // On its way, faint until the agent takes it.
                .graphicsLayer { alpha = if (row.sending == "sending") 0.55f else 1f },
            horizontalAlignment = Alignment.End,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (row.attachments.isNotEmpty()) SentFiles(row.attachments, model, dark)
            if (row.text.isNotEmpty()) {
                SelectionContainer {
                    Text(
                        symbolsFilled(row.text),
                        fontSize = 16.sp,
                        lineHeight = 23.sp,
                        color = ink,
                        modifier = Modifier
                            .widthIn(max = 320.dp)
                            .clip(RoundedCornerShape(20.dp, 20.dp, 6.dp, 20.dp))
                            .background(if (dark) Color(0xFF2C2C2E) else Color(0xFFE9E9EB))
                            .padding(horizontal = 14.dp, vertical = 9.dp),
                    )
                }
            }
            // Keep a delivery warning separate from the retry button.
            if (row.note != null) {
                Text(row.note, fontSize = 12.sp, color = secondary, modifier = Modifier.padding(end = 6.dp))
            }
            if (row.sending == "failed") {
                val again = row.failed.orEmpty()
                val binding = model.chat?.binding
                Row(
                    Modifier
                        .clip(RoundedCornerShape(8.dp))
                        .clickable(role = Role.Button) { model.chatResend(row.id, binding) }
                        .semantics { contentDescription = again }
                        .padding(horizontal = 6.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    DesktopIcon("triangle-alert", size = 14.dp, tint = Color(0xFFFF453A))
                    Text(again, fontSize = 12.5.sp, color = Color(0xFFFF453A))
                }
            }
        }
        // On its way, it grows a whole line at a time, each fading in.
        is ChatRow.Text -> Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            if (reveal != null) {
                LineReveal(reveal.marksOf(row.id), { reveal.linesOf(row.id, row.id in writing()) }, { reveal.wake(row.id) }) {
                    SelectionContainer { MdBlocks(row.blocks, ink, dark, onCopy = model::copyQuietly) }
                }
            } else {
                SelectionContainer { MdBlocks(row.blocks, ink, dark, onCopy = model::copyQuietly) }
            }
            // The answer whole, as written.
            row.copy?.let { words -> CopyButton(secondary, size = 15.dp) { model.copyQuietly(words) } }
        }
        is ChatRow.Fold -> FoldView(row, model, dark, secondary)
        is ChatRow.Group -> GroupView(row, model, dark, secondary)
        is ChatRow.Note -> if (row.aside) {
            // The end of a turn, small at the side: how long it worked,
            // and when it was done.
            val done = row.done?.let { at ->
                // Said again in another language, and on another day (a
                // time today becomes a date).
                remember(at, AppLanguage.tag, java.time.LocalDate.now()) { tr("chat.note.done", timeWords(at).replace('\n', ' ')) }
            }
            Text(
                if (done != null) "${row.text} · $done" else row.text,
                fontSize = 12.sp,
                color = secondary.copy(alpha = 0.85f),
                modifier = Modifier.fillMaxWidth(),
            )
        } else {
            Text(
                row.text,
                fontSize = 12.5.sp,
                color = secondary,
                textAlign = TextAlign.Center,
                modifier = Modifier.fillMaxWidth(),
            )
        }
    }
}

@Composable
private fun FoldView(row: ChatRow.Fold, model: TerminalModel, dark: Boolean, secondary: Color) {
    // Turned at the tap, before the core's view comes back with what opens.
    val open = rememberOpen(row.id, row.open)
    Column(Modifier.fillMaxWidth()) {
        Row(
            Modifier
                .fillMaxWidth()
                .heightIn(min = 28.dp)
                .clip(RoundedCornerShape(8.dp))
                .clickable(enabled = row.canOpen) {
                    open.value = !open.value
                    model.chatToggle(row.id)
                }
                .padding(vertical = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            if (row.state == "running") {
                CircularProgressIndicator(Modifier.size(12.dp), strokeWidth = 1.5.dp, color = secondary)
            } else {
                Chevron(open.value, secondary)
            }
            DesktopIcon(foldIcon(row.icon), size = 15.dp, tint = secondary)
            Text(
                symbolsFilled(row.label),
                fontSize = 14.sp,
                color = secondary,
                maxLines = if (open.value && row.icon == "note") Int.MAX_VALUE else 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
            row.added?.takeIf { it > 0 }?.let { Text("+$it", fontSize = 13.sp, color = Added) }
            row.removed?.takeIf { it > 0 }?.let { Text("−$it", fontSize = 13.sp, color = Removed) }
            when (row.state) {
                "failed" -> Text(row.badge ?: "✕", fontSize = 12.5.sp, color = Removed)
                "declined" -> Text(row.badge ?: "", fontSize = 12.5.sp, color = Waiting)
                "done" -> if (row.icon == "run") DesktopIcon("check", size = 13.dp, tint = Added)
            }
        }
        // The pictures it looked at, under its line, open or not.
        if (row.pictures.isNotEmpty()) ToolPictures(row.pictures, model, Modifier.padding(start = 22.dp, top = 4.dp, bottom = 4.dp))
        // What opens slides open and fades in, and closes the same way: the
        // last body shown stays on show while it goes.
        var shown by remember(row.id) { mutableStateOf(row.body) }
        if (row.body != null) shown = row.body
        AnimatedVisibility(
            visible = open.value && row.open && row.body != null,
            enter = expandVertically(tween(220)) + fadeIn(tween(220)),
            exit = shrinkVertically(tween(180)) + fadeOut(tween(140)),
        ) {
            shown?.let { body -> Box(Modifier.padding(start = 20.dp, top = 4.dp)) { FoldBodyView(body, dark, secondary) { model.chatOpenFile(it) } } }
        }
    }
}

/// `value`'s card, rising in as it comes and dropping away as it goes, with
/// what it last said -- the chat's own (`chat`), and not to be tapped once
/// it is going.
@Composable
private fun <T : Any> Appearing(chat: Int, value: T?, modifier: Modifier = Modifier, content: @Composable (T) -> Unit) {
    var last by remember(chat) { mutableStateOf(value) }
    if (value != null) last = value
    AnimatedVisibility(
        visible = value != null,
        modifier = modifier,
        enter = fadeIn(tween(200)) + slideInVertically(tween(220)) { it / 4 } + expandVertically(tween(220), expandFrom = Alignment.Bottom),
        exit = fadeOut(tween(150)) + shrinkVertically(tween(200), shrinkTowards = Alignment.Bottom),
    ) {
        val going = value == null
        Box(
            if (!going) Modifier else Modifier.pointerInput(Unit) {
                awaitPointerEventScope {
                    while (true) awaitPointerEvent(PointerEventPass.Initial).changes.forEach { it.consume() }
                }
            },
        ) {
            last?.let { content(it) }
        }
    }
}

/// Whether a row is open, as last tapped: turned at once, and following
/// the core's view when that says otherwise (another of the person's
/// devices, a fold opened by the core itself).
@Composable
private fun rememberOpen(id: String, open: Boolean): androidx.compose.runtime.MutableState<Boolean> {
    val state = remember(id) { mutableStateOf(open) }
    LaunchedEffect(open) { state.value = open }
    return state
}

/// The fold's chevron: right when shut, turning down as it opens.
@Composable
private fun Chevron(open: Boolean, tint: Color) {
    val turn by animateFloatAsState(if (open) 90f else 0f, tween(200), label = "chevron")
    DesktopIcon("chevron-right", size = 13.dp, tint = tint, modifier = Modifier.graphicsLayer { rotationZ = turn })
}

/// Work done between two things said, as one line; open, its folds.
@Composable
private fun GroupView(row: ChatRow.Group, model: TerminalModel, dark: Boolean, secondary: Color) {
    val open = rememberOpen(row.id, row.open)
    Column(Modifier.fillMaxWidth()) {
        Row(
            Modifier
                .fillMaxWidth()
                .heightIn(min = 28.dp)
                .clip(RoundedCornerShape(8.dp))
                .clickable {
                    open.value = !open.value
                    model.chatToggle(row.id)
                }
                .padding(vertical = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            if (row.state == "running") {
                CircularProgressIndicator(Modifier.size(12.dp), strokeWidth = 1.5.dp, color = secondary)
            } else {
                Chevron(open.value, secondary)
            }
            DesktopIcon(foldIcon(row.icon), size = 15.dp, tint = secondary)
            Text(
                symbolsFilled(row.label),
                fontSize = 14.sp,
                color = secondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
            row.added?.takeIf { it > 0 }?.let { Text("+$it", fontSize = 13.sp, color = Added) }
            row.removed?.takeIf { it > 0 }?.let { Text("−$it", fontSize = 13.sp, color = Removed) }
            row.badge?.let { Text(it, fontSize = 12.5.sp, color = if (row.state == "declined") Waiting else Removed) }
        }
        // Closed, its folds' pictures under its line.
        if (row.pictures.isNotEmpty() && !open.value) ToolPictures(row.pictures, model, Modifier.padding(start = 22.dp, top = 4.dp, bottom = 4.dp))
        var shown by remember(row.id) { mutableStateOf(row.rows) }
        if (row.rows.isNotEmpty()) shown = row.rows
        AnimatedVisibility(
            visible = open.value && row.open && row.rows.isNotEmpty(),
            enter = expandVertically(tween(220)) + fadeIn(tween(220)),
            exit = shrinkVertically(tween(180)) + fadeOut(tween(140)),
        ) {
            Column(
                Modifier.padding(start = 20.dp, top = 2.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                for (fold in shown) key(fold.id) { FoldView(fold, model, dark, secondary) }
            }
        }
    }
}

private fun foldIcon(icon: String) = when (icon) {
    "think" -> "lightbulb"
    "look" -> "file-text"
    "run" -> "terminal"
    "edit" -> "pencil"
    "group" -> "layers"
    // Something other than the person put in the conversation: a report.
    "note" -> "scroll-text"
    else -> "wrench"
}

@Composable
private fun FoldBodyView(body: FoldBody, dark: Boolean, secondary: Color, onOpen: (String) -> Unit = {}) {
    val mono = monoFamily()
    val codeGround = if (dark) Color(0xFF17181B) else Color(0xFFF2F2F5)
    when (body) {
        is FoldBody.Blocks -> MdBlocks(body.blocks, secondary, dark)
        is FoldBody.Output -> Box(
            Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(12.dp))
                .background(codeGround)
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 12.dp, vertical = 10.dp),
        ) {
            Text(symbolsFilled(body.text), fontFamily = mono, fontSize = 12.sp, lineHeight = 17.sp, color = secondary, softWrap = false)
        }
        is FoldBody.Listing -> Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            for ((n, line) in body.lines.withIndex()) {
                // A file read opens on a tap; a search or a folder does not.
                val path = body.paths.getOrNull(n).orEmpty()
                Text(
                    symbolsFilled(line),
                    fontFamily = mono,
                    fontSize = 12.5.sp,
                    color = if (path.isEmpty()) secondary else LeadBlue,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = if (path.isEmpty()) Modifier else Modifier.clip(RoundedCornerShape(4.dp)).clickable(role = Role.Button) { onOpen(path) },
                )
            }
        }
        is FoldBody.Diff -> Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (file in body.files) {
                Column(
                    Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(12.dp))
                        .background(codeGround),
                ) {
                    // The file as it is now, on a tap.
                    Row(
                        Modifier.fillMaxWidth().clickable(role = Role.Button) { onOpen(file.path) }.padding(horizontal = 10.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(symbolsFilled(file.path), fontFamily = mono, fontSize = 11.5.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
                        DesktopIcon("eye", size = 13.dp, tint = secondary.copy(alpha = 0.7f))
                    }
                    // As wide as its widest line, and the box at least: a
                    // line's colour goes all the way across.
                    BoxWithConstraints {
                        val across = maxWidth
                        Column(Modifier.horizontalScroll(rememberScrollState()).widthIn(min = across).width(IntrinsicSize.Max)) {
                            for (line in file.lines) {
                                val (bg, fg, mark) = when (line.t) {
                                    "add" -> Triple(Added.copy(alpha = 0.14f), if (dark) Color(0xFFBFF7CB) else Color(0xFF14692E), "+")
                                    "del" -> Triple(Removed.copy(alpha = 0.14f), if (dark) Color(0xFFFFC4BF) else Color(0xFF9F1D17), "-")
                                    "hunk" -> Triple(Color.Transparent, Color(0xFF7F8BFF), "")
                                    else -> Triple(Color.Transparent, secondary, " ")
                                }
                                Text(
                                    symbolsFilled(if (line.t == "hunk") line.s else "$mark ${line.s}"),
                                    fontFamily = mono,
                                    fontSize = 11.5.sp,
                                    lineHeight = 17.sp,
                                    color = fg,
                                    softWrap = false,
                                    modifier = Modifier.fillMaxWidth().background(bg).padding(horizontal = 10.dp),
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Markdown's blocks as text views. In a reply coming in a line at a time
/// (`LocalLineMarks`), each tells it where its lines end.
@Composable
fun MdBlocks(blocks: List<MdBlock>, color: Color, dark: Boolean, onCopy: ((String) -> Unit)? = null) {
    val mono = monoFamily()
    val codeGround = if (dark) Color(0xFF17181B) else Color(0xFFF2F2F5)
    val inlineGround = if (dark) Color(0x1CFFFFFF) else Color(0x10000000)
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        for ((at, block) in blocks.withIndex()) {
            when (block) {
                is MdBlock.Para -> {
                    val mark = lineMark()
                    Text(symbolsFilled(spans(block.spans, mono, inlineGround)), fontSize = 16.sp, lineHeight = 24.sp, color = color, onTextLayout = mark.onLayout, modifier = mark.modifier)
                }
                is MdBlock.Heading -> {
                    val mark = lineMark()
                    Text(
                        symbolsFilled(spans(block.spans, mono, inlineGround)),
                        fontSize = when (block.level) { 1 -> 20.sp; 2 -> 18.sp; else -> 16.5.sp },
                        lineHeight = when (block.level) { 1 -> 27.sp; 2 -> 25.sp; else -> 23.sp },
                        fontWeight = FontWeight.SemiBold,
                        color = color,
                        onTextLayout = mark.onLayout,
                        modifier = Modifier.padding(top = if (at > 0 && block.level <= 2) 6.dp else 0.dp).then(mark.modifier),
                    )
                }
                is MdBlock.Item -> Row(Modifier.padding(start = (block.depth * 18).dp)) {
                    val mark = lineMark()
                    Text(block.mark, fontSize = 16.sp, lineHeight = 24.sp, color = color.copy(alpha = 0.55f), modifier = Modifier.width(22.dp))
                    Text(symbolsFilled(spans(block.spans, mono, inlineGround)), fontSize = 16.sp, lineHeight = 24.sp, color = color, onTextLayout = mark.onLayout, modifier = mark.modifier)
                }
                is MdBlock.Quote -> Row(Modifier.height(IntrinsicSize.Min)) {
                    val mark = lineMark()
                    Box(Modifier.width(3.dp).fillMaxHeight().clip(CircleShape).background(color.copy(alpha = 0.25f)))
                    Text(
                        symbolsFilled(spans(block.spans, mono, inlineGround)),
                        fontSize = 16.sp,
                        lineHeight = 24.sp,
                        color = color.copy(alpha = 0.72f),
                        onTextLayout = mark.onLayout,
                        modifier = Modifier.padding(start = 12.dp).then(mark.modifier),
                    )
                }
                is MdBlock.Code -> Column(
                    Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(12.dp))
                        .background(codeGround),
                ) {
                    // Its language, and a way to copy it whole.
                    val headed = block.lang.isNotBlank() || onCopy != null
                    if (headed) {
                        Row(
                            Modifier.fillMaxWidth().padding(start = 12.dp, end = 4.dp, top = 2.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(block.lang, fontSize = 11.5.sp, color = color.copy(alpha = 0.5f), modifier = Modifier.weight(1f))
                            if (onCopy != null) CopyButton(color.copy(alpha = 0.5f), size = 14.dp) { onCopy(block.text) }
                        }
                    }
                    Box(
                        Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState())
                            .padding(start = 12.dp, end = 12.dp, top = if (headed) 0.dp else 10.dp, bottom = 10.dp),
                    ) {
                        val mark = lineMark()
                        Text(symbolsFilled(block.text), fontFamily = mono, fontSize = 13.sp, lineHeight = 19.sp, color = color, softWrap = false, onTextLayout = mark.onLayout, modifier = mark.modifier)
                    }
                }
                MdBlock.Rule -> Box(Modifier.fillMaxWidth().height(1.dp).background(color.copy(alpha = 0.15f)))
                is MdBlock.Table -> MdTable(block, color, mono, inlineGround)
            }
        }
    }
}

/// A table as a phone shows one: the header bold, a thin line under each
/// row, each column as wide as its widest cell (a longer one wraps), the
/// whole sliding sideways when wider than the screen.
@Composable
private fun MdTable(table: MdBlock.Table, color: Color, mono: FontFamily, inlineGround: Color) {
    val columns = maxOf(table.head.size, table.rows.maxOfOrNull { it.size } ?: 0)
    if (columns == 0) return
    val all = listOf(table.head) + table.rows
    val widest = with(LocalDensity.current) { 240.dp.roundToPx() }
    val thin = with(LocalDensity.current) { 0.5.dp.toPx() }
    val thick = with(LocalDensity.current) { 1.dp.toPx() }
    // A reply coming in a line at a time takes it a row at a time.
    val mark = lineMark()
    Box(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState())) {
        Layout(
            modifier = mark.modifier,
            content = {
                for ((r, row) in all.withIndex()) {
                    for (c in 0 until columns) {
                        val lines = when (table.align.getOrNull(c)) {
                            "center" -> TextAlign.Center
                            "right" -> TextAlign.End
                            else -> TextAlign.Start
                        }
                        val last = r == all.size - 1
                        Text(
                            symbolsFilled(spans(row.getOrNull(c).orEmpty(), mono, inlineGround)),
                            fontSize = 14.5.sp,
                            lineHeight = 21.sp,
                            fontWeight = if (r == 0) FontWeight.SemiBold else null,
                            textAlign = lines,
                            color = color,
                            modifier = Modifier
                                .drawBehind {
                                    if (!last) {
                                        val w = if (r == 0) thick else thin
                                        drawRect(
                                            color.copy(alpha = if (r == 0) 0.22f else 0.1f),
                                            topLeft = Offset(0f, size.height - w),
                                            size = Size(size.width, w),
                                        )
                                    }
                                }
                                .padding(horizontal = 10.dp, vertical = 8.dp),
                        )
                    }
                }
            },
        ) { cells, _ ->
            // Each column as wide as its widest cell, up to `widest`; each
            // row as tall as its tallest cell at those widths.
            val widths = IntArray(columns)
            cells.forEachIndexed { i, cell ->
                widths[i % columns] = maxOf(widths[i % columns], minOf(cell.maxIntrinsicWidth(Constraints.Infinity), widest))
            }
            val heights = IntArray(all.size)
            cells.forEachIndexed { i, cell ->
                heights[i / columns] = maxOf(heights[i / columns], cell.minIntrinsicHeight(widths[i % columns]))
            }
            val placed = cells.mapIndexed { i, cell -> cell.measure(Constraints.fixed(widths[i % columns], heights[i / columns])) }
            var foot = 0f
            mark.rows(FloatArray(all.size) { r -> (foot + heights[r]).also { foot = it } })
            layout(widths.sum(), heights.sum()) {
                var y = 0
                for (r in all.indices) {
                    var x = 0
                    for (c in 0 until columns) {
                        placed[r * columns + c].place(x, y)
                        x += widths[c]
                    }
                    y += heights[r]
                }
            }
        }
    }
}

private fun spans(spans: List<MdSpan>, mono: FontFamily, inlineGround: Color): AnnotatedString = buildAnnotatedString {
    for (span in spans) {
        val style = SpanStyle(
            fontWeight = if (span.bold) FontWeight.SemiBold else null,
            fontStyle = if (span.italic) FontStyle.Italic else null,
            fontFamily = if (span.code) mono else null,
            // Code a little smaller than the words around it, as it reads
            // larger in a fixed width.
            fontSize = if (span.code) 0.88.em else TextUnit.Unspecified,
            background = if (span.code) inlineGround else Color.Unspecified,
            textDecoration = when {
                span.strike -> TextDecoration.LineThrough
                span.link != null -> TextDecoration.Underline
                else -> null
            },
            color = if (span.link != null) LeadBlue else Color.Unspecified,
        )
        if (span.link != null) {
            withLink(LinkAnnotation.Url(span.link)) { withStyle(style) { append(span.text) } }
        } else {
            withStyle(style) { append(span.text) }
        }
    }
}

@Composable
private fun monoFamily(): FontFamily {
    val context = LocalContext.current
    return remember { runCatching { FontFamily(Font("JetBrainsMono-Regular.ttf", context.assets)) }.getOrDefault(FontFamily.Monospace) }
}

/// The slowest a reply comes in, in lines a second; and, faster, all it is
/// behind over this many seconds, again each frame: a burst comes in
/// quickly at first and eases as it catches up.
private const val LINE_PACE = 5f
private const val LINES_BEHIND = 0.8f
/// How many frames the reveal goes on after nothing moved: what just came
/// is laid out, and where its lines end known, a frame later.
private const val REVEAL_SPARE = 4

/// How many lines of each reply on its way are on show, and which rows came
/// after the chat opened (they come in; the rest are as they are).
private class Reveal {
    /// The lines on show of each reply still coming in: the whole ones,
    /// and how far the next has come in. One not here shows all of itself.
    private val shown = mutableStateMapOf<String, Float>()
    private val marks = HashMap<String, LineMarks>()
    private val lengths = HashMap<String, Pair<List<MdBlock>, Int>>()
    /// Replies come in whole: they stay so.
    private val done = HashSet<String>()
    private val known = HashSet<String>()
    /// The rows on show when the chat opened: one being written then shows
    /// as far as it had come.
    private val initial = HashSet<String>()
    private var primed = false
    /// When it last stepped, kept while more comes (each time more comes
    /// the stepping starts over): no time is lost to the new start.
    private var lastStep = 0L
    /// Replies come on screen: one still coming in goes on where it was,
    /// though nothing more has come of it.
    private val woken = mutableIntStateOf(0)
    val wakes: Int get() = woken.intValue

    /// Reply `id` came on screen.
    fun wake(id: String) {
        if (id in shown) woken.intValue++
    }

    fun prime(rows: List<ChatRow>) {
        if (primed) return
        primed = true
        known += rows.map { it.id }
        initial += rows.map { it.id }
    }

    /// Whether `id` came after the chat opened and has not come in yet: the
    /// newest few rows only (older ones loaded above are as they are).
    fun fresh(id: String, rows: List<ChatRow>): Boolean {
        if (!primed || id in known) return false
        known += id
        return rows.takeLast(3).any { it.id == id }
    }

    /// Nothing more to step: the next stepping starts afresh.
    fun rest() {
        lastStep = 0L
    }

    fun prune(ids: Set<String>) {
        shown.keys.retainAll(ids)
        marks.keys.retainAll(ids)
        lengths.keys.retainAll(ids)
        done.retainAll(ids)
    }

    /// How much of `row` there is: more of it, more to show.
    fun lengthOf(row: ChatRow.Text): Int {
        val held = lengths[row.id]
        if (held != null && held.first === row.blocks) return held.second
        return mdLength(row.blocks).also { lengths[row.id] = row.blocks to it }
    }

    fun marksOf(id: String): LineMarks = marks.getOrPut(id) { LineMarks() }

    /// How many lines of reply `id` show, read as it is laid out and drawn:
    /// none of one begun after the chat opened until its first is whole;
    /// null for all of it.
    fun linesOf(id: String, writing: Boolean): Float? =
        shown[id] ?: if (writing && primed && id !in initial && id !in done) 0f else null

    /// One frame on, at `now` (nanoseconds): each reply behind the whole
    /// lines come of it catches up a little. False when none moved.
    fun step(rows: List<ChatRow.Text>, writing: Set<String>, now: Long): Boolean {
        val seconds = if (lastStep == 0L) 1f / 60 else ((now - lastStep) / 1e9f).coerceIn(0f, 0.1f)
        lastStep = now
        var moved = false
        for (row in rows) {
            val id = row.id
            val on = id in writing
            val held = marks[id]
            var at = shown[id]
            if (at == null) {
                if (!on || !primed || id in done) continue
                at = if (id in initial) {
                    // Being written when the chat opened: as far as it had
                    // come, the line on its way too.
                    held?.takeIf { it.attached() }?.ends()?.size?.toFloat() ?: continue
                } else {
                    0f
                }
                shown[id] = at
            }
            // Off the screen (or never on it): whole when back, once written.
            if (held == null || !held.attached()) {
                if (!on) finish(id)
                continue
            }
            val ready = held.ready(on)
            if (at >= ready) {
                if (!on) finish(id)
                continue
            }
            val pace = maxOf(LINE_PACE, (ready - at) / LINES_BEHIND)
            shown[id] = minOf(ready.toFloat(), at + pace * seconds)
            moved = true
        }
        return moved
    }

    private fun finish(id: String) {
        shown.remove(id)
        done += id
    }
}

/// How many characters `blocks` show: how much of a reply has come.
private fun mdLength(blocks: List<MdBlock>): Int = blocks.sumOf { mdLength(it) }

private fun mdLength(block: MdBlock): Int = when (block) {
    is MdBlock.Para -> block.spans.sumOf { it.text.length }
    is MdBlock.Heading -> block.spans.sumOf { it.text.length }
    is MdBlock.Item -> block.spans.sumOf { it.text.length }
    is MdBlock.Quote -> block.spans.sumOf { it.text.length }
    is MdBlock.Code -> block.text.length
    MdBlock.Rule -> 1
    is MdBlock.Table -> (listOf(block.head) + block.rows).sumOf { row -> row.sumOf { cell -> cell.sumOf { it.text.length } } }
}

/// Where a reply's lines end, down from its top: what one on its way comes
/// in by. Its text views say where theirs are (`lineMark`).
private class LineMarks {
    /// The reply's own place, for where its text views are in it.
    var host: LayoutCoordinates? = null
    /// How tall the reply is whole.
    var full = 0
    private val parts = ArrayList<Part>()

    class Part {
        var at: LayoutCoordinates? = null
        /// Where its lines end, down from its own top.
        var ends = FloatArray(0)
    }

    fun add(part: Part) {
        parts += part
    }

    fun drop(part: Part) {
        parts -= part
    }

    fun attached() = host?.isAttached == true

    /// Each line's end, down from the reply's top, in order.
    fun ends(): FloatArray {
        val host = host?.takeIf { it.isAttached } ?: return FloatArray(0)
        val out = ArrayList<Float>()
        for (part in parts) {
            val at = part.at?.takeIf { it.isAttached } ?: continue
            val top = host.localPositionOf(at, Offset.Zero).y
            for (end in part.ends) out += top + end
        }
        out.sort()
        return out.toFloatArray()
    }

    /// Where the reply may stop as it comes in: each line's end, and its
    /// own foot when below the last (a code block's margin).
    fun stops(): FloatArray {
        val ends = ends()
        return if (ends.isEmpty() || full > ends.last() + 0.5f) ends + full.toFloat() else ends
    }

    /// How many stops may show: all of a reply written whole; of one still
    /// written, all its lines but the last, which may not be whole yet.
    fun ready(writing: Boolean): Int = if (writing) (ends().size - 1).coerceAtLeast(0) else stops().size
}

/// The reply whose lines a text view is among, while it comes in.
private val LocalLineMarks = staticCompositionLocalOf<LineMarks?> { null }

/// A text view's say in where its reply's lines end: the modifier to put
/// last on it, and what its layout goes to (a table gives its rows).
private class LineMark(private val part: LineMarks.Part?) {
    val modifier: Modifier = if (part == null) Modifier else Modifier.onPlaced { part.at = it }
    val onLayout: (TextLayoutResult) -> Unit = { layout -> part?.ends = FloatArray(layout.lineCount) { layout.getLineBottom(it) } }

    fun rows(ends: FloatArray) {
        part?.ends = ends
    }
}

private val NoLineMark = LineMark(null)

@Composable
private fun lineMark(): LineMark {
    val marks = LocalLineMarks.current ?: return NoLineMark
    val part = remember(marks) { LineMarks.Part() }
    DisposableEffect(marks, part) {
        marks.add(part)
        onDispose { marks.drop(part) }
    }
    return remember(part) { LineMark(part) }
}

/// Where `lines` leave a reply: all on show down to `solid`, then the line
/// coming in, `fade` of the way, down to `next`; the reply as tall as
/// `height` meanwhile, growing as the line fades in.
private class LineCut(val solid: Float, val next: Float, val fade: Float, val height: Float)

private fun lineCut(stops: FloatArray, lines: Float): LineCut {
    val whole = floor(lines).toInt().coerceIn(0, stops.size)
    val solid = if (whole == 0) 0f else stops[whole - 1]
    if (whole >= stops.size) return LineCut(solid, solid, 0f, solid)
    val next = stops[whole]
    // Quick at first, settling into its place.
    val t = 1f - (1f - (lines - whole)).let { it * it * it }
    return LineCut(solid, next, t, solid + (next - solid) * t)
}

/// A reply as much of it as `lines` says (null: all), the line coming in
/// fading in and rising a little into its place, the reply growing to hold
/// it: never past what it has grown to, over what comes after it. `onShown`
/// when it comes on screen.
@Composable
private fun LineReveal(marks: LineMarks, lines: () -> Float?, onShown: () -> Unit, content: @Composable () -> Unit) {
    val rise = with(LocalDensity.current) { 4.dp.toPx() }
    CompositionLocalProvider(LocalLineMarks provides marks) {
        Box(
            Modifier
                .onPlaced {
                    if (marks.host !== it) {
                        marks.host = it
                        onShown()
                    }
                }
                .layout { measurable, constraints ->
                    val placeable = measurable.measure(constraints)
                    marks.full = placeable.height
                    val height = lines()?.let { lineCut(marks.stops(), it).height.roundToInt().coerceIn(0, placeable.height) } ?: placeable.height
                    layout(placeable.width, height) { placeable.place(0, 0) }
                }
                .drawWithContent {
                    val n = lines() ?: return@drawWithContent drawContent()
                    val cut = lineCut(marks.stops(), n)
                    clipRect(bottom = cut.solid) { this@drawWithContent.drawContent() }
                    if (cut.fade > 0f && cut.next > cut.solid) {
                        val lift = (1f - cut.fade) * rise
                        drawContext.canvas.saveLayer(Rect(0f, cut.solid, size.width, size.height), Paint().apply { alpha = cut.fade })
                        clipRect(top = cut.solid, bottom = size.height) {
                            translate(top = lift) {
                                clipRect(top = cut.solid, bottom = cut.next) { this@drawWithContent.drawContent() }
                            }
                        }
                        drawContext.canvas.restore()
                    }
                },
        ) { content() }
    }
}

/// A row that came after the chat opened comes in: it fades in as it rises
/// into its place.
@Composable
private fun Entering(fresh: Boolean, content: @Composable () -> Unit) {
    val rise = remember { Animatable(if (fresh) 1f else 0f) }
    LaunchedEffect(Unit) { if (rise.value > 0f) rise.animateTo(0f, tween(320, easing = FastOutSlowInEasing)) }
    Box(
        Modifier.graphicsLayer {
            alpha = 1f - rise.value
            translationY = rise.value * 10.dp.toPx()
        }
    ) { content() }
}

/// When something came about, as the app's language words it: the time,
/// and the day above it when not today.
private fun timeWords(at: Long): String {
    val locale = java.util.Locale.forLanguageTag(L10n.currentTag(AppLanguage.tag))
    val then = java.time.Instant.ofEpochSecond(at).atZone(java.time.ZoneId.systemDefault())
    val today = java.time.LocalDate.now()
    val time = java.time.format.DateTimeFormatter.ofLocalizedTime(java.time.format.FormatStyle.SHORT).withLocale(locale).format(then)
    if (then.toLocalDate() == today) return time
    val skeleton = if (then.year == today.year) "MMMd" else "yMMMd"
    val day = java.time.format.DateTimeFormatter.ofPattern(android.text.format.DateFormat.getBestDateTimePattern(locale, skeleton), locale).format(then)
    return "$day\n$time"
}

/// Whether the system asks for less motion (animations turned off in its
/// accessibility or developer settings).
@Composable
internal fun rememberReducedMotion(): Boolean {
    val context = LocalContext.current
    return remember { android.provider.Settings.Global.getFloat(context.contentResolver, android.provider.Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f }
}

/// A small copy button: its icon turns to a check for a moment once it has
/// copied.
@Composable
private fun CopyButton(tint: Color, size: Dp, onCopy: () -> Unit) {
    var done by remember { mutableStateOf(false) }
    LaunchedEffect(done) {
        if (done) {
            delay(1500)
            done = false
        }
    }
    val view = LocalView.current
    val label = tr(if (done) "copied" else "copy")
    Box(
        Modifier
            .size(size + 22.dp)
            .clip(CircleShape)
            .clickable(role = Role.Button) {
                view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                onCopy()
                done = true
            }
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        Crossfade(done, animationSpec = tween(160), label = "copied") { copied ->
            DesktopIcon(if (copied) "check" else "copy", size = size, tint = if (copied) Added else tint)
        }
    }
}

/// How often the busy line's dots and light move: enough to read as
/// moving, a fraction of the screen's rate.
private const val BUSY_FPS = 30

/// How long each busy word is said, and how long the next one takes to roll in.
private const val BUSY_WORD_SECS = 4.0
private const val BUSY_ROLL_MS = 500

/// Each busy word's two colours, across it, in turn: sunset, sea, mint,
/// berry, dusk; the system's colours on a light page and on a dark one.
private val BUSY_GRADIENTS_LIGHT = listOf(
    Color(0xFFFF9500) to Color(0xFFFF2D55),
    Color(0xFF007AFF) to Color(0xFF32ADE6),
    Color(0xFF34C759) to Color(0xFF30B0C7),
    Color(0xFFAF52DE) to Color(0xFFFF2D55),
    Color(0xFF5856D6) to Color(0xFFAF52DE),
)
private val BUSY_GRADIENTS_DARK = listOf(
    Color(0xFFFF9F0A) to Color(0xFFFF375F),
    Color(0xFF0A84FF) to Color(0xFF64D2FF),
    Color(0xFF30D158) to Color(0xFF40C8E0),
    Color(0xFFBF5AF2) to Color(0xFFFF375F),
    Color(0xFF5E5CE6) to Color(0xFFBF5AF2),
)

/// A word's two colours across it, with the light at `at` (a share of its
/// width, half a quarter of it either side) brightening them towards
/// `light`: one brush, so the word is drawn once.
private fun sweptBrush(from: Color, to: Color, light: Color, at: Float): Brush {
    fun shade(x: Float): Color {
        val near = (1f - abs(x - at) / 0.25f).coerceIn(0f, 1f)
        return lerp(lerp(from, to, x), light, 0.6f * near)
    }
    val stops = sortedSetOf(0f, 1f, at - 0.25f, at - 0.125f, at, at + 0.125f, at + 0.25f).filter { it in 0f..1f }
    return Brush.horizontalGradient(*stops.map { it to shade(it) }.toTypedArray())
}

/// While it works: a word for it, the next one every few seconds
/// (`words`), each in two colours of its own across it, and how long it
/// has been at it at the end.
/// Without words -- while it reconnects -- what it is doing, by dots.
@Composable
private fun Busy(text: String, words: List<String>, since: Long?, secondary: Color, dark: Boolean) {
    val now by produceState(System.currentTimeMillis() / 1000) {
        while (true) {
            delay(1000)
            value = System.currentTimeMillis() / 1000
        }
    }
    // Still, when the system asks for less motion.
    val still = rememberReducedMotion()
    // One clock for the dots and the light, at BUSY_FPS: endless
    // animations at the screen's own rate had the whole page -- its glass
    // and blur with it -- drawn every frame, as long as the agent worked.
    val clock by produceState(0L, still) {
        if (still) return@produceState
        val start = System.nanoTime()
        while (true) {
            delay(1000L / BUSY_FPS)
            // Each step waits for a frame to be drawn in: none come while
            // the app is out of sight, and the clock stops with them.
            withFrameMillis { }
            value = (System.nanoTime() - start) / 1_000_000
        }
    }
    if (words.isNotEmpty()) {
        // Read so that each tick and second draws it again.
        @Suppress("UNUSED_VARIABLE") val ticks = clock + now
        val ink = LocalChrome.current.ink
        val elapsed = (System.currentTimeMillis() / 1000.0 - (since ?: 0L)).coerceAtLeast(0.0)
        val step = (elapsed / BUSY_WORD_SECS).toInt()
        // Each turn starts on a word of its own and keeps to its order.
        val first = ((since ?: 0L) % words.size).toInt()
        val turn = if (still) 0 else step
        val word = words[(first + turn) % words.size]
        val gradients = if (dark) BUSY_GRADIENTS_DARK else BUSY_GRADIENTS_LIGHT
        val colorsOf = { n: Int -> gradients[((n % gradients.size) + gradients.size) % gradients.size] }
        val light = if (dark) ink else Color.White
        val tilt = with(LocalDensity.current) { 11.dp.toPx() }
        val blur = with(LocalDensity.current) { 3.5.dp.toPx() }
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            // Where the light is, as a share of the word's width.
            val at = -0.4f + 1.8f * (clock % 1800) / 1800f
            // The next word rolls in whole, as on a picker's wheel: up from
            // below, turning towards the eye, as the last one turns away
            // above, each in its own colours. The slot it rolls through is
            // the line's own height.
            AnimatedContent(
                targetState = word to turn,
                transitionSpec = {
                    if (still) {
                        fadeIn(tween(0)) togetherWith fadeOut(tween(0))
                    } else {
                        fadeIn(tween(BUSY_ROLL_MS, easing = FastOutSlowInEasing)) togetherWith
                            fadeOut(tween(BUSY_ROLL_MS * 2 / 3, easing = FastOutSlowInEasing)) using
                            SizeTransform(clip = false)
                    }
                },
                modifier = Modifier.clipToBounds(),
                label = "busy word",
            ) { (shown, of) ->
                // Below and tilted as it comes, above and tilted the other
                // way as it goes.
                val side by transition.animateFloat(
                    transitionSpec = { tween(BUSY_ROLL_MS, easing = FastOutSlowInEasing) },
                    label = "busy wheel",
                ) { state ->
                    when (state) {
                        EnterExitState.PreEnter -> 1f
                        EnterExitState.Visible -> 0f
                        EnterExitState.PostExit -> -1f
                    }
                }
                val (from, to) = colorsOf(of)
                // A light: towards the ink on a dark page, towards white on a
                // light one, where the ink is black and passed as a shadow.
                val brush = if (still || shown != word) Brush.horizontalGradient(listOf(from, to)) else sweptBrush(from, to, light, at)
                Text(
                    "$shown…",
                    style = TextStyle(brush = brush, fontSize = 13.5.sp, fontWeight = FontWeight.Medium),
                    maxLines = 1,
                    modifier = Modifier
                        .graphicsLayer {
                            // Top away above the middle, bottom away below it.
                            rotationX = -62f * side
                            translationY = tilt * side
                            cameraDistance = 6f * density
                            // Blurred only while it moves: at rest there is
                            // no effect, and no layer drawn off screen for it.
                            val r = blur * abs(side)
                            renderEffect = if (r > 0.1f) BlurEffect(r, r, TileMode.Decal) else null
                        },
                )
            }
            Spacer(Modifier.weight(1f))
            if (since != null) {
                val secs = elapsed.toLong()
                val clockText = if (secs >= 3600) "%d:%02d:%02d".format(secs / 3600, secs / 60 % 60, secs % 60)
                else "%d:%02d".format(secs / 60, secs % 60)
                Text(clockText, fontSize = 13.5.sp, color = secondary, maxLines = 1)
            }
        }
        return
    }
    val phase = (clock % 1200) / 400f
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(9.dp)) {
        Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            for (i in 0 until 3) {
                val lit = !still && (phase.toInt() % 3) == i
                Box(Modifier.size(6.dp).clip(CircleShape).background(secondary.copy(alpha = if (lit || (still && i == 0)) 0.9f else 0.35f)))
            }
        }
        val secs = since?.let { (now - it).coerceAtLeast(0) }
        val said = if (secs != null) "$text · ${tr("chat.secs", secs)}" else text
        // A light passes over the words, as long as it works.
        val sweep = -0.4f + 1.8f * (clock % 1800) / 1800f
        var wide by remember { mutableIntStateOf(1) }
        val lit = LocalChrome.current.ink
        val at = sweep * wide
        // As the busy words' light: towards white on a light page.
        val brush = Brush.horizontalGradient(
            listOf(secondary, if (dark) lit.copy(alpha = 0.95f) else lerp(secondary, Color.White, 0.75f), secondary),
            startX = at - wide * 0.25f,
            endX = at + wide * 0.25f,
        )
        Text(
            said,
            style = if (still) TextStyle(color = secondary, fontSize = 13.5.sp) else TextStyle(brush = brush, fontSize = 13.5.sp),
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.onSizeChanged { wide = it.width.coerceAtLeast(1) },
        )
    }
}

/// The agent's sub-tasks, at the very end of the chat: the one line the
/// Agents panel folds them into, `summary`, which raises every one of
/// them (`SubtasksSheet`). Shown only while there are any.
@Composable
private fun SubtasksLine(summary: String, secondary: Color, open: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 32.dp)
            .clickable(role = Role.Button, onClick = open),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Text(summary, fontSize = 13.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
        DesktopIcon("chevron-right", size = 12.dp, tint = secondary)
    }
}

/// Every sub-task of the agent, risen from the bottom as glass over the
/// chat, as the models are (`GlassSheet`): each with its mark, as they go.
/// When they run out (`summary` empty) it goes with them, as it last was,
/// rather than come back by itself with the next ones.
@Composable
private fun SubtasksSheet(model: TerminalModel, pane: Int, summary: String, dark: Boolean, secondary: Color, onDismiss: () -> Unit) {
    RecordPage { PerformancePage.SUBTASKS }
    val ink = LocalChrome.current.ink
    val sheet = rememberGlassSheetState()
    val card = sheetCard(dark)
    val foot = sheetFoot()
    // Read again as the agents change.
    val agents = model.agents
    val subtasks = remember(agents, pane) {
        val listed = runCatching { JSONArray(model.core.view("subtasks:$pane")) }.getOrNull()
        if (listed == null) emptyList()
        else (0 until listed.length()).mapNotNull { listed.optJSONObject(it) }
            .map { AgentSubtask(it.optString("state"), it.optString("label")) }
    }
    var shown by remember { mutableStateOf(summary to subtasks) }
    if (summary.isNotEmpty()) shown = summary to subtasks
    LaunchedEffect(summary.isEmpty()) { if (summary.isEmpty()) sheet.close() }
    GlassSheet(sheet, dark, onGone = onDismiss, scrolls = false) {
        val (title, rows) = shown
        SheetBar(title, dark)
        Column(Modifier.fillMaxWidth().weight(1f).verticalScroll(rememberScrollState()).padding(bottom = foot)) {
            Column(Modifier.padding(horizontal = 16.dp).fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(card)) {
                rows.forEachIndexed { index, sub ->
                    if (index > 0) HorizontalDivider(Modifier.padding(start = 16.dp), color = secondary.copy(alpha = 0.14f))
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(horizontal = 16.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        ThreadMark(agentMark(sub.state), "Open", true, 9.dp, dark)
                        Text(symbolsFilled(sub.label), fontSize = 15.sp, color = ink, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    }
                }
            }
        }
    }
}

/// A word from the chat said once: shown a few seconds over the field --
/// not while `hidden`, the field out over the page, though its seconds run.
@Composable
private fun Notice(notice: ChatNotice?, backdrop: Backdrop, dark: Boolean, hidden: Boolean = false) {
    var shown by remember { mutableStateOf<ChatNotice?>(null) }
    var seen by rememberSaveable { mutableStateOf(0L) }
    LaunchedEffect(notice?.seq) {
        if (notice != null && notice.seq > seen) {
            seen = notice.seq
            shown = notice
            delay(4000)
            shown = null
        }
    }
    AnimatedVisibility(shown != null && !hidden, enter = fadeIn(), exit = fadeOut()) {
        Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            Text(
                shown?.text.orEmpty(),
                fontSize = 13.sp,
                color = LocalChrome.current.ink,
                textAlign = TextAlign.Center,
                modifier = Modifier
                    .clip(RoundedCornerShape(18.dp))
                    .glass(backdrop, dark, RoundedCornerShape(18.dp))
                    .padding(horizontal = 14.dp, vertical = 8.dp),
            )
        }
    }
}

@Composable
private fun AskCard(ask: ChatAsk, model: TerminalModel, backdrop: Backdrop, dark: Boolean, onTerminal: () -> Unit) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val shape = RoundedCornerShape(28.dp)
    Column(
        Modifier
            .fillMaxWidth()
            .glass(backdrop, dark, shape)
            .border(1.dp, Waiting.copy(alpha = 0.4f), shape)
            // A keyboard or split window can leave less room than the
            // buttons alone need. Keep the details and actions in order
            // in one viewport, starting at the top for each request.
            .verticalScroll(remember(ask.id) { ScrollState(0) })
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        val asking = ask.questions.isNotEmpty()
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            DesktopIcon(if (asking) "message-circle-question-mark" else "triangle-alert", size = 14.dp, tint = Waiting)
            Text(ask.label, fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = Waiting)
        }
        // One question that takes one pick is answered by tapping it; else
        // the picks are sent with the lead button.
        val instant = ask.questions.size == 1 && !ask.questions[0].multi
        var picks by remember(ask.id) { mutableStateOf(List(ask.questions.size) { emptySet<String>() }) }
        Column(
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(symbolsFilled(ask.question), fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = ink)
            if (asking) {
                Column(
                    Modifier.heightIn(max = 380.dp).verticalScroll(remember(ask.id) { ScrollState(0) }),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    ask.questions.forEachIndexed { at, q ->
                        if (ask.questions.size > 1) {
                            if (q.header.isNotEmpty()) Text(q.header, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = secondary)
                            Text(symbolsFilled(q.question), fontSize = 15.sp, fontWeight = FontWeight.Medium, color = ink)
                        }
                        for (option in q.options) {
                            val picked = option.label in picks[at]
                            Row(
                                Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(14.dp))
                                    .background(if (picked) LeadBlue.copy(alpha = 0.22f) else ink.copy(alpha = 0.07f))
                                    // Answered only in the terminal: read here, not picked.
                                    .clickable(enabled = ask.choices.isNotEmpty(), role = Role.Button) {
                                        if (instant) {
                                            model.chatAnswerQuestions(ask.id, listOf(listOf(option.label)))
                                        } else {
                                            val now = picks[at]
                                            val next = when {
                                                !q.multi -> setOf(option.label)
                                                picked -> now - option.label
                                                else -> now + option.label
                                            }
                                            picks = picks.toMutableList().also { it[at] = next }
                                        }
                                    }
                                    .padding(horizontal = 12.dp, vertical = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                Column(Modifier.weight(1f)) {
                                    Text(symbolsFilled(option.label), fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = ink)
                                    if (option.description.isNotEmpty()) {
                                        Text(symbolsFilled(option.description), fontSize = 13.sp, lineHeight = 18.sp, color = secondary)
                                    }
                                }
                                if (picked) DesktopIcon("check", size = 16.dp, tint = LeadBlue)
                            }
                        }
                    }
                }
            }
            if (ask.body.isNotEmpty()) {
                Box(
                    Modifier
                        .fillMaxWidth()
                        .heightIn(max = 140.dp)
                        .clip(RoundedCornerShape(12.dp))
                        .background(if (dark) Color(0x5C000000) else Color(0x0F000000))
                        // A long command scrolls rather than being cut.
                        .verticalScroll(remember(ask.id) { ScrollState(0) })
                        .padding(horizontal = 12.dp, vertical = 10.dp),
                ) {
                    SelectionContainer { Text(symbolsFilled(ask.body), fontFamily = monoFamily(), fontSize = 13.sp, lineHeight = 19.sp, color = ink) }
                }
            }
            ask.reason?.let { Text(symbolsFilled(it), fontSize = 13.sp, lineHeight = 18.sp, color = secondary) }
            ask.place?.let { Text(it, fontSize = 12.sp, color = secondary) }
        }
        Spacer(Modifier.height(2.dp))
        // Answered only in the agent's terminal, which is under the chat.
        ask.terminal?.let { label ->
            Box(
                Modifier
                    .fillMaxWidth()
                    .height(50.dp)
                    .clip(CircleShape)
                    .background(LeadBlue)
                    .clickable(role = Role.Button, onClick = onTerminal),
                contentAlignment = Alignment.Center,
            ) {
                Text(label, fontSize = 16.5.sp, fontWeight = FontWeight.SemiBold, color = Color.White)
            }
        }
        ask.choices.firstOrNull { it.lead }?.takeUnless { asking && instant }?.let { lead ->
            // A question's answers are all picked before they go.
            val ready = !asking || picks.all { it.isNotEmpty() }
            Box(
                Modifier
                    .fillMaxWidth()
                    .height(50.dp)
                    .clip(CircleShape)
                    .background(if (ready) LeadBlue else LeadBlue.copy(alpha = 0.35f))
                    .clickable(enabled = ready) {
                        if (asking) {
                            val answers = ask.questions.mapIndexed { at, q ->
                                q.options.map { it.label }.filter { it in picks[at] }
                            }
                            model.chatAnswerQuestions(ask.id, answers)
                        } else {
                            model.chatAnswer(ask.id, lead.id)
                        }
                    },
                contentAlignment = Alignment.Center,
            ) {
                Text(lead.label, fontSize = 16.5.sp, fontWeight = FontWeight.SemiBold, color = Color.White)
            }
        }
        val others = ask.choices.filter { !it.lead }
        if (others.isNotEmpty()) {
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                for (choice in others) {
                    Box(
                        Modifier
                            .weight(1f)
                            .height(46.dp)
                            .clip(CircleShape)
                            .background(ink.copy(alpha = 0.12f))
                            .clickable { model.chatAnswer(ask.id, choice.id) },
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(choice.label, fontSize = 15.5.sp, fontWeight = FontWeight.Medium, color = ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                }
            }
        }
    }
}

@Composable
private fun ProblemCard(problem: ChatProblem, model: TerminalModel, backdrop: Backdrop, dark: Boolean) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val shape = RoundedCornerShape(24.dp)
    Column(
        Modifier.fillMaxWidth().glass(backdrop, dark, shape).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(problem.text, fontSize = 15.sp, lineHeight = 21.sp, color = ink)
        if (problem.detail.isNotEmpty()) {
            // Whoever wants the detail can copy it.
            SelectionContainer {
                Text(
                    problem.detail,
                    fontFamily = monoFamily(),
                    fontSize = 11.5.sp,
                    color = secondary,
                    modifier = Modifier.heightIn(max = 96.dp).verticalScroll(rememberScrollState()),
                )
            }
        }
        problem.action?.let { action ->
            Box(
                Modifier
                    .fillMaxWidth()
                    .height(46.dp)
                    .clip(CircleShape)
                    .background(LeadBlue)
                    .clickable(role = Role.Button) {
                        // The terminal is the app's to show; the rest the core's.
                        if (action.id == "terminal") model.closeChat() else model.chatAction(action.id)
                    },
                contentAlignment = Alignment.Center,
            ) {
                Text(action.label, fontSize = 15.5.sp, fontWeight = FontWeight.SemiBold, color = Color.White)
            }
        }
    }
}

/// The agent runs an older extension than the one in its folder: a line
/// over the field, and the button that has it take the new one in.
@Composable
private fun OutdatedCard(outdated: ChatOutdated, model: TerminalModel, backdrop: Backdrop, dark: Boolean) {
    val ink = LocalChrome.current.ink
    val shape = RoundedCornerShape(18.dp)
    Row(
        Modifier
            .fillMaxWidth()
            .glass(backdrop, dark, shape)
            .padding(start = 14.dp, end = 6.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text(outdated.text, fontSize = 13.sp, lineHeight = 18.sp, color = ink.copy(alpha = 0.85f), modifier = Modifier.weight(1f))
        Text(
            outdated.action.label,
            fontSize = 13.5.sp,
            fontWeight = FontWeight.SemiBold,
            color = Color.White,
            maxLines = 1,
            modifier = Modifier
                .clip(CircleShape)
                .background(LeadBlue)
                .clickable(role = Role.Button) { model.chatAction(outdated.action.id) }
                .padding(horizontal = 14.dp, vertical = 8.dp),
        )
    }
}

/// What each part of the context is drawn in.
private fun partColor(kind: String, ink: Color): Color = when (kind) {
    "system" -> Color(0xFFAF52DE)
    "tools" -> Color(0xFF5E5CE6)
    "instructions" -> Color(0xFF64D2FF)
    "user", "messages" -> Color(0xFF0A84FF)
    "assistant" -> Color(0xFF30D158)
    "thinking" -> Color(0xFFFF9F0A)
    "tool_use" -> Color(0xFFFF375F)
    "summary" -> Color(0xFFFFD60A)
    "free" -> ink.copy(alpha = 0.1f)
    else -> Color(0xFF8E8E93)
}

/// The ring's colour: the ink while there is room, amber nearly full,
/// red full.
private fun levelColor(level: String, ink: Color): Color = when (level) {
    "full" -> Removed
    "high" -> Waiting
    else -> ink.copy(alpha = 0.85f)
}

/// A plan limit's bar colour: green while there is room, amber from 70%,
/// red from 90%.
private fun limitLevelColor(level: String): Color = when (level) {
    "full" -> Removed
    "high" -> Waiting
    else -> Added
}

/// How much of a plan limit is used: a thin bar on a faint track, grown
/// to it. A sliver shows from the first percent, so a little used is not
/// read as none.
@Composable
private fun LimitBar(fill: Float, color: Color, track: Color, modifier: Modifier = Modifier) {
    val shown by animateFloatAsState(fill, tween(700, easing = FastOutSlowInEasing), label = "limit")
    Box(
        modifier
            .fillMaxWidth()
            .height(6.dp)
            .clip(RoundedCornerShape(3.dp))
            .background(track)
            .drawBehind {
                if (shown > 0f) {
                    val width = (size.width * shown).coerceAtLeast(size.height)
                    drawRoundRect(color, size = Size(width, size.height), cornerRadius = CornerRadius(size.height / 2))
                }
            },
    )
}

/// How full the context is, in the bar: a ring in a glass circle. A tap
/// raises what it is made of.
@Composable
private fun ContextRing(context: ChatContext, backdrop: Backdrop, dark: Boolean, onClick: () -> Unit) {
    val ink = LocalChrome.current.ink
    val fill by animateFloatAsState(context.fill ?: 0f, tween(500), label = "ring")
    val color = levelColor(context.level, ink)
    val label = "${context.heading}: ${context.percent}"
    Box(
        Modifier
            .size(40.dp)
            .glass(backdrop, dark, CircleShape)
            .clickable(role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        // A whole ring under the part filled, and how full in its middle:
        // a gauge, not a spinner.
        Canvas(Modifier.size(28.dp)) {
            val stroke = 2.4.dp.toPx()
            val inset = stroke / 2
            val arc = Size(size.width - stroke, size.height - stroke)
            drawArc(ink.copy(alpha = 0.26f), 0f, 360f, false, Offset(inset, inset), arc, style = Stroke(stroke))
            if (fill > 0f) {
                drawArc(color, -90f, 360f * fill.coerceAtLeast(0.02f), false, Offset(inset, inset), arc, style = Stroke(stroke, cap = StrokeCap.Round))
            }
        }
        Text(
            context.percent.filter { it.isDigit() }.ifEmpty { "–" },
            fontSize = 9.sp,
            lineHeight = 9.sp,
            fontWeight = FontWeight.SemiBold,
            color = ink.copy(alpha = 0.85f),
            maxLines = 1,
        )
    }
}

/// A file the chat named. What came of it before shows while it is asked
/// for again.
@Composable
private fun ChatFileSheet(path: String, model: TerminalModel, dark: Boolean, onDismiss: () -> Unit) {
    val refused = if (model.chatShownLate[path] == true) tr("chat.file.failed") else null
    FileSheet(path, model.chatShown[path], refused, model, dark, onDismiss = onDismiss)
}

/// A file of the host's, risen from the bottom: its name, size and place
/// over it, then what it holds -- code coloured, Markdown laid out, a
/// picture (a tap shows it big) -- or why not (`refused`, while there is no
/// `file`). `progress`: how much of it is here, where that is known.
/// `original`: the file itself, on this device, which a picture shown big is
/// shared as. `foot`: what can be done with it, under it.
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun FileSheet(
    path: String,
    file: ChatShownFile?,
    refused: String?,
    model: TerminalModel,
    dark: Boolean,
    progress: Float? = null,
    original: File? = null,
    foot: (@Composable () -> Unit)? = null,
    onDismiss: () -> Unit,
) {
    RecordPage { PerformancePage.FILES }
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val state = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var big by remember(path) { mutableStateOf(false) }
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = state,
        containerColor = if (dark) Color(0xFF1C1C1E) else Color(0xFFF2F2F7),
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
    ) {
        Column(Modifier.fillMaxWidth().fillMaxHeight(0.9f)) {
            Row(
                Modifier.fillMaxWidth().padding(start = 20.dp, end = 10.dp, bottom = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Column(Modifier.weight(1f)) {
                    Text(
                        // One of a Windows computer's may have no slash.
                        legible(file?.name ?: path.trimEnd('/').substringAfterLast(if ('/' in path) '/' else '\\')),
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        listOfNotNull(file?.size?.takeIf { file.kind != "none" }, legible(path)).joinToString(" · "),
                        fontSize = 12.5.sp,
                        color = secondary,
                        maxLines = 1,
                        overflow = TextOverflow.MiddleEllipsis,
                    )
                }
                val copyPath = tr("chat.file.copy_path")
                Box(
                    Modifier
                        .size(40.dp)
                        .clip(CircleShape)
                        .clickable(role = Role.Button) { model.copyToClipboard(path) }
                        .semantics { contentDescription = copyPath },
                    contentAlignment = Alignment.Center,
                ) {
                    DesktopIcon("copy", size = 18.dp, tint = secondary)
                }
            }
            HorizontalDivider(color = secondary.copy(alpha = 0.15f))
            // All the height its foot leaves.
            val rest = Modifier.fillMaxWidth().weight(1f)
            val waiting = @Composable { words: String, busy: Boolean ->
                Column(
                    rest.padding(top = 48.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    if (busy) CircularProgressIndicator(Modifier.size(22.dp), strokeWidth = 2.dp, color = secondary)
                    Text(words, fontSize = 14.sp, color = secondary, textAlign = TextAlign.Center, modifier = Modifier.padding(horizontal = 24.dp))
                }
            }
            when {
                file == null -> waiting(refused ?: (tr("chat.file.loading") + progress?.let { " ${(it * 100).toInt()}%" }.orEmpty()), refused == null)
                file.kind == "picture" && file.picture != null -> Box(
                    rest.padding(16.dp),
                    contentAlignment = Alignment.TopCenter,
                ) {
                    Image(
                        file.picture,
                        contentDescription = file.name,
                        contentScale = ContentScale.Fit,
                        modifier = Modifier.clip(RoundedCornerShape(12.dp)).clickable(role = Role.Image) { big = true },
                    )
                }
                file.kind == "markdown" -> Column(
                    rest.verticalScroll(rememberScrollState()).padding(horizontal = 20.dp, vertical = 14.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    file.note?.let { FileNote(it, secondary) }
                    SelectionContainer { MdBlocks(file.blocks, ink, dark, onCopy = model::copyQuietly) }
                }
                file.kind == "code" -> CodeView(file, dark, secondary, rest)
                else -> waiting(file.note ?: tr("chat.file.failed"), false)
            }
            foot?.invoke()
        }
    }
    if (big) {
        file?.picture?.let { picture ->
            PictureView(1, 0, page = { PicturePage(ChatSent(file.name, true, null, path), null, original, sharp = picture) }) { big = false }
        }
    }
}

@Composable
private fun FileNote(text: String, color: Color) {
    Text(text, fontSize = 12.5.sp, color = color, modifier = Modifier.fillMaxWidth())
}

/// A file's code, a line each, numbered in a gutter, long lines wrapped
/// under their start, coloured as the host told.
@Composable
private fun CodeView(file: ChatShownFile, dark: Boolean, secondary: Color, modifier: Modifier) {
    val mono = monoFamily()
    val ink = LocalChrome.current.ink
    val lines = file.lines
    val gutter = with(LocalDensity.current) { (lines.size.toString().length * 8.5f).sp.toDp() + 14.dp }
    SelectionContainer(modifier) {
        LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(top = 10.dp, bottom = 28.dp)) {
            file.note?.let { note -> item(key = "note") { Box(Modifier.padding(horizontal = 16.dp, vertical = 6.dp)) { FileNote(note, secondary) } } }
            items(lines.size) { n ->
                Row(Modifier.fillMaxWidth().padding(end = 12.dp)) {
                    Text(
                        "${n + 1}",
                        fontFamily = mono,
                        fontSize = 12.sp,
                        lineHeight = 18.sp,
                        color = secondary.copy(alpha = 0.55f),
                        textAlign = TextAlign.End,
                        modifier = Modifier.width(gutter).padding(end = 10.dp),
                    )
                    // Coloured as it comes on screen: a long file is not
                    // made whole before any of it shows.
                    val text = remember(lines[n], dark) {
                        buildAnnotatedString {
                            for (run in lines[n]) {
                                val colour = codeColour(run.kind, dark)
                                if (colour == null && run.kind != "comment") {
                                    append(run.text)
                                } else {
                                    withStyle(SpanStyle(color = colour ?: Color.Unspecified, fontStyle = if (run.kind == "comment") FontStyle.Italic else null)) { append(run.text) }
                                }
                            }
                        }
                    }
                    Text(text, fontFamily = mono, fontSize = 12.5.sp, lineHeight = 18.sp, color = ink)
                }
            }
        }
    }
}

/// The colour of a run of code by what it is, as Xcode's default themes
/// colour it; none for what keeps the text's own.
private fun codeColour(kind: String?, dark: Boolean): Color? = when (kind) {
    "keyword" -> if (dark) Color(0xFFFF7AB2) else Color(0xFFAD3DA4)
    "string" -> if (dark) Color(0xFFFF8170) else Color(0xFFC41A16)
    "comment" -> if (dark) Color(0xFF7F8C98) else Color(0xFF5D6C79)
    "number", "constant" -> if (dark) Color(0xFFD9C97C) else Color(0xFF1C00CF)
    "function", "constructor" -> if (dark) Color(0xFF67B7A4) else Color(0xFF326D74)
    "type", "module" -> if (dark) Color(0xFF5DD8FF) else Color(0xFF0B4F79)
    "property", "attribute", "label", "tag" -> if (dark) Color(0xFFA167E6) else Color(0xFF6C36A9)
    else -> null
}

/// How full the context is, risen from the bottom as glass over the chat,
/// as the models are (`GlassSheet`): a ring of its parts with how full in
/// its middle, when it compacts by itself, what the session has used, and a
/// way to compact now. Each part with how much opens on a tap (of the ring,
/// or the row that says so).
@Composable
private fun ContextSheet(context: ChatContext, dark: Boolean, onDismiss: () -> Unit, onCompact: () -> Unit) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val sheet = rememberGlassSheetState()
    val card = sheetCard(dark)
    GlassSheet(sheet, dark, onGone = onDismiss) {
        Column(
            Modifier.fillMaxWidth().padding(start = 20.dp, end = 20.dp, top = 8.dp),
            verticalArrangement = Arrangement.spacedBy(18.dp),
        ) {
            // The parts as one ring, each its share, how full in its middle.
            var grown by remember { mutableStateOf(false) }
            var open by remember { mutableStateOf(false) }
            LaunchedEffect(Unit) { grown = true }
            val sweep by animateFloatAsState(if (grown) 1f else 0f, tween(700), label = "parts")
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(18.dp)) {
                Box(
                    Modifier
                        .size(112.dp)
                        .clip(CircleShape)
                        .clickable(enabled = context.parts.isNotEmpty(), role = Role.Button) { open = !open },
                    contentAlignment = Alignment.Center,
                ) {
                    Canvas(Modifier.fillMaxSize()) {
                        val stroke = 14.dp.toPx()
                        val inset = stroke / 2
                        val arc = Size(size.width - stroke, size.height - stroke)
                        drawArc(ink.copy(alpha = 0.08f), 0f, 360f, false, Offset(inset, inset), arc, style = Stroke(stroke))
                        var at = -90f
                        for (part in context.parts) {
                            if (part.kind == "free") continue
                            val angle = 360f * part.share * sweep
                            if (angle <= 0f) continue
                            // A hair's gap between parts.
                            drawArc(partColor(part.kind, ink), at, (angle - 1.2f).coerceAtLeast(0.6f), false, Offset(inset, inset), arc, style = Stroke(stroke, cap = StrokeCap.Butt))
                            at += angle
                        }
                    }
                    Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        Text(context.percent, fontSize = 24.sp, lineHeight = 28.sp, fontWeight = FontWeight.SemiBold, color = levelColor(context.level, ink))
                    }
                }
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                    Text(context.heading, fontSize = 20.sp, lineHeight = 25.sp, fontWeight = FontWeight.SemiBold, color = ink)
                    Text(context.amount, fontSize = 14.sp, lineHeight = 19.sp, color = secondary)
                    context.compactsAt?.let { Text(it, fontSize = 13.sp, lineHeight = 18.sp, color = secondary) }
                }
            }
            if (context.parts.isNotEmpty()) {
                val turn by animateFloatAsState(if (open) 90f else 0f, tween(200), label = "chevron")
                Column(
                    Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(16.dp))
                        .background(card)
                        .animateContentSize(tween(220)),
                ) {
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .clickable(role = Role.Button) { open = !open }
                            .padding(horizontal = 16.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(context.breakdown, fontSize = 15.sp, color = ink, modifier = Modifier.weight(1f))
                        DesktopIcon("chevron-right", size = 15.dp, tint = secondary, modifier = Modifier.graphicsLayer { rotationZ = turn })
                    }
                    if (open) for ((at, part) in context.parts.withIndex()) {
                        Box(Modifier.padding(start = if (at > 0) 40.dp else 16.dp).fillMaxWidth().height(0.5.dp).background(ink.copy(alpha = 0.08f)))
                        Row(
                            Modifier.fillMaxWidth().heightIn(min = 44.dp).padding(horizontal = 16.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Box(Modifier.size(10.dp).clip(CircleShape).background(partColor(part.kind, ink)))
                            Text(part.label, fontSize = 15.sp, color = ink, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                            Text(part.amount, fontSize = 14.sp, color = secondary)
                            Text(part.percent, fontSize = 14.sp, color = ink.copy(alpha = 0.8f), textAlign = TextAlign.End, modifier = Modifier.width(44.dp))
                        }
                    }
                }
            }
            if (open) context.note?.let { Text(it, fontSize = 12.5.sp, lineHeight = 17.sp, color = secondary) }
            if (context.totals.isNotEmpty()) {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(context.totalsHeading, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = secondary)
                    for (pair in context.totals.chunked(2)) {
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            for ((label, value) in pair) {
                                Column(
                                    Modifier
                                        .weight(1f)
                                        .clip(RoundedCornerShape(14.dp))
                                        .background(card)
                                        .padding(horizontal = 14.dp, vertical = 10.dp),
                                ) {
                                    Text(label, fontSize = 12.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    Text(value, fontSize = 18.sp, lineHeight = 24.sp, fontWeight = FontWeight.SemiBold, color = ink)
                                }
                            }
                            if (pair.size == 1) Spacer(Modifier.weight(1f))
                        }
                    }
                }
            }
            if (context.limits.isNotEmpty()) {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(context.limitsHeading, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = secondary)
                    // One a row: how much, and when it starts over, is long.
                    for (limit in context.limits) {
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(14.dp))
                                .background(card)
                                .padding(horizontal = 14.dp, vertical = 10.dp),
                        ) {
                            Text(limit.label, fontSize = 12.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            Text(limit.value, fontSize = 16.sp, lineHeight = 22.sp, fontWeight = FontWeight.SemiBold, color = ink)
                            LimitBar(if (grown) limit.fill else 0f, limitLevelColor(limit.level), ink.copy(alpha = 0.08f), Modifier.padding(top = 8.dp))
                        }
                    }
                }
            }
            context.compact?.let { label ->
                Box(
                    Modifier
                        .fillMaxWidth()
                        .height(50.dp)
                        .sheetButton(dark)
                        // At the tap, for the chat it is about: once the card
                        // has slid away another may be on show, or none. Once.
                        .clickable(role = Role.Button) {
                            if (!sheet.closing) {
                                onCompact()
                                sheet.close()
                            }
                        },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(label, fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = ink)
                }
            }
        }
    }
}

/// The chat's field out over the page, for a long message (`ChatField`):
/// whether it is `out`; whether it is `moving`, out or on its way out or
/// back; how far out it is (`outness`, 0 in and 1 out, a spring's, which
/// may pass a little), to be read as it is laid out or drawn; the height
/// it comes out to (`room`, in pixels), read as it is laid out; and `set`,
/// to send it out or back.
private class FieldOut(
    val out: () -> Boolean,
    val moving: () -> Boolean,
    val outness: () -> Float,
    val room: Density.() -> Int,
    val set: (Boolean) -> Unit,
    /// The keyboard shown, as the page knows it (one floating over the page
    /// takes no room at its foot, and shows only here).
    val keyboardShown: () -> Boolean,
    /// The field changing rows: how much more its card has to grow on the
    /// way (px, less to shrink), asked as it goes, for the list to make the
    /// room at once; null once it is there.
    val ahead: ((() -> Int)?) -> Unit,
)

/// The lines the field shows in its card before it scrolls; from
/// `FIELD_OUT_LINES` on, it offers to come out over the page.
private const val FIELD_LINES = 6
private const val FIELD_OUT_LINES = 3
private val FIELD_TOP = 11.dp
private val FIELD_BOTTOM = 3.dp

/// The field's card's heights, as last laid out, to take it out and back
/// with: the card's, the field's in it, and the field's as it stands in
/// the card (`inField`) for each count of lines, as seen -- the height it
/// goes back to.
private class FieldSizes {
    var card = 0
    var field = 0
    var text: TextLayoutResult? = null
    val inField = IntArray(FIELD_LINES + 1)

    /// How much shorter the card is than with the field over its own row
    /// (`placeFieldRows`): what its way out starts from. None on the way.
    var short = 0

    /// The field and its buttons' height in one row of one line, as last
    /// laid out: the pill the buttons stand in the ends of; and the
    /// buttons' row it was laid out with (another row, another pill).
    var pill = 0
    var pillRow = 0

    /// The field and its buttons' height as last laid out: now, in one row,
    /// and in two (`placeFieldRows`).
    var tall = 0
    var one = 0
    var two = 0

    /// The field's height in the card for what is in it now: as seen with
    /// as many lines, or else as its lines come to, `pad` around them.
    fun fieldIn(pad: Int): Int {
        val text = text ?: return field
        val lines = text.lineCount
        val shown = lines.coerceIn(1, FIELD_LINES)
        inField[shown].takeIf { it > 0 }?.let { return it }
        val tall = if (lines <= FIELD_LINES) {
            text.size.height
        } else {
            // All lines are the style's line height apart; the field shows
            // the first ones.
            val line = text.getLineBottom(1) - text.getLineBottom(0)
            (text.size.height - (lines - FIELD_LINES) * line).roundToInt()
        }
        return tall + pad
    }
}

/// The field to say something in, in one card with what goes with it:
/// the + for files and pictures, the model, and send -- or stop, while
/// the agent works and nothing is typed; with something typed, both. Over
/// it, as a `/` is typed, the commands the agent takes. What is typed and
/// not sent is kept for the pane's chat, as it comes and goes. Grown to
/// a few lines, it offers to come out over the page (`out`), for a long
/// message, and back. With the keyboard down it is one row, the + and
/// send either side of the field (`placeFieldRows`).
@OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)
@Composable
private fun ChatField(chat: ChatView?, target: TerminalModel.ChatTarget, model: TerminalModel, backdrop: Backdrop, dark: Boolean, out: FieldOut, onSend: () -> Unit) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val view = LocalView.current
    val draft = model.chatDraft
    // Keep the text with the session. Selection and IME composition belong
    // to this editor only, even if a refusal arrives after reopening it.
    var editing by remember(draft) { mutableStateOf(TextFieldValue()) }
    fun currentField(): TextFieldValue {
        val saved = draft.text
        return if (editing.text == saved) editing else TextFieldValue(saved, TextRange(saved.length))
    }
    val field = currentField()
    val text = field.text
    val maybeSent = draft.maybeSent
    fun edit(next: TextFieldValue) {
        editing = next
        draft.text = next.text
        if (draft.maybeSent?.let { next.text.contains(it) } == false) {
            draft.maybeSent = null
        }
    }
    var generation by remember(draft) { mutableIntStateOf(0) }
    val editor = generation
    fun takeDraft(): String {
        val original = currentField().text
        generation++
        edit(TextFieldValue())
        return original
    }
    fun putBack(original: String, uncertain: Boolean) {
        if (original.isBlank()) return
        val typed = draft.text
        draft.text = if (typed.isBlank() || typed == original) original else original + "\n" + typed
        if (uncertain) draft.maybeSent = original
    }
    // What the core did not send (a command only the terminal takes) comes
    // back, to be put right or sent again as words.
    var keptSeen by remember(target.pane) { mutableStateOf(chat?.notice?.seq ?: 0L) }
    LaunchedEffect(chat?.notice?.seq) {
        val notice = chat?.notice ?: return@LaunchedEffect
        if (notice.seq <= keptSeen) return@LaunchedEffect
        keptSeen = notice.seq
        val kept = notice.kept ?: return@LaunchedEffect
        if (currentField().text.isBlank()) edit(TextFieldValue(kept, TextRange(kept.length)))
    }
    val files = model.chatFiles
    // What is picked goes when all of it is there.
    val waiting = files.any { it.path == null && it.error == null }
    val ready = files.any { it.path != null }
    val canSend = chat?.canSend == true && !model.chatSubmitting && !waiting && (text.isNotBlank() || ready)
    val working = chat?.canStop == true
    val stop = working && text.isBlank() && files.isEmpty()
    val offer = remember(chat?.commands, text) { offerFor(chat?.commands.orEmpty(), text) }
    // What was offered stays on show while it goes.
    var lastOffer by remember { mutableStateOf<Offer?>(null) }
    if (offer != null) lastOffer = offer
    // Asked out over the page from one row: on the way to two rows first.
    // Sent on the way, it stays in.
    var expanding by remember { mutableStateOf<Job?>(null) }
    val scope = rememberCoroutineScope()
    val send = send@{
        if (model.chatDraft !== draft || model.chatWith?.pane != target.pane) return@send
        view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
        // Said: the field goes back under the chat, to see what comes of it.
        expanding?.cancel()
        expanding = null
        out.set(false)
        val original = takeDraft()
        model.chatSend(original.trim(), chat?.binding, refused = { putBack(original, it) }, accepted = onSend)
    }
    // Whether `said` can go now, read when asked: a key comes between
    // compositions, when what was read above may be a frame old.
    fun sendableNow(said: String): Boolean {
        val now = model.chatFiles
        val held = now.any { it.path == null && it.error == null }
        val picked = now.any { it.path != null }
        return model.chat?.canSend == true && !model.chatSubmitting && !held && (said.isNotBlank() || picked)
    }
    val pick = pick@{ command: ChatCommand, from: Int ->
        if (model.chatDraft !== draft || model.chatWith?.pane != target.pane) return@pick
        view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
        if (command.args == null && from == 0) {
            // One that runs as it is goes now, as typed.
            expanding?.cancel()
            expanding = null
            out.set(false)
            val original = takeDraft()
            model.chatCommand(command.name, chat?.binding, refused = { putBack(original, it) }, accepted = onSend)
        } else {
            val next = text.substring(0, from) + command.name + " "
            edit(TextFieldValue(next, TextRange(next.length)))
        }
    }
    val isOut = out.out()
    val moving = out.moving()
    // Back takes the field back in before it takes the chat away.
    BackHandler(enabled = isOut) { out.set(false) }
    val scale = chatTextScale(model.settings.chatText)
    val sizes = remember(scale) { FieldSizes() }
    // Lines as laid out, wrapped ones counted.
    var lines by remember { mutableIntStateOf(1) }
    // One line's height as the field lays it out, in px, once it has: its
    // height with one line, less its margins. (Empty, the text's own line
    // is only the font's; the field keeps a line's room.)
    var laidLine by remember(scale) { mutableIntStateOf(0) }
    // Where the field's rows are going (`rows`, below). In one row, the
    // keyboard down, what is typed shows on one line, cut short: tapped,
    // it opens to all of its lines (`placeFieldRows`), and only then
    // offers to come out over the page.
    var twoRows by remember { mutableStateOf(isOut || moving) }
    // Room for the button kept by the lines alone, so that the field's
    // lines do not wrap again as it opens or folds.
    val roomForOut = isOut || lines >= FIELD_OUT_LINES
    val offersOut = roomForOut && (isOut || twoRows || moving)
    val focus = remember { FocusRequester() }
    var focused by remember { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        AnimatedVisibility(
            // Over the field come out, they would stand over the bar.
            visible = offer != null && !moving,
            enter = fadeIn(tween(180)) +
                scaleIn(tween(180), initialScale = 0.96f, transformOrigin = TransformOrigin(0.5f, 1f)) +
                slideInVertically(tween(180)) { it / 16 },
            exit = fadeOut(tween(140)) + scaleOut(tween(140), targetScale = 0.98f, transformOrigin = TransformOrigin(0.5f, 1f)),
        ) {
            lastOffer?.let { shown ->
                CommandPalette(
                    shown.commands,
                    chat?.model,
                    model,
                    backdrop,
                    dark,
                    onPick = { pick(it, shown.from) },
                    onModelPicked = { edit(TextFieldValue()) },
                )
            }
        }
        // A pill in one row of one line, a card's corners taller.
        val shape = remember(sizes) { RoundedCornerShape(FieldCorner(sizes)) }
        // Opaque out over the page, as a sheet is: a raised ground.
        val raised = if (dark) Color(0xFF1C1C1E) else Color.White
        // Where the card is in the window, for the +'s menu to stand over.
        val cardAt = remember { mutableStateOf<IntRect?>(null) }
        Column(
            Modifier
                .fillMaxWidth()
                // On its way out or back, the card is as tall as `outness`
                // says, from its height in to the room above it, and the
                // field in it takes what that leaves.
                .layout { measurable, constraints ->
                    if (!moving) {
                        val card = measurable.measure(constraints)
                        sizes.card = card.height
                        return@layout layout(card.width, card.height) { card.place(0, 0) }
                    }
                    val pad = (FIELD_TOP + FIELD_BOTTOM).roundToPx()
                    val cardIn = sizes.card + sizes.short - sizes.field + sizes.fieldIn(pad)
                    val room = out.room(this).coerceAtLeast(cardIn)
                    val tall = (cardIn + (room - cardIn) * out.outness()).roundToInt().coerceIn(0, constraints.maxHeight)
                    val card = measurable.measure(constraints.copy(minHeight = tall, maxHeight = tall))
                    sizes.card = card.height
                    layout(card.width, card.height) { card.place(0, 0) }
                }
                .onGloballyPositioned { card ->
                    val at = IntRect(card.positionInWindow().round(), card.size)
                    if (cardAt.value != at) cardAt.value = at
                }
                .glass(backdrop, dark, shape)
                .drawBehind {
                    val t = out.outness().coerceIn(0f, 1f)
                    if (t > 0f) drawRect(raised.copy(alpha = t))
                }
                .border(0.5.dp, ink.copy(alpha = if (dark) 0.12f else 0.08f), shape)
                .padding(horizontal = 4.dp),
        ) {
            Appearing(target.pane, files.takeIf { it.isNotEmpty() }) { picked ->
                Box(Modifier.padding(start = 8.dp, end = 8.dp, top = 8.dp)) { PickedFiles(picked, model, dark) }
            }
            // Came back with no word whether it arrived: may be there.
            if (files.any { it.maybeSent } || maybeSent?.let { text.contains(it) } == true) {
                Text(
                    tr("chat.maybe_sent"),
                    fontSize = 12.sp,
                    color = secondary,
                    modifier = Modifier.padding(start = 12.dp, end = 12.dp, top = 10.dp),
                )
            }
            // Keyboard down, one row: the +, the field, send. Typing, the
            // field over a row of its own, with the model beside the + --
            // as out over the page. `rows` goes from the one (0) to the
            // other (1), and the field slides from its place in one to its
            // place in the other. Keys plugged in count as the keyboard up.
            val keys by rememberUpdatedState(
                LocalConfiguration.current.hardKeyboardHidden == Configuration.HARDKEYBOARDHIDDEN_NO,
            )
            // Where the keyboard is going, known as it starts to slide: the
            // field changes rows with it, not once it is all the way up or
            // down. Followed outside of composition: the keyboard coming and
            // going lays the card out again, and composes nothing.
            val keyboard = WindowInsets.imeAnimationTarget
            val keyboardFrom = WindowInsets.imeAnimationSource
            val keyboardNow = WindowInsets.ime
            val density = LocalDensity.current
            // A line of the field's text as it is laid out -- not its sp:
            // under a large system font size the text's sizes grow less
            // than in proportion, a line by its font's size. Till laid
            // out, what its sp makes.
            val line = with(density) { if (laidLine > 0) laidLine.toDp() else (22 * scale).sp.toDp() }
            // The circles grow half as fast as the text. Their frames
            // still keep at least 48 dp for a finger.
            val button = maxOf(36.dp, 24.dp + line / 2)
            val rows = remember { Animatable(if (isOut || moving) 1f else 0f) }
            // All the way in two rows: the line it folds to is not seen, and
            // is not laid out again with each letter typed.
            val opened by remember { derivedStateOf { rows.value >= 1f } }
            val still by rememberUpdatedState(rememberReducedMotion())
            LaunchedEffect(rows, keyboard, keyboardFrom, keyboardNow, density, out, sizes) {
                snapshotFlow {
                    // A keyboard floating over the page takes no room at its
                    // foot: shown, with none taken and none being given back.
                    val floating = out.keyboardShown() && keyboardNow.getBottom(density) == 0 &&
                        keyboardFrom.getBottom(density) == 0
                    (focused && (keys || floating || keyboard.getBottom(density) > 0)) || expanding != null || out.out() || out.moving()
                }.collectLatest { two ->
                    twoRows = two
                    val goal = if (two) 1f else 0f
                    if (rows.value == goal) return@collectLatest
                    if (still) {
                        rows.snapTo(goal)
                        return@collectLatest
                    }
                    // As it is laid out on the way: wrapped lines may change
                    // with the field's width.
                    if (!out.moving()) out.ahead { (if (two) sizes.two else sizes.one) - sizes.tall }
                    try {
                        rows.animateTo(goal, spring(dampingRatio = 1f, stiffness = 600f))
                    } finally {
                        out.ahead(null)
                    }
                }
            }
            Layout(
                modifier = if (moving) Modifier.weight(1f) else Modifier,
                content = {
                    Box(
                        Modifier
                            .layoutId(FieldPart.FIELD)
                            .onSizeChanged { box ->
                                if (!moving && (sizes.text?.lineCount ?: 1) <= 1) {
                                    laidLine = with(density) { box.height - FIELD_TOP.roundToPx() - FIELD_BOTTOM.roundToPx() }
                                }
                            },
                    ) {
                        // As large as the chat's text is set to be.
                        val typeStyle = TextStyle(color = ink, fontSize = (16 * scale).sp, lineHeight = (22 * scale).sp)
                        // In one row, what is typed on one line, cut short,
                        // over the field's own lines, which show as the rows
                        // go to two: the one fades as the other comes.
                        val folded = text.isNotEmpty() && !isOut && !moving
                        BasicTextField(
                            value = field,
                            onValueChange = { if (generation == editor) edit(it) },
                            textStyle = typeStyle,
                            cursorBrush = SolidColor(LeadBlue),
                            maxLines = if (moving) Int.MAX_VALUE else FIELD_LINES,
                            onTextLayout = {
                                sizes.text = it
                                lines = it.lineCount
                            },
                            modifier = Modifier
                                // Folded or on its way, its lines laid out in full and
                                // cut to the height shown: not scrolled to the cursor,
                                // its first line is under the one it folds to as it
                                // opens, and a tap lands where it shows. Open, as tall
                                // as there is room for, scrolled to the cursor.
                                .graphicsLayer { clip = folded && !opened }
                                .layout { measurable, constraints ->
                                    val cut = folded && !opened
                                    val all = measurable.measure(if (cut) constraints.copy(maxHeight = Constraints.Infinity) else constraints)
                                    layout(all.width, all.height.coerceIn(constraints.minHeight, constraints.maxHeight)) { all.place(0, 0) }
                                }
                                .fillMaxWidth()
                                .then(if (moving) Modifier.fillMaxHeight() else Modifier)
                                .focusRequester(focus)
                                .onFocusChanged { focused = it.isFocused }
                                // Return on a keyboard sends, as on the desktop; Shift+Return
                                // breaks the line, which the field does not do itself.
                                .onPreviewKeyEvent { e ->
                                    if (!keyboardReturn(e)) return@onPreviewKeyEvent false
                                    if (e.type == KeyEventType.KeyDown) {
                                        // The field as it is now, not as last drawn: the
                                        // last letter may have come a moment before.
                                        val current = currentField()
                                        val now = current.text
                                        val breakLine = {
                                            val at = current.selection
                                            edit(TextFieldValue(now.substring(0, at.min) + "\n" + now.substring(at.max), TextRange(at.min + 1)))
                                        }
                                        when {
                                            e.nativeKeyEvent.isShiftPressed -> breakLine()
                                            e.nativeKeyEvent.repeatCount > 0 -> {}
                                            sendableNow(now) -> send()
                                            // Nothing that can go yet (a picture on its
                                            // way): the line breaks, as it did before.
                                            now.isNotBlank() -> breakLine()
                                        }
                                    }
                                    true
                                }
                                // Clear of the button to take it out, where that is.
                                .padding(start = 12.dp, end = if (roomForOut) 44.dp else 12.dp, top = FIELD_TOP, bottom = FIELD_BOTTOM),
                            decorationBox = { inner ->
                                Box {
                                    if (text.isEmpty()) {
                                        Text(chat?.placeholder.orEmpty(), fontSize = (16 * scale).sp, lineHeight = (22 * scale).sp, color = secondary.copy(alpha = 0.7f), maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    }
                                    Box(Modifier.graphicsLayer { alpha = if (folded) rows.value.coerceIn(0f, 1f) else 1f }) { inner() }
                                }
                            },
                        )
                        if (folded && !opened) {
                            // Across the field: the button to take it out is not
                            // there, and its room is the same open or folded.
                            BasicText(
                                typedOnOneLine(text),
                                style = typeStyle,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier
                                    .matchParentSize()
                                    .padding(start = 12.dp, end = 12.dp, top = FIELD_TOP)
                                    .clearAndSetSemantics {}
                                    .graphicsLayer { alpha = 1f - rows.value.coerceIn(0f, 1f) },
                            )
                        }
                        // Out over the page and back, beside the first line: over
                        // the field, not making it taller.
                        Box(Modifier.matchParentSize(), contentAlignment = Alignment.TopEnd) {
                            // The plain one: the card column's own is not for in here.
                            androidx.compose.animation.AnimatedVisibility(
                                visible = offersOut,
                                enter = fadeIn(tween(160)) + scaleIn(spring(dampingRatio = 0.6f, stiffness = 500f), initialScale = 0.6f),
                                exit = fadeOut(tween(120)) + scaleOut(tween(120), targetScale = 0.6f),
                            ) {
                                FieldOutButton(out, secondary) {
                                    view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                                    if (out.out()) {
                                        out.set(false)
                                    } else {
                                        // Out to write more in: the keyboard comes with it.
                                        runCatching { focus.requestFocus() }
                                        if (rows.value >= 1f) {
                                            out.set(true)
                                        } else if (expanding == null) {
                                            // From one row: into two first, then out.
                                            expanding = scope.launch {
                                                try {
                                                    snapshotFlow { rows.value >= 1f }.first { it }
                                                    out.set(true)
                                                } finally {
                                                    if (expanding === coroutineContext[Job]) expanding = null
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if (chat?.canAttach == true) {
                        Box(Modifier.layoutId(FieldPart.ATTACH)) {
                            // Over the whole card, clear of what is typed; out
                            // over the page, where there is no room over it,
                            // over the + itself.
                            AttachMenu(model, dark, button) { if (out.out() || out.moving()) null else cardAt.value }
                        }
                    }
                    chat?.model?.let { Box(Modifier.layoutId(FieldPart.MODEL)) { ModelChip(it, model, dark) } }
                    // Something typed while it works: stopping stays at hand.
                    Box(Modifier.layoutId(FieldPart.STOP)) {
                        androidx.compose.animation.AnimatedVisibility(
                            visible = working && !stop,
                            enter = fadeIn(tween(160)) + scaleIn(tween(160), initialScale = 0.8f),
                            exit = fadeOut(tween(120)) + scaleOut(tween(120), targetScale = 0.8f),
                        ) {
                            StopButton(dark, button) {
                                view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                                model.chatInterrupt(chat?.binding)
                            }
                        }
                    }
                    Box(Modifier.layoutId(FieldPart.SEND)) {
                        SendButton(stop, canSend, dark, button) {
                            if (stop) {
                                view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                                model.chatInterrupt(chat?.binding)
                            } else if (sendableNow(currentField().text)) {
                                send()
                            }
                        }
                    }
                },
            ) { measurables, constraints ->
                // Out over the page and on the way, in two rows.
                val shown = if (isOut || moving) 1f else rows.value
                placeFieldRows(measurables, constraints, shown, moving, line, sizes, typed = text.isNotEmpty())
            }
        }
    }
}

/// The field card's corners: half its height -- a pill, its ends half
/// circles -- while it stands one row of one line high, easing to a card's
/// 24 dp as it grows past that into two rows. By its height alone: one row
/// of one line is `FieldSizes.pill` (a dp over, still that), two rows
/// are 30 dp more at least, at any text size. Not laid out in one row
/// yet: a card's.
private class FieldCorner(private val sizes: FieldSizes) : CornerSize {
    override fun toPx(shapeSize: Size, density: Density): Float = with(density) {
        val card = 24.dp.toPx()
        val tall = shapeSize.height
        if (sizes.pill <= 0) return@with minOf(card, tall / 2)
        val pill = sizes.pill.toFloat()
        val round = pill + 1.dp.toPx()
        val rows = pill + 28.dp.toPx()
        when {
            tall <= round -> tall / 2
            tall >= rows -> card
            else -> round / 2 + (card - round / 2) * (tall - round) / (rows - round)
        }
    }
}

/// The parts of the field's card that `placeFieldRows` places.
private enum class FieldPart { FIELD, ATTACH, MODEL, STOP, SEND }

/// The field and what goes with it, two ways. In one row (`rows` 0): the +,
/// the field, then stop and send, the buttons beside the middle of the
/// field's last line -- with one line, in the middles of the pill's half
/// circles (`FieldCorner`); lines typed there show as one, the field a
/// line high, opening to all of them on the way to two. In two (1): the
/// field across the card, over a row of the +, the model, stop and send.
/// Between the two, each is where it is on its way, the model fading in.
/// On the way out or back (`moving`, in two rows), the field takes what
/// its row leaves of the height given.
private fun MeasureScope.placeFieldRows(
    measurables: List<Measurable>,
    constraints: Constraints,
    rows: Float,
    moving: Boolean,
    line: Dp,
    sizes: FieldSizes,
    typed: Boolean,
): MeasureResult {
    fun part(p: FieldPart) = measurables.firstOrNull { it.layoutId == p }
    val t = rows.coerceIn(0f, 1f)
    val w = constraints.maxWidth
    val loose = Constraints(maxWidth = w, maxHeight = constraints.maxHeight)
    val attach = part(FieldPart.ATTACH)?.measure(loose)
    val stop = part(FieldPart.STOP)?.measure(loose)
    val send = part(FieldPart.SEND)?.measure(loose)
    val lead = attach?.width ?: 0
    val trail = (stop?.width ?: 0) + (send?.width ?: 0)
    val row = maxOf(attach?.height ?: 0, stop?.height ?: 0, send?.height ?: 0)
    // In one row the field reaches into the buttons' margins, to just
    // clear of their circles.
    val reach = 4.dp.roundToPx()
    // In one row the + and send stand in the middles of the pill's half
    // circles (`FieldCorner`): as far in from its ends as it is half tall,
    // less the card's side margins. Keep the buttons there as words wrap.
    val sides = 4.dp.roundToPx()
    val lineTall = maxOf(row, 2 * FIELD_TOP.roundToPx() + line.roundToPx())
    val sendW = send?.width ?: 0
    val stopW = stop?.width ?: 0
    val pill = if (sizes.pill > 0 && sizes.pillRow == row) sizes.pill else lineTall
    val endGuess = pill / 2 - sides
    val inX = if (lead > 0) endGuess + lead / 2 - reach else 0
    val inEnd = if (trail > 0) w - endGuess - sendW / 2 - stopW + reach else w
    val inW = (inEnd - inX).coerceAtLeast(0)
    val fieldX = (inX * (1 - t)).roundToInt()
    val fieldW = (inW + (w - inW) * t).roundToInt().coerceIn(0, w)
    val input = part(FieldPart.FIELD)!!
    // In one row, lines typed show as one, cut short (`ChatField`): the
    // field is a line high there, and opens to all of its lines on the
    // way to two rows. A line high as one line lays it out (`line`, with
    // the margins as the field rounds them). One line is not cut at all:
    // the field is its own height, which is what `line` is learnt from.
    val folds = !moving && t < 1f && typed
    val lineField = if ((sizes.text?.lineCount ?: 1) > 1) {
        FIELD_TOP.roundToPx() + FIELD_BOTTOM.roundToPx() + line.roundToPx()
    } else {
        Int.MAX_VALUE
    }
    val field = input.measure(
        when {
            moving -> Constraints.fixed(fieldW, (constraints.maxHeight - row).coerceAtLeast(0))
            folds -> {
                val all = input.minIntrinsicHeight(fieldW)
                val one = minOf(all, lineField)
                val open = (one + (all - one) * t).roundToInt().coerceAtMost(constraints.maxHeight)
                Constraints(minWidth = fieldW, maxWidth = fieldW, maxHeight = open)
            }
            else -> Constraints(minWidth = fieldW, maxWidth = fieldW, maxHeight = constraints.maxHeight)
        },
    )
    sizes.field = field.height
    // As seen with as many lines: folded, it shows one of them.
    if (!moving && !folds) sizes.text?.let { sizes.inField[it.lineCount.coerceIn(1, FIELD_LINES)] = field.height }
    // Wrapping can change a whole line at once during the move. Keep
    // the height on a continuous path between the two settled widths.
    val changing = t > 0f && t < 1f && sizes.text?.layoutInput?.text?.isNotEmpty() == true
    val compact = when {
        folds -> minOf(if (changing) input.minIntrinsicHeight(inW) else field.height, lineField)
        changing -> input.minIntrinsicHeight(inW)
        else -> field.height
    }
    // Folded, the height its lines come to in two rows: where it goes.
    val full = if (changing || folds) input.minIntrinsicHeight(w) else field.height
    // In one row: the field's last line's middle (its bottom margin and
    // half a line up from its foot) level with the buttons' middle.
    val lastMid = FIELD_BOTTOM.roundToPx() + line.roundToPx() / 2
    val drop = compact - lastMid - row / 2
    val oneFieldY = maxOf(-drop, 0)
    val oneRowY = maxOf(drop, 0)
    // One line in one row: as much room under the buttons as over them, so
    // the line and the buttons are in the card's middle at any text size.
    val oneLine = compact < (FIELD_TOP + FIELD_BOTTOM + line * 1.5f).roundToPx()
    val oneTall = maxOf(oneFieldY + compact, oneRowY + row + if (oneLine) oneRowY else 0)
    if (oneLine && !moving && !changing) {
        sizes.pill = oneTall
        sizes.pillRow = row
    }
    val end = (if (oneLine) oneTall else pill) / 2 - sides
    fun x(one: Int, two: Int) = (one + (two - one) * t).roundToInt()
    val twoTall = full + row
    val tall = (oneTall + (twoTall - oneTall) * t).roundToInt().coerceIn(constraints.minHeight, constraints.maxHeight)
    sizes.short = if (moving) 0 else twoTall - tall
    // Out or on the way, the field is as tall as the page gives: not a
    // size to go back to.
    if (!moving) {
        sizes.tall = tall
        sizes.one = oneTall
        sizes.two = twoTall
    }
    val fieldY = (oneFieldY * (1 - t)).roundToInt()
    val rowY = x(oneRowY, full)
    val model = part(FieldPart.MODEL)?.measure(Constraints(maxWidth = (w - lead - trail).coerceAtLeast(0), maxHeight = row))
    return layout(w, tall) {
        field.placeRelative(fieldX, fieldY)
        // Not there at all in one row: not to be tapped under the field.
        if (model != null && t > 0f) {
            model.placeRelativeWithLayer(lead, rowY + (row - model.height) / 2) { alpha = t }
        }
        attach?.let { it.placeRelative(x(end - lead / 2, 0), rowY + (row - it.height) / 2) }
        stop?.let { it.placeRelative(x(w - end - sendW / 2 - stopW, w - trail), rowY + (row - it.height) / 2) }
        send?.let { it.placeRelative(x(w - end - sendW / 2, w - sendW), rowY + (row - it.height) / 2) }
    }
}

/// What is typed, on one line: its lines joined, for the field folded in
/// one row. Its start is enough, the line being cut short anyway.
private fun typedOnOneLine(text: String): String = text.take(1000).trim().replace(LINE_BREAKS, " ")

private val LINE_BREAKS = Regex("\\s*\\n\\s*")

/// Return from a keyboard -- not the screen's, whose Return breaks the
/// line, with send a tap away. A language's keyboard that is still putting
/// a word together takes its Return first.
private fun keyboardReturn(e: KeyEvent): Boolean {
    val key = e.nativeKeyEvent
    if (key.keyCode != AndroidKeyEvent.KEYCODE_ENTER && key.keyCode != AndroidKeyEvent.KEYCODE_NUMPAD_ENTER) return false
    val device = key.device ?: return false
    return !device.isVirtual
}

/// Stop, beside send while something is typed: the agent can be stopped
/// without giving up what was typed.
@Composable
private fun StopButton(dark: Boolean, size: Dp, onClick: () -> Unit) {
    val ink = LocalChrome.current.ink
    val label = tr("chat.stop")
    val k = size / 40.dp
    Box(
        Modifier
            .roundButton(size)
            .clip(CircleShape)
            .background(ink.copy(alpha = if (dark) 0.14f else 0.10f))
            .clickable(role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        Box(Modifier.size(11.dp * k).clip(RoundedCornerShape(2.5.dp * k)).background(ink))
    }
}

/// A round button's place: at least 48 dp, with room around the circle.
private fun Modifier.roundButton(across: Dp): Modifier = size(maxOf(48.dp, across + 8.dp)).wrapContentSize().size(across)

/// Send, or stop: the one round button at the field's end, small, with
/// all of a finger's room around it.
@Composable
private fun SendButton(stop: Boolean, canSend: Boolean, dark: Boolean, size: Dp, onClick: () -> Unit) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val fill by animateColorAsState(
        when {
            stop -> ink
            canSend -> LeadBlue
            else -> ink.copy(alpha = 0.10f)
        },
        tween(160),
        label = "send",
    )
    val label = tr(if (stop) "chat.stop" else "chat.send")
    val k = size / 40.dp
    Box(
        Modifier
            .roundButton(size)
            .clip(CircleShape)
            .background(fill)
            .clickable(enabled = stop || canSend, role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        Crossfade(stop, animationSpec = tween(160), label = "send-icon") { stopping ->
            if (stopping) {
                Box(Modifier.size(11.dp * k).clip(RoundedCornerShape(2.5.dp * k)).background(listBackdrop(dark)))
            } else {
                DesktopIcon("arrow-up", size = 18.dp * k, tint = if (canSend) Color.White else secondary, modifier = Modifier.alpha(if (canSend) 1f else 0.55f))
            }
        }
    }
}

/// The button in the field's corner that takes it out over the page and
/// back: its two marks turn into each other as the field goes.
@Composable
private fun FieldOutButton(out: FieldOut, tint: Color, onClick: () -> Unit) {
    val label = tr(if (out.out()) "chat.field.collapse" else "chat.field.expand")
    Box(
        Modifier
            .padding(top = 6.dp, end = 4.dp)
            .size(34.dp)
            .clip(CircleShape)
            .clickable(role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon(
            "maximize-2",
            Modifier.graphicsLayer {
                val t = out.outness().coerceIn(0f, 1f)
                alpha = 1f - t
                rotationZ = 90f * t
            },
            size = 16.dp,
            tint = tint,
        )
        DesktopIcon(
            "minimize-2",
            Modifier.graphicsLayer {
                val t = out.outness().coerceIn(0f, 1f)
                alpha = t
                rotationZ = -90f * (1f - t)
            },
            size = 16.dp,
            tint = tint,
        )
    }
}

/// The word being typed, when it calls up commands: `/` at the start of
/// the field, which offers them all; or, anywhere, a word begun with a
/// skill's own sign (`$` for Codex, `@` for OpenCode), which offers those.
/// `from` is where the word begins: a pick takes its place.
private class Offer(val from: Int, val commands: List<ChatCommand>)

/// A command's name without its sign: what is matched against what is
/// typed (`/skill:review` and `$review` are both "review").
private fun bareName(name: String): String = name.drop(1).removePrefix("skill:").lowercase()

private fun offerFor(commands: List<ChatCommand>, text: String): Offer? {
    if (commands.isEmpty()) return null
    val from = if (text.startsWith("/")) 0 else text.indexOfLast { it.isWhitespace() } + 1
    val word = text.substring(from)
    if (word.isEmpty() || word.any { it.isWhitespace() }) return null
    val sign = word[0]
    val signs = commands.filter { it.kind == "skill" }.mapNotNull { it.name.firstOrNull() }.toSet() - '/'
    val offered = when {
        sign == '/' && from == 0 -> commands
        sign in signs -> commands.filter { it.name.startsWith(sign) }
        else -> return null
    }
    val typed = word.drop(1).lowercase()
    // Those whose names begin with it, then those whose names hold it, then
    // those whose words on what they do hold it -- each group kept whole,
    // and in its place.
    fun rank(command: ChatCommand): Int? {
        if (typed.isEmpty()) return 0
        val bare = bareName(command.name)
        return when {
            bare.startsWith(typed) || command.name.lowercase().startsWith(word.lowercase()) -> 0
            bare.contains(typed) -> 1
            command.description.lowercase().contains(typed) -> 2
            else -> null
        }
    }
    val groups = offered.map { it.group }.distinct()
    val all = offered.mapNotNull { command -> rank(command)?.let { command to it } }
        .sortedWith(compareBy({ groups.indexOf(it.first.group) }, { it.second }))
        .map { it.first }
    return if (all.isEmpty()) null else Offer(from, all)
}

/// The commands the word typed may be, over the field, by group: a tap
/// runs one that runs as it is, or puts one in the field to be followed.
@Composable
private fun CommandPalette(
    commands: List<ChatCommand>,
    menu: ChatModelMenu?,
    model: TerminalModel,
    backdrop: Backdrop,
    dark: Boolean,
    onPick: (ChatCommand) -> Unit,
    onModelPicked: () -> Unit,
) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val shape = RoundedCornerShape(22.dp)
    val list = rememberLazyListState()
    // A new word offers from its top.
    LaunchedEffect(commands.firstOrNull()?.name) { list.scrollToItem(0) }
    val headed = commands.map { it.group }.distinct().size > 1
    LazyColumn(
        state = list,
        modifier = Modifier
            .fillMaxWidth()
            .glass(backdrop, dark, shape)
            .border(0.5.dp, ink.copy(alpha = if (dark) 0.12f else 0.08f), shape)
            .heightIn(max = 300.dp),
        contentPadding = PaddingValues(vertical = 6.dp),
    ) {
        commands.forEachIndexed { at, command ->
            if (headed && command.group.isNotEmpty() && (at == 0 || commands[at - 1].group != command.group)) {
                item(key = "group:${command.group}") {
                    Text(
                        command.group,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = secondary,
                        modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = if (at == 0) 6.dp else 12.dp, bottom = 2.dp).semantics { heading() },
                    )
                }
            }
            item(key = command.name) {
                if (command.here == "model" && menu != null) {
                    var open by remember { mutableStateOf(false) }
                    CommandRow(command) { open = true }
                    if (open) {
                        // The field is cleared once one is picked, not when the
                        // sheet is only put away.
                        ModelSheet(menu, model, dark, onPicked = onModelPicked) { open = false }
                    }
                } else {
                    CommandRow(command) { onPick(command) }
                }
            }
        }
    }
}

@Composable
private fun CommandRow(command: ChatCommand, onClick: () -> Unit) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .clickable(role = Role.Button, onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Box(
            Modifier.size(30.dp).clip(RoundedCornerShape(9.dp)).background(ink.copy(alpha = 0.07f)),
            contentAlignment = Alignment.Center,
        ) {
            val icon = when {
                command.here == "model" -> "cpu"
                command.kind == "skill" -> "sparkles"
                command.kind == "prompt" -> "scroll-text"
                else -> "square-slash"
            }
            DesktopIcon(icon, size = 16.dp, tint = secondary)
        }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(1.dp)) {
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(command.name, fontSize = 14.5.sp, lineHeight = 19.sp, fontWeight = FontWeight.SemiBold, color = ink, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
                command.args?.takeIf { it.isNotBlank() }?.let {
                    Text(it, fontSize = 13.sp, lineHeight = 19.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
            if (command.description.isNotBlank()) {
                Text(command.description, fontSize = 12.5.sp, lineHeight = 16.sp, color = secondary, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}

/// The + beside the field: a photo, a file, or the clipboard's picture,
/// put on the host to go with what is said next. Its menu stands over what
/// `over` gives (the field's card, in the window), or over the + itself.
@Composable
private fun AttachMenu(model: TerminalModel, dark: Boolean, size: Dp, over: () -> IntRect?) {
    val context = LocalContext.current
    val ink = LocalChrome.current.ink
    var menu by remember { mutableStateOf(false) }
    val draft = model.chatDraft
    val subscription = model.chatSubscription
    val photos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(5)) { uris ->
        model.picking = false
        if (model.chatDraft !== draft || subscription != model.chatSubscription) return@rememberLauncherForActivityResult
        for (uri in uris) attachPhoto(context, model, uri)
    }
    val files = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        model.picking = false
        if (model.chatDraft !== draft || subscription != model.chatSubscription) return@rememberLauncherForActivityResult
        for (uri in uris) {
            val name = displayName(context, uri) ?: "file"
            when (context.contentResolver.getType(uri)) {
                // What agents take as pictures; a HEIF made one, as a photo is.
                "image/png", "image/jpeg", "image/gif", "image/webp" -> model.chatAttach(name, true) { copy(context, uri, it) }
                "image/heic", "image/heif" -> attachPhoto(context, model, uri)
                // Anything else (an SVG, a TIFF) goes by its path.
                else -> model.chatAttach(name, false) { copy(context, uri, it) }
            }
        }
    }
    val label = tr("chat.attach")
    Box {
        Box(
            Modifier
                .roundButton(size)
                .clip(CircleShape)
                .background(ink.copy(alpha = if (dark) 0.10f else 0.07f))
                .clickable(role = Role.Button) { menu = true }
                .semantics { contentDescription = label },
            contentAlignment = Alignment.Center,
        ) {
            DesktopIcon("plus", size = 19.dp * (size / 40.dp), tint = ink)
        }
        // A little clear of what it stands over, and the keyboard left as it
        // is: taking it down would move the field, and the menu with it.
        AppMenu(expanded = menu, onDismissRequest = { menu = false }, gap = 8.dp, keepKeyboard = true, around = over) {
            // A phone with nothing to pick with says so rather than closing.
            fun pick(what: String, launch: () -> Unit) {
                menu = false
                model.picking = true
                runCatching(launch).onFailure {
                    model.picking = false
                    model.note(tr("upload.unread", what))
                }
            }
            AppMenuItem(text = { Text(tr("attach.photo")) }, leadingIcon = { MenuIcon("image") }, onClick = {
                pick(tr("attach.photo")) { photos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) }
            })
            AppMenuItem(text = { Text(tr("attach.file")) }, leadingIcon = { MenuIcon("file-text") }, onClick = {
                pick(tr("attach.file")) { files.launch(arrayOf("*/*")) }
            })
            if (clipboardHasPicture(context)) {
                AppMenuItem(text = { Text(tr("attach.paste")) }, leadingIcon = { MenuIcon("clipboard-paste") }, onClick = {
                    menu = false
                    val clip = clipboardPicture(context)
                    if (clip != null) {
                        model.chatAttach(stamped("Pasted", extension(clip.second, "png")), true) { copy(context, clip.first, it) }
                    }
                })
            }
        }
    }
}

/// What is picked to go next, over the field: pictures small, files by
/// name and size; each on its way shows how far, and each can be taken
/// off.
@Composable
private fun PickedFiles(files: List<TerminalModel.ChatFile>, model: TerminalModel, dark: Boolean) {
    val ink = LocalChrome.current.ink
    val remove = tr("chat.attach.remove")
    val retry = tr("chat.attach.retry")
    Row(
        Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(top = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        for (file in files) key(file.id) {
            Box(Modifier.padding(end = 6.dp)) {
                val shape = RoundedCornerShape(12.dp)
                if (file.image && file.preview != null) {
                    Image(
                        file.preview,
                        contentDescription = file.name,
                        contentScale = ContentScale.Crop,
                        modifier = Modifier.size(64.dp).clip(shape),
                    )
                } else {
                    FileCard(file.name, sizeWords(file.size), file.image, dark, Modifier.height(64.dp))
                }
                when {
                    // Why it did not go, and a tap to send it again.
                    file.error != null -> Box(
                        Modifier
                            .matchParentSize()
                            .clip(shape)
                            .background(Color(0x99FF453A))
                            .clickable(role = Role.Button, onClickLabel = retry) { model.chatRetryFile(file) }
                            .semantics { contentDescription = "${file.name}: ${file.error}" },
                        contentAlignment = Alignment.Center,
                    ) { DesktopIcon("rotate-cw", size = 18.dp, tint = Color.White) }
                    file.path == null -> Box(
                        Modifier.matchParentSize().clip(shape).background(Color(0x59000000)),
                        contentAlignment = Alignment.Center,
                    ) {
                        val fraction = if (file.total > 0uL) file.sent.toFloat() / file.total.toFloat() else 0f
                        CircularProgressIndicator(
                            progress = { fraction },
                            modifier = Modifier.size(22.dp),
                            strokeWidth = 2.dp,
                            color = Color.White,
                            trackColor = Color.White.copy(alpha = 0.3f),
                        )
                    }
                }
                Box(
                    Modifier
                        .align(Alignment.TopEnd)
                        .offset(x = 8.dp, y = (-8).dp)
                        .size(22.dp)
                        .clip(CircleShape)
                        .background(if (dark) Color(0xFF48484A) else Color(0xFFC7C7CC))
                        .clickable(enabled = !model.chatSubmitting, role = Role.Button) { model.chatDetach(file) }
                        .semantics { contentDescription = remove },
                    contentAlignment = Alignment.Center,
                ) {
                    DesktopIcon("x", size = 12.dp, tint = ink)
                }
            }
        }
    }
}

/// A file as a card: its kind, its name, and a word under it (its size).
@Composable
private fun FileCard(name: String, under: String?, image: Boolean, dark: Boolean, modifier: Modifier = Modifier) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    Row(
        modifier
            .widthIn(min = 120.dp, max = 220.dp)
            .clip(RoundedCornerShape(12.dp))
            .background(if (dark) Color(0xFF2C2C2E) else Color(0xFFE9E9EB))
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        DesktopIcon(if (image) "image" else "file-text", size = 20.dp, tint = secondary)
        Column {
            Text(name, fontSize = 13.5.sp, color = ink, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
            if (under != null) Text(under, fontSize = 12.sp, color = secondary, maxLines = 1)
        }
    }
}

/// "1.2 MB".
private fun sizeWords(bytes: Long): String = when {
    bytes >= 1_000_000_000 -> String.format(java.util.Locale.ROOT, "%.1f GB", bytes / 1e9)
    bytes >= 1_000_000 -> String.format(java.util.Locale.ROOT, "%.1f MB", bytes / 1e6)
    bytes >= 1_000 -> String.format(java.util.Locale.ROOT, "%.0f KB", bytes / 1e3)
    else -> "$bytes B"
}

/// What was sent with something said: its pictures, small, a tap showing
/// one big; its files as cards.
@Composable
private fun SentFiles(files: List<ChatSent>, model: TerminalModel, dark: Boolean) {
    // The pictures among them, kept as they were when one was tapped: big,
    // a swipe goes from one to the next.
    var shown by remember { mutableStateOf<Pair<List<ChatSent>, Int>?>(null) }
    Row(
        Modifier.horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        for (file in files) {
            val local = file.path?.let { model.chatPictures[it] }
            val thumb = file.picture?.let { model.chatThumbs[it] }
            val picture = if (file.image) rememberPicture(thumb, local, 480) else null
            if (picture != null) {
                Image(
                    picture,
                    contentDescription = file.name,
                    contentScale = ContentScale.Crop,
                    modifier = Modifier
                        .size(132.dp)
                        .clip(RoundedCornerShape(14.dp))
                        .clickable(role = Role.Image) {
                            val pictures = files.filter { f ->
                                f.image && (f.path?.let { model.chatPictures[it] } != null || f.picture?.let { model.chatThumbs[it] } != null)
                            }
                            shown = pictures to pictures.indexOfFirst { it === file }.coerceAtLeast(0)
                        },
                )
            } else {
                // What it holds, from the host, on a tap.
                val path = file.path
                FileCard(
                    file.name,
                    null,
                    file.image,
                    dark,
                    if (path != null) Modifier.clip(RoundedCornerShape(12.dp)).clickable(role = Role.Button) { model.chatOpenFile(path) } else Modifier,
                )
            }
        }
    }
    shown?.let { (pictures, start) ->
        PictureView(pictures.size, start, page = { at ->
            val file = pictures[at]
            val thumb = file.picture?.let { model.chatThumbs[it] }
            // Said so when the phone's copy cannot be read and there is no
            // small one.
            PicturePage(file, thumb, file.path?.let { model.chatPictures[it] }, failed = thumb == null)
        }) { shown = null }
    }
}

/// The pictures a call looked at, small under its line, each as wide as
/// its shape: a tap shows one big, the host's whole picture asked for
/// meanwhile.
@Composable
private fun ToolPictures(pictures: List<ChatSent>, model: TerminalModel, modifier: Modifier = Modifier) {
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    // Those to be had, kept as they were when one was tapped: big, a swipe
    // goes from one to the next.
    var shown by remember { mutableStateOf<Pair<List<ChatSent>, Int>?>(null) }
    Row(
        modifier.horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        for (picture in pictures) {
            val thumb = picture.picture?.let { model.chatThumbs[it] }
            val ratio = thumb?.let { it.width.toFloat() / it.height.coerceAtLeast(1) }?.coerceIn(0.5f, 2.2f) ?: 1.4f
            Box(
                Modifier
                    .height(104.dp)
                    .aspectRatio(ratio)
                    .clip(RoundedCornerShape(10.dp))
                    .background(secondary.copy(alpha = 0.12f))
                    .clickable(enabled = picture.path != null || thumb != null, role = Role.Image) {
                        val open = pictures.filter { p -> p.path != null || p.picture?.let { model.chatThumbs[it] } != null }
                        shown = open to open.indexOfFirst { it === picture }.coerceAtLeast(0)
                    },
                contentAlignment = Alignment.Center,
            ) {
                if (thumb != null) {
                    Image(thumb, contentDescription = picture.name, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
                } else {
                    DesktopIcon("image", size = 20.dp, tint = secondary)
                }
            }
        }
    }
    shown?.let { (open, start) ->
        PictureView(
            open.size,
            start,
            page = { at ->
                val picture = open[at]
                val path = picture.path
                // Not to be had whole, and no small one either: said so, not
                // a blank screen.
                val failed = path == null || model.chatShownLate[path] == true || model.chatShown[path]?.let { it.picture == null } == true
                PicturePage(picture, picture.picture?.let { model.chatThumbs[it] }, null, sharp = path?.let { model.chatShown[it]?.picture }, failed = failed)
            },
            // The host's whole picture asked for, once on show.
            onShown = { at -> open[at].path?.let { model.chatOpenFile(it, sheet = false) } },
        ) { shown = null }
    }
}

/// One of the pictures shown big together, and what is had of it: the
/// phone's own copy when it sent it, else the host's whole one when it
/// came (`sharp`), else its small one.
private class PicturePage(
    val file: ChatSent,
    val thumb: ImageBitmap?,
    val local: File?,
    val sharp: ImageBitmap? = null,
    /// It could not be had: said so where it would be.
    val failed: Boolean = false,
)

/// Pictures over everything, each as large as it fits, a swipe going to
/// the one beside it (`count` of them, `start` first). Two fingers zoom
/// one, a double tap zooms in or back; a tap puts them away. Share hands
/// the one on show to another app (to save it, or send it on). `onShown`
/// hears of each the first time it is on show.
@Composable
private fun PictureView(count: Int, start: Int, page: (Int) -> PicturePage, onShown: (Int) -> Unit = {}, onClose: () -> Unit) {
    RecordPage { PerformancePage.MEDIA }
    val context = LocalContext.current
    val pager = rememberPagerState(initialPage = start.coerceIn(0, (count - 1).coerceAtLeast(0))) { count }
    // A zoomed picture's drag moves it about, not to the next one.
    var zoomed by remember { mutableStateOf(false) }
    val told = remember { HashSet<Int>() }
    LaunchedEffect(pager.currentPage) { if (told.add(pager.currentPage)) onShown(pager.currentPage) }
    Dialog(onDismissRequest = onClose, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Box(Modifier.fillMaxSize().background(Color.Black)) {
            HorizontalPager(pager, Modifier.fillMaxSize(), userScrollEnabled = !zoomed, pageSpacing = 12.dp) { at ->
                PicturePane(page(at), onZoomed = { if (at == pager.currentPage) zoomed = it }, onClose = onClose)
            }
            val shown = if (count > 0) page(pager.currentPage.coerceIn(0, count - 1)) else null
            // The way out, where a page's is: a tap anywhere puts it away
            // too, but a button says so.
            val closeLabel = tr("close")
            Box(
                Modifier
                    .align(Alignment.TopStart)
                    .statusBarsPadding()
                    .padding(12.dp)
                    .size(44.dp)
                    .clip(CircleShape)
                    .background(Color.White.copy(alpha = 0.16f))
                    .clickable(role = Role.Button) { onClose() }
                    .semantics { contentDescription = closeLabel },
                contentAlignment = Alignment.Center,
            ) {
                DesktopIcon("x", size = 19.dp, tint = Color.White)
            }
            if (count > 1) {
                Box(
                    Modifier.align(Alignment.TopCenter).statusBarsPadding().padding(12.dp).height(44.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text("${pager.currentPage + 1} / $count", fontSize = 15.sp, color = Color.White.copy(alpha = 0.85f))
                }
            }
            val share = tr("chat.share")
            Box(
                Modifier
                    .align(Alignment.TopEnd)
                    .statusBarsPadding()
                    .padding(12.dp)
                    .size(44.dp)
                    .clip(CircleShape)
                    .background(Color.White.copy(alpha = 0.16f))
                    .clickable(role = Role.Button) { shown?.let { sharePicture(context, it.file.name, it.local, it.sharp ?: it.thumb) } }
                    .semantics { contentDescription = share },
                contentAlignment = Alignment.Center,
            ) {
                DesktopIcon("share-2", size = 19.dp, tint = Color.White)
            }
        }
    }
}

/// One picture of `PictureView`, as large as it fits, zoomed by itself.
/// One finger on it at its size is left to the pages, to swipe on.
@Composable
private fun PicturePane(shown: PicturePage, onZoomed: (Boolean) -> Unit, onClose: () -> Unit) {
    val picture = rememberPicture(shown.sharp ?: shown.thumb, shown.local.takeIf { shown.sharp == null }, 2048)
    var scale by remember { mutableFloatStateOf(1f) }
    var offset by remember { mutableStateOf(Offset.Zero) }
    LaunchedEffect(scale > 1f) { onZoomed(scale > 1f) }
    Box(
        Modifier
            .fillMaxSize()
            .clipToBounds()
            .pointerInput(Unit) {
                detectTapGestures(
                    onTap = { onClose() },
                    onDoubleTap = { at ->
                        if (scale > 1f) {
                            scale = 1f
                            offset = Offset.Zero
                        } else {
                            scale = 2.5f
                            // The point tapped stays under the finger.
                            offset = (Offset(size.width / 2f, size.height / 2f) - at) * 1.5f
                        }
                    },
                )
            }
            .pointerInput(Unit) {
                awaitEachGesture {
                    awaitFirstDown(requireUnconsumed = false)
                    do {
                        val event = awaitPointerEvent()
                        if (scale > 1f || event.changes.count { it.pressed } > 1) {
                            scale = (scale * event.calculateZoom()).coerceIn(1f, 6f)
                            offset = if (scale == 1f) Offset.Zero else offset + event.calculatePan()
                            event.changes.forEach { if (it.positionChanged()) it.consume() }
                        }
                    } while (event.changes.any { it.pressed })
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        if (picture == null) {
            if (shown.failed) {
                Text(tr("chat.file.failed"), fontSize = 15.sp, color = Color.White.copy(alpha = 0.8f))
            } else {
                CircularProgressIndicator(Modifier.size(28.dp), strokeWidth = 2.5.dp, color = Color.White.copy(alpha = 0.8f))
            }
        } else {
            Image(
                picture,
                contentDescription = shown.file.name,
                contentScale = ContentScale.Fit,
                modifier = Modifier.fillMaxSize().graphicsLayer {
                    scaleX = scale
                    scaleY = scale
                    translationX = offset.x
                    translationY = offset.y
                },
            )
        }
    }
}

/// The picture to another app, by the system's share sheet: the phone's own
/// copy as it is, else the small one shown, as a JPEG. Named after the
/// picture but never put anywhere else by its name.
private fun sharePicture(context: android.content.Context, name: String, local: File?, shown: ImageBitmap?) {
    val own = local?.takeIf { it.exists() }
    val bitmap = if (own == null) shown?.asAndroidBitmap() ?: return else null
    share(context, "image/*") { folder ->
        val base = File(name).name.substringBeforeLast('.').replace(Regex("[^\\w .-]"), "_").trim('.', ' ').take(60).ifEmpty { "picture" }
        val file = if (own != null) {
            val ext = own.extension.filter { it.isLetterOrDigit() }.take(5).ifEmpty { "jpg" }
            own.copyTo(File(folder, "$base.$ext"))
        } else {
            File(folder, "$base.jpg").also { out ->
                out.outputStream().use { bitmap!!.compress(android.graphics.Bitmap.CompressFormat.JPEG, 92, it) }
            }
        }
        check(file.canonicalPath.startsWith(folder.canonicalPath + File.separator))
        file
    }
}

/// A file to another app, by the system's share sheet: the one `make` leaves
/// in the folder it is given, called an `otherwise` where its name does not
/// say what it is. Each share is a file of its own (an app given one reads
/// that one only); those over an hour old go. Made off the main thread.
internal fun share(context: android.content.Context, otherwise: String = "*/*", make: (File) -> File) {
    val main = androidx.core.content.ContextCompat.getMainExecutor(context)
    kotlin.concurrent.thread(name = "share-file") {
        runCatching {
            val folder = File(context.cacheDir, "shared/" + java.util.UUID.randomUUID()).apply { mkdirs() }
            val file = make(folder)
            // Files may reuse a copy from an earlier share. Renew its lifetime
            // before expiring the other copies, without invalidating its URI.
            if (file.parentFile != folder) folder.delete()
            clearShared(context.cacheDir, file.parentFile)
            val uri = androidx.core.content.FileProvider.getUriForFile(context, context.packageName + ".files", file)
            val send = android.content.Intent(android.content.Intent.ACTION_SEND).apply {
                type = context.contentResolver.getType(uri) ?: otherwise
                putExtra(android.content.Intent.EXTRA_STREAM, uri)
                addFlags(android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            main.execute {
                runCatching {
                    context.startActivity(android.content.Intent.createChooser(send, null).addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK))
                }
            }
        }
    }
}

/// What was shared over an hour ago goes.
internal fun clearShared(cache: File, keep: File? = null) {
    val now = System.currentTimeMillis()
    File(cache, "shared").listFiles()?.forEach { folder ->
        if (folder == keep) folder.setLastModified(now)
        else if (now - folder.lastModified() > SHARED_KEPT_MS) folder.deleteRecursively()
    }
}

/// How long a shared file is kept for the app it went to.
private const val SHARED_KEPT_MS = 60 * 60 * 1000L

/// A picture to show: the phone's own file when there is one (`side` its
/// longest side at most), else the host's small one.
@Composable
private fun rememberPicture(thumb: ImageBitmap?, local: File?, side: Int): ImageBitmap? {
    val own = remember(local, side) { local?.let { runCatching { pictureOf(it, side) }.getOrNull() } }
    return own ?: thumb
}

/// The picture in `file`, its longest side at most about `side` pixels.
internal fun pictureOf(file: File, side: Int): ImageBitmap? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(file.path, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    var sample = 1
    while (maxOf(bounds.outWidth, bounds.outHeight) / (sample * 2) >= side) sample *= 2
    val options = BitmapFactory.Options().apply { inSampleSize = sample }
    return BitmapFactory.decodeFile(file.path, options)?.asImageBitmap()
}

/// The model in use, in the field beside send: a tap raises the models
/// (`ModelSheet`).
@Composable
private fun ModelChip(menu: ChatModelMenu, model: TerminalModel, dark: Boolean, modifier: Modifier = Modifier) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    var open by remember { mutableStateOf(false) }
    val label = tr("chat.model")
    Box(modifier) {
        Row(
            Modifier
                .minimumInteractiveComponentSize()
                .height(34.dp)
                .widthIn(max = 220.dp)
                .clip(CircleShape)
                .clickable(role = Role.Button) { open = true }
                .semantics { contentDescription = "$label: ${menu.label}" }
                .padding(horizontal = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Text(menu.label, fontSize = 13.5.sp, color = ink.copy(alpha = 0.8f), maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
            DesktopIcon("chevron-down", size = 13.dp, tint = secondary)
        }
    }
    if (open) ModelSheet(menu, model, dark) { open = false }
}

/// The pages of the model sheet: its first, with a row for each setting,
/// and one for each setting's choices.
private enum class ModelPage { ROOT, MODELS, EFFORTS }

/// The model and how hard it thinks, risen from the bottom as glass over
/// the chat (`GlassSheet`): two rows, the model in use and how hard it
/// thinks, each a tap away from its own page -- the models with what each
/// is for, the efforts one under another -- whose pick comes back here.
/// What the model chip and `/model` raise.
@Composable
private fun ModelSheet(
    menu: ChatModelMenu, model: TerminalModel, dark: Boolean, onPicked: () -> Unit = {}, onDismiss: () -> Unit,
) = key(model.chat?.binding) {
    val binding = model.chat?.binding
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val view = LocalView.current
    val sheet = rememberGlassSheetState()
    val card = sheetCard(dark)
    val foot = sheetFoot()
    val using = menu.models.firstOrNull { it.current }
    // What was picked here, before the host says it is in use.
    var picked by remember { mutableStateOf(using?.id) }
    var pickedEffort by remember { mutableStateOf<String?>(null) }
    val chosen = menu.models.firstOrNull { it.id == picked } ?: using
    val efforts = chosen?.efforts.orEmpty()
    val effort = efforts.firstOrNull { it.id == pickedEffort } ?: efforts.firstOrNull { it.current }
    var page by remember { mutableStateOf(ModelPage.ROOT) }
    // Something was picked: told as the sheet goes (`/model`'s field is
    // cleared then; cleared at the pick, the sheet would go with it).
    var pickedAny by remember { mutableStateOf(false) }
    val done = {
        if (pickedAny) onPicked()
        onDismiss()
    }
    val tick = { view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK) }
    GlassSheet(sheet, dark, onGone = done, scrolls = false) {
        // Back from a page of choices is the first page, not away.
        BackHandler(enabled = page != ModelPage.ROOT) { page = ModelPage.ROOT }
        SheetBar(
            when (page) {
                ModelPage.ROOT -> tr("chat.model.pick")
                ModelPage.MODELS -> menu.modelsHeading
                ModelPage.EFFORTS -> menu.effortsHeading
            },
            dark,
            onBack = if (page == ModelPage.ROOT) null else ({ page = ModelPage.ROOT }),
        )
        AnimatedContent(
            targetState = page,
            modifier = Modifier.fillMaxWidth().weight(1f),
            transitionSpec = { sheetTurn(into = targetState != ModelPage.ROOT) },
            label = "model page",
        ) { shown ->
            // A long list of models scrolls under the bar.
            Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(bottom = foot)) {
                Column(Modifier.padding(horizontal = 16.dp).fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(card)) {
                    when (shown) {
                        ModelPage.ROOT -> {
                            SheetRow(menu.modelsHeading, chosen?.label.orEmpty(), ink, secondary) { page = ModelPage.MODELS }
                            if (chosen != null && efforts.isNotEmpty()) {
                                HorizontalDivider(Modifier.padding(start = 16.dp), color = secondary.copy(alpha = 0.14f))
                                SheetRow(menu.effortsHeading, effort?.label.orEmpty(), ink, secondary) { page = ModelPage.EFFORTS }
                            }
                        }
                        ModelPage.MODELS -> for ((n, choice) in menu.models.withIndex()) {
                            if (n > 0) HorizontalDivider(Modifier.padding(start = 16.dp), color = secondary.copy(alpha = 0.14f))
                            ChoiceRow(choice.label, choice.description, choice.id == chosen?.id, ink, secondary) {
                                tick()
                                pickedAny = true
                                // Another than the one picked last (the one in
                                // use, or one picked here not yet confirmed):
                                // how hard it thinks stays as it was, where it
                                // can.
                                if (choice.id != chosen?.id) {
                                    val kept = effort?.id?.takeIf { e -> choice.efforts.any { it.id == e } }
                                    picked = choice.id
                                    pickedEffort = kept
                                    model.chatSetModel(choice.id, kept, binding)
                                }
                                page = ModelPage.ROOT
                            }
                        }
                        ModelPage.EFFORTS -> for ((n, option) in efforts.withIndex()) {
                            if (n > 0) HorizontalDivider(Modifier.padding(start = 16.dp), color = secondary.copy(alpha = 0.14f))
                            ChoiceRow(option.label, "", option.id == effort?.id, ink, secondary) {
                                tick()
                                if (chosen != null && option.id != effort?.id) {
                                    pickedEffort = option.id
                                    model.chatSetModel(chosen.id, option.id, binding)
                                }
                                pickedAny = true
                                page = ModelPage.ROOT
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A row of the model sheet's first page: what it sets, what it is set to,
/// and that a tap opens its choices.
@Composable
private fun SheetRow(title: String, value: String, ink: Color, secondary: Color, onClick: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .clickable(role = Role.Button, onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(title, fontSize = 16.sp, color = ink, maxLines = 1, modifier = Modifier.weight(1f))
        Text(value, fontSize = 15.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.widthIn(max = 200.dp))
        DesktopIcon("chevron-right", size = 15.dp, tint = secondary)
    }
}

/// A choice on one of the model sheet's pages: its name, what it is for,
/// and a tick on the one picked.
@Composable
private fun ChoiceRow(label: String, description: String, on: Boolean, ink: Color, secondary: Color, onClick: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .clickable(role = Role.RadioButton, onClick = onClick)
            .semantics { selected = on }
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(label, fontSize = 16.sp, color = ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (description.isNotEmpty()) {
                Text(description, fontSize = 13.sp, lineHeight = 17.sp, color = secondary, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
        }
        Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) {
            if (on) DesktopIcon("check", size = 18.dp, tint = LeadBlue)
        }
    }
}

