package com.roversx.thinkterm

import android.content.Context
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.background
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Notifications
import androidx.compose.material.icons.filled.PriorityHigh
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.kyant.backdrop.Backdrop
import com.roversx.thinkterm.core.Core
import kotlinx.coroutines.delay
import org.json.JSONObject

/// A word in the app that an agent finished, failed or waits on the
/// person, or that a program asked for a notification: a banner over
/// whatever is on show, while the app is in front. A tap goes to the agent
/// or the program as a notification's does (`AgentLinks`), on whichever
/// host it is.
data class AgentNotice(
    val id: Long,
    val kind: Kind,
    val hostId: String,
    /// The host's name, said when its terminal is not the one on show.
    val hostName: String?,
    val pane: Int,
    val agent: String,
    val name: String,
    val place: String,
    val thread: String?,
    /// What it said of itself (OSC 7501: what it waits for, why it
    /// stopped), or its pane's title when it said nothing.
    val detail: String,
    val chat: Boolean,
    /// The card its tab shows, as the Agents panel's row draws it, and the
    /// core of its host, which draws it.
    val card: String?,
    val core: Core,
) {
    enum class Kind { FINISHED, FAILED, WAITING, NOTICE }

    val title: String
        get() = when (kind) {
            Kind.FINISHED -> tr("agent.banner.finished", name)
            Kind.FAILED -> tr("agent.banner.failed", name)
            Kind.WAITING -> tr("chat.notify.title", name)
            // The program's title, or its pane's when it gave none.
            Kind.NOTICE -> name.ifEmpty { tr("notice.title") }
        }

    /// Where it is: the host, when not the one on show, and its place.
    val where: String
        get() = listOfNotNull(hostName, place.ifEmpty { null }).joinToString(" · ")
}

/// The banner on show, one at a time: the newest takes the place of one
/// still up. Main thread only.
object AgentBanners {
    var shown by mutableStateOf<AgentNotice?>(null)
        private set
    private var made = 0L

    /// How long a banner stays when nobody touches it.
    const val SHOWN_FOR_MS = 5_000L

    /// The core told of an agent that finished ("agent_finished") or waits
    /// on the person ("agent_waiting"), or of a program's notification
    /// ("program_notice", `notice`): a banner, unless the app is away (a
    /// notification says it then, `AgentAlerts`) or the person is looking
    /// at the agent or the program already.
    fun post(model: TerminalModel, json: String, waiting: Boolean, notice: Boolean = false) {
        if (Sessions.away) return
        val told = runCatching { JSONObject(json) }.getOrNull() ?: return
        // Looked at already, or a wait told before the connection was let
        // go: no news.
        if (told.optBoolean("seen") || told.optBoolean("again")) return
        val host = model.host
        shown = AgentNotice(
            id = ++made,
            kind = when {
                notice -> AgentNotice.Kind.NOTICE
                waiting -> AgentNotice.Kind.WAITING
                told.optString("state") == "error" -> AgentNotice.Kind.FAILED
                else -> AgentNotice.Kind.FINISHED
            },
            hostId = host.id,
            hostName = if (model.isOnScreen) null else host.name.ifEmpty { host.hostname },
            pane = told.optInt("pane"),
            agent = told.optString("agent"),
            name = told.optString("name"),
            place = told.optString("place"),
            thread = if (told.isNull("thread")) null else told.optString("thread").ifEmpty { null },
            detail = told.optString("detail"),
            chat = told.optBoolean("chat"),
            card = if (told.isNull("card")) null else told.optString("card").ifEmpty { null },
            core = model.core,
        )
    }

    /// The agent in `pane` of `host` no longer waits: a banner saying it
    /// does goes.
    fun resumed(host: Host, pane: String) {
        val now = shown ?: return
        if (now.kind == AgentNotice.Kind.WAITING && now.hostId == host.id && now.pane.toString() == pane) shown = null
    }

    fun dismiss(id: Long? = null) {
        if (id == null || shown?.id == id) shown = null
    }

    /// The banner tapped: its agent, as the Agents panel shows one -- its
    /// chat when chats come first and it has one, else its pane -- on its
    /// host's terminal, which the app goes to (`Root`).
    /// The banner `id` tapped (not one come in its place meanwhile). As the
    /// Agents panel's row does, one whose agent has a chat asks first
    /// whether chats come first, until that was asked (`asking`).
    fun open(context: Context, id: Long) {
        val notice = shown?.takeIf { it.id == id } ?: return
        shown = null
        if (notice.chat && !AppSettings.get(context).chatFirstAsked) asking = notice else go(context, notice)
    }

    /// A banner tapped whose agent has a chat, while it is asked whether
    /// chats come first (`ChatFirstAsk`, at `AgentBannerHost`).
    var asking by mutableStateOf<AgentNotice?>(null)
        private set

    fun answered(context: Context, go: Boolean) {
        val notice = asking ?: return
        asking = null
        if (go) go(context, notice)
    }

    private fun go(context: Context, notice: AgentNotice) {
        AgentLinks.pending = AgentLink(
            hostId = notice.hostId,
            pane = notice.pane,
            agent = notice.agent,
            place = notice.place.ifEmpty { notice.name },
            chat = notice.chat && AppSettings.get(context).chatFirst,
            thread = notice.thread,
        )
    }
}

/// Where the banner shows: at the top of whatever is on show, in glass
/// over it (`glass`: the app's pages, recorded under it). It goes by
/// itself after a while, or with a flick up.
@Composable
fun AgentBannerHost(glass: Backdrop?, modifier: Modifier = Modifier) {
    val notice = AgentBanners.shown
    LaunchedEffect(notice?.id) {
        val up = notice ?: return@LaunchedEffect
        delay(AgentBanners.SHOWN_FOR_MS)
        AgentBanners.dismiss(up.id)
    }
    AnimatedContent(
        targetState = notice,
        transitionSpec = {
            (slideInVertically { -it } + fadeIn()) togetherWith (slideOutVertically { -it } + fadeOut())
        },
        contentKey = { it?.id },
        contentAlignment = Alignment.TopCenter,
        modifier = modifier,
        label = "agent banner",
    ) { shown ->
        if (shown != null) AgentBannerCard(shown, glass) else Box(Modifier)
    }
    if (AgentBanners.asking != null) {
        val context = LocalContext.current
        ChatFirstAsk(AppSettings.get(context), onDismiss = { AgentBanners.answered(context, go = false) }) {
            AgentBanners.answered(context, go = true)
        }
    }
}

@Composable
private fun AgentBannerCard(notice: AgentNotice, glass: Backdrop?) {
    val context = LocalContext.current
    val shape = RoundedCornerShape(22.dp)
    val colors = MaterialTheme.colorScheme
    val dark = colors.surface.luminance() < 0.5f
    val (icon, tint) = when (notice.kind) {
        AgentNotice.Kind.FINISHED -> Icons.Filled.Check to Color(0xFF34C759)
        AgentNotice.Kind.FAILED -> Icons.Filled.PriorityHigh to Color(0xFFFF9500)
        AgentNotice.Kind.WAITING -> Icons.Filled.Notifications to colors.primary
        AgentNotice.Kind.NOTICE -> Icons.Filled.Info to colors.primary
    }
    val said = listOf(notice.title, notice.detail, notice.where).filter { it.isNotEmpty() }.joinToString(". ")
    Row(
        Modifier
            .padding(horizontal = 12.dp)
            .widthIn(max = 460.dp)
            .fillMaxWidth()
            .glass(glass, dark, shape)
            .pointerInput(notice.id) {
                var lifted = 0f
                detectVerticalDragGestures(
                    onDragStart = { lifted = 0f },
                    onDragEnd = { if (lifted < -16.dp.toPx()) AgentBanners.dismiss(notice.id) },
                ) { _, dy -> lifted += dy }
            }
            .clickable { AgentBanners.open(context, notice.id) }
            .clearAndSetSemantics {
                contentDescription = said
                role = Role.Button
                onClick { AgentBanners.open(context, notice.id); true }
                customActions = listOf(CustomAccessibilityAction(tr("close")) { AgentBanners.dismiss(notice.id); true })
            }
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        // The agent's card, as its Agents row has it, what happened marked
        // at its corner; the mark alone for an agent with no card.
        val badge = @Composable { side: androidx.compose.ui.unit.Dp ->
            Box(Modifier.size(side).background(tint, CircleShape), contentAlignment = Alignment.Center) {
                Icon(icon, contentDescription = null, tint = Color.White, modifier = Modifier.size(side * 0.68f))
            }
        }
        if (notice.card != null) {
            // The card's own square, not the room a row keeps beside it for
            // a second card: the mark sits on the card's rim.
            Box(Modifier.size(40.dp)) {
                ThreadCards(notice.core, listOf(notice.card), 40.dp, dark)
                Box(Modifier.align(Alignment.BottomEnd).offset(x = 3.dp, y = 3.dp)) { badge(18.dp) }
            }
        } else {
            badge(34.dp)
        }
        Column(Modifier.weight(1f)) {
            // Over everything, with no surface to say its ink: said here.
            Text(
                notice.title,
                color = colors.onSurface,
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (notice.detail.isNotEmpty()) {
                Text(
                    notice.detail,
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.onSurface,
                    maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(top = 2.dp),
                )
            }
            if (notice.where.isNotEmpty()) {
                Text(
                    notice.where,
                    style = MaterialTheme.typography.bodySmall,
                    color = colors.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(top = 2.dp),
                )
            }
        }
        Icon(
            Icons.AutoMirrored.Filled.KeyboardArrowRight,
            contentDescription = null,
            tint = colors.onSurfaceVariant.copy(alpha = 0.6f),
            modifier = Modifier.size(20.dp),
        )
    }
}
