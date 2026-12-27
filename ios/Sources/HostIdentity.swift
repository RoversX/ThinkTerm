import Foundation

extension Host {
    /// An existing host keeps its original Keychain account until its
    /// identity is replaced. A newly verified key gets fresh credentials.
    var credentialAccount: String {
        id.uuidString + (credentialVersion.map { "." + $0.uuidString } ?? "")
    }

    func sameServer(as other: Host) -> Bool {
        hostname.caseInsensitiveCompare(other.hostname) == .orderedSame
            && port == other.port && jumpHost == other.jumpHost
    }

    /// Only changes to the connection invalidate an in-flight handshake.
    /// The editor checks the full snapshot again before writing a record.
    func sameDial(as other: Host) -> Bool {
        id == other.id && hostname == other.hostname && port == other.port
            && user == other.user && auth == other.auth && remoteCommand == other.remoteCommand
            && knownHost == other.knownHost && credentialVersion == other.credentialVersion
            && jumpHost == other.jumpHost && otherAddresses == other.otherAddresses
    }

    func sameKeyRequest(as other: Host) -> Bool {
        var copy = self
        copy.lastConnected = other.lastConnected
        return copy == other
    }
}

/// A stopped handshake or a review started on the host's own page.
/// No action here can continue a handshake or switch a running session.
struct HostKeyReview {
    let source: Host
    let received: String?
    var jump = false

    static func valid(_ value: String) -> Bool {
        guard value.hasPrefix("SHA256:"), value.utf8.count == 50 else { return false }
        let encoded = String(value.dropFirst(7)) + "="
        guard let bytes = Data(base64Encoded: encoded), bytes.count == 32 else { return false }
        return bytes.base64EncodedString() == encoded
    }

    func matching(_ value: String, in hosts: [Host], user: String? = nil) -> Host? {
        guard Self.valid(value) else { return nil }
        return hosts.first {
            $0.id != source.id && source.sameServer(as: $0) && $0.knownHost == value
                && $0.user == (user ?? source.user)
        }
    }

    /// Other accounts may share the key, but updating one account must
    /// never prevent the rest from verifying a rotation independently.
    func suggestion(_ value: String, in hosts: [Host]) -> Host? {
        if let same = matching(value, in: hosts) { return same }
        guard source.knownHost != nil, Self.valid(value) else { return nil }
        return hosts.first { $0.id != source.id && source.sameServer(as: $0) && $0.knownHost == value }
    }

    func current(in hosts: [Host]) -> Bool {
        hosts.contains { $0.id == source.id && $0.sameKeyRequest(as: source) }
    }
}

/// The editor always starts with a fresh id. It cannot look up the old
/// password or key. Replacement keeps the host id and rotates just the
/// credential account once the user explicitly saves.
struct HostKeyEdit {
    let review: HostKeyReview
    let fingerprint: String
    let adding: Bool
    let id = UUID()

    var draft: Host {
        let source = review.source
        var host = adding ? Host() : source
        host.id = id
        host.credentialVersion = nil
        host.hostname = source.hostname
        host.port = source.port
        host.otherAddresses = source.otherAddresses
        host.jumpHost = source.jumpHost
        host.auth = source.auth
        host.publicKey = nil
        host.lastConnected = nil
        host.knownHost = nil
        if adding { host.autoConnect = false }
        return host
    }

    func validated(_ edited: Host, in hosts: [Host]) -> Host? {
        let source = review.source
        let name = edited.name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard source.knownHost != nil, review.current(in: hosts), HostKeyReview.valid(fingerprint),
              review.received == nil || review.received == fingerprint,
              fingerprint != source.knownHost, review.matching(fingerprint, in: hosts, user: edited.user) == nil,
              id == edited.id, !hosts.contains(where: { $0.id == id }),
              edited.hostname == source.hostname, edited.port == source.port,
              edited.jumpHost == source.jumpHost, edited.otherAddresses == source.otherAddresses,
              !edited.user.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              !adding || (!name.isEmpty && !hosts.contains { $0.display.caseInsensitiveCompare(name) == .orderedSame })
        else { return nil }
        var result = adding ? draft : source
        result.name = name
        result.user = edited.user
        result.auth = edited.auth
        result.publicKey = edited.auth == .key ? edited.publicKey : nil
        result.knownHost = fingerprint
        result.credentialVersion = adding ? nil : id
        result.lastConnected = nil
        return result
    }
}
