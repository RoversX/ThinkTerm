import SwiftUI

/// A change needs a separate decision from the first connection. The old
/// connection has stopped, so this sheet never offers a sign-in action.
struct HostKeyReviewView: View {
    @Environment(\.dismiss) private var dismiss
    @EnvironmentObject private var store: HostStore
    let review: HostKeyReview
    let sessions: Sessions
    var isCurrent: () -> Bool = { true }
    var finished: () -> Void = {}

    @State private var entered = ""
    @State private var confirmed: String?
    @State private var edit: HostKeyEdit?
    @State private var failed = false

    private var fingerprint: String {
        review.received ?? entered.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    var body: some View {
        Group {
            if let edit {
                HostEditView(host: edit.draft, verification: edit) { draft, secret, passphrase in
                    guard isCurrent(), let saved = store.keepVerified(
                        edit, draft: draft, secret: secret, passphrase: passphrase
                    ) else {
                        failed = true
                        return
                    }
                    if !edit.adding { sessions.replacedHostKey(saved, previous: review.source, store: store) }
                    finished()
                    dismiss()
                }
                .id(edit.id)
            } else {
                let current = review.current(in: store.hosts)
                let other = current ? review.suggestion(fingerprint, in: store.hosts) : nil
                NavigationStack {
                    Form {
                        Section {
                            Label(review.source.display, systemImage: review.jump ? "arrow.triangle.branch" : "server.rack")
                            Text(verbatim: "\(review.source.hostname):\(review.source.port)")
                                .foregroundStyle(.secondary)
                            if review.received != nil && other == nil {
                                Label(tr("hostkey.stopped"), systemImage: "exclamationmark.triangle.fill")
                                    .foregroundStyle(.orange)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                        if let other {
                            Section(tr("hostkey.match")) {
                                Label(other.display, systemImage: other.iconSymbol)
                                Text(verbatim: store.line(for: other)).foregroundStyle(.secondary)
                                Text(tr("hostkey.usematch"))
                            }
                        }
                        if let previous = review.source.knownHost {
                            Section(tr("hostkey.previous")) { value(previous) }
                        }
                        Section(tr("hostkey.received")) {
                            if review.received == nil {
                                TextField("SHA256:…", text: $entered, axis: .vertical)
                                    .font(.system(.body, design: .monospaced))
                                    .textInputAutocapitalization(.never)
                                    .autocorrectionDisabled()
                                    .onChange(of: entered) { _, _ in confirmed = nil }
                            } else {
                                value(fingerprint)
                            }
                        }
                        if other?.user == review.source.user {
                            Button(tr("done")) { finished(); dismiss() }
                        } else if current && review.source.knownHost != nil {
                            decision
                        } else {
                            Text(tr("hostkey.stale")).foregroundStyle(.secondary)
                        }
                    }
                    .navigationTitle(tr(review.jump ? "hostkey.jump" : "f.hostkey"))
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button(tr("cancel")) { finished(); dismiss() }
                        }
                    }
                }
            }
        }
        .alert(tr("hostkey.unsaved"), isPresented: $failed) {
            Button(tr("ok"), role: .cancel) {}
        }
    }

    @ViewBuilder private var decision: some View {
        if !HostKeyReview.valid(fingerprint) || review.source.knownHost == fingerprint {
            if !fingerprint.isEmpty { Text(tr("hostkey.invalid")).foregroundStyle(.secondary) }
        } else if confirmed != fingerprint {
            Section {
                Button(tr("hostkey.verified")) { confirmed = fingerprint }
            } footer: {
                Text(tr("hostkey.verify"))
            }
        } else {
            Section {
                Button(tr("hostkey.another")) {
                    edit = HostKeyEdit(review: review, fingerprint: fingerprint, adding: true)
                }
                Button(tr("hostkey.replace"), role: .destructive) {
                    edit = HostKeyEdit(review: review, fingerprint: fingerprint, adding: false)
                }
            } footer: {
                Text(tr("hostkey.separate"))
            }
        }
    }

    private func value(_ text: String) -> some View {
        Text(verbatim: text).font(.system(.body, design: .monospaced))
            .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
    }
}
