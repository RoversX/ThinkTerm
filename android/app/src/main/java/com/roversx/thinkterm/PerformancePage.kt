package com.roversx.thinkterm

import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.ime
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.platform.LocalDensity
import androidx.lifecycle.compose.LifecycleResumeEffect
import com.roversx.thinkterm.applock.AppLock

/// Explicit categories only. No route, title, input or search text is recorded.
internal enum class PerformancePage(val wire: String, val titleKey: String, val level: Int) {
    THREADS("threads", "threads", 0), REPOSITORIES("repositories", "home.view.repos", 0),
    SEARCH("search", "search", 1), TERMINAL("terminal", "sec.terminal", 2),
    CHAT("chat", "chat.open", 2), SIDEBAR("sidebar", "sidebar", 2),
    RIGHT_PANEL("rightPanel", "panel.right", 2), PANE_MAP("paneMap", "panes.title", 2),
    CONNECTION("connection", "sec.connection", 2), OVERVIEW("overview", "overview", 2),
    KEYBOARD_PANEL("keyboardPanel", "sec.keyboard", 2), HOSTS("hosts", "hosts", 3),
    HOST_DETAILS("hostDetails", "f.host", 4), SERVER_STATUS("serverStatus", "monitor.title", 4),
    SPACE_PICKER("spacePicker", "home.view.pick", 5), HOST_APPROVAL("hostApproval", "f.hostkey", 5),
    MENU("menu", "perf.menu", 5), MEDIA("media", "perf.media", 5),
    FILES("files", "perf.files", 5), SUBTASKS("subtasks", "perf.subtasks", 5),
    SETTINGS("settings", "settings", 6), DIAGNOSTICS("diagnostics", "diagnostics", 7),
    HOST_EDITOR("hostEditor", "edithost", 7), TAILSCALE("tailscale", "", 7),
    TIMELINE("timeline", "perf.timeline", 8), LAUNCH("launch", "perf.launch", 9),
    ONBOARDING("onboarding", "ob.welcome", 9), LOCK("lock", "lock.locked", 10);

    companion object {
        fun title(code: String?): String {
            val page = entries.firstOrNull { it.wire == code } ?: return tr("perf.unknown")
            return if (page == TAILSCALE) "Tailscale" else tr(page.titleKey)
        }
    }
}

@Composable
internal fun RecordPage(page: () -> PerformancePage?) {
    if (!PerformanceHistory.enabled) return
    val current = page() ?: return
    // A paused activity can keep its composition while another one records.
    LifecycleResumeEffect(current) {
        val owner = Any()
        PerformanceHistory.show(owner, current)
        onPauseOrDispose { PerformanceHistory.show(owner, null) }
    }
}

@Composable
internal fun PerformanceObservers() {
    if (!PerformanceHistory.enabled) return
    RecordPage { if (AppLock.locked) PerformancePage.LOCK else null }
    val ime = WindowInsets.ime
    val density = LocalDensity.current
    LaunchedEffect(ime, density) {
        snapshotFlow { ime.getBottom(density) > 0 }.collect { PerformanceHistory.keyboardChanged(it) }
    }
    LaunchedEffect(Unit) {
        snapshotFlow { TailnetStore.enabled to TailnetStore.status.state }.collect { PerformanceHistory.contextChanged() }
    }
}
