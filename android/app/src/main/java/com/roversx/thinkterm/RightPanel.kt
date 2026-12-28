package com.roversx.thinkterm

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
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
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.kyant.backdrop.Backdrop
import com.kyant.backdrop.backdrops.layerBackdrop
import com.kyant.backdrop.backdrops.rememberCombinedBackdrop
import com.kyant.backdrop.backdrops.rememberLayerBackdrop

/// What the panel shows, one at a time.
private enum class Face(val icon: String, val label: String) {
    AGENTS("eye", "panel.agents"),
    FILES("folder", "panel.files"),
    SNIPPETS("code-xml", "p.snippets"),
}

/// One list of the connected hosts' agents, and the files of this host. Only
/// a visible terminal offers snippets: its focused pane can differ from the
/// chat's pane.
@Composable
fun RightPanel(
    model: TerminalModel,
    store: HostStore,
    onHost: (Host, Boolean) -> Unit,
    coveredPage: Backdrop?,
    progress: (() -> Float)?,
    openedFromChat: Boolean,
    done: () -> Unit,
) {
    val dark = LocalChrome.current.dark
    val ground = listBackdrop(dark)
    val cover = coveredPage != null
    val opacity = if (!cover) 1f else if (dark) COVER_GROUND else 0.75f
    val still = progress != null && rememberReducedMotion()
    val overChat = (progress != null && openedFromChat) || model.chatWith != null
    val incoming = if (progress == null) Modifier else sidebarIncoming(progress, still, cover && openedFromChat, fromRight = true)
    var picked by rememberSaveable { mutableStateOf(if (model.files.kept) Face.FILES else Face.AGENTS) }
    LaunchedEffect(model, picked) { model.files.kept = picked == Face.FILES }
    val faces = if (overChat) listOf(Face.AGENTS, Face.FILES) else Face.entries
    val face = picked.takeIf { it in faces } ?: Face.AGENTS
    val listLayer = rememberLayerBackdrop()
    val groundLayer = rememberLayerBackdrop()
    val backdrop = if (coveredPage != null) {
        rememberCombinedBackdrop(rememberCombinedBackdrop(coveredPage, groundLayer), listLayer)
    } else listLayer
    val bars = WindowInsets.statusBars.asPaddingValues()
    val foot = WindowInsets.navigationBars.asPaddingValues()
    val inset = if (cover) 12.dp else 6.dp
    val barFoot = bars.calculateTopPadding() + (if (cover) 60.dp else 52.dp)
    // Files left in the folder on show go up over the foot of its list.
    val goingUp by remember(model) { derivedStateOf { model.uploads.count { it.into != null } } }
    val padding = PaddingValues(
        start = inset,
        end = inset,
        top = if (face == Face.FILES) barFoot + FILES_BAR else barFoot,
        bottom = 24.dp + foot.calculateBottomPadding() + if (face == Face.FILES) 60.dp * goingUp else 0.dp,
    )

    Box(Modifier.fillMaxSize()) {
        Box(Modifier.matchParentSize().layerBackdrop(groundLayer).background(ground.copy(alpha = opacity)))
        val list = Modifier.fillMaxSize().then(incoming).layerBackdrop(listLayer)
            .background(if (cover) Color.Transparent else ground)
        when (face) {
            Face.AGENTS -> Agents(model, store, onHost, dark, list, padding, compact = !cover) {
                if (progress != null) done()
            }
            Face.FILES -> FilesFace(model, list, padding, compact = !cover)
            Face.SNIPPETS -> LazyColumn(list, contentPadding = padding) { item { SnippetRows(model, done) } }
        }
        val barMotion = if (progress == null) Modifier else sidebarBarMotion(progress, still)
        if (face == Face.FILES) FilesBar(model, compact = !cover, incoming.then(barMotion).padding(top = barFoot))
        Box(Modifier.fillMaxWidth().then(incoming)) {
            Box(Modifier.matchParentSize().progressiveBlur(listLayer, ground, top = true, cover = GlassLooks.EDGE_COVER * opacity))
            val margin = if (cover) 14.dp else 10.dp
            Row(
                Modifier.fillMaxWidth()
                    .then(barMotion)
                    .padding(start = margin, end = margin,
                        top = bars.calculateTopPadding() + (if (cover) 6.dp else 4.dp), bottom = if (cover) 8.dp else 4.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Faces(faces, face, !cover, Modifier.weight(1f).glass(backdrop, dark, CircleShape).padding(4.dp),
                    enabled = { it != Face.SNIPPETS || model.canSendSnippet }) { picked = it }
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
        if (face == Face.FILES) {
            Box(Modifier.align(Alignment.BottomCenter).then(incoming).padding(bottom = 10.dp + foot.calculateBottomPadding())) {
                UploadStrip(model, backdrop, onFiles = true)
            }
        }
    }
}

/// The panel's faces side by side, each as wide as the next, all told apart
/// the same way in the room there is: by icon and word, by word, by icon.
@Composable
private fun Faces(faces: List<Face>, on: Face, compact: Boolean, modifier: Modifier, enabled: (Face) -> Boolean, onPick: (Face) -> Unit) {
    val labels = faces.map { tr(it.label) }
    val style = LocalTextStyle.current.merge(TextStyle(fontSize = if (compact) 13.sp else 14.sp, fontWeight = FontWeight.SemiBold))
    val measurer = rememberTextMeasurer()
    BoxWithConstraints(modifier) {
        val room = (maxWidth - 4.dp * (faces.size - 1)) / faces.size
        val word = with(LocalDensity.current) { labels.maxOf { measurer.measure(it, style, maxLines = 1).size.width }.toDp() }
        val words = room >= word + 12.dp
        val icons = !words || room >= word + 16.dp + 6.dp + 20.dp
        Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            faces.forEachIndexed { at, face ->
                val primary = MaterialTheme.colorScheme.onSurface
                val ink = if (face == on) primary else MaterialTheme.colorScheme.onSurfaceVariant
                Row(
                    Modifier.weight(1f).height(if (compact) 36.dp else 38.dp).clip(CircleShape)
                        .background(if (face == on) primary.copy(alpha = 0.14f) else Color.Transparent)
                        .alpha(if (enabled(face)) 1f else 0.45f)
                        .clickable(enabled = enabled(face), role = Role.Button) { onPick(face) }
                        .semantics {
                            selected = face == on
                            if (!words) contentDescription = labels[at]
                        },
                    horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (icons) DesktopIcon(face.icon, size = 16.dp, tint = ink)
                    if (words) Text(labels[at], color = ink, maxLines = 1, style = style,
                        fontWeight = if (face == on) FontWeight.SemiBold else FontWeight.Normal)
                }
            }
        }
    }
}

private val ORDER = listOf("blocked", "error", "done", "working", "idle", "unknown")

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
    compact: Boolean,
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

    // Terminal focus can change underneath a chat. Pane numbers are host-local.
    val chat = current.chatWith
    val activePane = chat?.pane ?: current.panes?.panes?.firstOrNull { it.focused }?.pane

    var chatAsk by remember { mutableStateOf<(() -> Unit)?>(null) }
    fun open(item: PanelAgent, chat: Boolean) {
        val model = item.model
        val row = item.resolve() ?: return
        val shown = model.chatWith
        if (model === current && chat && row.chat && shown?.pane == row.pane && shown.agent == row.agentId) {
            done()
            return
        }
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
                    Modifier.fillMaxWidth().padding(horizontal = if (compact) 8.dp else 12.dp)
                        .padding(top = if (compact) 10.dp else 18.dp, bottom = if (compact) 2.dp else 4.dp)
                        .semantics { heading() },
                    horizontalArrangement = Arrangement.spacedBy(if (compact) 6.dp else 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    ThreadMark(agentMark(state), "Open", true, 8.dp, dark)
                    Text(group.first().row.stateLabel, color = ink, fontSize = if (compact) 13.sp else 15.sp, fontWeight = FontWeight.SemiBold)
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
                val active = model === current && row.pane == activePane && (chat == null || row.agentId == chat.agent)
                val iconSize = if (compact) 26.dp else 34.dp
                Box(Modifier.padding(vertical = if (compact) 0.5.dp else if (more) 1.dp else 5.dp)) {
                    HomeRow(
                        lead = { ThreadCards(model.core, listOfNotNull(row.paneCard), iconSize, dark, agent = row.agentId) },
                        title = title, subtitle = subtitle, compact = compact,
                        titleColor = if (active) LeadBlue else null,
                        rowModifier = Modifier.semantics { selected = active },
                        trailing = if (row.chat) ({
                            ChatButton(waiting = row.state == "blocked", compact = compact) { open(item, true) }
                        }) else null,
                        below = if (more) ({ AgentMore(item, detail, dark, compact) }) else null,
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
private fun ChatButton(waiting: Boolean, compact: Boolean, onClick: () -> Unit) {
    val tint = if (waiting) LeadBlue else MaterialTheme.colorScheme.onSurfaceVariant
    val label = tr("chat.open")
    Box(
        Modifier
            .size(44.dp)
            .clip(CircleShape)
            .clickable(role = Role.Button, onClickLabel = label, onClick = onClick)
            .padding(if (compact) 8.dp else 5.dp)
            .background(tint.copy(alpha = if (waiting) 0.16f else 0.1f), CircleShape)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon("message-circle", size = if (compact) 14.dp else 16.dp, tint = tint)
    }
}

/// What an agent said of its progress under its row, as the web's panel
/// shows it: how far it got, and its sub-tasks folded into one line that a
/// tap opens into the list.
@Composable
private fun AgentMore(item: PanelAgent, detail: String, dark: Boolean, compact: Boolean) {
    val row = item.row
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    Column(Modifier.fillMaxWidth()) {
        if (detail.isNotEmpty()) {
            Text(detail, fontSize = if (compact) 12.sp else 13.sp,
                lineHeight = if (compact) 15.sp else TextUnit.Unspecified,
                color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        row.progress?.let { progress ->
            val percent = progress.coerceIn(0, 100)
            val done = percent / 100f
            Row(
                Modifier.fillMaxWidth().padding(top = if (compact) 1.dp else 4.dp),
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
                    verticalArrangement = Arrangement.spacedBy(if (compact) 4.dp else 6.dp),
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
                    .alpha(if (model.canSendSnippet) 1f else 0.45f)
                    .clickable(enabled = model.canSendSnippet) {
                        if (!model.canSendSnippet) return@clickable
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
