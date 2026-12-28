package com.roversx.thinkterm

import android.view.View
import android.view.ViewTreeObserver
import android.view.WindowManager
import androidx.compose.animation.core.MutableTransitionState
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.rememberTransition
import androidx.compose.foundation.border
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Check
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.LocalRippleConfiguration
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.MenuDefaults
import androidx.compose.material3.ProvideTextStyle
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupProperties

/// The app's dropdown, every one of them, as iOS draws its menus: liquid
/// glass over what lies under it (`LocalMenuGlass`), well rounded, edged
/// with a hairline and lifted by a shadow, at least a thumb's reach wide.
/// It grows out of its anchor on a spring and closes back into it; its lit
/// row is one wash that flows from row to row; a finger drawn over it
/// lights the row under it, with a tick each time, and lifting the finger
/// chooses that row, the menu giving a little as the finger goes
/// (`MenuMotion`). It sits where Material puts its dropdowns
/// (`MenuPlacement`), `gap` from its anchor -- or from other bounds, while
/// `around` gives them (window coordinates). Opened from a field's own
/// buttons it may leave the keyboard up (`keepKeyboard`), as iOS's menus
/// do: taking it down would move the field, and the menu with it.
@Composable
fun AppMenu(
    expanded: Boolean,
    onDismissRequest: () -> Unit,
    modifier: Modifier = Modifier,
    gap: Dp = 0.dp,
    keepKeyboard: Boolean = false,
    around: (() -> IntRect?)? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    val state = remember { MutableTransitionState(false) }
    state.targetState = expanded
    if (state.currentState || state.targetState) {
        RecordPage { PerformancePage.MENU }
        val density = LocalDensity.current
        val host = LocalView.current
        val origin = remember { mutableStateOf(TransformOrigin.Center) }
        // Read as it is placed: new bounds place it again.
        val bounds by rememberUpdatedState(around)
        val placement = remember(density, host, gap) {
            with(density) {
                MenuPlacement(
                    MENU_MARGIN.roundToPx(), 8.dp.roundToPx(), 48.dp.roundToPx(), gap.roundToPx(), origin,
                    shown = { host.shownInWindow() },
                    around = { bounds?.invoke() },
                )
            }
        }
        // Never longer than the window less its bars (and keyboard) and
        // Material's 48 dp at each end: the rest scrolls.
        val bars = WindowInsets.safeDrawing
        val tallest = with(density) {
            (LocalWindowInfo.current.containerSize.height - bars.getTop(this) - bars.getBottom(this)).toDp()
        } - 96.dp
        // The glass shows what the window under it draws, so it is drawn
        // again each time that window draws, while the menu is open.
        val behind = remember { mutableIntStateOf(0) }
        DisposableEffect(host) {
            val observer = host.viewTreeObserver
            val listener = ViewTreeObserver.OnDrawListener { behind.intValue++ }
            if (observer.isAlive) observer.addOnDrawListener(listener)
            onDispose { if (observer.isAlive) observer.removeOnDrawListener(listener) }
        }
        Popup(
            popupPositionProvider = placement,
            onDismissRequest = onDismissRequest,
            // Its margin may run off the screen; the menu itself never does.
            properties = if (keepKeyboard) KEEPS_KEYBOARD else PopupProperties(focusable = true, clippingEnabled = false),
        ) {
            MenuBody(state, origin, behind, tallest.coerceAtLeast(96.dp), onDismissRequest, modifier, content)
        }
    }
}

/// The popup's room round a menu, for its shadow and for it to give.
private val MENU_MARGIN = 32.dp

/// As `PopupProperties(focusable = true, clippingEnabled = false)` makes
/// them, and not the keyboard's: taking the focus, it leaves the keyboard
/// as it is.
private val KEEPS_KEYBOARD = PopupProperties(
    flags = WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH or
        WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS or
        WindowManager.LayoutParams.FLAG_ALT_FOCUSABLE_IM,
)

/// What of this view's window is seen -- not under its bars or the
/// keyboard -- in the window's own coordinates, a popup's anchor's.
private fun View.shownInWindow(): IntRect {
    val seen = android.graphics.Rect()
    getWindowVisibleDisplayFrame(seen)
    val corner = IntArray(2)
    rootView.getLocationOnScreen(corner)
    return IntRect(seen.left - corner[0], seen.top - corner[1], seen.right - corner[0], seen.bottom - corner[1])
}

@Composable
private fun MenuBody(
    state: MutableTransitionState<Boolean>,
    origin: State<TransformOrigin>,
    behind: State<Int>,
    tallest: Dp,
    onDismissRequest: () -> Unit,
    modifier: Modifier,
    content: @Composable ColumnScope.() -> Unit,
) {
    val scheme = MaterialTheme.colorScheme
    val dark = scheme.surface.luminance() < 0.5f
    val shape = RoundedCornerShape(26.dp)
    val scope = rememberCoroutineScope()
    val view = LocalView.current
    val density = LocalDensity.current
    val scroll = rememberScrollState()
    val rows = remember { MenuRows(scope, view, density, scroll) }
    val transition = rememberTransition(state, label = "menu")
    val grow = transition.animateFloat({ if (targetState) MenuFeel.open else MenuFeel.close }, label = "grow") { if (it) 1f else 0f }
    val fade = transition.animateFloat({ if (targetState) MenuFeel.fadeIn else MenuFeel.fadeOut }, label = "fade") { if (it) 1f else 0f }
    val ink = scheme.onSurface
    val dismiss by rememberUpdatedState(onDismissRequest)
    Box(
        Modifier
            .menuGestures(rows, MENU_MARGIN, closing = { !state.targetState }, onOutside = { dismiss() })
            .padding(MENU_MARGIN),
    ) {
        Box(
            Modifier
                // Opening and closing, from and into its anchor...
                .graphicsLayer {
                    val scale = MenuFeel.GROW_FROM + (1f - MenuFeel.GROW_FROM) * grow.value
                    scaleX = scale
                    scaleY = scale
                    alpha = fade.value
                    transformOrigin = origin.value
                }
                // ...and giving under a finger.
                .graphicsLayer { rows.deform(this) }
                .shadow(GlassLooks.menu.elevation, shape, clip = false)
                .menuGlass(LocalMenuGlass.current, dark, shape) {
                    grow.value
                    origin.value
                    behind.value
                    rows.moving()
                }
                .border(0.5.dp, if (dark) Color.White.copy(alpha = 0.14f) else Color.White.copy(alpha = 0.7f), shape),
        ) {
            CompositionLocalProvider(LocalMenuRows provides rows, LocalContentColor provides ink) {
                Column(
                    modifier
                        .widthIn(min = 220.dp)
                        .heightIn(max = tallest)
                        .width(IntrinsicSize.Max)
                        .verticalScroll(scroll)
                        .onPlaced {
                            rows.column = it
                            rows.placed()
                        }
                        .drawBehind { rows.drawWash(this, ink) }
                        .padding(vertical = 8.dp),
                    content = content,
                )
            }
        }
    }
}

/// A row of an `AppMenu`: its words at body size and an icon before them
/// in their colour. Under a finger (or a pointer, or focus) it is lit as
/// iOS's menu rows are, by the menu's one rounded wash (`MenuRows`), where
/// Material would ripple. One of a choice (`selected` not null) has a check
/// before it when it is the chosen one and room for one when not, so the
/// choice's words line up, and its own icon goes after them (before any
/// arrow of its own). A greyed row's icons are greyed with its words.
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AppMenuItem(
    text: @Composable () -> Unit,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    leadingIcon: (@Composable () -> Unit)? = null,
    trailingIcon: (@Composable () -> Unit)? = null,
    enabled: Boolean = true,
    selected: Boolean? = null,
) {
    val scheme = MaterialTheme.colorScheme
    val interaction = remember { MutableInteractionSource() }
    // Joined to its menu, for the menu to light it and to choose it from a
    // finger drawn over it.
    val rows = LocalMenuRows.current
    val item = remember { MenuRows.Item() }
    SideEffect {
        item.enabled = enabled
        item.onClick = onClick
    }
    if (rows != null) {
        DisposableEffect(rows, item) {
            rows.add(item)
            onDispose { rows.remove(item) }
        }
        LaunchedEffect(rows, item) {
            interaction.interactions.collect { rows.interaction(item, it) }
        }
    }
    val check: @Composable () -> Unit = {
        if (selected == true) {
            val tint = if (enabled) scheme.primary else scheme.primary.copy(alpha = 0.38f)
            Icon(Icons.Filled.Check, contentDescription = null, tint = tint, modifier = Modifier.size(18.dp))
        } else {
            Spacer(Modifier.size(18.dp))
        }
    }
    // A choice's row: its own icon after its words, in their colour, then
    // its arrow if it has one.
    val after: (@Composable () -> Unit)? = if (selected == null || leadingIcon == null) trailingIcon else ({
        Row(verticalAlignment = Alignment.CenterVertically) {
            val ink = if (enabled) scheme.onSurface else scheme.onSurface.copy(alpha = 0.38f)
            CompositionLocalProvider(LocalContentColor provides ink) { leadingIcon() }
            trailingIcon?.invoke()
        }
    })
    CompositionLocalProvider(LocalRippleConfiguration provides null) {
        DropdownMenuItem(
            text = { ProvideTextStyle(TextStyle(fontSize = 16.sp, fontWeight = FontWeight.Normal)) { text() } },
            onClick = onClick,
            // Tappable across the menu's whole width, as it lights; its
            // content 18 dp in, 6 inside the wash's edge.
            modifier = modifier
                .onPlaced { item.coordinates = it }
                .semantics { if (selected != null) this.selected = selected },
            leadingIcon = if (selected != null) check else leadingIcon,
            trailingIcon = after,
            enabled = enabled,
            colors = MenuDefaults.itemColors(
                textColor = scheme.onSurface,
                leadingIconColor = scheme.onSurface,
                trailingIconColor = scheme.onSurfaceVariant,
            ),
            contentPadding = PaddingValues(horizontal = 18.dp),
            interactionSource = interaction,
        )
    }
}

/// A row's icon: the desktop's own, at a menu's size, in its words' colour
/// as iOS draws them, greyed with them (or `tint`: red for a row that
/// deletes, grey for one dimmed).
@Composable
fun MenuIcon(name: String, tint: Color = LocalContentColor.current) {
    DesktopIcon(name, size = 18.dp, tint = tint)
}

/// The line between an `AppMenu`'s groups of rows.
@Composable
fun AppMenuDivider() {
    HorizontalDivider(Modifier.padding(vertical = 4.dp), thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
}

/// The App's context menu for something (a thread, a tab, a pane, a
/// project, the space), as a dropdown a long press opens: its items,
/// checks, separators and submenus (a submenu takes over the dropdown,
/// with a row that goes back). Built when the menu shows.
@Composable
fun AppContextMenu(
    model: TerminalModel,
    kind: String,
    id: String,
    expanded: Boolean,
    onDismiss: () -> Unit,
    /// Rows the shell adds above the App's own (already dropdown items).
    extra: @Composable (() -> Unit)? = null,
) {
    var items by remember(kind, id) { mutableStateOf<List<MenuItem>>(emptyList()) }
    var stack by remember(kind, id) { mutableStateOf<List<MenuItem>>(emptyList()) }
    // A row that `asks`, chosen: asked about once the menu has closed.
    var asking by remember(kind, id) { mutableStateOf<MenuItem?>(null) }
    // Built afresh, at its top level, each time it opens; left as it is
    // while it closes, so the closing menu keeps its shape.
    val built = remember(kind, id) { BooleanArray(1) }
    if (!expanded) {
        built[0] = false
    } else if (!built[0]) {
        items = model.contextMenu(kind, id)
        stack = emptyList()
        built[0] = items.isNotEmpty()
    }
    AppMenu(expanded = expanded, onDismissRequest = onDismiss) {
        val parent = stack.lastOrNull()
        if (parent == null && extra != null) {
            extra()
            AppMenuDivider()
        }
        if (parent != null) {
            AppMenuItem(
                text = { Text(parent.label) },
                leadingIcon = { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = null) },
                onClick = { stack = stack.dropLast(1) },
            )
            AppMenuDivider()
        }
        val level = parent?.submenu ?: items
        // A level with a check in it is a choice: its rows line up after
        // the check's room. Where the desktop marks the choice by giving its
        // row a check for an icon, the rows' icons are only that mark, and
        // the check before the words stands for it.
        val choice = level.any { it.checked }
        val marks = level.any { it.icon == "check" }
        for (item in level) {
            MenuRow(if (marks) item.copy(icon = null) else item, choice, onOpen = { stack = stack + it }) {
                if (item.asks != null) asking = item else model.menuAction(item.id)
                onDismiss()
            }
        }
    }
    asking?.let { row -> AskBeforeMenuAction(model, row, onDone = { asking = null }) }
}

/// The question a row that `asks` puts before it acts: a thread deleted
/// while a program is at work in it ends that program, as iOS asks too.
@Composable
private fun AskBeforeMenuAction(model: TerminalModel, row: MenuItem, onDone: () -> Unit) {
    // `delete-thread:<id>:asked`: the thread is the id's second part.
    val thread = row.id.removePrefix("delete-thread:").takeIf { it != row.id }?.substringBefore(':')
    val name = thread?.let { id ->
        model.tree?.spaces.orEmpty().flatMap { it.projects }.flatMap { it.threads }.firstOrNull { it.id == id }?.name
    }
    AlertDialog(
        onDismissRequest = onDone,
        title = { Text(if (thread != null) tr("thread.delete.title", name ?: "") else row.label) },
        text = { Text(if (thread != null) tr("thread.delete.body") else row.asks.orEmpty()) },
        confirmButton = {
            TextButton(onClick = {
                onDone()
                model.menuAction(row.id)
            }) { Text(tr("delete"), color = Color(0xFFFF453A)) }
        },
        dismissButton = { TextButton(onClick = onDone) { Text(tr("cancel")) } },
    )
}

@Composable
private fun MenuRow(item: MenuItem, choice: Boolean, onOpen: (MenuItem) -> Unit, onRun: () -> Unit) {
    when (item.kind) {
        "separator" -> AppMenuDivider()
        "header" -> Text(
            item.label,
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            // In line with the rows' leading edge: their icons, or their
            // words where they have none.
            modifier = Modifier.padding(horizontal = 18.dp, vertical = 6.dp),
        )
        else -> AppMenuItem(
            text = { Text(item.label) },
            enabled = item.enabled,
            leadingIcon = item.icon?.let { icon -> { MenuIcon(icon) } },
            selected = if (choice) item.checked else null,
            trailingIcon = if (item.submenu.isNotEmpty()) ({
                Row { Spacer(Modifier.width(8.dp)); Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, contentDescription = null) }
            }) else null,
            onClick = { if (item.submenu.isNotEmpty()) onOpen(item) else onRun() },
        )
    }
}

/// The colour a thread's state dot takes, as on the desktop and iOS.
fun threadColor(status: String, live: Boolean): androidx.compose.ui.graphics.Color = when (status) {
    "Running" -> androidx.compose.ui.graphics.Color(0xFF34C759)
    "NeedsAttention" -> androidx.compose.ui.graphics.Color(0xFFFF9F0A)
    "Done" -> androidx.compose.ui.graphics.Color(0xFF0A84FF)
    else -> if (live) androidx.compose.ui.graphics.Color(0xFF8E8E93) else androidx.compose.ui.graphics.Color(0x668E8E93)
}
