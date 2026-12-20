package com.roversx.thinkterm

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import org.json.JSONArray
import org.json.JSONObject

// MARK: the background tasks as the core makes them (thinkterm_agent_chat::view::TasksView)

/// The line at the chat's end that opens the background tasks: `running`
/// of them have not ended; `revision` changes with any of them.
data class ChatTasksLine(val label: String, val running: Int, val revision: Long)

/// "chat_tasks": the line alone, when only the background tasks changed.
data class ChatTasksPublished(val subscription: Long?, val pane: Int, val binding: String?, val revision: Long, val tasks: ChatTasksLine?)

data class TasksPage(
    val title: String,
    /// Something goes on: its times change by the second.
    val live: Boolean,
    val groups: List<TaskGroup>,
    val empty: String,
    val phasesHeading: String,
    val agentHeading: String,
    val tokensHeading: String,
    val timeHeading: String,
    val resultHeading: String,
    val errorHeading: String,
)

/// `id` "dreamer" (the Live Agent's Dreamer), "running" or "finished".
data class TaskGroup(val id: String, val label: String, val open: Boolean, val runs: List<TaskRunCard>)

data class TaskRunCard(
    val id: String,
    val name: String,
    val state: String,
    val stateLabel: String,
    val kind: String,
    val elapsed: String,
    val agents: String,
    val tokens: String?,
    val description: String,
    val result: String?,
    val error: String?,
    val phases: List<TaskPhase>,
)

/// `count` "7/21"; `cells` each agent's status, in order: the row of squares.
data class TaskPhase(
    val id: String,
    val title: String,
    val detail: String?,
    val count: String,
    val open: Boolean,
    val cells: List<String>,
    val agents: List<TaskAgentRow>,
)

data class TaskAgentRow(
    val index: Int,
    val label: String,
    val state: String,
    val stateLabel: String,
    val tokens: String,
    val time: String,
    val facts: List<Pair<String, String>>,
    val result: String?,
    val error: String?,
)

/// One agent on its own page (`view("task_agent:…")`): its row with all of
/// what the list leaves out; `live` while its time goes on.
data class TaskAgentDetail(val agent: TaskAgentRow, val live: Boolean)

object ChatTasks {
    fun line(o: JSONObject?): ChatTasksLine? =
        o?.let { ChatTasksLine(it.optString("label"), it.optInt("running"), it.optLong("revision")) }

    fun published(json: String): ChatTasksPublished? = runCatching {
        val o = JSONObject(json)
        ChatTasksPublished(
            subscription = if (o.isNull("subscription")) null else o.optLong("subscription"),
            pane = o.optInt("pane", -1),
            binding = o.text("binding"),
            revision = o.optLong("revision"),
            tasks = line(o.optJSONObject("tasks")),
        )
    }.getOrNull()

    fun page(json: String): TasksPage? = runCatching {
        if (json == "null") return null
        val o = JSONObject(json)
        TasksPage(
            title = o.optString("title"),
            live = o.optBoolean("live"),
            groups = o.optJSONArray("groups").objects().map { g ->
                TaskGroup(g.optString("id"), g.optString("label"), g.optBoolean("open"), g.optJSONArray("runs").objects().map(::run))
            },
            empty = o.optString("empty"),
            phasesHeading = o.optString("phases_heading"),
            agentHeading = o.optString("agent_heading"),
            tokensHeading = o.optString("tokens_heading"),
            timeHeading = o.optString("time_heading"),
            resultHeading = o.optString("result_heading"),
            errorHeading = o.optString("error_heading"),
        )
    }.getOrNull()

    fun agentPage(json: String): TaskAgentDetail? = runCatching {
        if (json == "null") return null
        val o = JSONObject(json)
        TaskAgentDetail(agent(o.getJSONObject("agent")), o.optBoolean("live"))
    }.getOrNull()

    private fun run(r: JSONObject) = TaskRunCard(
        id = r.optString("id"),
        name = r.optString("name"),
        state = r.optString("state"),
        stateLabel = r.optString("state_label"),
        kind = r.optString("kind"),
        elapsed = r.optString("elapsed"),
        agents = r.optString("agents"),
        tokens = r.text("tokens"),
        description = r.optString("description"),
        result = r.text("result"),
        error = r.text("error"),
        phases = r.optJSONArray("phases").objects().map { p ->
            TaskPhase(
                id = p.optString("id"),
                title = p.optString("title"),
                detail = p.text("detail"),
                count = p.optString("count"),
                open = p.optBoolean("open"),
                cells = p.optJSONArray("cells").let { a -> (0 until (a?.length() ?: 0)).map { a!!.optString(it) } },
                agents = p.optJSONArray("agents").objects().map(::agent),
            )
        },
    )

    private fun agent(a: JSONObject) = TaskAgentRow(
        index = a.optInt("index"),
        label = a.optString("label"),
        state = a.optString("state"),
        stateLabel = a.optString("state_label"),
        tokens = a.optString("tokens"),
        time = a.optString("time"),
        facts = a.optJSONArray("facts").objects().map { it.optString("label") to it.optString("value") },
        result = a.text("result"),
        error = a.text("error"),
    )

    private fun JSONArray?.objects(): List<JSONObject> =
        if (this == null) emptyList() else (0 until length()).mapNotNull { optJSONObject(it) }

    private fun JSONObject.text(key: String): String? =
        if (isNull(key)) null else optString(key).takeIf { has(key) }
}

/// The colours a status is shown in: the same on iOS (`TaskColors` in
/// ChatTasks.swift).
object TaskColors {
    val running = Color(0xFF4085F5)
    val paused = Color(0xFFFF9E0A)
    val done = Color(0xFF30D159)
    val failed = Color(0xFFFF6961)

    /// A run's dot.
    fun dot(state: String, secondary: Color): Color = when (state) {
        "running" -> running
        "paused" -> paused
        "completed" -> done
        "failed" -> failed
        else -> secondary
    }
}

/// One agent's square: an outline while it waits, filled once it works or
/// ended.
@Composable
private fun TaskCell(state: String, secondary: Color, size: androidx.compose.ui.unit.Dp = 14.dp) {
    val shape = RoundedCornerShape(3.dp)
    val modifier = Modifier.size(size).clip(shape)
    when (state) {
        "waiting" -> Box(modifier.border(1.dp, secondary.copy(alpha = 0.6f), shape))
        "running" -> Box(modifier.background(TaskColors.running))
        "failed" -> Box(modifier.background(TaskColors.failed))
        "skipped", "stopped" -> Box(modifier.background(secondary.copy(alpha = 0.25f)))
        else -> Box(modifier.background(secondary.copy(alpha = 0.55f)))
    }
}

/// The background tasks' line, at the very end of the chat: a tap raises
/// them all (`TasksSheet`). A spinner while `running` of them work.
@Composable
fun TasksLine(label: String, running: Int, secondary: Color, open: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 32.dp)
            .clickable(role = Role.Button, onClick = open),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (running > 0) CircularProgressIndicator(Modifier.size(12.dp), color = secondary, strokeWidth = 1.5.dp)
        Text(label, fontSize = 13.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
        DesktopIcon("chevron-right", size = 12.dp, tint = secondary)
    }
}

/// Every background task of the agent, risen from the bottom: the runs
/// going on, then those that ended, each with its phases and the agents in
/// each; an agent tapped opens on its own page. What is on show -- the
/// list, or that page -- is read from the core as it opens and as the
/// tasks change, or each second while something works, which takes the
/// changes in too: once a second, not twice. What is not on show is not
/// read.
@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
fun TasksSheet(model: TerminalModel, dark: Boolean, secondary: Color, onDismiss: () -> Unit) {
    val ink = LocalChrome.current.ink
    val state = rememberModalBottomSheetState()
    val card = if (dark) Color(0xFF2C2C2E) else Color.White
    // Read here rather than by the chat page: while the tasks work it
    // changes every second, and only the sheet is drawn again for it.
    val revision = model.chatTasks?.revision ?: 0
    var page by remember { mutableStateOf(model.tasksPage()) }
    // The agent whose own page is on show, and that page.
    var picked by remember { mutableStateOf<Pair<String, Int>?>(null) }
    var agentPage by remember { mutableStateOf<TaskAgentDetail?>(null) }
    val pick = picked
    val read = {
        if (pick == null) {
            page = model.tasksPage()
        } else {
            agentPage = model.taskAgentPage(pick.first, pick.second)
            // Gone with a reset: the list again.
            if (agentPage == null) {
                picked = null
                page = model.tasksPage()
            }
        }
    }
    val live = if (pick == null) page?.live == true else agentPage?.live == true
    LaunchedEffect(pick, revision) { if (!live) read() }
    LaunchedEffect(pick, live) {
        while (live) {
            delay(1000)
            read()
        }
    }
    val openAgent = { run: String, index: Int ->
        model.taskAgentPage(run, index)?.let {
            agentPage = it
            picked = run to index
        }
    }
    val back = {
        picked = null
        agentPage = null
        page = model.tasksPage()
    }
    // Groups and phases the person opened or shut, by id, over how the
    // core says each starts.
    val turned = remember { mutableStateMapOf<String, Boolean>() }
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = state,
        containerColor = if (dark) Color(0xFF1C1C1E) else Color(0xFFF2F2F7),
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
    ) {
        val shown = page
        val agent = agentPage?.agent?.takeIf { pick != null }
        // Back leaves the agent's page.
        BackHandler(enabled = agent != null) { back() }
        Column(Modifier.fillMaxWidth().padding(bottom = 28.dp)) {
            Box(Modifier.fillMaxWidth().height(52.dp).padding(horizontal = 12.dp)) {
                if (agent != null) {
                    Box(
                        Modifier
                            .align(Alignment.CenterStart)
                            .size(40.dp)
                            .clip(CircleShape)
                            .clickable(role = Role.Button) { back() }
                            .semantics { contentDescription = tr("back") },
                        contentAlignment = Alignment.Center,
                    ) { DesktopIcon("chevron-left", size = 18.dp, tint = ink) }
                }
                Text(
                    agent?.label ?: shown?.title.orEmpty(),
                    fontSize = 17.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = ink,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.align(Alignment.Center).padding(horizontal = 44.dp).semantics { heading() },
                )
            }
            Spacer(Modifier.height(8.dp))
            Column(
                Modifier
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp)
                    .fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                if (shown == null) return@Column
                if (agent != null && pick != null) {
                    TaskAgentPage(shown, agent, card, ink, secondary)
                    return@Column
                }
                if (shown.groups.isEmpty()) {
                    Text(shown.empty, color = secondary, fontSize = 15.sp, modifier = Modifier.fillMaxWidth().padding(top = 40.dp))
                }
                for (group in shown.groups) {
                    val open = turned[group.id] ?: group.open
                    Row(
                        Modifier.fillMaxWidth().heightIn(min = 32.dp).clickable(role = Role.Button) { turned[group.id] = !open },
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(group.label, fontSize = 14.sp, fontWeight = FontWeight.Medium, color = secondary)
                        DesktopIcon("chevron-down", size = 12.dp, tint = secondary, modifier = Modifier.rotate(if (open) 0f else -90f))
                    }
                    if (open) for (run in group.runs) {
                        RunCard(shown, run, card, ink, secondary, turned) { index -> openAgent(run.id, index) }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RunCard(
    page: TasksPage,
    run: TaskRunCard,
    card: Color,
    ink: Color,
    secondary: Color,
    turned: MutableMap<String, Boolean>,
    pick: (Int) -> Unit,
) {
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(card).padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Box(Modifier.size(9.dp).clip(CircleShape).background(TaskColors.dot(run.state, secondary)))
            Text(run.name, fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = ink, maxLines = 2, overflow = TextOverflow.Ellipsis)
        }
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Text(run.kind, fontSize = 15.sp, color = ink)
            Text(run.elapsed, fontSize = 15.sp, color = secondary)
            if (run.state != "running") Text(run.stateLabel, fontSize = 15.sp, color = secondary)
        }
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Text(run.agents, fontSize = 15.sp, color = ink)
            run.tokens?.let { Text(it, fontSize = 15.sp, color = ink) }
        }
        if (run.description.isNotEmpty()) Text(run.description, fontSize = 15.sp, color = secondary)
        run.error?.let { SelectionContainer { Text(it, fontSize = 13.sp, color = TaskColors.failed) } }
        run.result?.let { SelectionContainer { Text(it, fontSize = 13.sp, color = secondary, maxLines = 8, overflow = TextOverflow.Ellipsis) } }
        if (run.phases.isNotEmpty()) {
            Text(page.phasesHeading, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = ink, modifier = Modifier.padding(top = 4.dp))
            for (phase in run.phases) {
                val key = "${run.id}/${phase.id}"
                val open = turned[key] ?: phase.open
                val canOpen = phase.agents.isNotEmpty()
                Row(
                    Modifier
                        .fillMaxWidth()
                        .heightIn(min = 30.dp)
                        .clickable(enabled = canOpen, role = Role.Button) { turned[key] = !open },
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(phase.title, fontSize = 16.sp, color = ink, modifier = Modifier.weight(1f))
                    Text(phase.count, fontSize = 15.sp, color = secondary)
                    DesktopIcon("chevron-right", size = 12.dp, tint = secondary, modifier = Modifier.rotate(if (open && canOpen) 90f else 0f))
                }
                phase.detail?.let { Text(it, fontSize = 12.sp, color = secondary) }
                if (phase.cells.isNotEmpty()) {
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(4.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        for (cell in phase.cells) TaskCell(cell, secondary)
                    }
                }
                if (open && canOpen) {
                    AgentRow(page.agentHeading, page.tokensHeading, page.timeHeading, secondary, 13.sp, Modifier.padding(top = 2.dp))
                    for (agent in phase.agents) {
                        AgentRow(
                            agent.label,
                            agent.tokens,
                            agent.time,
                            if (agent.state == "failed") TaskColors.failed else ink,
                            15.sp,
                            Modifier.clickable(role = Role.Button) { pick(agent.index) },
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun AgentRow(label: String, tokens: String, time: String, color: Color, size: androidx.compose.ui.unit.TextUnit, modifier: Modifier = Modifier) {
    Row(modifier.fillMaxWidth().heightIn(min = 24.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(label, fontSize = size, color = color, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
        Text(tokens, fontSize = size, color = color, maxLines = 1, textAlign = androidx.compose.ui.text.style.TextAlign.End, modifier = Modifier.width(56.dp))
        Text(time, fontSize = size, color = color, maxLines = 1, textAlign = androidx.compose.ui.text.style.TextAlign.End, modifier = Modifier.width(76.dp))
    }
}

/// One agent of a run, on its own page: how it stands, what is known of
/// it, and what it came to.
@Composable
private fun TaskAgentPage(page: TasksPage, agent: TaskAgentRow, card: Color, ink: Color, secondary: Color) {
    val facts = buildList {
        if (agent.tokens.isNotEmpty()) add(page.tokensHeading to agent.tokens)
        if (agent.time.isNotEmpty()) add(page.timeHeading to agent.time)
        addAll(agent.facts)
    }
    Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(card)) {
        Row(
            Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(horizontal = 16.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            TaskCell(agent.state, secondary, 12.dp)
            Text(agent.stateLabel, fontSize = 15.sp, color = ink)
        }
        for ((label, value) in facts) {
            HorizontalDivider(Modifier.padding(start = 16.dp), color = secondary.copy(alpha = 0.14f))
            Row(
                Modifier.fillMaxWidth().heightIn(min = 44.dp).padding(horizontal = 16.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(label, fontSize = 15.sp, color = ink, modifier = Modifier.weight(1f))
                if (value.isNotEmpty()) Text(value, fontSize = 15.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
    }
    agent.error?.let { text ->
        Text(page.errorHeading, fontSize = 13.sp, color = secondary, modifier = Modifier.padding(start = 16.dp, top = 4.dp))
        SelectionContainer(Modifier.fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(card).padding(16.dp)) {
            Text(text, fontSize = 15.sp, color = TaskColors.failed)
        }
    }
    agent.result?.let { text ->
        Text(page.resultHeading, fontSize = 13.sp, color = secondary, modifier = Modifier.padding(start = 16.dp, top = 4.dp))
        SelectionContainer(Modifier.fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(card).padding(16.dp)) {
            Text(text, fontSize = 15.sp, color = ink)
        }
    }
}
