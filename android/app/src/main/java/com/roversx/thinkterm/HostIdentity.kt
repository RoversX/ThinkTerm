package com.roversx.thinkterm

import java.util.Base64
import java.util.UUID

/// An unchanged record still uses the original account in the encrypted store.
val Host.credentialAccount: String
    get() = credentialVersion?.let { "$id.$it" } ?: id

internal fun Host.sameServer(other: Host) =
    hostname.equals(other.hostname, ignoreCase = true) && port == other.port && jumpHost == other.jumpHost

internal fun Host.sameKeyRequest(other: Host) = copy(lastConnected = other.lastConnected) == other

/// The host is a snapshot from this attempt. A later edit invalidates it.
class HostKeyReview(val source: Host, val received: String?, val jump: Boolean = false) {
    companion object {
        fun valid(value: String): Boolean {
            if (value.length != 50 || !value.startsWith("SHA256:")) return false
            val body = value.substring(7)
            val bytes = runCatching { Base64.getDecoder().decode(body) }.getOrNull() ?: return false
            return bytes.size == 32 && Base64.getEncoder().withoutPadding().encodeToString(bytes) == body
        }
    }

    fun matching(value: String, hosts: List<Host>, user: String = source.user): Host? = if (!valid(value)) null else hosts.firstOrNull {
        it.id != source.id && source.sameServer(it) && it.knownHost == value &&
            it.user == user
    }

    /// A different account on this system can help identify it, but
    /// cannot authorize or block this account's own key rotation.
    fun suggestion(value: String, hosts: List<Host>): Host? {
        matching(value, hosts)?.let { return it }
        if (source.knownHost == null || !valid(value)) return null
        return hosts.firstOrNull { it.id != source.id && source.sameServer(it) && it.knownHost == value }
    }

    fun current(hosts: List<Host>) = hosts.any { it.id == source.id && it.sameKeyRequest(source) }
}

/// Even a replacement starts as a fresh draft. Login fields therefore
/// never read the previous system's secret or passphrase.
class HostKeyEdit(val review: HostKeyReview, val fingerprint: String, val adding: Boolean) {
    val id = UUID.randomUUID().toString()
    private val source = review.source
    val draft = if (adding) {
        Host(
            id = id, hostname = source.hostname, port = source.port, otherAddresses = source.otherAddresses,
            auth = source.auth, jumpHost = source.jumpHost, autoConnect = false,
        )
    } else {
        source.copy(id = id, credentialVersion = null, knownHost = null, publicKey = null, lastConnected = null)
    }

    fun validated(edited: Host, hosts: List<Host>): Host? {
        val name = edited.name.trim()
        if (source.knownHost == null || !review.current(hosts) || !HostKeyReview.valid(fingerprint) ||
            (review.received != null && review.received != fingerprint) ||
            source.knownHost == fingerprint || review.matching(fingerprint, hosts, edited.user) != null ||
            id != edited.id || hosts.any { it.id == id } || edited.hostname != source.hostname ||
            edited.port != source.port || edited.jumpHost != source.jumpHost ||
            edited.otherAddresses != source.otherAddresses || edited.user.isBlank() ||
            (adding && (name.isEmpty() || hosts.any { it.display.equals(name, ignoreCase = true) }))
        ) return null
        return (if (adding) draft else source).copy(
            name = name, user = edited.user, auth = edited.auth,
            publicKey = edited.publicKey.takeIf { edited.auth == "key" },
            knownHost = fingerprint, credentialVersion = if (adding) null else id, lastConnected = null,
        )
    }
}
