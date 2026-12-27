import Combine
import SwiftUI

/// The hosts, each a row that opens its own page; connecting is that page's,
/// a row's menu's, or home's. The automated flows reach the probe's local
/// sshd by their launch arguments, with no row of its own here.
struct HostsView: View {
    var onDeleted: ((UUID) -> Void)? = nil
    @EnvironmentObject var store: HostStore
    @EnvironmentObject var sessions: Sessions
    /// Another host's terminal in place of one opened here (its sidebar's
    /// Space menu), from Threads.
    @Environment(\.openTerminal) private var openTerminal
    /// Threads' stack, this page's own on it: none on the automated flows'.
    @Environment(\.threadsPath) private var threadsPath
    @ObservedObject private var lang = AppLanguage.shared
    @State private var adding = false
    @State private var search = ""
    @State private var pendingDelete: Host?
    /// A host others are reached through, asked to be deleted: it is not.
    @State private var jumpInUse: Host?
    @State private var connecting: ConnectTarget?
    /// A host about to be added for a machine of the tailnet.
    @State private var addingMachine: Host?
    /// Putting the hosts in order: each row drags by its handle.
    @State private var editMode: EditMode = .inactive

    var body: some View {
        List {
            if store.hosts.isEmpty {
                Section {
                    HostsEmptyState { adding = true }
                }
                .listRowBackground(Color.clear)
                .listRowSeparator(.hidden)
            } else if matches.isEmpty {
                Section {
                    Text(tr("hosts.nomatch.q", search))
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .center)
                        .padding(.vertical, 24)
                }
                .listRowBackground(Color.clear)
                .listRowSeparator(.hidden)
            } else if sections.count == 1, sections[0].title == nil {
                Section {
                    ForEach(sections[0].hosts) { row($0) }
                        .onMove(perform: mover(sections[0]))
                }
            } else {
                ForEach(sections) { group in
                    Section(group.title ?? tr("hosts.other")) {
                        ForEach(group.hosts) { row($0) }
                            .onMove(perform: mover(group))
                    }
                }
            }

            // The tailnet ThinkTerm joined by itself, and its machines.
            TailnetSection(
                saved: { peer in
                    let names = peer.names(among: TailnetStore.shared.machines)
                    return store.hosts.first { names.contains($0.hostname.lowercased()) }
                },
                add: { addingMachine = $0 }
            )
        }
        .listStyle(.insetGrouped)
        .environment(\.editMode, $editMode)
        .scrollContentBackground(.hidden)
        .background(Color.pageBackdrop.ignoresSafeArea())
        .performancePage(.hosts)
        .navigationTitle(tr("hosts"))
        .navigationBarTitleDisplayMode(.large)
        .searchable(text: $search, placement: .navigationBarDrawer, prompt: tr("hosts.search"))
        .navigationDestination(for: Host.self) { host in
            page(host)
        }
        // A host's page opens its terminal by value, in this same stack.
        .navigationDestination(for: HostTerminal.self) { target in
            terminal(target.host)
        }
        // The menu's Connect on a stack with no path to push it on (the
        // automated flows'): a type of its own, so as not to fight the
        // value-based destinations above.
        .navigationDestination(item: $connecting) { target in
            terminal(target.host)
        }
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if editMode.isEditing {
                    Button(tr("done")) { withAnimation { editMode = .inactive } }
                        .fontWeight(.semibold)
                } else {
                    if canReorder {
                        Button(tr("edit")) { withAnimation { editMode = .active } }
                    }
                    Button { adding = true } label: { Image(systemName: "plus") }
                        .accessibilityLabel(tr("hosts.add"))
                }
            }
        }
        .sheet(isPresented: $adding) {
            HostEditView(host: Host()) { host, secret, passphrase in keep(host, secret: secret, passphrase: passphrase) }
                .environmentObject(store)
        }
        .sheet(item: $addingMachine) { machine in
            HostEditView(host: machine) { host, secret, passphrase in keep(host, secret: secret, passphrase: passphrase) }
                .environmentObject(store)
        }
        .confirmationDialog(
            tr("host.delete.title"),
            isPresented: Binding(get: { pendingDelete != nil }, set: { if !$0 { pendingDelete = nil } }),
            titleVisibility: .visible,
            presenting: pendingDelete
        ) { host in
            Button(tr("host.delete.confirm", host.display), role: .destructive) { remove(host) }
            Button(tr("cancel"), role: .cancel) {}
        } message: { _ in
            Text(tr("host.delete.body"))
        }
        .alert(
            tr("jump.inuse.title"),
            isPresented: Binding(get: { jumpInUse != nil }, set: { if !$0 { jumpInUse = nil } }),
            presenting: jumpInUse
        ) { _ in
            Button(tr("ok"), role: .cancel) { jumpInUse = nil }
        } message: { host in
            Text(tr("jump.inuse.body", store.reachedThrough(host.id).map(\.display).joined(separator: ", ")))
        }
    }

    @ViewBuilder private func terminal(_ host: Host) -> some View {
        if let current = store.hosts.first(where: { $0.id == host.id }) {
            let session = sessions.model(for: current, store: store)
            TerminalScreen(model: session, onHost: openTerminal)
                .id(ObjectIdentifier(session))
        }
    }

    /// Into `host`'s terminal from its row's menu: by value on Threads'
    /// stack, as its page's Connect goes there. Pushed by a flag, it was no
    /// part of the path: the hosts' page its sidebar pushes by value
    /// (`openHosts`) took its place, and back from that went past it.
    private func connect(_ host: Host) {
        if let threadsPath {
            threadsPath.wrappedValue.append(HostTerminal(host: host))
        } else {
            connecting = ConnectTarget(host: host)
        }
    }

    /// Delete, once asked: not a host others are reached through.
    private func askDelete(_ host: Host) {
        if store.reachedThrough(host.id).isEmpty { pendingDelete = host } else { jumpInUse = host }
    }

    /// A host's own page: its picture and session, its settings to edit.
    private func page(_ host: Host) -> some View {
        HostEditView(
            host: host,
            page: HostPage(
                sessions: sessions,
                // As the store has it now: the page may have saved edits.
                duplicate: { duplicate(store.hosts.first { $0.id == host.id } ?? host) },
                delete: { remove(host) }
            )
        ) { host, secret, passphrase in
            keep(host, secret: secret, passphrase: passphrase)
        }
    }

    @ViewBuilder
    private func row(_ host: Host) -> some View {
        NavigationLink(value: host) {
            HostRow(host: host, session: sessions.existing(host.id), line: store.line(for: host))
        }
        .swipeActions(edge: .trailing) {
            Button(role: .destructive) { askDelete(host) } label: { Label(tr("delete"), systemImage: "trash") }
            Button { connect(host) } label: { Label(tr("connect"), systemImage: "bolt.horizontal") }
                .tint(.green)
        }
        .contextMenu {
            Button { connect(host) } label: { Label(tr("connect"), systemImage: "bolt.horizontal") }
            if let session = sessions.existing(host.id), session.isConnected {
                // Disconnected, not closed: a session the list no longer
                // holds is one home connects again.
                Button { sessions.existing(host.id)?.disconnect() } label: { Label(tr("disconnect"), systemImage: "power") }
            }
            Button { duplicate(host) } label: { Label(tr("duplicate"), systemImage: "plus.square.on.square") }
            if host.knownHost != nil {
                Button { sessions.forgetHostKey(host.id, store: store) } label: { Label(tr("forgetkey"), systemImage: "xmark.shield") }
            }
            Divider()
            Button(role: .destructive) { askDelete(host) } label: { Label(tr("delete"), systemImage: "trash") }
        }
    }

    /// Keeps a host as edited or added, its secret in the Keychain; a
    /// session open on it takes the edit, as stored: another address, login
    /// or key is a connection made again.
    private func keep(_ host: Host, secret: String, passphrase: String?) {
        let before = store.hosts.first { $0.id == host.id }
        if !secret.isEmpty { Keychain.save(secret, account: host.credentialAccount) }
        if let passphrase { Keychain.save(passphrase, account: host.credentialAccount + ".passphrase") }
        store.upsert(host)
        guard let saved = store.hosts.first(where: { $0.id == host.id }) else { return }
        let credentialsChanged = !secret.isEmpty || passphrase != nil
        sessions.existing(host.id)?.applyHostEdit(saved, credentialsChanged: credentialsChanged, connectOnSave: false)
        sessions.jumpHostKept(before: before, saved: saved, credentialsChanged: credentialsChanged, store: store)
    }

    private func remove(_ host: Host) {
        sessions.close(host.id)
        store.remove(host)
        onDeleted?(host.id)
    }

    /// A copy under a new id, with the Keychain secret copied across so the
    /// duplicate connects without being re-keyed.
    private func duplicate(_ host: Host) {
        var copy = host
        copy.id = UUID()
        copy.credentialVersion = nil
        copy.name = (host.name.isEmpty ? host.display : host.name) + tr("host.copysuffix")
        copy.lastConnected = nil
        if let secret = Keychain.load(account: host.credentialAccount) {
            Keychain.save(secret, account: copy.credentialAccount)
        }
        if let passphrase = Keychain.load(account: host.credentialAccount + ".passphrase") {
            Keychain.save(passphrase, account: copy.credentialAccount + ".passphrase")
        }
        store.upsert(copy)
    }

    /// Order is the whole list's: not while a search shows part of it. A
    /// row moves within its own section, so only while one has two or more.
    private var canReorder: Bool {
        search.trimmingCharacters(in: .whitespaces).isEmpty && sections.contains { $0.hosts.count > 1 }
    }

    /// A section's rows moved: the store keeps the order, which home, the
    /// sidebar's Space menu and its swipes follow. A section of one has
    /// nowhere to move its row: no handle.
    private func mover(_ section: HostSection) -> ((IndexSet, Int) -> Void)? {
        guard canReorder, section.hosts.count > 1 else { return nil }
        return { from, to in
            var ids = section.hosts.map(\.id)
            ids.move(fromOffsets: from, toOffset: to)
            store.reorder(ids)
        }
    }

    private var matches: [Host] {
        let query = search.trimmingCharacters(in: .whitespaces).lowercased()
        guard !query.isEmpty else { return store.hosts }
        return store.hosts.filter { host in
            [host.name, host.hostname, host.user, host.group].contains { $0.lowercased().contains(query) }
        }
    }

    /// One section per group once any host has one, ungrouped hosts last;
    /// a single title-less section when nobody uses groups.
    private var sections: [HostSection] {
        let hosts = matches
        guard store.hosts.contains(where: { !$0.group.isEmpty }) else {
            return [HostSection(id: "all", title: nil, hosts: hosts)]
        }
        var byGroup: [String: [Host]] = [:]
        for host in hosts { byGroup[host.group, default: []].append(host) }
        var out = byGroup.keys.filter { !$0.isEmpty }.sorted().map {
            HostSection(id: "g:" + $0, title: $0, hosts: byGroup[$0] ?? [])
        }
        if let ungrouped = byGroup[""], !ungrouped.isEmpty {
            out.append(HostSection(id: "other", title: nil, hosts: ungrouped))
        }
        return out
    }
}

private struct HostSection: Identifiable {
    let id: String
    let title: String?
    let hosts: [Host]
}

/// The push target for the menu's Connect where there is no path to push
/// a `HostTerminal` on. Its own type so it does not collide with the list's
/// `navigationDestination(for: Host.self)`.
private struct ConnectTarget: Hashable {
    let host: Host
}

/// A host's terminal, pushed from its page, or its row's menu.
struct HostTerminal: Hashable {
    let host: Host
}

/// One host: its picture, with a dot while its session is up or on its
/// way, its name and its address.
struct HostRow: View {
    let host: Host
    /// The host's open session, if any.
    var session: TerminalModel? = nil
    /// Its address and what it is reached through (`HostStore.line`).
    var line: String? = nil
    @ObservedObject private var lang = AppLanguage.shared
    /// The other address its session went through, if it went through one:
    /// kept from the session's, so the row redraws for that alone.
    @State private var via: String?
    /// Whether QUIC carries its session, kept likewise.
    @State private var quic = false

    var body: some View {
        HostRowLayout(title: host.title, subtitle: HostStore.withVia(line ?? host.address, via, quic), monospaced: true, session: session) {
            Image(systemName: host.iconSymbol).font(.system(size: 17, weight: .medium))
        }
        .onReceive(session?.$reachedVia.eraseToAnyPublisher() ?? Just(nil).eraseToAnyPublisher()) { via = $0 }
        .onReceive(session?.$reachedQuic.eraseToAnyPublisher() ?? Just(false).eraseToAnyPublisher()) { quic = $0 }
    }
}

/// The square a host or a machine leads with: its picture on a quiet fill,
/// and the session's dot at the corner (`SessionDot`).
struct HostTile<Mark: View>: View {
    var size: CGFloat = 40
    var session: TerminalModel? = nil
    @ViewBuilder var mark: () -> Mark

    var body: some View {
        mark()
            .foregroundStyle(Color.primary.opacity(0.88))
            .frame(width: size, height: size)
            .background(
                RoundedRectangle(cornerRadius: size * 0.28, style: .continuous)
                    .fill(Color(.tertiarySystemFill))
            )
            .overlay(alignment: .bottomTrailing) {
                if let session {
                    SessionDot(model: session).offset(x: 3, y: 3)
                }
            }
    }
}

/// The shape of a row: a tile, a name, and an address under it.
struct HostRowLayout<Mark: View>: View {
    let title: String
    let subtitle: String
    /// The address in the terminal's kind of type.
    var monospaced = false
    var session: TerminalModel? = nil
    @ViewBuilder var mark: () -> Mark

    var body: some View {
        HStack(spacing: 12) {
            HostTile(session: session, mark: mark)
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.body.weight(.semibold)).lineLimit(1)
                Text(subtitle)
                    .font(monospaced ? .footnote.monospaced() : .footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 0)
        }
        .padding(.vertical, 3)
    }
}

struct HostsEmptyState: View {
    var add: () -> Void
    @ObservedObject private var lang = AppLanguage.shared

    var body: some View {
        VStack(spacing: 10) {
            Image(systemName: "server.rack")
                .font(.system(size: 46, weight: .light))
                .foregroundStyle(.secondary)
                .padding(.bottom, 4)
            Text(tr("hosts.empty"))
                .font(.title3.weight(.semibold))
            Text(tr("hosts.empty.body"))
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
            Button(action: add) {
                Label(tr("hosts.add"), systemImage: "plus")
                    .font(.headline)
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .padding(.top, 14)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 32)
        .frame(maxWidth: .infinity)
    }
}

extension Host {
    /// The headline of a row: `display` would repeat the address below it
    /// when the host has no name.
    var title: String { name.isEmpty ? hostname : name }
}
