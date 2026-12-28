package com.roversx.thinkterm

import android.os.Build
import android.view.HapticFeedbackConstants
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.zIndex
import kotlin.math.abs
import kotlinx.coroutines.launch

/// The saved hosts, searched and grouped, each a row that opens its own
/// page (`hostPage`, kept by the caller so the way back from its terminal
/// comes back to it); plus -- in a debuggable build -- the entry that
/// reaches the probe sshd on the developer's Mac. Adding a host takes the
/// whole screen as a sheet; system back closes it.
/// Follows ios/Sources/HostsView.swift.
@Composable
fun HostsScreen(
    store: HostStore,
    showProbe: Boolean,
    onBack: (() -> Unit)? = null,
    hostPage: String? = null,
    onHostPage: (String?) -> Unit = {},
    onDeleted: (Host) -> Unit = {},
    onOpen: (Host) -> Unit,
) {
    val context = LocalContext.current
    val probe = remember(context, showProbe) {
        if (showProbe) Host.probe(context).takeIf { it.user.isNotEmpty() } else null
    }
    var adding by remember { mutableStateOf<Host?>(null) }
    var search by remember { mutableStateOf("") }
    var pendingDelete by remember { mutableStateOf<Host?>(null) }
    // A host others are reached through, asked to be deleted: it is not.
    var jumpInUse by remember { mutableStateOf<Host?>(null) }
    var tailnetOpen by remember { mutableStateOf(false) }
    fun remove(host: Host) {
        Sessions.close(host.id)
        store.remove(host)
        onDeleted(host)
    }
    // A page for a host since removed is no page.
    val paged = hostPage?.let { id -> store.hosts.firstOrNull { it.id == id } }
    RecordPage { if (paged == null) PerformancePage.HOSTS else PerformancePage.HOST_DETAILS }
    val pushed = when {
        paged != null -> "host:" + paged.id
        tailnetOpen -> "tailnet"
        else -> null
    }

    // A host added comes up over the list as a sheet, and goes down again.
    AnimatedContent(
        targetState = adding,
        transitionSpec = { sheetTransition(targetState != null) },
        contentKey = { it?.id },
        label = "host-editor",
    ) { target ->
        if (target != null) {
            BackHandler { adding = null }
            HostEditScreen(
                store = store,
                host = target,
                onSave = { host, secret, passphrase ->
                    keepHost(store, host, secret, passphrase)
                    adding = null
                },
                onCancel = { adding = null },
            )
        } else {
            // A host's page, or the tailnet's settings, pushed over the list.
            AnimatedContent(
                targetState = pushed,
                transitionSpec = { pushTransition(targetState != null) },
                label = "hosts-pushed",
            ) { shown ->
                when {
                    shown == "tailnet" -> {
                        BackHandler { tailnetOpen = false }
                        TailnetSettingsScreen { tailnetOpen = false }
                    }
                    shown != null && paged != null -> {
                        BackHandler { onHostPage(null) }
                        HostEditScreen(
                            store = store,
                            host = paged,
                            onSave = { host, secret, passphrase -> keepHost(store, host, secret, passphrase) },
                            onCancel = { onHostPage(null) },
                            page = HostPageActions(
                                open = onOpen,
                                duplicate = {
                                    store.duplicate(paged, tr("host.copysuffix"))
                                    onHostPage(null)
                                },
                                delete = {
                                    if (store.reachedThrough(paged.id).isNotEmpty()) {
                                        jumpInUse = paged
                                    } else {
                                        remove(paged)
                                        onHostPage(null)
                                    }
                                },
                            ),
                        )
                    }
                    else -> HostList(
                        store, probe, search, { search = it }, onBack, onOpen,
                        page = { onHostPage(it.id) },
                        add = { adding = it },
                        delete = { if (store.reachedThrough(it.id).isNotEmpty()) jumpInUse = it else pendingDelete = it },
                        openTailnet = { tailnetOpen = true },
                    )
                }
            }
        }
    }

    pendingDelete?.let { host ->
        val colors = GroupedColors(MaterialTheme.colorScheme.surface.luminance() < 0.5f)
        AlertDialog(
            onDismissRequest = { pendingDelete = null },
            title = { Text(tr("host.delete.title")) },
            text = { Text(tr("host.delete.body")) },
            confirmButton = {
                TextButton(onClick = { remove(host); pendingDelete = null }) {
                    Text(tr("host.delete.confirm", host.display), color = colors.destructive)
                }
            },
            dismissButton = {
                TextButton(onClick = { pendingDelete = null }) { Text(tr("cancel")) }
            },
        )
    }

    jumpInUse?.let { host ->
        AlertDialog(
            onDismissRequest = { jumpInUse = null },
            title = { Text(tr("jump.inuse.title")) },
            text = { Text(tr("jump.inuse.body", store.reachedThrough(host.id).joinToString { it.display })) },
            confirmButton = { TextButton(onClick = { jumpInUse = null }) { Text(tr("ok")) } },
        )
    }
}

/// Forgets a host's pinned key, in the store and in a session open on it,
/// whose next connection would otherwise still hold the host to the old
/// one: it asks for the key the host has now.
internal fun forgetHostKey(store: HostStore, id: String) {
    store.forgetHostKey(id)
    // Not an edit of the connection: the one up stays, and one down waits
    // for the user's retry rather than dialling into the key's question.
    Sessions.existing(id)?.forgetHostKey()
    // Those reached through it ask for its key on their next dial too.
    for (behind in store.reachedThrough(id)) Sessions.existing(behind.id)?.forgetJumpHostKey()
}

/// Keeps a host as edited or added; a session open on it takes the edit:
/// another address, login or key is a connection made again.
private fun keepHost(store: HostStore, host: Host, secret: String, passphrase: String?) {
    val before = store.hosts.firstOrNull { it.id == host.id }
    val saved = store.saveEdit(host, secret, passphrase)
    val credentialsChanged = secret.isNotEmpty() || passphrase != null
    Sessions.existing(host.id)?.applyHostEdit(saved, credentialsChanged, connectOnSave = false)
    jumpHostKept(store, before, saved, credentialsChanged)
}

/// A host kept as edited: the sessions reached through it go the new way,
/// when the way to it changed -- not for its command, which they never run.
internal fun jumpHostKept(store: HostStore, before: Host?, saved: Host, credentialsChanged: Boolean) {
    if (before != null && before.sameJumpWay(saved) && before.knownHost == saved.knownHost && !credentialsChanged) return
    for (behind in store.reachedThrough(saved.id)) Sessions.existing(behind.id)?.applyJumpHostEdit()
}

/// A host's address in a row, and what it is reached through.
internal fun hostLine(store: HostStore, host: Host): String =
    store.jumpOf(host)?.let { host.address + "  ·  " + tr("jump.via", it.title) } ?: host.address

/// A host's line with the other address its session went through, if it
/// went through one (`TerminalModel.reachedVia`), and QUIC while that
/// carries it (`TerminalModel.reachedQuic`).
internal fun withVia(line: String, via: String?, quic: Boolean = false): String {
    val reached = if (via.isNullOrEmpty()) line else line + "  ·  " + tr("reached.at", via)
    return if (quic) "$reached  ·  QUIC" else reached
}

/// The hosts themselves: searched, grouped, each a row that opens its page.
@Composable
private fun HostList(
    store: HostStore,
    probe: Host?,
    search: String,
    onSearch: (String) -> Unit,
    onBack: (() -> Unit)?,
    onOpen: (Host) -> Unit,
    page: (Host) -> Unit,
    add: (Host) -> Unit,
    delete: (Host) -> Unit,
    openTailnet: () -> Unit,
) {
    val hosts = store.hosts
    val matches = remember(hosts, search) { matchingHosts(hosts, search) }
    val sections = remember(hosts, matches) { hostSections(hosts, matches) }
    val colors = GroupedColors(MaterialTheme.colorScheme.surface.luminance() < 0.5f)
    // Putting the hosts in order, as iOS's list in edit mode: each row
    // drags by its handle. Order is the whole list's: not while a search
    // shows part of it. A row moves within its own section, so only while
    // one has two or more.
    var editing by remember { mutableStateOf(false) }
    val canReorder = search.isBlank() && sections.any { it.hosts.size > 1 }
    val moving = editing && canReorder
    BackHandler(enabled = editing) { editing = false }
    fun line(host: Host): String = Sessions.existing(host.id).let { session ->
        withVia(hostLine(store, host), session?.reachedVia, session?.reachedQuic == true)
    }

    GroupedPage(
        tr("hosts"),
        onBack = onBack,
        trailing = {
            if (editing) {
                GlassTextButton(tr("done"), bold = true) { editing = false }
            } else {
                if (canReorder) GlassTextButton(tr("edit")) { editing = true }
                GlassIconButton("plus", tr("newhost")) { add(Host()) }
            }
        },
    ) {
        GlassSearchField(search, tr("hosts.search"), Modifier.padding(horizontal = 16.dp, vertical = 6.dp), onSearch)

        if (hosts.isEmpty()) {
            HostsEmptyState { add(Host()) }
        } else if (matches.isEmpty()) {
            Text(
                tr("hosts.nomatch.q", search),
                fontSize = 15.sp,
                color = colors.secondary,
                textAlign = TextAlign.Center,
                modifier = Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 28.dp),
            )
        } else {
            val grouped = sections.size > 1 || sections.firstOrNull()?.title != null
            for (section in sections) {
                Group(if (grouped) section.title ?: tr("hosts.other") else null) {
                    // The store keeps the order, which home, the sidebar's
                    // Space menu and its swipes follow.
                    if (moving) {
                        MovableRows(section.hosts.map { it.id }, onMove = store::reorder) { id ->
                            section.hosts.firstOrNull { it.id == id }?.let { host ->
                                HostRowContent(host.title, line(host), monospaced = true, session = Sessions.existing(host.id)) {
                                    DesktopIcon(host.iconFile, size = 21.dp, tint = colors.primary)
                                }
                            }
                        }
                    } else for (host in section.hosts) {
                        HostListRow(
                            host = host,
                            line = line(host),
                            session = Sessions.existing(host.id),
                            // Disconnected, not closed: a session the list no
                            // longer holds is one home connects again.
                            onDisconnect = { Sessions.existing(host.id)?.disconnect() },
                            onPage = { page(host) },
                            onOpen = { onOpen(host) },
                            onDuplicate = { store.duplicate(host, tr("host.copysuffix")) },
                            onForgetKey = { forgetHostKey(store, host.id) },
                            onDelete = { delete(host) },
                        )
                    }
                }
            }
        }

        // The tailnet ThinkTerm joined by itself, and its machines.
        TailnetSection(store, openTailnet, open = page, add = add)

        if (probe != null) {
            Group(tr("dev")) {
                GroupRow(onClick = { onOpen(probe) }) {
                    HostRowContent(tr("thismac"), "probe sshd on ${probe.hostname}:${probe.port}", session = Sessions.existing(Host.PROBE_ID)) {
                        DesktopIcon("app-window", size = 20.dp, tint = colors.primary)
                    }
                }
            }
        }
    }
}

/// One host: its picture, with a dot while its session is up or on its
/// way, its name and its address; a tap opens its page, a long press the
/// menu.
@Composable
private fun HostListRow(
    host: Host,
    line: String,
    session: TerminalModel?,
    onDisconnect: () -> Unit,
    onPage: () -> Unit,
    onOpen: () -> Unit,
    onDuplicate: () -> Unit,
    onForgetKey: () -> Unit,
    onDelete: () -> Unit,
) {
    val colors = groupedColors()
    var menu by remember { mutableStateOf(false) }
    Box {
        GroupRow(onClick = onPage, onLongClick = { menu = true }) {
            HostRowContent(host.title, line, monospaced = true, session = session) {
                DesktopIcon(host.iconFile, size = 21.dp, tint = colors.primary)
            }
            RowChevron()
        }
        AppMenu(expanded = menu, onDismissRequest = { menu = false }) {
            AppMenuItem(text = { Text(tr("connect")) }, leadingIcon = { MenuIcon("link-2") }, onClick = { menu = false; onOpen() })
            if (session?.isConnected == true) {
                AppMenuItem(text = { Text(tr("disconnect")) }, leadingIcon = { MenuIcon("power") }, onClick = { menu = false; onDisconnect() })
            }
            AppMenuItem(text = { Text(tr("duplicate")) }, leadingIcon = { MenuIcon("copy") }, onClick = { menu = false; onDuplicate() })
            if (host.knownHost != null) {
                AppMenuItem(text = { Text(tr("forgetkey")) }, leadingIcon = { MenuIcon("key-round") }, onClick = { menu = false; onForgetKey() })
            }
            AppMenuDivider()
            AppMenuItem(
                text = { Text(tr("delete"), color = colors.destructive) },
                leadingIcon = { MenuIcon("trash-2", tint = colors.destructive) },
                onClick = { menu = false; onDelete() },
            )
        }
    }
}

/// Where a host's session stands, for its dot in the list and its page.
internal enum class SessionState {
    /// No session, or one that never got anywhere.
    NONE,
    /// Dialling, attaching, or redialing by itself.
    CONNECTING,
    CONNECTED,
    /// Lost, and not redialing (auto-reconnect off): the way back is a tap.
    LOST;

    /// The dot a host's picture wears: up, or on its way.
    val dot: Color?
        get() = when (this) {
            CONNECTED -> Color(0xFF34C759)
            CONNECTING -> Color(0xFFFF9F0A)
            NONE, LOST -> null
        }

    companion object {
        fun of(model: TerminalModel): SessionState = when {
            // A quiet redial hides the banner, never the loss of the link.
            model.reconnecting -> if (model.autoReconnect) CONNECTING else LOST
            model.connection.startsWith("pane ") && model.sessionReady && model.pendingHostKey == null -> CONNECTED
            model.isConnected -> CONNECTING
            else -> NONE
        }
    }
}

/// The square a host or a machine leads with: its picture on a quiet fill,
/// and the session's dot at the corner, cut out of the row's background.
@Composable
internal fun HostTile(size: Dp = 40.dp, session: TerminalModel? = null, mark: @Composable () -> Unit) {
    val colors = groupedColors()
    Box(Modifier.size(size)) {
        Box(
            Modifier.fillMaxSize().clip(RoundedCornerShape(size * 0.28f)).background(colors.fill),
            contentAlignment = Alignment.Center,
        ) { mark() }
        val dot = session?.let { SessionState.of(it).dot }
        if (dot != null) {
            LaunchedEffect(session) { keepViewsListed(session) }
            Box(
                Modifier
                    .align(Alignment.BottomEnd)
                    .offset(3.dp, 3.dp)
                    .size(12.dp)
                    .background(colors.card, CircleShape)
                    .padding(2.5.dp)
                    .background(dot, CircleShape),
            )
        }
    }
}

/// The shape of a row: a tile, a name, and an address under it.
@Composable
internal fun RowScope.HostRowContent(
    title: String,
    subtitle: String,
    monospaced: Boolean = false,
    session: TerminalModel? = null,
    mark: @Composable () -> Unit,
) {
    val colors = groupedColors()
    HostTile(session = session, mark = mark)
    Spacer(Modifier.width(2.dp))
    Column(Modifier.weight(1f).padding(vertical = 4.dp)) {
        Text(title, color = colors.primary, fontSize = 16.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Text(
            subtitle,
            color = colors.secondary,
            fontSize = 13.sp,
            fontFamily = if (monospaced) FontFamily.Monospace else null,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
internal fun HostsEmptyState(add: () -> Unit) {
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    Column(
        Modifier.fillMaxWidth().padding(horizontal = 28.dp, vertical = 40.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        DesktopIcon("server", size = 46.dp, tint = secondary)
        Spacer(Modifier.height(14.dp))
        Text(tr("hosts.empty"), fontSize = 18.sp, fontWeight = FontWeight.SemiBold, color = MaterialTheme.colorScheme.onSurface)
        Spacer(Modifier.height(6.dp))
        Text(tr("hosts.empty.body"), fontSize = 15.sp, color = secondary, textAlign = TextAlign.Center)
        Spacer(Modifier.height(18.dp))
        Row(
            Modifier.fillMaxWidth().height(50.dp).clip(CircleShape).background(LeadBlue).clickable(onClick = add),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.Center,
        ) {
            DesktopIcon("plus", size = 20.dp, tint = Color.White)
            Spacer(Modifier.width(8.dp))
            Text(tr("hosts.add"), color = Color.White, fontSize = 16.sp, fontWeight = FontWeight.SemiBold)
        }
    }
}

/// A card's rows put in another order by hand: each drags by its handle,
/// the others making room as it passes them; let go, `onMove` has the new
/// order at once, and the row settles into the place it landed in. A drag
/// taken away by another gesture puts the row back, and moves nothing. A
/// row moves only within its card. Drawn as `Group`'s rows are -- the
/// card's colour, a hairline between two -- with the card's colour, not a
/// hole, where a held row was.
@Composable
private fun MovableRows(ids: List<String>, onMove: (List<String>) -> Unit, content: @Composable RowScope.(String) -> Unit) {
    val colors = groupedColors()
    val view = LocalView.current
    val gap = with(LocalDensity.current) { 0.5.dp.toPx() }
    val scope = rememberCoroutineScope()
    val heights = remember { mutableStateMapOf<String, Int>() }
    // The row in hand, how far the finger has taken it, and its way into
    // its place once let go.
    var held by remember { mutableStateOf<String?>(null) }
    var drag by remember { mutableFloatStateOf(0f) }
    var landing by remember { mutableStateOf(false) }
    val land = remember { Animatable(0f) }
    val latest by rememberUpdatedState(ids)
    // While a row lands, the order it was let go in: the new one is had
    // already, and shown once it has landed.
    var settling by remember { mutableStateOf<List<String>?>(null) }
    val order by remember { derivedStateOf { settling ?: latest } }
    val moved by rememberUpdatedState(onMove)

    fun step(i: Int): Float = (heights[order[i]] ?: 0) + gap
    // As far as the card's first and last place, and no further.
    fun travel(from: Int): Float =
        drag.coerceIn(-(0 until from).sumOf { step(it).toDouble() }.toFloat(), (from + 1 until order.size).sumOf { step(it).toDouble() }.toFloat())
    // The place the held row is over: past the middle of a row, it has it.
    fun target(from: Int, travel: Float): Int {
        var at = from
        var passed = 0f
        val rows = if (travel > 0) (from + 1 until order.size) else (from - 1 downTo 0)
        for (i in rows) {
            val half = (heights[order[i]] ?: 0) / 2f
            if (abs(travel) <= passed + gap + half) break
            at = i
            passed += step(i)
        }
        return at
    }
    // How far the held row goes to sit in place `to`.
    fun slot(from: Int, to: Int): Float = when {
        to > from -> (from + 1..to).sumOf { step(it).toDouble() }.toFloat()
        to < from -> -(to until from).sumOf { step(it).toDouble() }.toFloat()
        else -> 0f
    }
    fun letGo(id: String) {
        val from = order.indexOf(id)
        if (held != id || landing) return
        if (from < 0) {
            held = null
            drag = 0f
            return
        }
        val to = target(from, travel(from))
        landing = true
        view.performHapticFeedback(HapticFeedbackConstants.GESTURE_END)
        // Where it was let go is where it goes, now, not once it has
        // landed: what takes the rows away meanwhile -- done, back, a
        // search -- does not take the new order with them.
        if (to != from) {
            settling = order
            moved(order.toMutableList().apply { add(to, removeAt(from)) })
        }
        scope.launch {
            land.snapTo(travel(from))
            land.animateTo(slot(from, to), tween(180, easing = FastOutSlowInEasing))
            // The new order shown and the rows back in their own places, in
            // one frame: nothing jumps.
            settling = null
            held = null
            drag = 0f
            landing = false
        }
    }
    // Taken from the finger by another gesture: back where it was, the
    // rows it had passed with it, and nothing moved.
    fun putBack(id: String) {
        val from = order.indexOf(id)
        if (held != id || landing) return
        if (from < 0) {
            held = null
            drag = 0f
            return
        }
        val at = travel(from)
        drag = 0f
        landing = true
        scope.launch {
            land.snapTo(at)
            land.animateTo(0f, tween(180, easing = FastOutSlowInEasing))
            held = null
            landing = false
        }
    }

    val from = held?.let { order.indexOf(it) } ?: -1
    val to = if (from >= 0) target(from, travel(from)) else -1
    Column(
        Modifier.fillMaxWidth().drawBehind {
            drawRect(colors.card)
            var y = 0f
            for (i in 0 until order.lastIndex) {
                y += heights[order[i]] ?: 0
                drawRect(colors.hairline, Offset(0f, y), Size(size.width, gap))
                y += gap
            }
        },
        verticalArrangement = Arrangement.spacedBy(0.5.dp),
    ) {
        order.forEachIndexed { i, id ->
            key(id) {
                // The rows the held one has passed step aside by its height.
                val aside = when {
                    from < 0 || i == from -> 0f
                    i in (from + 1)..to -> -step(from)
                    i in to until from -> step(from)
                    else -> 0f
                }
                val shift by animateFloatAsState(aside, if (from >= 0) tween(180, easing = FastOutSlowInEasing) else snap(), label = "aside")
                val inHand = id == held && from >= 0
                Box(
                    Modifier
                        .onSizeChanged { heights[id] = it.height }
                        // A screen reader's way to move it, a place at a time:
                        // on the row as one, which a screen reader lands on
                        // and reads by the host's name.
                        .semantics(mergeDescendants = true) {
                            fun swap(other: Int): Boolean {
                                if (other !in order.indices || held != null) return false
                                moved(order.toMutableList().apply { this[other] = this[i].also { this[i] = this[other] } })
                                return true
                            }
                            customActions = listOfNotNull(
                                if (i > 0) CustomAccessibilityAction(tr("move.up")) { swap(i - 1) } else null,
                                if (i < order.lastIndex) CustomAccessibilityAction(tr("move.down")) { swap(i + 1) } else null,
                            )
                        }
                        .zIndex(if (inHand) 1f else 0f)
                        .graphicsLayer {
                            translationY = when {
                                from < 0 -> 0f
                                inHand -> if (landing) land.value else travel(from)
                                else -> shift
                            }
                            shadowElevation = if (inHand) 8.dp.toPx() else 0f
                        },
                ) {
                    GroupRow {
                        content(id)
                        // A card of one has nowhere to move its row: no handle.
                        if (order.size > 1) Box(
                            Modifier
                                .size(40.dp)
                                .pointerInput(id) {
                                    detectVerticalDragGestures(
                                        onDragStart = {
                                            if (held == null) {
                                                held = id
                                                drag = 0f
                                                view.performHapticFeedback(HapticFeedbackConstants.GESTURE_START)
                                            }
                                        },
                                        onDragEnd = { letGo(id) },
                                        onDragCancel = { putBack(id) },
                                    ) { change, dy ->
                                        if (held != id || landing) return@detectVerticalDragGestures
                                        change.consume()
                                        val at = order.indexOf(id)
                                        if (at < 0) return@detectVerticalDragGestures
                                        val before = target(at, travel(at))
                                        drag += dy
                                        if (target(at, travel(at)) != before) {
                                            view.performHapticFeedback(
                                                if (Build.VERSION.SDK_INT >= 34) HapticFeedbackConstants.SEGMENT_FREQUENT_TICK else HapticFeedbackConstants.CLOCK_TICK,
                                            )
                                        }
                                    }
                                },
                            contentAlignment = Alignment.Center,
                        ) { MoveHandle(colors.tertiary) }
                    }
                }
            }
        }
    }
}

/// The handle a row drags by: three lines, as iOS's.
@Composable
private fun MoveHandle(tint: Color) {
    Canvas(Modifier.size(width = 18.dp, height = 12.dp)) {
        val stroke = 1.8.dp.toPx()
        for (k in 0..2) {
            val y = stroke / 2 + k * (size.height - stroke) / 2
            drawLine(tint, Offset(0f, y), Offset(size.width, y), stroke, StrokeCap.Round)
        }
    }
}

private data class HostSection(val title: String?, val hosts: List<Host>)

private fun matchingHosts(hosts: List<Host>, search: String): List<Host> {
    val query = search.trim().lowercase()
    if (query.isEmpty()) return hosts
    return hosts.filter { host ->
        listOf(host.name, host.hostname, host.user, host.group).any { it.lowercase().contains(query) }
    }
}

/// One section per group once any host has one, ungrouped hosts last; a
/// single title-less section when nobody uses groups.
private fun hostSections(all: List<Host>, matches: List<Host>): List<HostSection> {
    if (all.none { it.group.isNotEmpty() }) return listOf(HostSection(null, matches))
    val byGroup = matches.groupBy { it.group }
    val out = byGroup.keys.filter { it.isNotEmpty() }.sorted()
        .map { HostSection(it, byGroup[it].orEmpty()) }
        .toMutableList()
    byGroup[""]?.takeIf { it.isNotEmpty() }?.let { out.add(HostSection(null, it)) }
    return out
}
