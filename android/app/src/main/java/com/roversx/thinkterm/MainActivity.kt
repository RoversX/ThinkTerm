package com.roversx.thinkterm

import android.Manifest
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.view.ActionMode
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Box
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.EnterExitState
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.ui.Alignment
import androidx.compose.ui.unit.dp
import com.kyant.backdrop.backdrops.rememberLayerBackdrop
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.core.os.BundleCompat
import com.roversx.thinkterm.applock.AppLock
import com.roversx.thinkterm.applock.AppLockGate
import com.roversx.thinkterm.applock.AppLockTexts

class MainActivity : ComponentActivity() {
    /// This window's floating text bars: another copy of the activity has
    /// its own (the launcher guard's comes and goes at once).
    val textMenus = TextMenus()

    override fun onCreate(savedInstanceState: Bundle?) {
        // 15 and later lay every screen out under the system's bars by
        // themselves; 13 and 14 are asked to, so the app looks the same.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.VANILLA_ICE_CREAM) enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        // The launcher's icon, with the app's task already open from
        // elsewhere (a notification, the store's Open): Android puts a
        // second copy of this screen on top, which opens on Threads home.
        // The icon asks for the app as it was, under it.
        if (!isTaskRoot && intent.action == Intent.ACTION_MAIN && intent.hasCategory(Intent.CATEGORY_LAUNCHER)) {
            finish()
            return
        }
        // The core opens the faces as files, so they leave the APK once.
        Assets.install(this)
        AppSettings.get(this)
        L10n.load(this)
        Schemes.load(this)
        AppLanguage.tag = AppSettings.get(this).language
        // On, a fresh start opens locked (Settings > Security).
        AppLock.init(this)
        // A security key signs SSH sign-ins through its sheet.
        SecurityKeys.install(this)
        restoreHeld(savedInstanceState)
        val debuggable = (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
        GlassProbe.on = debuggable && intent.getBooleanExtra("glass_probe", false)
        if (debuggable) intent.getStringExtra("security_key_preview")?.let { SecurityKeys.preview(it) }
        // Opened from an agent's notification: it is shown once the app is up.
        if (savedInstanceState == null) AgentLinks.take(intent)
        val store = HostStore.get(this)
        // The tailnet ThinkTerm joins by itself is up before any host of it
        // is dialled.
        TailnetStore.init(this, store)
        Sessions.watchSystem(this)
        PerformanceHistory.init(this)
        if (debuggable && intent.getBooleanExtra("tailnet_test", false)) TailnetStore.debugJoin() else TailnetStore.apply()
        // A fresh start opens on the starry sky; a screen made again does
        // not. A first run with no host kept has its pages on it, and so
        // does a debug start asked to (`replay_onboarding`), hosts or not.
        val sky = savedInstanceState == null && !LaunchSky.played
        val settings = AppSettings.get(this)
        val replay = debuggable && intent.getBooleanExtra("replay_onboarding", false)
        val firstRun = sky && (replay || !settings.onboarded && store.hosts.isEmpty())
        setContent {
            PerformanceObservers()
            // The app follows the system's light or dark; the terminal's
            // screen follows its scheme instead (TerminalChrome).
            MaterialTheme(colorScheme = appColors(isSystemInDarkTheme()), shapes = appShapes) {
                Box(Modifier.fillMaxSize()) {
                    LaunchSkyHost(
                        play = sky,
                        onboard = firstRun,
                        pages = { enter, travel -> Onboarding(store, travel) { settings.onboarded = true; enter() } },
                    ) { Locked { Root(store, debuggable) } }
                    // Over everything while a security key is asked for.
                    SecurityKeySheet()
                }
            }
        }
    }

    // A key held to the phone is read while the app is in front.
    override fun onResume() {
        super.onResume()
        PerformanceHistory.resume()
        SecurityKeys.attach(this)
    }

    override fun onPause() {
        PerformanceHistory.pause()
        SecurityKeys.detach(this)
        super.onPause()
    }

    override fun onActionModeStarted(mode: ActionMode) {
        super.onActionModeStarted(mode)
        textMenus.started(mode)
    }

    override fun onActionModeFinished(mode: ActionMode) {
        textMenus.finished(mode)
        super.onActionModeFinished(mode)
    }

    /// A notification's tap while the app is up: its agent is shown.
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        AgentLinks.take(intent)
    }

    /// What another app hands back (a file or a photo picked) while the app
    /// is locked waits for the lock to lift, so nothing picked is uploaded
    /// before the check passes. The result API's launchers hear it from
    /// here, whichever screen launched them. Kept as data, in the saved
    /// state too, so a screen made again still has it.
    @Deprecated("Overridden only to hold results while locked")
    @Suppress("DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        val result = Bundle().apply {
            putInt(HELD_REQUEST, requestCode)
            putInt(HELD_RESULT, resultCode)
            putParcelable(HELD_DATA, data)
        }
        if (!hold(result)) super.onActivityResult(requestCode, resultCode, data)
    }

    private val held = ArrayList<Bundle>()

    /// Keeps `result` until the lock lifts; false, and nothing kept, when
    /// the app is not locked.
    private fun hold(result: Bundle): Boolean {
        held += result
        if (AppLock.holdWhileLocked { deliver(result) }) return true
        held.remove(result)
        return false
    }

    /// A screen gone since hands nothing on: the one made in its place
    /// took its results over (`restoreHeld`).
    @Suppress("DEPRECATION")
    private fun deliver(result: Bundle) {
        if (isDestroyed || !held.remove(result)) return
        super.onActivityResult(
            result.getInt(HELD_REQUEST),
            result.getInt(HELD_RESULT),
            BundleCompat.getParcelable(result, HELD_DATA, Intent::class.java),
        )
    }

    /// Held results of the screen this one replaces: kept again while
    /// locked, handed on at once otherwise.
    private fun restoreHeld(saved: Bundle?) {
        // BundleCompat: the typed getters of Android 13 itself are broken.
        val results = saved?.let { BundleCompat.getParcelableArrayList(it, HELD_KEY, Bundle::class.java) } ?: return
        for (result in results) {
            if (hold(result)) continue
            held += result
            deliver(result)
        }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        if (held.isNotEmpty()) outState.putParcelableArrayList(HELD_KEY, ArrayList(held))
    }

    private companion object {
        const val HELD_KEY = "applock.held"
        const val HELD_REQUEST = "request"
        const val HELD_RESULT = "result"
        const val HELD_DATA = "data"
    }
}

/// The app under its lock (android/applock), in the app's words. Locked,
/// a fresh start shows the lock at once, over the sky: what the app opens
/// meanwhile (a dialog of a terminal a notification opened) stays under it.
@Composable
private fun Locked(content: @Composable () -> Unit) {
    AppLanguage.tag
    AppLockGate(
        texts = AppLockTexts(locked = tr("lock.locked"), unlock = tr("lock.unlock"), prompt = tr("lock.reason")),
        content = content,
    )
}

/// The threads of every host, and over them a host's terminal, the hosts
/// or the settings, as iOS's navigation stack pushes them.
@Composable
private fun Root(store: HostStore, debuggable: Boolean) {
    // Reading the tag here relabels the screens with the rest of the app.
    AppLanguage.tag
    // Leaving the app (Home, another app) with the setting off drops
    // every connection; coming back redials them.
    val lifecycle = androidx.compose.ui.platform.LocalLifecycleOwner.current.lifecycle
    androidx.compose.runtime.DisposableEffect(lifecycle) {
        val observer = androidx.lifecycle.LifecycleEventObserver { _, event ->
            when (event) {
                androidx.lifecycle.Lifecycle.Event.ON_STOP -> Sessions.screenStopped()
                androidx.lifecycle.Lifecycle.Event.ON_START -> Sessions.screenStarted()
                else -> {}
            }
        }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }
    // The notification that keeps connections up while the app is away
    // (ConnectionService) is asked leave to show once, when the first one
    // comes up. Refused, the service keeps them all the same, unseen.
    val context = androidx.compose.ui.platform.LocalContext.current
    val askNotifications = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {}
    val anyUp = Sessions.all.any { it.connection.startsWith("pane ") }
    LaunchedEffect(anyUp) {
        val settings = AppSettings.get(context)
        if (anyUp && settings.keepSessionInBackground && !settings.notificationsAsked &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            settings.notificationsAsked = true
            askNotifications.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }
    var page by remember { mutableStateOf(Page.THREADS) }
    var open by remember { mutableStateOf<Host?>(null) }
    // A connected computer's Server Status, over Threads.
    var server by remember { mutableStateOf<Host?>(null) }
    // A terminal the sidebar brought from another host's comes with it out.
    var openPanel by remember { mutableStateOf(false) }
    // The host whose own page is up on the hosts' screen: kept here, so the
    // way back from its terminal comes back to it, as iOS's stack does.
    var hostPage by remember { mutableStateOf<String?>(null) }
    // A notification's agent is on a host: its terminal opens, wherever the
    // app was, over Threads (back goes there, as iOS's). A host since
    // removed leaves the link with nowhere to go.
    val link = AgentLinks.pending
    LaunchedEffect(link) {
        val wanted = link ?: return@LaunchedEffect
        // As the lists have them: a debug build's probe too.
        val host = listedHosts(context, store).firstOrNull { it.id == wanted.hostId }
        if (host == null) {
            AgentLinks.pending = null
        } else if (open?.id != host.id) {
            open = host
            openPanel = false
            page = Page.THREADS
            hostPage = null
        }
    }
    val route = open?.let { Route.OnTerminal(it, openPanel) } ?: server?.let { Route.OnServer(it) } ?: Route.OnPage(page)
    val dark = isSystemInDarkTheme()

    // Every page, recorded for the glass of an agent's banner over them.
    val bannerGlass = rememberLayerBackdrop()
    // The same, for the menus on them.
    val menuGlass = remember(bannerGlass) { MenuGlass(bannerGlass) }
    Box(Modifier.fillMaxSize()) {
        // A page pushed slides in over the one it leaves, as iOS's stack does.
        AnimatedContent(
            targetState = route,
            transitionSpec = {
                // One host's terminal for another's (the sidebar went there):
                // a cross-fade, not a page pushed.
                if (targetState is Route.OnTerminal && initialState is Route.OnTerminal) {
                    androidx.compose.animation.fadeIn(androidx.compose.animation.core.tween(240)) togetherWith
                        androidx.compose.animation.fadeOut(androidx.compose.animation.core.tween(200))
                } else {
                    // Both lists have the same dark ground. Fading home over
                    // the black window makes the whole page brighten on return.
                    val home = Route.OnPage(Page.THREADS)
                    val hosts = Route.OnPage(Page.HOSTS)
                    val betweenLists = (initialState == home && targetState == hosts) ||
                        (initialState == hosts && targetState == home)
                    pushTransition(targetState.depth > initialState.depth, dim = !(dark && betweenLists))
                }
            },
            contentKey = { it.key },
            label = "pages",
            modifier = Modifier.fillMaxSize().menuGlassSource(menuGlass),
        ) { shown ->
            // What a menu on any page is glass over.
            CompositionLocalProvider(LocalMenuGlass provides menuGlass) {
                when (shown) {
                    // Another host's, from the sidebar: the terminal is swapped
                    // for it in place; back from it is back to Threads.
                    is Route.OnTerminal -> TerminalScreen(
                        shown.host,
                        store,
                        panelOut = shown.panel,
                        leaving = transition.targetState == EnterExitState.PostExit,
                        onHost = { to, panel ->
                            open = to
                            openPanel = panel
                            page = Page.THREADS
                            hostPage = null
                        },
                    ) { open = null; openPanel = false }
                    is Route.OnServer -> {
                        BackHandler { server = null }
                        SystemBars(dark = dark)
                        ServerStatusScreen(shown.host) { server = null }
                    }
                    is Route.OnPage -> {
                        SystemBars(dark = dark)
                        when (shown.page) {
                            Page.THREADS -> ThreadsHome(
                                store = store,
                                onOpen = { open = it; openPanel = false },
                                onHosts = { page = Page.HOSTS },
                                onSettings = { page = Page.SETTINGS },
                                onServerStatus = { server = it },
                            )
                            Page.HOSTS -> {
                                BackHandler { page = Page.THREADS; hostPage = null }
                                HostsScreen(
                                    store,
                                    showProbe = false,
                                    onBack = { page = Page.THREADS; hostPage = null },
                                    hostPage = hostPage,
                                    onHostPage = { hostPage = it },
                                ) { open = it; openPanel = false }
                            }
                            Page.SETTINGS -> {
                                BackHandler { page = Page.THREADS }
                                Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
                                    SettingsScreen(model = null, showLog = null, onDone = { page = Page.THREADS })
                                }
                            }
                        }
                    }
                }
            }
        }
        // An agent that finished or waits, over whatever is on show.
        AgentBannerHost(
            bannerGlass,
            Modifier
                .align(Alignment.TopCenter)
                .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Top))
                .padding(top = 4.dp),
        )
    }
}

/// Where the app is: a page of its own, or a host's terminal over it.
/// Equal by value, so a recomposition is not a move; `key` says which
/// screen it is, so a host edited in place is not one either.
private sealed class Route {
    abstract val depth: Int
    abstract val key: String

    data class OnPage(val page: Page) : Route() {
        override val depth get() = if (page == Page.THREADS) 0 else 1
        override val key get() = page.name
    }

    data class OnServer(val host: Host) : Route() {
        override val depth get() = 1
        override val key get() = "server:" + host.id
    }

    data class OnTerminal(val host: Host, val panel: Boolean = false) : Route() {
        override val depth get() = 2
        override val key get() = "terminal:" + host.id
    }
}

internal enum class Page { THREADS, HOSTS, SETTINGS }

/// An activity's floating text bars: Copy and Select all over selected
/// text, or a field's Paste. Compose keeps a selection to itself; the bar
/// over it is the system's, and the activity hears when one comes and
/// goes. A selection with no bar (scrolled out of sight) is not seen.
class TextMenus {
    private val open = mutableSetOf<ActionMode>()

    /// A bar is up.
    val shown: Boolean get() = open.isNotEmpty()

    fun started(mode: ActionMode) {
        if (mode.type == ActionMode.TYPE_FLOATING) open.add(mode)
    }

    fun finished(mode: ActionMode) {
        open.remove(mode)
    }

    /// Every bar put away.
    fun dismiss() = open.toList().forEach { it.finish() }
}
