package com.roversx.thinkterm

import android.util.Log
import org.json.JSONArray
import org.json.JSONObject

// The App's views, as its JSON names them (thinkterm-web/src/views.rs,
// chrome.rs, navbar.rs and app.rs are the reference; ios/Sources/Views.swift
// is the same set in Swift). org.json is in the platform, so no codegen.

data class PaneView(val pane: Int, val title: String, val current: Boolean)

data class TabEntry(
    val tab: Int,
    val window: Int,
    val title: String,
    val label: String,
    val target: Int,
    val current: Boolean,
    val panes: List<PaneView>,
)

data class Controls(val following: Boolean, val fit: Boolean, val closing: Int?)

/// `icon`: the terminal's card, which every window tab wears, as on the desktop.
data class TabsView(val tabs: List<TabEntry>, val controls: Controls, val icon: String? = null) {
    val current: TabEntry? get() = tabs.firstOrNull { it.current }
}

data class NavRect(val pane: Int, val left: Double, val top: Double, val width: Double, val height: Double)

data class CapsuleView(val pane: Int, val title: String, val busy: Boolean, val current: Boolean, val icon: String? = null)

/// The panes of the tab on show, each where the split puts it, in cells of
/// a grid `cols` by `rows`: `App::panes_view`.
data class PanesView(val cols: Int, val rows: Int, val zoomed: Int?, val panes: List<PaneBox>)

/// One frame of the split: the pane in front of it, and every pane that
/// shares it.
data class PaneBox(
    val pane: Int,
    val left: Int,
    val top: Int,
    val cols: Int,
    val rows: Int,
    val focused: Boolean,
    val members: List<CapsuleView>,
)

/// The Agents panel: `App::agents_view`.
data class AgentsView(val rows: List<AgentRow>, val summary: String, val known: Boolean = true, val connection: ULong = 0uL)

/// One pane an agent runs in. `state` is "working", "blocked", "error",
/// "done", "idle" or "unknown"; `place` is "Project · Thread", or the
/// workspace when no thread claims it.
data class AgentRow(
    val pane: Int,
    /// The agent as its detection names it: "codex", "pi".
    val agentId: String,
    /// Its conversation can be shown as a chat.
    val chat: Boolean,
    val name: String,
    val title: String,
    val state: String,
    val stateLabel: String,
    val place: String,
    /// The id of the thread whose tabs hold it: a chat switches between
    /// its thread's agents.
    val thread: String?,
    val paneCard: String?,
    val kind: String?,
    val said: String?,
    /// How far it got, 0 to 100, when it says.
    val progress: Int?,
    /// "7 sub-tasks · 5 working": the one line its sub-tasks fold into;
    /// empty when it has none.
    val subtasksSummary: String,
    /// Changes with any of its sub-tasks, where the line above may read the
    /// same: what tells a sheet listing them all to read them again.
    val subtasksRevision: Long,
    val subtasksOpen: Boolean,
    /// While that line is open: the sub-tasks listed, and how many more.
    val subtasks: List<AgentSubtask>,
    val moreSubtasks: Int,
)

/// One of an agent's sub-tasks: `state` is "working", "blocked", "error",
/// "done" or "idle".
data class AgentSubtask(val state: String, val label: String)

data class NavView(
    val rect: NavRect,
    val members: List<CapsuleView>,
    val focused: Boolean,
    val zoomed: Boolean,
    val closing: Boolean,
)

/// The desktop's sidebar layer with its tabs: `App::threads_view`.
data class ThreadsView(val space: String, val threads: List<ThreadView>) {
    val current: ThreadView? get() = threads.firstOrNull { it.current }
}

data class ThreadView(
    val id: String,
    val name: String,
    val project: String,
    val projectId: String,
    val status: String,
    val dot: String,
    val live: Boolean,
    val pinned: Boolean,
    val unread: Boolean,
    val current: Boolean,
    val window: Int?,
    val tabs: List<ThreadTab>,
    /// A program in it stopped on an error: it has a mark of its own.
    val failed: Boolean = false,
) {
    /// The status word its mark is drawn for (`threadMark`).
    val markStatus: String get() = if (failed) "Failed" else status

    /// The tab its card in the overview shows.
    val shownTab: ThreadTab? get() = tabs.firstOrNull { it.current } ?: tabs.firstOrNull()
}

data class ThreadTab(
    val tab: Int,
    val title: String,
    val target: Int,
    val current: Boolean,
    val panes: List<PaneRef>,
)

data class PaneRef(val pane: Int, val title: String)

/// The tree whole, every Space with its projects and threads: `App::tree_view`.
data class TreeView(val spaces: List<TreeSpace>, val chatPane: Int? = null) {
    fun thread(matches: (ThreadRow) -> Boolean): Pair<TreeSpace, ThreadRow>? {
        for (space in spaces) {
            for (project in space.projects) {
                val row = project.threads.firstOrNull(matches) ?: continue
                return space to row
            }
        }
        return null
    }
}

data class TreeSpace(val id: String, val name: String, val current: Boolean, val projects: List<TreeProject>)

data class TreeProject(val id: String, val name: String, val path: String, val threads: List<ThreadRow>, val repo: ProjectRepo? = null)

/// The git repository a project's folder is in, as its server read it:
/// `codec::ThinkTermProjectRepo`. `remote` is `github.com/owner/repo`.
data class ProjectRepo(val remote: String?, val branch: String?, val worktree: String?)

/// A tab as it is split, for a picture of the whole of it, in the tab's
/// cells: `App::TabPreview`. Colours are ARGB.
class TabPreview(
    val cols: Int,
    val rows: Int,
    val foreground: Int,
    val background: Int,
    val panes: List<PanePreview>,
)

/// A pane of it where it lies, with its whole screen, row by row.
class PanePreview(
    val left: Int,
    val top: Int,
    val cols: Int,
    val rows: Int,
    val background: Int,
    val lines: List<List<ScreenRun>>,
)

/// Text from column `col` across `width` columns: one wide character, or
/// narrow ones a cell each. `ground` 0: the screen's own shows.
class ScreenRun(val text: String, val ink: Int, val ground: Int, val col: Int, val width: Int)

data class Toast(val text: String, val sticky: Boolean, val at: Double)

data class Card(val title: String, val hint: String, val state: String, val action: String)

data class StatusView(val toast: Toast?, val card: Card?, val summary: String)

/// One row of the sidebar, tagged by `kind` in the JSON.
sealed class SideRow {
    abstract val key: String

    data class Space(val id: String, val name: String) : SideRow() {
        override val key get() = "space:$id"
    }

    object NewThread : SideRow() {
        override val key get() = "new-thread"
    }

    object Pinned : SideRow() {
        override val key get() = "pinned"
    }

    object Workspaces : SideRow() {
        override val key get() = "workspaces"
    }

    data class Project(val id: String, val name: String, val path: String, val collapsed: Boolean, val archived: Boolean) : SideRow() {
        override val key get() = "project:$id"
    }

    data class Thread(val row: ThreadRow) : SideRow() {
        override val key get() = "thread:${row.id}"
    }

    data class Archived(val count: Int, val open: Boolean, val label: String) : SideRow() {
        override val key get() = "archived"
    }

    object Others : SideRow() {
        override val key get() = "others"
    }

    /// `agent`: the Status panel lists something in it (`ThreadRow.agent`).
    data class Window(val id: Int, val title: String, val selected: Boolean, val agent: Boolean = false) : SideRow() {
        override val key get() = "window:$id"
    }
}

data class ThreadRow(
    val id: String,
    val project: String,
    val name: String,
    val status: String,
    val dot: String,
    val pinned: Boolean,
    val unread: Boolean,
    val live: Boolean,
    val selected: Boolean,
    val deleting: Boolean,
    /// The cards of what it runs (`ThreadCards`); none from a core before them.
    val icons: List<String> = emptyList(),
    /// A program in it stopped on an error: it has a mark of its own.
    val failed: Boolean = false,
    /// The Status panel lists something in it: an agents-only list keeps it.
    val agent: Boolean = false,
    /// The agent in it a chat can be had with, for a tap to open.
    val chat: ThreadChat? = null,
) {
    /// The status word its mark is drawn for (`threadMark`).
    val markStatus: String get() = if (failed) "Failed" else status

    fun markDot(selected: Boolean): String = when {
        selected -> "Active"
        unread -> "Unread"
        pinned -> "Pinned"
        live -> "Open"
        else -> "Quiet"
    }
}

/// An agent a thread's row opens the chat of: its pane, and the agent as
/// its detection names it ("codex", "pi").
data class ThreadChat(val pane: Int, val agent: String)

/// What the sidebar's field is open for, and `name`, the current name a
/// rename starts from (none for a new project).
data class Editing(val kind: String, val id: String?, val name: String? = null)

data class SidebarView(
    val rows: List<SideRow>,
    val editing: Editing,
    val space: String?,
    val newProjectError: String?,
)

data class MenuItem(
    val id: String,
    val label: String,
    val icon: String?,
    val kind: String,
    val enabled: Boolean,
    val checked: Boolean,
    val submenu: List<MenuItem>,
    /// What the row's action ends, when that is a program still at work (a
    /// thread with one, deleted): it is asked first. Null otherwise.
    val asks: String? = null,
) {
    /// Separators and headers share an empty id; rows need a stable one.
    val rowId: String get() = if (id.isEmpty()) "$kind:$label" else id
}

data class MenuOutcome(val handled: Boolean, val copy: String?, val paste: Boolean)

/// The focused pane's text, for a selection: `App::screen_text`.
data class ScreenText(
    val cols: Int,
    val rows: Int,
    val text: String,
    val originX: Double,
    val originY: Double,
    val cellW: Double,
    val cellH: Double,
    /// (row, col) of both ends, ordered, inclusive; null for none.
    val selection: Pair<Pair<Int, Int>, Pair<Int, Int>>?,
)

/// A split's gap cell in terminal coordinates, independent of the pane bars.
data class PaneDivider(val tab: Int, val vertical: Boolean, val x: Double, val y: Double, val length: Double)

/// What the layout view carries that the shell reads.
data class LayoutView(
    val cellW: Double,
    val cellH: Double,
    val fontPt: Double,
    /// Rows above the bottom (with the fraction a smooth scroll is part
    /// way through), and rows there are to scroll through.
    val scrollAbove: Double,
    val scrollMax: Int,
    val focused: Int,
    val dividers: List<PaneDivider>,
)

object Views {
    fun tabs(json: String): TabsView? {
        val root = obj(json) ?: return null
        val tabs = root.optJSONArray("tabs").map { t ->
            TabEntry(
                tab = t.optInt("tab"),
                window = t.optInt("window"),
                title = t.optString("title"),
                label = t.optString("label"),
                target = t.optInt("target"),
                current = t.optBoolean("current"),
                panes = t.optJSONArray("panes").map { p ->
                    PaneView(p.optInt("pane"), p.optString("title"), p.optBoolean("current"))
                },
            )
        }
        val c = root.optJSONObject("controls")
        val controls = Controls(
            following = c?.optBoolean("following") ?: false,
            fit = c?.optBoolean("fit") ?: false,
            closing = c?.takeIf { it.has("closing") && !it.isNull("closing") }?.optInt("closing"),
        )
        return TabsView(tabs, controls, optString(root, "icon"))
    }

    fun navs(json: String): List<NavView> {
        val arr = array(json) ?: return emptyList()
        return arr.map { n ->
            val r = n.optJSONObject("rect") ?: JSONObject()
            NavView(
                rect = NavRect(r.optInt("pane"), r.optDouble("left"), r.optDouble("top"), r.optDouble("width"), r.optDouble("height")),
                members = n.optJSONArray("members").map { capsule(it) },
                focused = n.optBoolean("focused"),
                zoomed = n.optBoolean("zoomed"),
                closing = n.optBoolean("closing"),
            )
        }
    }

    fun threads(json: String): ThreadsView? {
        val root = obj(json) ?: return null
        return ThreadsView(
            space = root.optString("space"),
            threads = root.optJSONArray("threads").map { t ->
                ThreadView(
                    id = t.optString("id"),
                    name = t.optString("name"),
                    project = t.optString("project"),
                    projectId = t.optString("project_id"),
                    status = t.optString("status"),
                    dot = t.optString("dot"),
                    live = t.optBoolean("live"),
                    pinned = t.optBoolean("pinned"),
                    unread = t.optBoolean("unread"),
                    current = t.optBoolean("current"),
                    window = t.takeIf { it.has("window") && !it.isNull("window") }?.optInt("window"),
                    tabs = t.optJSONArray("tabs").map { tab ->
                        ThreadTab(
                            tab = tab.optInt("tab"),
                            title = tab.optString("title"),
                            target = tab.optInt("target"),
                            current = tab.optBoolean("current"),
                            panes = tab.optJSONArray("panes").map { p -> PaneRef(p.optInt("pane"), p.optString("title")) },
                        )
                    },
                    failed = t.optBoolean("failed"),
                )
            },
        )
    }

    fun tree(json: String): TreeView? {
        val root = obj(json) ?: return null
        return TreeView(
            root.optJSONArray("spaces").map { sp ->
                TreeSpace(
                    id = sp.optString("id"),
                    name = sp.optString("name"),
                    current = sp.optBoolean("current"),
                    projects = sp.optJSONArray("projects").map { pr ->
                        TreeProject(
                            id = pr.optString("id"),
                            name = pr.optString("name"),
                            path = pr.optString("path"),
                            threads = pr.optJSONArray("threads").map { threadRow(it) },
                            repo = pr.optJSONObject("repo")?.let { r ->
                                fun text(key: String) = if (r.isNull(key)) null else r.optString(key).ifEmpty { null }
                                ProjectRepo(text("remote"), text("branch"), text("worktree"))
                            },
                        )
                    },
                )
            },
            chatPane = if (root.isNull("chat_pane")) null else root.getInt("chat_pane"),
        )
    }

    private fun threadRow(r: JSONObject) = ThreadRow(
        id = r.optString("id"),
        project = r.optString("project"),
        name = r.optString("name"),
        status = r.optString("status"),
        dot = r.optString("dot"),
        pinned = r.optBoolean("pinned"),
        unread = r.optBoolean("unread"),
        live = r.optBoolean("live"),
        selected = r.optBoolean("selected"),
        deleting = r.optBoolean("deleting"),
        icons = strings(r.optJSONArray("icons")),
        failed = r.optBoolean("failed"),
        agent = r.optBoolean("agent"),
        chat = r.optJSONObject("chat")?.let { ThreadChat(it.optInt("pane"), it.optString("agent")) },
    )

    fun panes(json: String): PanesView? {
        val root = obj(json) ?: return null
        return PanesView(
            cols = root.optInt("cols"),
            rows = root.optInt("rows"),
            zoomed = root.takeIf { it.has("zoomed") && !it.isNull("zoomed") }?.optInt("zoomed"),
            panes = root.optJSONArray("panes").map { b ->
                PaneBox(
                    pane = b.optInt("pane"),
                    left = b.optInt("left"),
                    top = b.optInt("top"),
                    cols = b.optInt("cols"),
                    rows = b.optInt("rows"),
                    focused = b.optBoolean("focused"),
                    members = b.optJSONArray("members").map { capsule(it) },
                )
            },
        )
    }

    fun agents(json: String): AgentsView? {
        val root = obj(json) ?: return null
        return AgentsView(
            rows = root.optJSONArray("rows").map { r ->
                AgentRow(
                    pane = r.optInt("pane"),
                    agentId = r.optString("agent_id"),
                    chat = r.optBoolean("chat"),
                    name = r.optString("name"),
                    title = r.optString("title"),
                    state = r.optString("state"),
                    stateLabel = r.optString("state_label"),
                    place = r.optString("place"),
                    thread = optString(r, "thread"),
                    paneCard = optString(r, "pane_card"),
                    kind = optString(r, "kind"),
                    said = optString(r, "said"),
                    progress = r.takeIf { it.has("progress") && !it.isNull("progress") }?.optInt("progress"),
                    subtasksSummary = r.optString("subtasks_summary"),
                    subtasksRevision = r.optLong("subtasks_revision"),
                    subtasksOpen = r.optBoolean("subtasks_open"),
                    subtasks = r.optJSONArray("subtasks").map { AgentSubtask(it.optString("state"), it.optString("label")) },
                    moreSubtasks = r.optInt("more_subtasks"),
                )
            },
            summary = root.optString("summary"),
            known = root.optBoolean("known", true),
        )
    }

    private fun capsule(m: JSONObject) = CapsuleView(
        m.optInt("pane"), m.optString("title"), m.optBoolean("busy"), m.optBoolean("current"), optString(m, "icon"),
    )

    private fun optString(o: JSONObject, key: String): String? =
        if (o.has(key) && !o.isNull(key)) o.optString(key) else null

    private fun strings(a: JSONArray?): List<String> {
        if (a == null) return emptyList()
        return (0 until a.length()).mapNotNull { a.optString(it).takeIf { s -> s.isNotEmpty() } }
    }

    fun tabPreview(json: String): TabPreview? {
        val root = obj(json) ?: return null
        val white = 0xFFFFFFFF.toInt()
        val black = 0xFF000000.toInt()
        return TabPreview(
            cols = root.optInt("cols"),
            rows = root.optInt("rows"),
            foreground = argb(root.optString("foreground"), white),
            background = argb(root.optString("background"), black),
            panes = root.optJSONArray("panes").mapNotNull { pane ->
                val screen = pane.optJSONObject("screen") ?: return@mapNotNull null
                val ink = argb(screen.optString("foreground"), white)
                val lines = screen.optJSONArray("lines")
                PanePreview(
                    left = pane.optInt("left"),
                    top = pane.optInt("top"),
                    cols = screen.optInt("cols"),
                    rows = screen.optInt("rows"),
                    background = argb(screen.optString("background"), black),
                    lines = (0 until (lines?.length() ?: 0)).map { row ->
                        lines?.optJSONArray(row).map { run ->
                            ScreenRun(
                                text = run.optString("text"),
                                ink = argb(run.optString("fg"), ink),
                                ground = argb(run.optString("bg"), 0),
                                col = run.optInt("col"),
                                width = run.optInt("width"),
                            )
                        }
                    },
                )
            },
        )
    }

    /// "#rrggbb" as an ARGB colour, whole; `none` for anything else.
    private fun argb(hex: String, none: Int): Int =
        if (hex.length != 7 || hex[0] != '#') none else hex.substring(1).toIntOrNull(16)?.or(0xFF000000.toInt()) ?: none

    fun status(json: String): StatusView? {
        val root = obj(json) ?: return null
        val toast = root.optJSONObject("toast")?.let {
            Toast(it.optString("text"), it.optBoolean("sticky"), it.optDouble("at"))
        }
        val card = root.optJSONObject("card")?.let {
            Card(it.optString("title"), it.optString("hint"), it.optString("state"), it.optString("action"))
        }
        return StatusView(toast, card, root.optString("summary"))
    }

    fun sidebar(json: String): SidebarView? {
        val root = obj(json) ?: return null
        val rows = root.optJSONArray("rows").mapNotNull { r ->
            when (r.optString("kind")) {
                "space" -> SideRow.Space(r.optString("id"), r.optString("name"))
                "new-thread" -> SideRow.NewThread
                "pinned" -> SideRow.Pinned
                "workspaces" -> SideRow.Workspaces
                "project" -> SideRow.Project(
                    r.optString("id"), r.optString("name"), r.optString("path"),
                    r.optBoolean("collapsed"), r.optBoolean("archived"),
                )
                "thread" -> SideRow.Thread(
                    ThreadRow(
                        id = r.optString("id"),
                        project = r.optString("project"),
                        name = r.optString("name"),
                        status = r.optString("status"),
                        dot = r.optString("dot"),
                        pinned = r.optBoolean("pinned"),
                        unread = r.optBoolean("unread"),
                        live = r.optBoolean("live"),
                        selected = r.optBoolean("selected"),
                        deleting = r.optBoolean("deleting"),
                        failed = r.optBoolean("failed"),
                    )
                )
                "archived" -> SideRow.Archived(r.optInt("count"), r.optBoolean("open"), r.optString("label"))
                "others" -> SideRow.Others
                "window" -> SideRow.Window(r.optInt("id"), r.optString("title"), r.optBoolean("selected"), r.optBoolean("agent"))
                else -> null
            }
        }
        val e = root.optJSONObject("editing")
        return SidebarView(
            rows = rows,
            editing = Editing(
                e?.optString("kind") ?: "none",
                e?.takeIf { it.has("id") && !it.isNull("id") }?.optString("id"),
                e?.takeIf { it.has("name") && !it.isNull("name") }?.optString("name"),
            ),
            space = root.takeIf { it.has("space") && !it.isNull("space") }?.optString("space"),
            newProjectError = root.takeIf { it.has("new_project_error") && !it.isNull("new_project_error") }?.optString("new_project_error"),
        )
    }

    fun menu(json: String): List<MenuItem> = array(json)?.map { menuItem(it) } ?: emptyList()

    private fun menuItem(o: JSONObject): MenuItem = MenuItem(
        id = o.optString("id"),
        label = o.optString("label"),
        icon = o.takeIf { it.has("icon") && !it.isNull("icon") }?.optString("icon"),
        kind = o.optString("kind", "item"),
        enabled = o.optBoolean("enabled", true),
        checked = o.optBoolean("checked"),
        submenu = o.optJSONArray("submenu").map { menuItem(it) },
        asks = o.takeIf { it.has("asks") && !it.isNull("asks") }?.optString("asks"),
    )

    fun menuOutcome(json: String): MenuOutcome? {
        val root = obj(json) ?: return null
        return MenuOutcome(
            handled = root.optBoolean("handled"),
            copy = root.takeIf { it.has("copy") && !it.isNull("copy") }?.optString("copy"),
            paste = root.optBoolean("paste"),
        )
    }

    fun screenText(json: String): ScreenText? {
        val root = obj(json) ?: return null
        val origin = root.optJSONArray("origin")
        val cell = root.optJSONArray("cell")
        val sel = root.optJSONArray("selection")?.let { s ->
            val a = s.optJSONArray(0) ?: return@let null
            val b = s.optJSONArray(1) ?: return@let null
            Pair(Pair(a.optInt(0), a.optInt(1)), Pair(b.optInt(0), b.optInt(1)))
        }
        return ScreenText(
            cols = root.optInt("cols"),
            rows = root.optInt("rows"),
            text = root.optString("text"),
            originX = origin?.optDouble(0) ?: 0.0,
            originY = origin?.optDouble(1) ?: 0.0,
            cellW = cell?.optDouble(0) ?: 1.0,
            cellH = cell?.optDouble(1) ?: 1.0,
            selection = sel,
        )
    }

    fun layout(json: String): LayoutView? {
        val root = obj(json) ?: return null
        val cell = root.optJSONArray("cell")
        val scroll = root.optJSONArray("scroll")
        val w = cell?.optDouble(0) ?: 0.0
        val h = cell?.optDouble(1) ?: 0.0
        val pad = root.optJSONArray("pad")
        val tab = root.optInt("tab")
        val dividers = if (pad == null || !root.isNull("zoomed") || !(w > 0 && h > 0)) emptyList()
        else root.optJSONArray("dividers").mapNotNull { gap ->
            val vertical = gap.has("col")
            val length = if (vertical) gap.optInt("rows") * h else gap.optInt("cols") * w
            val x = pad.optDouble(0) + if (vertical) (gap.optDouble("col") + 0.5) * w else gap.optDouble("left") * w + length / 2
            val y = pad.optDouble(1) + if (vertical) gap.optDouble("top") * h + length / 2 else (gap.optDouble("row") + 0.5) * h
            if (length > 0 && x.isFinite() && y.isFinite()) PaneDivider(tab, vertical, x, y, length) else null
        }
        return LayoutView(
            cellW = w,
            cellH = h,
            dividers = dividers,
            fontPt = root.optDouble("font_pt"),
            scrollAbove = scroll?.optDouble(0) ?: 0.0,
            scrollMax = scroll?.optInt(1) ?: 0,
            focused = root.optInt("focused"),
        )
    }

    private fun obj(json: String): JSONObject? {
        if (json.isEmpty() || json == "null") return null
        return try {
            JSONObject(json)
        } catch (e: Throwable) {
            Log.w("thinkterm", "view decode failed: ${json.take(200)}")
            null
        }
    }

    private fun array(json: String): JSONArray? {
        if (json.isEmpty() || json == "null") return null
        return try {
            JSONArray(json)
        } catch (e: Throwable) {
            Log.w("thinkterm", "view decode failed: ${json.take(200)}")
            null
        }
    }

    private inline fun <T> JSONArray?.map(f: (JSONObject) -> T): List<T> {
        if (this == null) return emptyList()
        val out = ArrayList<T>(length())
        for (i in 0 until length()) {
            val o = optJSONObject(i) ?: continue
            out.add(f(o))
        }
        return out
    }

    private inline fun <T> JSONArray?.mapNotNull(f: (JSONObject) -> T?): List<T> {
        if (this == null) return emptyList()
        val out = ArrayList<T>(length())
        for (i in 0 until length()) {
            val o = optJSONObject(i) ?: continue
            f(o)?.let { out.add(it) }
        }
        return out
    }
}
