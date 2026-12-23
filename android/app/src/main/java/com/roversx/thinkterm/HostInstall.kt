package com.roversx.thinkterm

import org.json.JSONObject

/// ThinkTerm's install on a host from here, or its update to this app's
/// release, as the core tells it ("host_install", `install::Sheet`): where
/// it is, what it asks, what the host printed, how it ended. The iOS app
/// reads the same (ios/Sources/HostInstall.swift).
data class HostInstall(
    val id: Long,
    /// The host had an older ThinkTerm; else it had none.
    val update: Boolean,
    /// The release the host is brought to: this app's.
    val version: String,
    /// "connecting", "probing", "asking", "looking_up", "installing",
    /// "handing_over", "asking_restart", "stopping" or "done".
    val phase: String,
    /// Leaving now stops it: not once the host is being changed.
    val mayStop: Boolean,
    /// What an update does about a desktop app the installer did not put
    /// there: "absent", "updated" (it comes along) or "left_behind"
    /// (`packageReason` says why it cannot).
    val packageNote: String,
    val packageReason: String,
    /// "installed", "handed_over", "restarted", "left_running",
    /// "declined", "unavailable" or "failed"; empty while it runs.
    val done: String,
    /// Why it was unavailable or failed: "dev", "remote_command",
    /// "refused", "lookup", "installer" or "error".
    val why: String,
    val lines: List<String>,
    /// The download sources, in the order offered, and the command that
    /// installs from each by hand.
    val sources: List<String>,
    val commands: Map<String, String>,
    val stopHint: String,
) {
    /// The host answers with this release now: the next connection is
    /// made at once.
    val reconnects: Boolean get() = done in listOf("installed", "handed_over", "restarted")

    /// What the sheet says it is doing, while it does.
    val working: String?
        get() = when (phase) {
            "connecting" -> tr("install.connecting")
            "probing" -> tr("install.probing")
            "looking_up" -> tr("install.lookingup")
            "installing" -> tr("install.installing")
            "handing_over" -> tr("install.handingover")
            "stopping" -> tr("install.stopping")
            else -> null
        }

    /// How it ended, in a sentence; null while it runs.
    val outcome: String?
        get() = when (done) {
            "" -> null
            "installed" -> tr("install.done.installed")
            "handed_over" -> tr("install.done.handedover")
            "restarted" -> tr("install.done.restarted")
            "left_running" -> tr("install.done.left", stopHint)
            "declined" -> tr("install.declined")
            else -> when (why) {
                "dev" -> tr("install.why.dev")
                "remote_command" -> tr("install.why.remote")
                "refused" -> tr("install.why.refused")
                "windows" -> tr("install.why.windows")
                "lookup" -> tr("install.why.lookup")
                "installer" -> tr("install.why.installer")
                else -> tr("install.why.error")
            }
        }

    /// Whether it ended without the host being brought to this release.
    val stopped: Boolean get() = done == "unavailable" || done == "failed"

    /// Worth trying again: a step that may go another way next time.
    val retries: Boolean get() = stopped && why in listOf("lookup", "installer", "error")

    /// The download source the person keeps (`AppSettings.downloadSource`)
    /// when this sheet offers it, else Auto: the one shown, asked for and
    /// copied, as the iOS app picks it.
    fun chosenSource(kept: String): String = if (kept in sources) kept else "auto"

    companion object {
        fun of(json: String): HostInstall? {
            if (json.isEmpty()) return null
            val o = runCatching { JSONObject(json) }.getOrNull() ?: return null
            val lines = o.optJSONArray("lines")
            val sources = o.optJSONArray("sources")
            val commands = o.optJSONObject("commands")
            return HostInstall(
                id = o.optLong("id"),
                update = o.optBoolean("update"),
                version = o.optString("version"),
                phase = o.optString("phase"),
                mayStop = o.optBoolean("may_stop"),
                packageNote = o.optString("package"),
                packageReason = o.optString("package_reason"),
                done = if (o.isNull("done")) "" else o.optString("done"),
                why = if (o.isNull("why")) "" else o.optString("why"),
                lines = List(lines?.length() ?: 0) { lines!!.optString(it) },
                sources = List(sources?.length() ?: 0) { sources!!.optString(it) },
                commands = commands?.keys()?.asSequence()?.associateWith { commands.optString(it) }.orEmpty(),
                stopHint = o.optString("stop_hint"),
            )
        }

        /// A download source as Settings names it: the desktop's words.
        fun sourceLabel(source: String): String = when (source) {
            "auto" -> tr("install.source.auto")
            "direct" -> tr("install.source.direct")
            else -> source
        }

        /// A mirror's host, not Auto or GitHub direct.
        fun isMirror(source: String): Boolean = source != "auto" && source != "direct"

        /// What `source` does, in plain words: as install.sh and the
        /// release lookup go about it.
        fun sourceNote(source: String): String = when (source) {
            "auto" -> tr("install.source.auto.note")
            "direct" -> tr("install.source.direct.note")
            else -> tr("install.source.mirror.note", source)
        }

        /// What a connection's failure offers to do on the host: "install"
        /// where it has no ThinkTerm, "update" where it has an older one
        /// (the core's words, `find_cli` and `mismatch_text`); null else.
        fun offerFor(reason: String): String? {
            val r = reason.lowercase()
            return when {
                r.contains("no thinkterm on the host") -> "install"
                r.contains("runs an older thinkterm") -> "update"
                else -> null
            }
        }
    }
}
