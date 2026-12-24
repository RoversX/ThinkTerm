package com.roversx.thinkterm

import android.os.Build
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandHorizontally
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkHorizontally
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.isSystemInDarkTheme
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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import com.roversx.thinkterm.core.RepoProject
import com.roversx.thinkterm.core.repoGroups
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.kyant.backdrop.backdrops.layerBackdrop
import com.kyant.backdrop.backdrops.rememberLayerBackdrop
import kotlinx.coroutines.delay

/// The ground of the app's own lists -- the threads, the sidebar -- in the
/// system's lightness, as iOS's `chromeBackdrop`.
fun listBackdrop(dark: Boolean) = if (dark) Color(0xFF121212) else Color(0xFFF2F2F2)

/// The widest a list runs on a wide screen: wider, it keeps to the middle.
val READABLE_WIDTH = 720.dp

/// The blue of the one button that leads (New Thread), in either lightness.
val LeadBlue = Color(0xFF0A84FF)

/// Where the app opens: the threads of one Space, of any of the hosts --
/// the Space on show picked at the list's head, as the desktop's Space
/// menu picks it, or swiped to -- the same list a terminal's sidebar is.
/// A thread tapped opens its host's terminal on it; a host this phone has
/// been in before is connected to as the screen comes up, and one it has
/// not waits for a tap. From ios/Sources/ThreadsHome.swift.
@Composable
fun ThreadsHome(
    store: HostStore,
    onOpen: (Host) -> Unit,
    onHosts: () -> Unit,
    onSettings: () -> Unit,
    /// A connected computer's Server Status, from its menu.
    onServerStatus: (Host) -> Unit = {},
) {
    val context = LocalContext.current
    val entries = listedHosts(context, store)
    // Populate threads on arrival for known hosts that allow automatic connections.
    LaunchedEffect(Unit) {
        for (host in entries) {
            if (Sessions.existing(host.id) != null) continue
            if (!host.autoConnect || (host.id != Host.PROBE_ID && host.lastConnected == null)) continue
            Sessions.get(context, store, host).connect()
        }
    }
    val dark = isSystemInDarkTheme()
    CompositionLocalProvider(LocalChrome provides Chrome(dark = dark)) {
        SpaceList(
            place = ListPlace.HOME,
            store = store,
            host = shownHost(entries),
            onOpen = onOpen,
            onSettings = onSettings,
            onHosts = onHosts,
            onServerStatus = onServerStatus,
        )
    }
}

/// A row as the desktop's sidebar draws it: an icon (or a thread's cards),
/// the title, and at the end a thread's mark or a button of its own.
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun HomeRow(
    icon: String? = null,
    lead: (@Composable () -> Unit)? = null,
    mark: (@Composable () -> Unit)? = null,
    title: String,
    subtitle: String? = null,
    depth: Int = 0,
    bold: Boolean = false,
    dim: Boolean = false,
    selected: Boolean = false,
    /// Unfolded (true), folded (false), or nothing to fold (null).
    chevron: Boolean? = null,
    trailing: (@Composable () -> Unit)? = null,
    /// An agent's summary, progress and sub-tasks under the machine name.
    below: (@Composable () -> Unit)? = null,
    onLongClick: (() -> Unit)? = null,
    /// More for the row's own node, after its click: what a screen reader
    /// can do with it besides.
    rowModifier: Modifier = Modifier,
    /// The agent column uses tighter text and gaps with the same tap height.
    compact: Boolean = false,
    titleColor: Color? = null,
    onClick: () -> Unit,
) {
    val primary = MaterialTheme.colorScheme.onSurface
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val rowGlass = LocalRowGlass.current
    val detailed = below != null
    val pill = when {
        !selected -> Modifier
        rowGlass != null -> Modifier.glass(rowGlass, MaterialTheme.colorScheme.surface.luminance() < 0.5f, CircleShape)
        else -> Modifier
            .background(primary.copy(alpha = 0.13f), CircleShape)
            .border(1.dp, primary.copy(alpha = 0.1f), CircleShape)
    }
    // Let the text set its own height inside the row's tap target.
    Row(
        Modifier.fillMaxWidth().heightIn(min = 44.dp).then(pill)
            .combinedClickable(onClick = onClick, onLongClick = onLongClick).then(rowModifier)
            .padding(start = ((if (compact) 8 else 12) + depth * 18).dp, end = if (compact) 2.dp else 10.dp),
        verticalAlignment = if (detailed) Alignment.Top else Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(if (compact) 8.dp else 12.dp),
    ) {
        when {
            lead != null && detailed -> Box(Modifier.height(44.dp), contentAlignment = Alignment.Center) { lead() }
            lead != null -> lead()
            icon != null -> Box(Modifier.width(24.dp), contentAlignment = Alignment.Center) {
                DesktopIcon(icon, tint = secondary)
            }
        }
        Column(
            Modifier.weight(1f).padding(vertical = if (!detailed) 0.dp else if (compact) 4.dp else 5.dp),
            verticalArrangement = Arrangement.spacedBy(if (compact) (-1.5).dp else 1.dp),
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(if (compact) (-3).dp else 0.dp)) {
                Text(
                    title,
                    fontSize = if (compact) 15.sp else 16.sp,
                    lineHeight = if (compact) 18.sp else TextUnit.Unspecified,
                    fontWeight = if (bold || lead != null) FontWeight.SemiBold else FontWeight.Normal,
                    color = titleColor ?: if (dim) secondary else primary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (subtitle != null) {
                    Text(subtitle, fontSize = if (compact) 12.sp else 13.sp,
                        lineHeight = if (compact) 15.sp else TextUnit.Unspecified,
                        color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
            if (below != null) below()
        }
        if (trailing != null) CompositionLocalProvider(LocalContentColor provides secondary) { trailing() }
        if (mark != null) Box(Modifier.padding(end = 4.dp)) { mark() }
        if (chevron != null) {
            DesktopIcon("chevron-right", size = 14.dp, tint = secondary, modifier = Modifier.rotate(if (chevron) 90f else 0f))
        }
    }
}
