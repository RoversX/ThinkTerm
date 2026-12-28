package com.roversx.thinkterm

import android.content.Context
import android.content.pm.ApplicationInfo
import android.os.Build
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.LinearOutSlowInEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.expandHorizontally
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkHorizontally
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.TextButton
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.zIndex
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.input.pointer.positionChangeIgnoreConsumed
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.kyant.backdrop.Backdrop
import com.kyant.backdrop.backdrops.layerBackdrop
import com.kyant.backdrop.backdrops.rememberCombinedBackdrop
import com.roversx.thinkterm.core.RepoProject
import com.roversx.thinkterm.core.repoGroups
import com.kyant.backdrop.backdrops.rememberLayerBackdrop
import kotlinx.coroutines.launch
import kotlin.math.abs

/// Where a Space list is: Threads home, the whole screen; or a terminal's
/// sidebar, beside it or under it.
enum class ListPlace { HOME, PANEL }

/// The hosts the lists name, in the hosts list's order: the store's, and
/// on an emulator of a debug build the Mac it runs on ("This Mac").
fun listedHosts(context: Context, store: HostStore): List<Host> {
    val debuggable = (context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
    val emulator = Build.HARDWARE.contains("ranchu") || Build.HARDWARE.contains("goldfish") || Build.FINGERPRINT.contains("generic")
    val probe = if (debuggable && emulator) Host.probe(context).takeIf { it.user.isNotEmpty() } else null
    return store.hosts + listOfNotNull(probe?.copy(name = tr("thismac")))
}

/// The host whose Space the lists show: the one looked at last (a Space
/// of it picked, its terminal shown), else one whose connection is up,
/// else the first.
fun shownHost(entries: List<Host>): Host? {
    val last = AppSettings.shared.spaceHost
    return entries.firstOrNull { it.id == last }
        ?: entries.firstOrNull { Sessions.existing(it.id)?.listReady() == true }
        ?: entries.firstOrNull()
}

/// The last tree stays available while redialing. Only SessionState
/// decides whether the session is usable now.
internal fun TerminalModel.listReady() = connection.startsWith("pane ") && !(reconnecting && !autoReconnect)

/// The Space a host's lists show: the one on show in its App.
private fun TerminalModel.shownSpace(): TreeSpace? = tree?.spaces?.let { all -> all.firstOrNull { it.current } ?: all.firstOrNull() }

private data class DrawerSelection(val thread: String, val space: String, val unfold: String?)

private fun TreeView.drawerSelection(chat: TerminalModel.ChatTarget?, byRepo: Boolean): DrawerSelection? {
    val matches = chatPane == chat?.pane
    if (!matches && chat?.thread == null) return null
    for (space in spaces) for (project in space.projects) {
        val thread = project.threads.firstOrNull { if (matches) it.selected else it.id == chat?.thread } ?: continue
        val inRepo = byRepo && project.repo?.remote != null
        return DrawerSelection(thread.id, space.id, project.id.takeUnless { thread.pinned || inRepo })
    }
    return null
}

/// The threads the list shows: with the eye on, only the ones the Status
/// panel has something in -- an agent, a program saying how it is doing.
internal fun shownThread(thread: ThreadRow, agentsOnly: Boolean) = !agentsOnly || thread.agent

/// A project has its row unless agents only are shown and it has none.
internal fun listedProject(project: TreeProject, agentsOnly: Boolean) =
    !agentsOnly || project.threads.any { it.agent }

/// Every Space a swipe goes through, in the order the Space menu lists
/// them: host by host, the hosts whose connection is up. (One whose views
/// no list reads now still has its tree from when one did.)
private fun swipeOrder(entries: List<Host>): List<Pair<Host, String>> = entries.flatMap { host ->
    val model = Sessions.existing(host.id)?.takeIf { it.isConnected && !(it.reconnecting && !it.autoReconnect) }
        ?: return@flatMap emptyList()
    (model.tree?.spaces ?: emptyList()).map { host to it.id }
}

/// The threads of one Space -- of any host, picked at the list's head as
/// the desktop's Space menu picks one, or swiped to -- its pinned threads,
/// its projects and their threads, and what the desktop lists after them.
/// Threads home is this list, the whole screen; a terminal's sidebar is
/// this list again, beside the terminal or under it. A search looks
/// through every host's threads.
@Composable
fun SpaceList(
    place: ListPlace,
    store: HostStore,
    /// The host whose Space is shown.
    host: Host?,
    /// A thread (or its chat) is to be shown, on `host`, its model told
    /// already: the host's terminal comes up.
    onOpen: (Host) -> Unit,
    onSettings: () -> Unit,
    /// Threads home and the full-screen sidebar: the list of hosts.
    onHosts: (() -> Unit)? = null,
    /// A sidebar: back to Threads home.
    onBack: (() -> Unit)? = null,
    /// A sidebar: the host's editor.
    onEditHost: (() -> Unit)? = null,
    /// A sidebar: the overview's row, lit while it is up, and its tap.
    overview: Pair<Boolean, () -> Unit>? = null,
    /// A sidebar's drawer closes as something is picked.
    done: () -> Unit = {},
    /// The terminal on screen's own session: it reads its views already.
    inFront: TerminalModel? = null,
    /// A connected computer's Server Status: on Threads home from its ⋯
    /// menu, in a sidebar from a row under the overview's.
    onServerStatus: ((Host) -> Unit)? = null,
    drawerOpen: Boolean = false,
    /// A sidebar: a Space of another host was picked (or swiped to): that
    /// host's terminal, with its sidebar out.
    onSwitch: ((Host) -> Unit)? = null,
    /// A sidebar over the whole screen (`AppSettings.sidebarCover`): a
    /// swipe to the left is its screen's, which takes it back, so its
    /// Spaces are picked from the menu at its head, as on Threads home.
    coveredPage: Backdrop? = null,
    coverProgress: () -> Float = { 1f },
) {
    val context = LocalContext.current
    val dark = LocalChrome.current.dark
    val ground = listBackdrop(dark)
    val cover = coveredPage != null
    // Match iOS's CoverIn. The glass ground stays still, including
    // during the small rebound past the end of the spring.
    val still = cover && rememberReducedMotion()
    val chat = inFront?.chatWith
    // A selection can close the chat before the cover finishes leaving.
    val chatTravel = remember(cover) { cover && chat != null }
    val incoming = if (!cover) Modifier else sidebarIncoming(coverProgress, still, chatTravel)
    val barMotion = if (!cover) Modifier else sidebarBarMotion(coverProgress, still)
    // Over the whole screen the list leaves its translucent ground to the
    // layer under it, so it is only painted once.
    val coverGround = if (cover) ground.copy(alpha = COVER_GROUND) else ground
    val layerGround = if (cover) Color.Transparent else ground
    // The bars' bands fade into the ground as far as it is there.
    val edgeCover = if (cover) GlassLooks.EDGE_COVER * COVER_GROUND else GlassLooks.EDGE_COVER
    val settings = AppSettings.get(context)
    val entries = listedHosts(context, store)
    val model = host?.let { Sessions.existing(it.id) }
    val chatPane = chat?.pane
    var searching by rememberSaveable(place) { mutableStateOf(false) }
    var query by rememberSaveable(place) { mutableStateOf("") }
    val listLayer = rememberLayerBackdrop()
    val groundLayer = rememberLayerBackdrop()
    // Rows see the page through the ground. Buttons above the list see
    // both, including where no row is scrolling under them.
    val groundGlass = if (coveredPage != null) rememberCombinedBackdrop(coveredPage, groundLayer) else groundLayer
    val backdrop = if (cover) rememberCombinedBackdrop(groundGlass, listLayer) else listLayer
    val bars = WindowInsets.statusBars.asPaddingValues()
    val foot = WindowInsets.navigationBars.asPaddingValues()
    val allMachines = settings.homeView == "all"
    val byRepo = settings.byRepo && !searching && !allMachines
    // Threads home's view of every computer's projects by repository, in
    // place of a Space; a sidebar shows its Space, as ever.
    val reposView = place == ListPlace.HOME && byRepo && settings.homeView == "repos"
    RecordPage {
        when {
            place != ListPlace.HOME -> null
            searching -> PerformancePage.SEARCH
            reposView -> PerformancePage.REPOSITORIES
            else -> PerformancePage.THREADS
        }
    }
    // Folded projects, by id, the list over.
    val folded = remember { mutableStateListOf<String>() }
    val tree = inFront?.tree
    val active = remember(tree, chat, byRepo) { tree?.drawerSelection(chat, byRepo) }
    val chatThread = if (chat != null) active?.thread else null
    // Position the selection while the cover is entering, before release.
    val positioning = drawerOpen || (cover && chat != null)
    var centeredDrawer by remember(positioning, inFront, chatPane, chatThread) { mutableStateOf(false) }
    val seekingRow = positioning && !centeredDrawer && !searching
    val selection = active.takeIf { seekingRow }
    LaunchedEffect(selection, chatPane, drawerOpen, allMachines) {
        if (drawerOpen && inFront != null && selection != null && chatPane != null) {
            if (!allMachines && selection.space != inFront.shownSpace()?.id) inFront.setSpace(selection.space)
            selection.unfold?.let { folded.remove(projectKey(inFront, it)) }
        }
    }

    // Threads home reads every host's views, its rows on the screen or
    // not: the Space menu and a search name them all. A sidebar reads the
    // others' only while it looks at them (a search, the menu, the repos),
    // the terminal on show reading its own.
    var picking by remember { mutableStateOf(false) }
    val readAll = place == ListPlace.HOME || searching || picking || byRepo || allMachines
    for (listed in entries.mapNotNull { Sessions.existing(it.id) }) key(listed) {
        if (listed !== inFront && (readAll || listed === model)) {
            LaunchedEffect(listed) { keepViewsListed(listed) }
        }
        // A rename asked from a row's menu asks for the name here.
        NameAsk(listed)
    }
    LaunchedEffect(model) { model?.refreshViews() }

    fun pick(to: Host, spaceId: String?) {
        val session = Sessions.get(context, store, to)
        val down = !session.isConnected || (session.reconnecting && !session.autoReconnect)
        if (allMachines && spaceId == null) {
            if (down && !session.onItsWay()) session.connect()
            return
        }
        if (spaceId != null) session.setSpace(spaceId) else if (down) session.connect()
        if (place == ListPlace.PANEL && (to.id != host?.id || spaceId != session.shownSpace()?.id)) {
            session.preferChatOnEntry(spaceId)
        }
        settings.spaceHost = to.id
        // A sidebar's terminal goes with its Space to the other host.
        if (place == ListPlace.PANEL && to.id != host?.id) onSwitch?.invoke(to)
    }

    // A terminal comes to the front (a new thread, a window, one in a
    // repository's group): a chat over it goes.
    fun toTerminal(on: Host) {
        Sessions.existing(on.id)?.closeChat()
        onOpen(on)
    }

    // The first tap on an agent with a chat asks what such a tap opens.
    var chatAsk by remember { mutableStateOf<(() -> Unit)?>(null) }

    fun openRow(on: Host, session: TerminalModel, space: TreeSpace, project: TreeProject, thread: ThreadRow) {
        val chat = thread.chat
        if (chat != null && !settings.chatFirstAsked) {
            chatAsk = { openRow(on, session, space, project, thread) }
            return
        }
        if (settings.chatFirst && chat != null) {
            // Its agent's chat, over the terminal of the agent's pane; back
            // from it brings out the sidebar, as from the terminal. The
            // thread is read and recent all the same, as an opened one is.
            if (!space.current) session.setSpace(space.id)
            session.openChat(chat.pane, chat.agent, project.name + " · " + thread.name, thread.id)
        } else {
            // Its terminal, in front: a chat over it goes.
            session.closeChat()
            session.openThread(thread.id, space.id)
        }
        settings.spaceHost = on.id
        done()
        onOpen(on)
    }

    BoxWithConstraints(Modifier.fillMaxSize()) {
        // On a wide screen Threads home keeps to a readable width, in the
        // middle, as iOS's lists on an iPad.
        val extra = if (place == ListPlace.HOME) ((maxWidth - READABLE_WIDTH) / 2).coerceAtLeast(0.dp) else 0.dp
        Box(Modifier.matchParentSize().layerBackdrop(groundLayer).background(coverGround))

        // Swiped sideways, a sidebar's list goes to the Space before or
        // after the one on show, as the desktop's sidebar does: decided as
        // the touch sets off, plainly sideways, so a scroll stays a scroll.
        // Threads home stays put, as does a sidebar over the whole screen:
        // their Spaces are picked from the menu at their head.
        val spaceId = model?.shownSpace()?.id
        val shownKey = when {
            allMachines -> ALL_MACHINES_KEY
            reposView -> REPOS_KEY
            else -> (host?.id ?: "") + "/" + (spaceId ?: "")
        }
        var compactTitle by remember(shownKey) { mutableStateOf(false) }
        val order = if (allMachines) emptyList() else swipeOrder(entries)
        val at = order.indexOfFirst { it.first.id == host?.id && it.second == spaceId }
        val scope = rememberCoroutineScope()
        var drag by remember { androidx.compose.runtime.mutableFloatStateOf(0f) }
        // The spring back of the last swipe, stopped by the next one.
        var settle by remember { mutableStateOf<kotlinx.coroutines.Job?>(null) }
        val pickNow by androidx.compose.runtime.rememberUpdatedState<(Host, String?) -> Unit> { to, space -> pick(to, space) }
        val swipeAt = with(LocalDensity.current) { 64.dp.toPx() }
        val orderNow by androidx.compose.runtime.rememberUpdatedState(order)
        val atNow by androidx.compose.runtime.rememberUpdatedState(at)
        val swipe = Modifier.pointerInput(place) {
            awaitEachGesture {
                val down = awaitFirstDown(requireUnconsumed = false)
                var moved = androidx.compose.ui.geometry.Offset.Zero
                while (true) {
                    val change = awaitPointerEvent().changes.firstOrNull { it.id == down.id } ?: return@awaitEachGesture
                    if (!change.pressed || change.isConsumed) return@awaitEachGesture
                    moved += change.positionChange()
                    if (moved.getDistance() >= viewConfiguration.touchSlop * 2) {
                        if (abs(moved.x) < abs(moved.y) * 2f || orderNow.size < 2 || atNow < 0) return@awaitEachGesture
                        change.consume()
                        break
                    }
                }
                settle?.cancel()
                // Followed to its end by hand: the drag helpers give up on a
                // pointer whose first move was taken here.
                var dx = 0f
                while (true) {
                    val change = awaitPointerEvent().changes.firstOrNull { it.id == down.id } ?: break
                    if (!change.pressed) break
                    dx += change.positionChangeIgnoreConsumed().x
                    change.consume()
                    drag = dx / 3
                }
                val to = when {
                    dx <= -swipeAt -> atNow + 1
                    dx >= swipeAt -> atNow - 1
                    else -> -1
                }
                settle = scope.launch {
                    androidx.compose.animation.core.animate(drag, 0f, animationSpec = spring(dampingRatio = 0.8f, stiffness = 500f)) { at, _ -> drag = at }
                }
                orderNow.getOrNull(to)?.let { (toHost, toSpace) -> pickNow(toHost, toSpace) }
            }
        }

        AnimatedContent(
            targetState = shownKey,
            transitionSpec = {
                // The Space after the one left comes in from the right.
                val forward = order.indexOfFirst { (it.first.id + "/" + it.second) == targetState } >=
                    order.indexOfFirst { (it.first.id + "/" + it.second) == initialState }
                val spec = tween<androidx.compose.ui.unit.IntOffset>(320)
                (slideInHorizontally(spec) { if (forward) it / 3 else -it / 3 } + fadeIn(tween(240))) togetherWith
                    (slideOutHorizontally(spec) { if (forward) -it / 3 else it / 3 } + fadeOut(tween(200)))
            },
            modifier = Modifier.fillMaxSize().then(if (cover) incoming else if (allMachines || searching || place == ListPlace.HOME) Modifier else swipe)
                .graphicsLayer { translationX = drag },
            label = "space",
        ) { key ->
            val repos = key == REPOS_KEY
            val all = key == ALL_MACHINES_KEY
            val (keyHost, keySpace) = if (repos || all) "" to "" else key.split("/", limit = 2).let { it[0] to it.getOrElse(1) { "" } }
            val listHost = entries.firstOrNull { it.id == keyHost }
            val listModel = listHost?.let { Sessions.existing(it.id) }
            val listState = rememberLazyListState()
            if (key == shownKey && (place == ListPlace.HOME || cover)) {
                LaunchedEffect(listState) {
                    snapshotFlow { listState.firstVisibleItemIndex > 0 }.collect { compactTitle = it }
                }
            }
            val seeking = selection != null && key == shownKey && (all || chatPane == null || keySpace == selection.space)
            var viewport by remember { mutableStateOf<LayoutCoordinates?>(null) }
            var selectedRow by remember(seeking, selection) { mutableStateOf<LayoutCoordinates?>(null) }
            LaunchedEffect(seeking, selection, viewport, selectedRow) {
                val list = viewport ?: return@LaunchedEffect
                val row = selectedRow ?: return@LaunchedEffect
                if (seeking && list.isAttached && row.isAttached) {
                    val rowCenter = list.localPositionOf(row, Offset(0f, row.size.height / 2f)).y
                    listState.scrollBy(rowCenter - list.size.height / 2f)
                    centeredDrawer = true
                }
            }
            LazyColumn(
                Modifier.fillMaxSize().layerBackdrop(listLayer).background(layerGround)
                    .then(if (seeking) Modifier.onGloballyPositioned { viewport = it } else Modifier),
                state = listState,
                contentPadding = PaddingValues(
                    start = 10.dp + extra,
                    end = 10.dp + extra,
                    top = bars.calculateTopPadding() + 62.dp,
                    bottom = 88.dp + foot.calculateBottomPadding(),
                ),
            ) {
                item(key = "head") {
                    Column {
                        if (all && entries.isNotEmpty()) {
                            HomeTitle(tr("home.view.all"), null, null, panel = place == ListPlace.PANEL) { picking = true }
                        } else if (repos && entries.isNotEmpty()) {
                            HomeTitle(tr("home.view.repos"), tr("home.view.repos.all"), null) { picking = true }
                        } else if (listHost != null) {
                            HomeTitle(
                                listModel?.tree?.spaces?.firstOrNull { it.id == keySpace }?.name ?: listHost.display,
                                listHost.display,
                                listModel,
                                panel = place == ListPlace.PANEL,
                            ) { picking = true }
                        } else {
                            Box(Modifier.padding(top = 20.dp)) { HostsEmptyState { onHosts?.invoke() } }
                        }
                        AnimatedVisibility(searching, enter = fadeIn(), exit = fadeOut()) {
                            ListSearchField(query, groundGlass, dark) { query = it }
                        }
                    }
                }
                item(key = "list") {
                    CompositionLocalProvider(
                        LocalRowGlass provides groundGlass,
                        LocalSidebarSelection provides if (place == ListPlace.PANEL) SidebarSelection(inFront, active?.thread) else null,
                        LocalDrawerThreadModifier provides { rowModel, threadId ->
                            if (seeking && rowModel === inFront && threadId == selection.thread) Modifier.onGloballyPositioned { selectedRow = it }
                            else Modifier
                        },
                    ) {
                        Column {
                            when {
                                searching -> Found(entries, query, dark, ::openRow)
                                all && entries.isNotEmpty() -> {
                                    overview?.let { (on, tap) ->
                                        HomeRow(icon = "grid-2x2", title = tr("overview"), selected = on, onClick = tap)
                                    }
                                    if (place == ListPlace.PANEL && host != null && model?.isConnected == true &&
                                        settings.serverStatus && onServerStatus != null) {
                                        HomeRow(icon = "cpu", title = tr("monitor.title")) { onServerStatus(host) }
                                    }
                                    AllMachines(entries, dark, folded, connect = { pick(it, null) }, onOpen = {
                                        settings.spaceHost = it.id
                                        done()
                                        toTerminal(it)
                                    }, onRow = ::openRow)
                                }
                                // Every computer's projects by repository, then
                                // the rest, computer by computer.
                                repos && entries.isNotEmpty() -> {
                                    RepoGroups(entries, dark, ::toTerminal, ::openRow)
                                    OtherProjects(entries, dark, folded, onOpen = ::toTerminal, onRow = ::openRow, connect = { pick(it, null) })
                                }
                                listHost != null -> {
                                    // A sidebar's repositories are above its Space;
                                    // Threads home has a view of them of its own.
                                    val grouped = byRepo && place == ListPlace.PANEL
                                    if (grouped) RepoGroups(entries, dark, ::toTerminal, ::openRow)
                                    SpaceRows(
                                        host = listHost,
                                        model = listModel,
                                        spaceId = keySpace,
                                        dark = dark,
                                        folded = folded,
                                        skipGrouped = grouped,
                                        overview = overview,
                                        // The computer whose Space this is.
                                        serverStatus = if (place == ListPlace.PANEL) onServerStatus?.let { open -> { open(listHost) } } else null,
                                        onOpen = { done(); toTerminal(listHost) },
                                        onRow = ::openRow,
                                        connect = { pick(listHost, null) },
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }

        // On a dark page the cover has already dimmed what the glass
        // sees. Lift clear buttons off it, as on iOS.
        val tint = if (cover && dark) Color.White.copy(alpha = 0.14f) else null
        // The way back, the eye and the search, floating over the list:
        // what scrolls under them shows through, fading there.
        // The band is a layer behind the buttons, not drawn under them: the
        // library clips what it is drawn under to its bounds, and the
        // buttons' shadows ended in a line along the band's edge.
        Box(Modifier.fillMaxWidth().then(incoming)) {
            Box(Modifier.matchParentSize().progressiveBlur(listLayer, ground, top = true, cover = edgeCover))
            Row(
                Modifier
                    .fillMaxWidth()
                    .then(barMotion)
                    .padding(start = 14.dp + extra, end = 14.dp + extra, top = 6.dp + bars.calculateTopPadding(), bottom = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (onBack != null) ListCircle("chevron-left", tr("threads"), backdrop, dark, tint = tint) { onBack() }
                Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                    if ((place == ListPlace.HOME || cover) && host != null) {
                        CompactHomeTitle(
                            when {
                                allMachines -> tr("home.view.all")
                                reposView -> tr("home.view.repos")
                                else -> model?.shownSpace()?.name ?: host.display
                            },
                            visible = compactTitle && !searching,
                        ) { picking = true }
                    }
                }
                // Only the threads the Status panel has something in, or every
                // one; kept from one launch to the next. A search looks through
                // them all, and the eye narrows away as it fades.
                AnimatedVisibility(
                    !searching,
                    enter = fadeIn() + expandHorizontally(),
                    exit = fadeOut() + shrinkHorizontally(),
                ) {
                    Row {
                        ListCircle(
                            "eye",
                            tr(if (settings.agentsOnly) "home.agents.all" else "home.agents.only"),
                            backdrop,
                            dark,
                            tint = if (settings.agentsOnly) LeadBlue else tint,
                        ) { settings.agentsOnly = !settings.agentsOnly }
                        Spacer(Modifier.width(10.dp))
                    }
                }
                ListCircle(if (searching) "x" else "search", tr(if (searching) "cancel" else "search"), backdrop, dark, tint = tint) {
                    searching = !searching
                    if (!searching) query = ""
                }
            }
        }

        if (!searching) Box(Modifier.align(Alignment.BottomCenter).fillMaxWidth().then(incoming)) {
            Box(Modifier.matchParentSize().progressiveBlur(listLayer, ground, top = false, cover = edgeCover))
            Row(
                Modifier
                    .fillMaxWidth()
                    .then(barMotion)
                    // Clear of a large rounded screen corner too.
                    .padding(
                        start = 14.dp + extra,
                        end = 14.dp + extra,
                        top = 14.dp,
                        bottom = 20.dp + foot.calculateBottomPadding() +
                            if (place == ListPlace.HOME) cornerClearance(14.dp + extra, 24.dp, 20.dp + foot.calculateBottomPadding()) else 0.dp,
                    ),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                // A thread of its own in the Space on show (none in the view
                // of every computer's repositories: each group has its +).
                if (host != null && model?.listReady() == true && !reposView) {
                    Row(
                        Modifier
                            .height(50.dp)
                            .glass(backdrop, dark, CircleShape, tint = LeadBlue)
                            .clickable {
                                model.sideClick("new-thread")
                                settings.spaceHost = host.id
                                done()
                                toTerminal(host)
                            }
                            // The word on it is short; what it makes is said in full.
                            .clearAndSetSemantics {
                                contentDescription = tr("thread.new")
                                role = Role.Button
                            }
                            .padding(horizontal = 18.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        // On the blue, in either lightness.
                        DesktopIcon("square-pen", size = 20.dp, tint = Color.White)
                        Spacer(Modifier.width(8.dp))
                        Text(tr("thread.new.short"), color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 16.sp, maxLines = 1)
                    }
                }
                Spacer(Modifier.weight(1f))
                if (onHosts != null) {
                    ListCircle("server", tr("hosts"), backdrop, dark, size = 50, tint = tint, onClick = onHosts)
                    Spacer(Modifier.width(10.dp))
                }
                ListCircle("settings", tr("settings"), backdrop, dark, size = 50, tint = tint) { done(); onSettings() }
            }
        }
    }

    if (picking) {
        HomeViewSheet(
            entries = entries,
            shown = host,
            allShown = allMachines,
            reposShown = reposView,
            byRepo = place == ListPlace.HOME && settings.byRepo,
            panel = place == ListPlace.PANEL,
            onEditHost = onEditHost,
            dark = dark,
            onAll = { settings.homeView = "all" },
            onRepos = { settings.homeView = "repos" },
            onPick = { to, space ->
                if (allMachines && space != null || !allMachines && place == ListPlace.HOME) settings.homeView = ""
                pick(to, space)
            },
            onOpen = { done(); toTerminal(it) },
            onServerStatus = onServerStatus,
        ) { picking = false }
    }
    chatAsk?.let { again ->
        ChatFirstAsk(settings, onDismiss = { chatAsk = null }) {
            chatAsk = null
            again()
        }
    }
}

/// How much of the ground a sidebar over the whole screen keeps: the rest
/// is the screen under it, blurred. As on iOS.
internal const val COVER_GROUND = 0.4f

internal fun sidebarIncoming(
    progress: () -> Float, still: Boolean, chatTravel: Boolean = false, fromRight: Boolean = false,
) = Modifier.graphicsLayer {
    val travel = if (chatTravel) size.width / 2f else 44.dp.toPx()
    val offset = travel * (progress().coerceAtLeast(0f) - 1f)
    val limit = 8.dp.toPx()
    val x = when {
        still -> 0f
        offset > 0f -> limit * offset / (limit + offset)
        else -> offset
    }
    translationX = if (fromRight) -x else x
}

internal fun sidebarBarMotion(progress: () -> Float, still: Boolean) = Modifier.graphicsLayer {
    val t = ((progress() - 0.35f) / 0.65f).coerceIn(0f, 1f)
    alpha = t * t * (3f - 2f * t)
    scaleX = if (still) 1f else 0.88f + 0.12f * alpha
    scaleY = scaleX
}

/// Asked at the first tap on an agent a chat can be had with, on Threads or
/// in the Agents list: whether such a tap opens its chat or its terminal
/// from now on (`AppSettings.chatFirst`), and where that is changed after.
/// `then` goes on with the tap, as answered; put aside, nothing opens, and
/// the next such tap asks again.
@Composable
internal fun ChatFirstAsk(settings: AppSettings, onDismiss: () -> Unit, then: () -> Unit) {
    fun answer(chat: Boolean) {
        settings.chatFirst = chat
        settings.chatFirstAsked = true
        then()
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(tr("chat.ask.title")) },
        text = { Text(tr("chat.ask.body")) },
        confirmButton = { TextButton(onClick = { answer(true) }) { Text(tr("chat.ask.chat")) } },
        dismissButton = { TextButton(onClick = { answer(false) }) { Text(tr("chat.ask.terminal")) } },
    )
}

/// The key of Threads home's view of every computer's repositories, in
/// place of a host's Space.
private const val REPOS_KEY = "\u0000repos"
private const val ALL_MACHINES_KEY = "\u0000all"

/// Keep both sizes of the title plain. A press softens the lettering
/// without drawing a ripple behind it.
@Composable
private fun Modifier.viewPickerButton(enabled: Boolean = true, onClick: () -> Unit): Modifier {
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val opacity = animateFloatAsState(
        if (pressed) 0.6f else 1f,
        animationSpec = tween(if (pressed) 55 else 140),
        label = "view picker press",
    )
    return clickable(
        interactionSource = interactions,
        indication = null,
        enabled = enabled,
        role = Role.Button,
        onClickLabel = tr("home.view.pick"),
        onClick = onClick,
    ).graphicsLayer { alpha = opacity.value }
}

@Composable
private fun CompactHomeTitle(title: String, visible: Boolean, onClick: () -> Unit) {
    AnimatedVisibility(
        visible = visible,
        enter = fadeIn(tween(140, easing = LinearOutSlowInEasing)),
        exit = fadeOut(tween(110)),
    ) {
        Box(
            Modifier.heightIn(min = 44.dp)
                .viewPickerButton(enabled = visible, onClick = onClick)
                .padding(horizontal = 8.dp),
            contentAlignment = Alignment.CenterStart,
        ) {
            Text(
                title,
                color = MaterialTheme.colorScheme.onSurface,
                fontSize = 17.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

/// Threads home's head: what it shows, large -- a Space, or every
/// computer's projects by repository -- and under it where (the computer,
/// its dot saying how its connection is). A tap picks another
/// (`HomeViewSheet`).
@Composable
private fun HomeTitle(title: String, under: String?, model: TerminalModel?, panel: Boolean = false, onClick: () -> Unit) {
    val primary = MaterialTheme.colorScheme.onSurface
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    Box(Modifier.padding(start = 6.dp, end = 4.dp, top = 4.dp, bottom = 8.dp)) {
        Column(Modifier.clip(MaterialTheme.shapes.medium).viewPickerButton(onClick = onClick).padding(horizontal = 6.dp, vertical = 4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    title,
                    fontSize = if (panel) 24.sp else 30.sp,
                    fontWeight = FontWeight.Bold,
                    color = primary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
                Spacer(Modifier.width(6.dp))
                DesktopIcon("chevrons-up-down", size = 16.dp, tint = secondary)
            }
            if (under != null) Row(verticalAlignment = Alignment.CenterVertically) {
                if (model != null) {
                    if (model.onItsWay()) {
                        CircularProgressIndicator(Modifier.size(10.dp), strokeWidth = 1.5.dp, color = Color(0xFFFF9F0A))
                    } else {
                        Box(Modifier.size(8.dp).clip(CircleShape).background(hostDot(model)))
                    }
                    Spacer(Modifier.width(6.dp))
                }
                Text(under, fontSize = 14.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}

/// The shared home and sidebar picker. Home can show every computer's
/// projects by repository (while those are asked for), then each computer
/// with its Spaces -- the one on show ticked, a long press to rename or
/// delete one, and a new one at the end. A computer not connected says how
/// its connection stands, and a tap connects it; its connection's own
/// actions are behind the dots at its name.
///
/// As iOS's (`GlassSheet`): open to half the screen, it is glass over the
/// page; drawn up to the whole, it grows opaque.
@Composable
private fun HomeViewSheet(
    entries: List<Host>,
    shown: Host?,
    allShown: Boolean,
    reposShown: Boolean,
    panel: Boolean,
    onEditHost: (() -> Unit)?,
    byRepo: Boolean,
    dark: Boolean,
    onAll: () -> Unit,
    onRepos: () -> Unit,
    onPick: (Host, String?) -> Unit,
    /// A host's terminal, for its key to be trusted there.
    onOpen: (Host) -> Unit,
    /// A connected computer's Server Status page.
    onServerStatus: ((Host) -> Unit)?,
    onDismiss: () -> Unit,
) {
    val ink = MaterialTheme.colorScheme.onSurface
    val serverStatus = AppSettings.get(LocalContext.current).serverStatus
    RecordPage { PerformancePage.SPACE_PICKER }
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val card = sheetCard(dark)
    val sheet = rememberGlassSheetState()
    // Gone first, then what was picked: the list changes under no sheet.
    val then = { act: () -> Unit -> sheet.close(act) }
    // A Space to be deleted, asked about first: its threads' tabs close.
    var deleting by remember { mutableStateOf<Pair<TerminalModel, TreeSpace>?>(null) }
    GlassSheet(sheet, dark, onGone = onDismiss) {
        Text(
            tr("home.view.pick"),
            fontSize = 17.sp,
            fontWeight = FontWeight.SemiBold,
            color = ink,
            modifier = Modifier.align(Alignment.CenterHorizontally).padding(bottom = 12.dp).semantics { heading() },
        )
        ViewCard(card) {
            ViewRow("globe", tr("home.view.all"), null, allShown, ink, secondary) { then(onAll) }
            if (byRepo) {
                ViewRow("git-branch", tr("home.view.repos"), tr("home.view.repos.all"), reposShown, ink, secondary) { then(onRepos) }
            }
        }
        for (entry in entries) key(entry.id) {
            val session = Sessions.existing(entry.id)
            val ready = session?.listReady() == true
            val managing = panel && entry.id == shown?.id
            val up = session != null && session.isConnected && !(session.reconnecting && !session.autoReconnect)
            var menu by remember { mutableStateOf(false) }
            // The computer: its dot and name, how its connection stands,
            // and that connection's own actions.
            Row(
                Modifier.fillMaxWidth().padding(start = 28.dp, end = 16.dp, top = 18.dp, bottom = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(Modifier.size(8.dp).clip(CircleShape).background(hostDot(session)))
                Spacer(Modifier.width(8.dp))
                Text(entry.display, fontSize = 14.sp, fontWeight = FontWeight.SemiBold, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                if (session != null && (!managing || (up && serverStatus && onServerStatus != null))) {
                    Box {
                        Box(
                            Modifier.size(32.dp).clip(CircleShape).clickable(role = Role.Button) { menu = true },
                            contentAlignment = Alignment.Center,
                        ) {
                            DesktopIcon("ellipsis", size = 18.dp, tint = secondary)
                        }
                        AppMenu(expanded = menu, onDismissRequest = { menu = false }) {
                            if (up && serverStatus && onServerStatus != null) {
                                AppMenuItem(
                                    text = { Text(tr("monitor.title")) },
                                    leadingIcon = { MenuIcon("cpu") },
                                    onClick = {
                                        menu = false
                                        then { onServerStatus(entry) }
                                    },
                                )
                            }
                            if (!managing) AppMenuItem(
                                text = { Text(tr(if (up) "disconnect" else "reconnect")) },
                                leadingIcon = { MenuIcon(if (up) "power" else "rotate-ccw") },
                                onClick = {
                                    menu = false
                                    if (up) session.disconnect() else session.connect()
                                },
                            )
                        }
                    }
                }
            }
            ViewCard(card) {
                val spaces = session?.takeIf { ready }?.tree?.spaces
                if (session?.pendingHostKey != null) {
                    // Its key waits to be trusted, on its terminal's screen.
                    ViewRow("key-round", tr("hostkey.approve.title"), null, false, ink, secondary) { then { onOpen(entry) } }
                } else if (spaces == null && managing && session != null) {
                    Text(
                        tr(if (session.onItsWay()) "connecting" else "conn.disconnected"),
                        color = secondary,
                        modifier = Modifier.padding(16.dp),
                    )
                } else if (spaces == null) {
                    val word = when {
                        session?.onItsWay() == true -> tr("connecting")
                        session?.connection?.startsWith("failed") == true -> tr("reconnect")
                        else -> tr("connect")
                    }
                    ViewRow("link-2", word, null, false, ink, secondary) { then { onPick(entry, null) } }
                } else {
                    for (space in spaces) key(space.id) {
                        var actions by remember { mutableStateOf(false) }
                        Box {
                            ViewRow(
                                "layers",
                                space.name,
                                null,
                                !allShown && !reposShown && entry.id == shown?.id && space.current,
                                ink,
                                secondary,
                                onLongClick = { actions = true },
                            ) { then { onPick(entry, space.id) } }
                            AppMenu(expanded = actions, onDismissRequest = { actions = false }) {
                                AppMenuItem(
                                    text = { Text(tr("rename")) },
                                    leadingIcon = { MenuIcon("pencil") },
                                    onClick = {
                                        actions = false
                                        then { session.menuAction("rename-space:" + space.id) }
                                    },
                                )
                                if (spaces.size > 1) {
                                    AppMenuItem(
                                        text = { Text(tr("delete"), color = Color(0xFFFF453A)) },
                                        leadingIcon = { MenuIcon("trash-2", tint = Color(0xFFFF453A)) },
                                        onClick = {
                                            actions = false
                                            deleting = session to space
                                        },
                                    )
                                }
                            }
                        }
                    }
                    ViewRow("plus", tr("space.new"), null, false, ink, secondary) {
                        then {
                            session.menuAction("new-space")
                            onPick(entry, null)
                        }
                    }
                }
            }
        }
        if (panel && shown != null) {
            val session = Sessions.existing(shown.id)
            Text(
                shown.display,
                fontSize = 14.sp,
                fontWeight = FontWeight.SemiBold,
                color = secondary,
                modifier = Modifier.padding(start = 28.dp, top = 18.dp, bottom = 6.dp),
            )
            ViewCard(card) {
                if (session != null) {
                    val spaces = session.takeIf { it.listReady() }?.tree?.spaces.orEmpty()
                    spaces.firstOrNull { it.current }?.let { space ->
                        ViewRow("pencil", tr("rename"), null, false, ink, secondary) {
                            then { session.menuAction("rename-space:" + space.id) }
                        }
                        if (spaces.size > 1) {
                            val red = Color(0xFFFF453A)
                            ViewRow("trash-2", tr("delete"), null, false, red, red) { deleting = session to space }
                        }
                    }
                    val up = session.isConnected && !(session.reconnecting && !session.autoReconnect)
                    ViewRow(if (up) "power" else "rotate-ccw", tr(if (up) "disconnect" else "reconnect"), null, false, ink, secondary) {
                        then { if (up) session.disconnect() else session.connect() }
                    }
                }
                if (onEditHost != null && shown.id != Host.PROBE_ID) {
                    ViewRow("pencil", tr("edithost"), null, false, ink, secondary) { then(onEditHost) }
                }
            }
        }
    }
    deleting?.let { (session, space) ->
        AlertDialog(
            onDismissRequest = { deleting = null },
            title = { Text(tr("thread.delete.title", space.name)) },
            text = { Text(tr("space.delete.body")) },
            confirmButton = {
                TextButton(onClick = {
                    deleting = null
                    session.menuAction("delete-space:" + space.id)
                }) { Text(tr("delete"), color = Color(0xFFFF453A)) }
            },
            dismissButton = { TextButton(onClick = { deleting = null }) { Text(tr("cancel")) } },
        )
    }
}

/// A group of rows on the sheet, as a card.
@Composable
private fun ViewCard(card: Color, content: @Composable () -> Unit) {
    Column(Modifier.padding(horizontal = 16.dp).fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(card)) { content() }
}

/// A row of the sheet: its icon, its name and what it holds, a tick on the
/// one on show.
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun ViewRow(
    icon: String,
    title: String,
    under: String?,
    on: Boolean,
    ink: Color,
    secondary: Color,
    onLongClick: (() -> Unit)? = null,
    onClick: () -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .combinedClickable(onClick = onClick, onLongClick = onLongClick)
            .semantics { selected = on }
            .padding(horizontal = 16.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        DesktopIcon(icon, size = 18.dp, tint = secondary)
        Column(Modifier.weight(1f)) {
            Text(title, fontSize = 16.sp, color = ink, fontWeight = if (on) FontWeight.SemiBold else null, maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (under != null) Text(under, fontSize = 13.sp, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        Box(Modifier.size(20.dp), contentAlignment = Alignment.Center) {
            if (on) DesktopIcon("check", size = 18.dp, tint = LeadBlue)
        }
    }
}

/// Under every computer's repositories on Threads home: each connected
/// computer's projects in none (or in one with no remote), wherever its
/// Space, as their projects list them; a computer not connected, a tap
/// away from connecting.
@Composable
private fun OtherProjects(
    entries: List<Host>,
    dark: Boolean,
    folded: MutableList<String>,
    onOpen: (Host) -> Unit,
    onRow: (Host, TerminalModel, TreeSpace, TreeProject, ThreadRow) -> Unit,
    connect: (Host) -> Unit,
) {
    val agentsOnly = AppSettings.shared.agentsOnly
    for (host in entries) key("others:" + host.id) {
        val model = Sessions.existing(host.id)
        val rest = model?.takeIf { it.listReady() }?.tree?.spaces.orEmpty().flatMap { space ->
            space.projects.filter { it.repo?.remote == null && listedProject(it, agentsOnly) }.map { space to it }
        }
        if (model?.pendingHostKey != null) {
            // Its key waits to be trusted, on its terminal's screen.
            HomeRow(icon = "key-round", title = host.display + " · " + tr("hostkey.approve.title"), bold = true) { onOpen(host) }
        } else if (model == null || !model.listReady()) {
            HomeRow(
                icon = "link-2",
                title = host.display + " · " + tr(if (model?.onItsWay() == true) "connecting" else "host.notconnected"),
                dim = true,
            ) { connect(host) }
        } else if (rest.isNotEmpty()) {
            OtherProjectsOf(host, model, rest, dark, folded, agentsOnly, onOpen, onRow)
        }
    }
}

/// One computer's projects in no repository with a remote, under its name.
@Composable
private fun OtherProjectsOf(
    host: Host,
    model: TerminalModel,
    rest: List<Pair<TreeSpace, TreeProject>>,
    dark: Boolean,
    folded: MutableList<String>,
    agentsOnly: Boolean,
    onOpen: (Host) -> Unit,
    onRow: (Host, TerminalModel, TreeSpace, TreeProject, ThreadRow) -> Unit,
) {
    MachineHeading(host, model)
    for ((space, project) in rest) key(project.id) {
        ProjectItem(model, space, project, folded, dark, agentsOnly, { onOpen(host) }) { thread -> onRow(host, model, space, project, thread) }
    }
}

@Composable
private fun MachineHeading(host: Host, model: TerminalModel) {
    Row(
        Modifier.padding(start = 12.dp, end = 12.dp, top = 18.dp, bottom = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.size(7.dp).clip(CircleShape).background(hostDot(model)))
        Spacer(Modifier.width(7.dp))
        Text(host.display, fontSize = 14.sp, fontWeight = FontWeight.SemiBold, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
    }
}

private fun projectKey(model: TerminalModel, project: String) = model.host.id + "/" + project

/// Keep the store order, including each server's order of Spaces. Only a
/// tap within a Space should switch the server to it.
@Composable
private fun AllMachines(
    entries: List<Host>,
    dark: Boolean,
    folded: MutableList<String>,
    connect: (Host) -> Unit,
    onOpen: (Host) -> Unit,
    onRow: (Host, TerminalModel, TreeSpace, TreeProject, ThreadRow) -> Unit,
) {
    val agentsOnly = AppSettings.shared.agentsOnly
    val machines = entries.mapNotNull { host ->
        val model = Sessions.existing(host.id)
        val spaces = model?.takeIf { it.listReady() }?.tree?.spaces.orEmpty()
        val visible = if (!agentsOnly) spaces else spaces.filter { space ->
            space.projects.any { listedProject(it, true) } ||
                (space.current && model?.sidebar?.rows.orEmpty().any { it is SideRow.Window && it.agent })
        }
        if (agentsOnly && visible.isEmpty()) null else Triple(host, model, visible)
    }
    if (machines.isEmpty()) SectionTitle(tr("home.agents.none"))
    for ((host, model, spaces) in machines) key(host.id) {
        when {
            model?.pendingHostKey != null ->
                HomeRow(icon = "key-round", title = host.display + " · " + tr("hostkey.approve.title"), bold = true) { onOpen(host) }
            model == null || !model.listReady() -> {
                val label = if (model?.onItsWay() == true) "connecting" else "host.notconnected"
                HomeRow(icon = "link-2", title = host.display + " · " + tr(label), dim = true) { connect(host) }
            }
            else -> {
                MachineHeading(host, model)
                for (space in spaces) key(space.id) {
                    if (model.tree?.spaces.orEmpty().size > 1) SectionTitle(space.name)
                    SpaceRows(
                        host, model, space.id, dark, folded, skipGrouped = false,
                        includeTail = space.id == model.shownSpace()?.id,
                        overview = null, serverStatus = null,
                        onOpen = { onOpen(host) }, onRow = onRow, connect = { connect(host) },
                    )
                }
            }
        }
    }
}

/// A round glass button carrying one of the desktop's icons; `label` is
/// what a screen reader says for it.
@Composable
private fun ListCircle(
    icon: String,
    label: String,
    backdrop: Backdrop,
    dark: Boolean,
    size: Int = 44,
    /// A light wash over the dimmed page, or the accent for a button that is on.
    tint: Color? = null,
    onClick: () -> Unit,
) {
    Box(
        Modifier
            .size(size.dp)
            .glass(backdrop, dark, CircleShape, tint = tint)
            .clickable(role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        DesktopIcon(icon, size = if (size >= 50) 22.dp else 20.dp, tint = if (tint != null) Color.White else MaterialTheme.colorScheme.onSurface)
    }
}

/// The same fixed categories appear in the sidebar and the performance history.
internal enum class HostDot(val wire: String, val color: Color?) {
    UP("green", SessionState.CONNECTED.dot),
    WAITING("orange", SessionState.CONNECTING.dot),
    FAILED("red", Color(0xFFFF453A)),
    OFF("off", null),
}

internal fun TerminalModel.hostDotState(): HostDot = when {
    pendingHostKey != null -> HostDot.WAITING
    connection.startsWith("failed") -> HostDot.FAILED
    else -> when (SessionState.of(this)) {
        SessionState.CONNECTED -> HostDot.UP
        SessionState.CONNECTING -> HostDot.WAITING
        else -> HostDot.OFF
    }
}

@Composable
private fun hostDot(model: TerminalModel?): Color =
    model?.hostDotState()?.color ?: MaterialTheme.colorScheme.onSurface.copy(alpha = 0.25f)

/// On its way: dialling, redialling, or up and not ready yet.
private fun TerminalModel.onItsWay(): Boolean {
    val lost = reconnecting && !autoReconnect
    val ready = connection.startsWith("pane ") && !lost
    val redialing = reconnecting && autoReconnect
    return pendingHostKey == null && !lost && (redialing || (isConnected && !ready) || connection.contains("reconnect"))
}

/// The Space's rows: the overview (a sidebar's), its pinned threads, its
/// projects and their threads, and what the desktop lists after them --
/// archived projects, windows no thread claims. A host not connected says
/// how its connection stands instead.
@Composable
private fun SpaceRows(
    host: Host,
    model: TerminalModel?,
    spaceId: String,
    dark: Boolean,
    folded: MutableList<String>,
    skipGrouped: Boolean,
    includeTail: Boolean = true,
    overview: Pair<Boolean, () -> Unit>?,
    /// A sidebar: this computer's Server Status, a row under the
    /// overview's while it is connected and the page is not turned off.
    serverStatus: (() -> Unit)?,
    onOpen: () -> Unit,
    onRow: (Host, TerminalModel, TreeSpace, TreeProject, ThreadRow) -> Unit,
    connect: () -> Unit,
) {
    val agentsOnly = AppSettings.shared.agentsOnly
    if (model == null) {
        HomeRow(icon = "link-2", title = tr("connect"), dim = true, onClick = connect)
        return
    }
    val lost = model.reconnecting && !model.autoReconnect
    when {
        // The key is shown, and trusted or not, on its screen.
        model.pendingHostKey != null -> {
            HomeRow(icon = "key-round", title = tr("hostkey.approve.title"), bold = true, onClick = onOpen)
            return
        }
        !model.listReady() && model.onItsWay() -> {
            HomeRow(icon = "link-2", title = tr("connecting"), dim = true, onClick = {})
            return
        }
        !model.listReady() || lost -> {
            HomeRow(icon = "rotate-ccw", title = tr("reconnect"), dim = true, onClick = { model.connect() })
            return
        }
    }
    val space = model.tree?.spaces?.firstOrNull { it.id == spaceId } ?: model.shownSpace()
    overview?.let { (on, tap) -> HomeRow(icon = "grid-2x2", title = tr("overview"), selected = on, onClick = tap) }
    if (serverStatus != null && AppSettings.shared.serverStatus && model.isConnected) {
        HomeRow(icon = "cpu", title = tr("monitor.title"), onClick = serverStatus)
    }
    if (space == null) return
    // With projects by repository, the ones in a repository are listed in
    // theirs, above, and only the rest here.
    fun listedHere(project: TreeProject) = listedProject(project, agentsOnly) && !(skipGrouped && project.repo?.remote != null)

    // Projects and their threads put in another order by hand, the
    // desktop's way: each among its own siblings.
    val scope = rememberCoroutineScope()
    val view = LocalView.current
    val reorder = remember(model) { Reorder(model, scope, view) }
    reorder.siblings = { kind, id ->
        when (kind) {
            "project" -> {
                val all = reorder.ordered("p:" + space.id, space.projects) { it.id }
                all.filter { listedHere(it) }.map { it.id } to all.map { it.id }
            }
            "thread" -> space.projects.firstOrNull { p -> p.threads.any { it.id == id } }?.let { project ->
                val all = reorder.ordered("t:" + project.id, project.threads.filter { !it.pinned }) { it.id }
                all.filter { shownThread(it, agentsOnly) }.map { it.id } to all.map { it.id }
            }
            else -> null
        }
    }
    val density = LocalDensity.current
    val topBar = WindowInsets.statusBars.getTop(density)
    val bottomBar = WindowInsets.navigationBars.getBottom(density)
    reorder.edges = with(density) {
        // The bars over the list (`SpaceList`'s padding), and room to aim.
        Reorder.Edges(topBar + 62.dp.toPx(), bottomBar + 88.dp.toPx(), 56.dp.toPx(), 900.dp.toPx())
    }
    Box(reorder.area()) {
        Column {
            // As the desktop pins them: they leave their projects' lists. A
            // repository's are in its group, above, with the rest of its threads.
            val pinned = space.projects
                .filter { !(skipGrouped && it.repo?.remote != null) }
                .flatMap { project -> project.threads.filter { it.pinned }.map { project to it } }
            Shown(pinned.any { shownThread(it.second, agentsOnly) }) {
                SectionTitle(tr("pinned"))
                for ((project, thread) in pinned) key("pin:" + thread.id) {
                    Shown(shownThread(thread, agentsOnly)) {
                        ThreadItem(model, thread, 0, dark, project.name) { onRow(host, model, space, project, thread) }
                    }
                }
            }

            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.weight(1f)) { SectionTitle(tr("workspaces")) }
                Box(
                    Modifier.size(36.dp).clip(CircleShape).clickable {
                        if (!space.current) model.setSpace(space.id)
                        model.sideClick("new-project")
                    },
                    contentAlignment = Alignment.Center,
                ) {
                    DesktopIcon("project-add", size = 18.dp, tint = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
            // Each row's showing is its own, kept by its id: a row added or gone
            // elsewhere in the list does not play another's fold.
            for (project in reorder.ordered("p:" + space.id, space.projects) { it.id }) key(project.id) {
                Shown(listedHere(project)) {
                    ProjectItem(model, space, project, folded, dark, agentsOnly, onOpen, reorder) { thread -> onRow(host, model, space, project, thread) }
                }
            }
            if (includeTail) TailRows(model, agentsOnly, onOpen)

            val windows = if (includeTail) model.sidebar?.rows.orEmpty().filterIsInstance<SideRow.Window>() else emptyList()
            val none = space.projects.none { listedHere(it) } && (if (agentsOnly) windows.none { it.agent } else windows.isEmpty())
            // Only when the groups do list one of them: with the eye on, a
            // repository's projects without agents are in neither place.
            val above = skipGrouped && space.projects.any { it.repo?.remote != null && listedProject(it, agentsOnly) }
            if (none) {
                Text(
                    tr(if (above) "home.repos.above" else if (agentsOnly) "home.agents.none" else "overview.none"),
                    fontSize = 14.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                )
            }
        }
        ReorderGhost(reorder, model, space, dark)
    }
}

@Composable
private fun SectionTitle(text: String) {
    Text(
        text,
        fontSize = 14.sp,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.padding(start = 12.dp, end = 12.dp, top = 16.dp, bottom = 2.dp),
    )
}

/// Rows that come and go with the eye in the bar: folding up and fading,
/// what is under them closing up.
@Composable
internal fun Shown(visible: Boolean, content: @Composable () -> Unit) {
    AnimatedVisibility(
        visible,
        enter = expandVertically() + fadeIn(),
        exit = shrinkVertically() + fadeOut(),
    ) { Column { content() } }
}

@Composable
private fun ProjectItem(
    model: TerminalModel,
    space: TreeSpace,
    project: TreeProject,
    folded: MutableList<String>,
    dark: Boolean,
    agentsOnly: Boolean,
    onOpen: () -> Unit,
    /// Its Space's list, where it and its threads can be moved by hand.
    reorder: Reorder? = null,
    onThread: (ThreadRow) -> Unit,
) {
    val key = projectKey(model, project.id)
    val isFolded = key in folded
    var menu by remember(project.id) { mutableStateOf(false) }
    val group = "p:" + space.id
    // Picked up, its menu goes and its threads fold away under it.
    val carried = reorder?.isCarried("project", project.id) == true
    LaunchedEffect(carried) { if (carried) menu = false }
    if (reorder != null) DisposableEffect(reorder, project.id) { onDispose { reorder.forget("project", project.id) } }
    Column(if (reorder != null) reorder.block(project.id, group) else Modifier) {
        Box(if (reorder != null) reorder.row("project", project.id, group) else Modifier) {
            HomeRow(
                icon = if (isFolded) "folder" else "folder-open",
                title = project.name,
                dim = true,
                trailing = {
                    Box(
                        Modifier.size(32.dp).clip(CircleShape).clickable {
                            model.setSpace(space.id)
                            model.sideClick("new-thread", project.id)
                            onOpen()
                        },
                        contentAlignment = Alignment.Center,
                    ) {
                        DesktopIcon("circle-plus", size = 18.dp, tint = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                },
                onLongClick = { menu = true },
                rowModifier = reorder?.moves("project", project.id, group) ?: Modifier,
            ) {
                if (isFolded) folded.remove(key) else folded.add(key)
            }
            AppContextMenu(model, "project", project.id, expanded = menu && !carried, onDismiss = { menu = false })
        }
        if (!isFolded && !carried) {
            // Under the project's name, not stepped in: the desktop's rows all
            // start at one edge. Pinned threads are above, in their own list.
            val threads = reorder?.ordered("t:" + project.id, project.threads) { it.id } ?: project.threads
            for (thread in threads) key(thread.id) {
                Shown(shownThread(thread, agentsOnly) && !thread.pinned) {
                    ThreadItem(model, thread, 0, dark, null, reorder?.takeIf { !thread.pinned }?.let { it to "t:" + project.id }) { onThread(thread) }
                }
            }
        }
    }
}

// A repository group can contain selected rows from several hosts.
private val LocalDrawerThreadModifier = compositionLocalOf<(TerminalModel, String) -> Modifier> { { _, _ -> Modifier } }

private data class SidebarSelection(val host: TerminalModel?, val id: String?)
private val LocalSidebarSelection = compositionLocalOf<SidebarSelection?> { null }

@Composable
private fun ThreadRow.selectedInList(model: TerminalModel): Boolean =
    LocalSidebarSelection.current?.let { it.host === model && it.id == id }
        ?: (selected && model.tree?.chatPane == model.chatWith?.pane)

@Composable
private fun ThreadItem(
    model: TerminalModel,
    thread: ThreadRow,
    depth: Int,
    dark: Boolean,
    subtitle: String?,
    /// Its project's list and the group of its siblings there, where it
    /// can be moved by hand.
    reorder: Pair<Reorder, String>? = null,
    onClick: () -> Unit,
) {
    var menu by remember(thread.id) { mutableStateOf(false) }
    // Picked up, its menu goes.
    val carried = reorder?.first?.isCarried("thread", thread.id) == true
    LaunchedEffect(carried) { if (carried) menu = false }
    if (reorder != null) DisposableEffect(reorder.first, thread.id) { onDispose { reorder.first.forget("thread", thread.id) } }
    val movable = reorder?.let { (list, group) -> list.row("thread", thread.id, group) } ?: Modifier
    val selected = thread.selectedInList(model)
    Box((if (selected) LocalDrawerThreadModifier.current(model, thread.id) else Modifier).then(movable)) {
        HomeRow(
            lead = { ThreadCards(model.core, thread.icons, 30.dp, dark) },
            mark = { ThreadMark(thread.markStatus, thread.markDot(selected), thread.live, 9.dp, dark) },
            title = thread.name,
            subtitle = subtitle,
            depth = depth,
            dim = !thread.live,
            selected = selected,
            onLongClick = { menu = true },
            rowModifier = reorder?.let { (list, group) -> list.moves("thread", thread.id, group) } ?: Modifier,
            onClick = onClick,
        )
        AppContextMenu(model, "thread", thread.id, expanded = menu && !carried, onDismiss = { menu = false })
    }
}

/// The row in the hand, over the list where the finger has it: lifted off
/// it, on a card of its own; its place in the list a gap.
@Composable
private fun ReorderGhost(reorder: Reorder, model: TerminalModel, space: TreeSpace, dark: Boolean) {
    val held = reorder.carried ?: return
    val box = reorder.ghost
    val density = LocalDensity.current
    val card = if (dark) Color(0xFF2C2C2E) else Color.White
    val shape = RoundedCornerShape(22.dp)
    Box(
        Modifier
            .offset { androidx.compose.ui.unit.IntOffset(box.left.toInt(), reorder.ghostY.toInt()) }
            .requiredSize(with(density) { box.width.toDp() }, with(density) { box.height.toDp() })
            .zIndex(1f)
            .graphicsLayer {
                scaleX = 1.02f
                scaleY = 1.02f
            }
            .shadow(10.dp, shape)
            .background(card, shape),
    ) {
        when (held.kind) {
            "project" -> space.projects.firstOrNull { it.id == held.id }?.let { project ->
                HomeRow(icon = "folder", title = project.name, dim = true) {}
            }
            "thread" -> space.projects.firstNotNullOfOrNull { p -> p.threads.firstOrNull { it.id == held.id } }?.let { thread ->
                HomeRow(
                    lead = { ThreadCards(model.core, thread.icons, 30.dp, dark) },
                    mark = { ThreadMark(thread.markStatus, thread.markDot(thread.selectedInList(model)), thread.live, 9.dp, dark) },
                    title = thread.name,
                    dim = !thread.live,
                ) {}
            }
        }
    }
}

/// What the desktop lists after the tree: archived projects of the Space
/// on show, and windows no thread claims (with the eye on, the ones an
/// agent runs in).
@Composable
private fun TailRows(model: TerminalModel, agentsOnly: Boolean, onOpen: () -> Unit) {
    val rows = model.sidebar?.rows ?: emptyList()
    val tail = rows.dropWhile { it !is SideRow.Archived && it !is SideRow.Others }
    val anyWindow = tail.any { it is SideRow.Window && (!agentsOnly || it.agent) }
    for (row in tail) {
        when (row) {
            // The label carries the count.
            is SideRow.Archived -> if (!agentsOnly) {
                HomeRow(icon = "archive", title = row.label, dim = true, chevron = row.open) {
                    model.sideClick("toggle-archived", flag = !row.open)
                }
            }
            is SideRow.Project -> if (row.archived && !agentsOnly) key("archived:" + row.id) {
                var menu by remember(row.id) { mutableStateOf(false) }
                Box {
                    HomeRow(icon = "folder", title = row.name, depth = 1, dim = true, onLongClick = { menu = true }) {}
                    AppContextMenu(model, "archived-project", row.id, expanded = menu, onDismiss = { menu = false })
                }
            }
            is SideRow.Others -> if (anyWindow) SectionTitle(tr("otherwindows"))
            is SideRow.Window -> if (!agentsOnly || row.agent) key("window:" + row.id) {
                HomeRow(
                    icon = "app-window",
                    title = row.title.ifEmpty { tr("window.n", row.id) },
                    selected = row.selected,
                ) {
                    model.sideClick("window", row.id.toString())
                    onOpen()
                }
            }
            else -> {}
        }
    }
}

/// Every host's threads whose names hold the query, under the host's name,
/// each with the project it is in; a host with none says nothing.
@Composable
private fun Found(
    entries: List<Host>,
    query: String,
    dark: Boolean,
    onRow: (Host, TerminalModel, TreeSpace, TreeProject, ThreadRow) -> Unit,
) {
    val needle = query.trim().lowercase()
    var any = false
    for (host in entries) {
        val model = Sessions.existing(host.id)?.takeIf { it.listReady() } ?: continue
        val hits = (model.tree?.spaces ?: emptyList()).flatMap { space ->
            space.projects.flatMap { project ->
                project.threads.filter { needle.isEmpty() || it.name.lowercase().contains(needle) }.map { Triple(space, project, it) }
            }
        }
        if (hits.isEmpty()) continue
        any = true
        Text(
            host.display,
            fontSize = 14.sp,
            fontWeight = FontWeight.SemiBold,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(start = 12.dp, end = 12.dp, top = 14.dp, bottom = 2.dp),
        )
        for ((space, project, thread) in hits) key(host.id + "/" + thread.id) {
            ThreadItem(model, thread, 0, dark, listOf(space.name, project.name).joinToString(" · ")) {
                onRow(host, model, space, project, thread)
            }
        }
    }
    if (!any) {
        Text(tr("thread.find.none"), fontSize = 14.sp, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(12.dp))
    }
}

@Composable
private fun ListSearchField(query: String, glass: Backdrop, dark: Boolean, onChange: (String) -> Unit) {
    val focus = remember { androidx.compose.ui.focus.FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    Row(
        Modifier
            .padding(start = 4.dp, end = 4.dp, bottom = 8.dp)
            .fillMaxWidth()
            .height(40.dp)
            .glass(glass, dark, CircleShape)
            .padding(horizontal = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        DesktopIcon("search", size = 18.dp, tint = MaterialTheme.colorScheme.onSurfaceVariant)
        Spacer(Modifier.width(8.dp))
        Box(Modifier.weight(1f)) {
            if (query.isEmpty()) {
                Text(tr("thread.find"), color = MaterialTheme.colorScheme.onSurfaceVariant, fontSize = 16.sp, maxLines = 1)
            }
            androidx.compose.foundation.text.BasicTextField(
                value = query,
                onValueChange = onChange,
                singleLine = true,
                textStyle = androidx.compose.ui.text.TextStyle(color = MaterialTheme.colorScheme.onSurface, fontSize = 16.sp),
                cursorBrush = androidx.compose.ui.graphics.SolidColor(MaterialTheme.colorScheme.onSurface),
                keyboardOptions = androidx.compose.foundation.text.KeyboardOptions(
                    capitalization = androidx.compose.ui.text.input.KeyboardCapitalization.None,
                    autoCorrectEnabled = false,
                    imeAction = androidx.compose.ui.text.input.ImeAction.Search,
                ),
                modifier = Modifier.fillMaxWidth().focusRequester(focus),
            )
        }
    }
}

/// How many parts of the app read a host's views now -- its rows in a
/// list, the repository groups showing its projects -- so that one going
/// does not stop the views another still shows. Main thread only.
private val listHolds = HashMap<TerminalModel, Int>()

/// Keep `model`'s views read while this part of the list shows them, and
/// read as the core says they changed (`TerminalModel.setViewsListed`):
/// from the first part that reads them to the last.
internal suspend fun keepViewsListed(model: TerminalModel) {
    listHolds[model] = (listHolds[model] ?: 0) + 1
    try {
        if (listHolds[model] == 1) model.setViewsListed(true)
        kotlinx.coroutines.awaitCancellation()
    } finally {
        val left = (listHolds[model] ?: 1) - 1
        if (left > 0) {
            listHolds[model] = left
        } else {
            listHolds.remove(model)
            model.setViewsListed(false)
        }
    }
}

/// A project of one host in a repository's group: that host's copy.
private data class RepoCopy(
    val host: Host,
    val model: TerminalModel,
    val space: TreeSpace,
    val project: TreeProject,
    val branch: String?,
)

/// Every connected host's projects that are in a repository with a remote,
/// put together by repository: its name, then the threads of all its
/// copies. The group is the project, so which computer a thread is on is not
/// said -- unless that computer's connection is down -- and its branch only
/// when the group's threads are on more than one. A host not connected yet
/// has its projects here once it is.
@Composable
private fun RepoGroups(
    entries: List<Host>,
    dark: Boolean,
    onOpen: (Host) -> Unit,
    onRow: (Host, TerminalModel, TreeSpace, TreeProject, ThreadRow) -> Unit,
) {
    val agentsOnly = AppSettings.shared.agentsOnly
    val hosts = entries.mapNotNull { host -> Sessions.existing(host.id)?.takeIf { it.listReady() }?.let { host to it } }
    val projects = hosts.flatMap { (host, model) ->
        (model.tree?.spaces ?: emptyList()).flatMap { space ->
            space.projects.mapNotNull { project ->
                val repo = project.repo ?: return@mapNotNull null
                val remote = repo.remote ?: return@mapNotNull null
                RepoProject(host.id, space.id, project.id, remote, repo.branch, repo.worktree)
            }
        }
    }
    val groups = remember(projects) { repoGroups(projects) }
    for (group in groups) key("repo:" + group.remote.lowercase()) {
        val copies = group.projects.mapNotNull { at ->
            val (host, model) = hosts.firstOrNull { it.first.id == at.host } ?: return@mapNotNull null
            val space = model.tree?.spaces?.firstOrNull { it.id == at.space } ?: return@mapNotNull null
            val project = space.projects.firstOrNull { it.id == at.project } ?: return@mapNotNull null
            RepoCopy(host, model, space, project, at.branch)
        }
        val sayBranch = copies
            .filter { copy -> copy.project.threads.any { shownThread(it, agentsOnly) } }
            .mapTo(HashSet()) { it.branch }
            .size > 1
        // Its owner, not where it is hosted, unless asked for or the
        // host is what tells it from another.
        val under = if (AppSettings.shared.repoHost || group.hostNeeded) group.remote else group.owner.ifEmpty { null }
        Shown(copies.any { listedProject(it.project, agentsOnly) }) {
            RepoTitle(group.name, under, copies, onOpen)
            for (copy in copies) for (thread in copy.project.threads) key(copy.host.id + "/" + thread.id) {
                val subtitle = listOfNotNull(
                    if (copy.model.reconnecting) copy.host.display + " " + tr("offline") else null,
                    copy.branch.takeIf { sayBranch },
                ).joinToString(" · ").ifEmpty { null }
                Shown(shownThread(thread, agentsOnly)) {
                    ThreadItem(copy.model, thread, 0, dark, subtitle) { onRow(copy.host, copy.model, copy.space, copy.project, thread) }
                }
            }
        }
    }
}

/// A repository's name, the group's root, with whose it is under it, and
/// the + that starts a thread in it: in its one copy, or in the one picked
/// from a menu -- the only place a computer is named.
@Composable
private fun RepoTitle(name: String, under: String?, copies: List<RepoCopy>, onOpen: (Host) -> Unit) {
    var menu by remember { mutableStateOf(false) }
    fun start(copy: RepoCopy) {
        copy.model.setSpace(copy.space.id)
        copy.model.sideClick("new-thread", copy.project.id)
        AppSettings.shared.spaceHost = copy.host.id
        onOpen(copy.host)
    }
    Row(
        Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, top = 18.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(
                name,
                fontSize = 20.sp,
                fontWeight = FontWeight.Bold,
                color = MaterialTheme.colorScheme.onSurface,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (under != null) {
                Text(
                    under,
                    fontSize = 12.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        Box {
            Box(
                Modifier.size(32.dp).clip(CircleShape).clickable {
                    if (copies.size == 1) start(copies[0]) else menu = true
                },
                contentAlignment = Alignment.Center,
            ) {
                DesktopIcon("circle-plus", size = 18.dp, tint = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            AppMenu(expanded = menu, onDismissRequest = { menu = false }) {
                for (copy in copies) AppMenuItem(
                    text = { Text(listOfNotNull(copy.host.display, copy.branch).joinToString(" · ")) },
                    leadingIcon = { MenuIcon("git-branch") },
                    onClick = {
                        menu = false
                        start(copy)
                    },
                )
            }
        }
    }
}
