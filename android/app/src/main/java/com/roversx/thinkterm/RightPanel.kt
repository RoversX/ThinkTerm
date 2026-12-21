package com.roversx.thinkterm

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.progressSemantics
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.kyant.backdrop.Backdrop
import com.kyant.backdrop.backdrops.layerBackdrop
import com.kyant.backdrop.backdrops.rememberCombinedBackdrop
import com.kyant.backdrop.backdrops.rememberLayerBackdrop

/// One list of the connected hosts' agents. Snippets still go to the
/// terminal that opened the panel.
@Composable
fun RightPanel(
    model: TerminalModel,
    store: HostStore,
    onHost: (Host, Boolean) -> Unit,
    coveredPage: Backdrop?,
    progress: (() -> Float)?,
    done: () -> Unit,
) {
    val dark = LocalChrome.current.dark
    val ground = listBackdrop(dark)
    val cover = coveredPage != null
    val opacity = if (!cover) 1f else if (dark) COVER_GROUND else 0.75f
    val still = progress != null && rememberReducedMotion()
    val incoming = if (progress == null) Modifier else sidebarIncoming(progress, still, fromRight = true)
    var agentsFace by rememberSaveable { mutableStateOf(true) }
    val listLayer = rememberLayerBackdrop()
    val groundLayer = rememberLayerBackdrop()
    val backdrop = if (coveredPage != null) {
        rememberCombinedBackdrop(rememberCombinedBackdrop(coveredPage, groundLayer), listLayer)
    } else listLayer
    val bars = WindowInsets.statusBars.asPaddingValues()
    val foot = WindowInsets.navigationBars.asPaddingValues()
    val inset = if (cover) 12.dp else 6.dp
    val padding = PaddingValues(
        start = inset,
        end = inset,
        top = bars.calculateTopPadding() + 60.dp,
        bottom = 24.dp + foot.calculateBottomPadding(),
    )

    Box(Modifier.fillMaxSize()) {
        Box(Modifier.matchParentSize().layerBackdrop(groundLayer).background(ground.copy(alpha = opacity)))
        val list = Modifier.fillMaxSize().then(incoming).layerBackdrop(listLayer)
            .background(if (cover) Color.Transparent else ground)
        if (agentsFace) {
            Agents(model, store, onHost, dark, list, padding, done)
        } else {
            LazyColumn(list, contentPadding = padding) { item { SnippetRows(model, done) } }
        }
        Box(Modifier.fillMaxWidth().then(incoming)) {
            Box(Modifier.matchParentSize().progressiveBlur(listLayer, ground, top = true, cover = GlassLooks.EDGE_COVER * opacity))
            val margin = if (cover) 14.dp else 10.dp
            Row(
                Modifier.fillMaxWidth()
                    .then(if (progress == null) Modifier else sidebarBarMotion(progress, still))
                    .padding(start = margin, end = margin, top = 6.dp + bars.calculateTopPadding(), bottom = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(Modifier.weight(1f).glass(backdrop, dark, CircleShape).padding(4.dp), horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    Face("eye", tr("panel.agents"), agentsFace, Modifier.weight(1f)) { agentsFace = true }
                    Face("code-xml", tr("p.snippets"), !agentsFace, Modifier.weight(1f)) { agentsFace = false }
                }
                val close = tr("close")
                Box(
                    Modifier.size(44.dp).glass(backdrop, dark, CircleShape)
                        .clip(CircleShape).clickable(role = Role.Button, onClick = done)
                        .semantics { contentDescription = close },
                    contentAlignment = Alignment.Center,
                ) {
                    DesktopIcon("chevron-right", tint = MaterialTheme.colorScheme.onSurface)
                }
            }
        }
    }
}

@Composable
private fun Face(icon: String, label: String, on: Boolean, modifier: Modifier, onClick: () -> Unit) {
    val primary = MaterialTheme.colorScheme.onSurface
    val ink = if (on) primary else MaterialTheme.colorScheme.onSurfaceVariant
    Row(
        modifier.height(38.dp).clip(CircleShape)
            .background(if (on) primary.copy(alpha = 0.14f) else Color.Transparent)
            .clickable(role = Role.Button, onClick = onClick).semantics { selected = on },
        horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        DesktopIcon(icon, size = 16.dp, tint = ink)
        Text(label, fontSize = 14.sp, fontWeight = if (on) FontWeight.SemiBold else FontWeight.Normal,
            color = ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

private val ORDER = listOf("blocked", "error", "working", "done", "idle", "unknown")

/// Pane numbers are local to each server. A first-tap question can also
/// outlive the session or agent it was asked for.
private data class PanelAgent(val model: TerminalModel, val connection: ULong, val row: AgentRow) {
    fun resolve(): AgentRow? {
        if (Sessions.existing(model.host.id) !== model) return null
        model.refreshViews()
        val listing = model.currentAgents?.takeIf { it.connection == connection } ?: return null
        return listing.rows.firstOrNull {
            it.pane == row.pane && it.agentId == row.agentId && it.thread == row.thread
        }
    }
}

@Composable
private fun Agents(
    current: TerminalModel,
    store: HostStore,
    onHost: (Host, Boolean) -> Unit,
    dark: Boolean,
    modifier: Modifier,
    padding: PaddingValues,
    done: () -> Unit,
) {
    val models = listedHosts(LocalContext.current, store).mapNotNull { Sessions.existing(it.id) }
    for (model in models) key(model) {
        if (model !== current && model.isConnected) LaunchedEffect(model) { keepViewsListed(model) }
    }
    val groups = models.flatMap { model ->
        val listing = model.currentAgents ?: return@flatMap emptyList()
        listing.rows.map { PanelAgent(model, listing.connection, it) }
    }.groupBy { it.row.state }

    var chatAsk by remember { mutableStateOf<(() -> Unit)?>(null) }
    fun open(item: PanelAgent, chat: Boolean) {
        val model = item.model
        val row = item.resolve() ?: return
        val space = row.thread?.let { id -> model.tree?.thread { it.id == id }?.first }
        if (space != null && !space.current) model.setSpace(space.id)
        if (chat && row.chat) {
            model.openChat(row)
        } else {
            model.closeChat()
            model.chromeClick("pane", pane = row.pane)
        }
        done()
        if (model !== current) onHost(model.host, false)
    }

    LazyColumn(modifier, contentPadding = padding) {
        if (groups.isEmpty()) item {
            Column(
                Modifier.fillMaxWidth().padding(top = 72.dp),
                horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                DesktopIcon("eye", size = 40.dp, tint = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(tr("home.agents.none"), color = MaterialTheme.colorScheme.onSurface, fontWeight = FontWeight.SemiBold)
            }
        }
        for (state in ORDER) {
            val group = groups[state] ?: continue
            item(key = state) {
                val ink = MaterialTheme.colorScheme.onSurface
                Row(
                    Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, top = 18.dp, bottom = 4.dp)
                        .semantics { heading() },
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    ThreadMark(agentMark(state), "Open", true, 8.dp, dark)
                    Text(group.first().row.stateLabel, color = ink, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                    Text(group.size.toString(), color = MaterialTheme.colorScheme.onSurfaceVariant, fontSize = 13.sp)
                    Box(Modifier.weight(1f).height(1.dp).background(ink.copy(alpha = 0.12f)))
                }
            }
            items(group, key = { it.model.host.id + "/" + it.connection + "/" + it.row.pane }) { item ->
                val model = item.model
                val row = item.row
                val title = row.place.ifEmpty { row.name }
                val subtitle = if (row.place.isEmpty()) model.host.display else model.host.display + " · " + row.name
                val said = listOfNotNull(row.kind, row.said).filter { it.isNotEmpty() }.joinToString(" · ")
                val detail = said.ifEmpty { row.title.takeUnless { it == title }.orEmpty() }
                val more = detail.isNotEmpty() || row.progress != null || row.subtasksSummary.isNotEmpty()
                Box(Modifier.padding(vertical = 5.dp)) {
                    HomeRow(
                        lead = { ThreadCards(model.core, listOfNotNull(row.paneCard), 34.dp, dark, agent = row.agentId) },
                        title = title, subtitle = subtitle,
                        trailing = if (row.chat) ({
                            ChatButton(waiting = row.state == "blocked") { open(item, true) }
                        }) else null,
                        below = if (more) ({ AgentMore(item, detail, dark) }) else null,
                    ) {
                        val tap = { open(item, model.settings.chatFirst) }
                        if (row.chat && !model.settings.chatFirstAsked) chatAsk = tap else tap()
                    }
                }
            }
        }
    }
    chatAsk?.let { again ->
        ChatFirstAsk(current.settings, onDismiss = { chatAsk = null }) {
            chatAsk = null
            again()
        }
    }
}

/// The round button that opens an agent's chat, lit while it waits on you.
@Composable
private fun ChatButton(waiting: Boolean, onClick: () -> Unit) {
    val tint = if (waiting) LeadBlue else MaterialTheme.colorScheme.onSurfaceVariant
    val label = tr("chat.open")
    Box(
        Modifier
            .size(44.dp)
            .clip(CircleShape)
            .clickable(role = Role.Button, onClickLabel = label, onClick = onClick)
            .padding(5.dp)
            .background(tint.copy(alpha = if (waiting) 0.16f else 0.1f), CircleShape)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon("message-circle", size = 16.dp, tint = tint)
    }
}

/// What an agent said of its progress under its row, as the web's panel
/// shows it: how far it got, and its sub-tasks folded into one line that a
/// tap opens into the list.
@Composable
private fun AgentMore(item: PanelAgent, detail: String, dark: Boolean) {
    val row = item.row
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    Column(Modifier.fillMaxWidth().padding(bottom = if (row.subtasksOpen) 0.dp else 4.dp)) {
        if (detail.isNotEmpty()) {
            Text(detail, fontSize = 13.sp, color = secondary, maxLines = 2, overflow = TextOverflow.Ellipsis)
        }
        row.progress?.let { progress ->
            val percent = progress.coerceIn(0, 100)
            val done = percent / 100f
            Row(
                Modifier.fillMaxWidth().padding(top = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(Modifier.weight(1f).height(4.dp).progressSemantics(done).clip(CircleShape).background(secondary.copy(alpha = 0.22f))) {
                    Box(Modifier.fillMaxHeight().fillMaxWidth(done).clip(CircleShape).background(LeadBlue))
                }
                Text("$percent%", fontSize = 12.sp, color = secondary)
            }
        }
        if (row.subtasksSummary.isNotEmpty()) {
            // A target of its own inside the row: it opens or folds the list
            // rather than showing the pane.
            Row(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = 36.dp)
                    .clickable(role = Role.Button) { item.resolve()?.let { item.model.toggleSubtasks(it.pane) } },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                DesktopIcon(
                    "chevron-right",
                    size = 12.dp,
                    tint = secondary,
                    modifier = Modifier.rotate(if (row.subtasksOpen) 90f else 0f),
                )
                Text(row.subtasksSummary, fontSize = 13.sp, color = secondary, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
            if (row.subtasksOpen) {
                Column(
                    Modifier.padding(start = 18.dp, bottom = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    for (sub in row.subtasks) {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            ThreadMark(agentMark(sub.state), "Open", true, 7.dp, dark)
                            Text(sub.label, fontSize = 13.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                    }
                    if (row.moreSubtasks > 0) {
                        Text(tr("agents.more", row.moreSubtasks), fontSize = 13.sp, color = secondary)
                    }
                }
            }
        }
    }
}

/// An agent's state, or a sub-task's, as the thread's whose mark stands
/// for it.
internal fun agentMark(state: String) = when (state) {
    "working" -> "Running"
    "blocked" -> "NeedsAttention"
    // Stopped on an error: the desktop's red cross, not a wait's amber.
    "error" -> "Failed"
    "done" -> "Done"
    else -> "Idle"
}

@Composable
private fun SnippetRows(model: TerminalModel, done: () -> Unit) {
    val context = LocalContext.current
    val snippets = remember(context) { SnippetStore.get(context) }
    val history = remember(context) { KeyHistory.get(context) }
    val tap = rememberKeyTap(model)
    Column {
        Row(
            Modifier.padding(start = 12.dp, end = 12.dp, top = 16.dp, bottom = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            DesktopIcon(model.host.iconFile, size = 17.dp, tint = MaterialTheme.colorScheme.onSurface)
            Text(model.host.display, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        for (snippet in snippets.items) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = 54.dp)
                    .clip(CircleShape)
                    .clickable {
                        model.text(snippet.text)
                        if (snippet.runs) model.key("Enter")
                        history.record(snippet.text)
                        tap()
                        done()
                    }
                    .padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Box(
                    Modifier.size(32.dp).background(MaterialTheme.colorScheme.onSurface.copy(alpha = 0.06f), RoundedCornerShape(9.dp)),
                    contentAlignment = Alignment.Center,
                ) {
                    DesktopIcon("terminal", size = 18.dp, tint = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                Text(
                    snippet.text,
                    fontSize = 14.sp,
                    fontFamily = FontFamily.Monospace,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (snippet.runs) Text(tr("p.run"), fontSize = 13.sp, color = LeadBlue)
            }
        }
    }
}
