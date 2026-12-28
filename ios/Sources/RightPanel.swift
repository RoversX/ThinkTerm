import Combine
import SwiftUI

/// Keep taps off the terminal while a cover settles. In a narrow iPad
/// window the exposed strip beside the panel also dismisses it.
struct RightPanelShade: View {
    let motion: CoverMotion
    let dim: Bool
    let done: () -> Void

    var body: some View {
        Color.black.opacity(dim ? 0.22 * motion.shown : 0)
            .ignoresSafeArea()
            .contentShape(Rectangle())
            .onTapGesture { if dim && motion.phase == .open { done() } }
            .accessibilityHidden(true)
    }
}

/// Agents from all connected hosts, and the files of this one. Only a visible
/// terminal offers snippets: its focused pane can change independently of
/// the chat.
struct RightPanel: View {
    let model: TerminalModel
    let onHost: ((UUID, Bool) -> Void)?
    let fullScreen: Bool
    let docked: Bool
    let selection: Selection
    let done: () -> Void
    @ObservedObject private var lang = AppLanguage.shared
    @ObservedObject private var snippets = SnippetStore.shared
    @Environment(\.accessibilityReduceTransparency) private var solid
    @Environment(\.colorScheme) private var scheme
    /// The face picked since the panel came up.
    @State private var picked: Face?
    @State private var room = EdgeInsets()

    /// Capture just the selection in TerminalScreen, which already observes
    /// the current session. Terminal focus can change underneath a chat.
    struct Selection {
        let pane: Int?
        let chatAgent: String?
        let snippetsReady: Bool
        let connected: Bool

        init(_ model: TerminalModel) {
            pane = model.chatWith?.pane ?? model.panes?.panes.first(where: { $0.focused })?.pane
            chatAgent = model.chatWith?.agent
            snippetsReady = model.canSendSnippet
            connected = model.listReady && !model.reconnecting
        }
    }

    private var faces: [Face] { selection.chatAgent == nil ? Face.allCases : [.agents, .files] }

    /// The one on show: files again if the panel was put away there.
    private var face: Face {
        let face = picked ?? (model.files.kept ? .files : .agents)
        return faces.contains(face) ? face : .agents
    }

    enum Face: String, CaseIterable, Identifiable {
        case agents, files, snippets
        var id: String { rawValue }
        var label: String {
            switch self {
            case .agents: return tr("panel.agents")
            case .files: return tr("panel.files")
            case .snippets: return tr("p.snippets")
            }
        }
        var symbol: String {
            switch self {
            case .agents: return "eye"
            case .files: return "folder"
            case .snippets: return "chevron.left.forwardslash.chevron.right"
            }
        }
    }

    var body: some View {
        // A dark terminal can still be behind the light interface while
        // it repaints. Keep the smaller lines legible over that frame.
        let tint = scheme == .light ? 0.75 : SpaceList.coverGround
        let ground = Color.chromeBackdrop.opacity(fullScreen && !solid ? tint : 1)
        Group {
            if face == .files {
                FilesFace(model: model, files: model.files, compact: !fullScreen, connected: selection.connected)
                    .id(ObjectIdentifier(model))
            } else {
                ScrollView {
                    Group {
                        if face == .agents {
                            AgentList(current: model, selection: selection, onHost: onHost, compact: !fullScreen) {
                                if !docked { done() }
                            }
                        } else {
                            LazyVStack(alignment: .leading, spacing: 2) { snippetRows }
                        }
                    }
                    .padding(.horizontal, fullScreen ? 12 : 6)
                    .padding(.bottom, 24)
                    .frame(maxWidth: ThreadsHome.readableWidth)
                    .frame(maxWidth: .infinity)
                }
                .id(face)
            }
        }
        .foregroundColor(.primary)
        .floatingBar(edge: .top, fading: ground, scrim: solid) {
            VStack(spacing: 0) {
                header
                if face == .files {
                    FilesBar(model: model, files: model.files, compact: !fullScreen, connected: selection.connected)
                }
            }
            .modifier(CoverBars())
        }
        .barRoom(.top, height: fullScreen ? 60 : 52, $room)
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        .overlay(alignment: .leading) {
            if !fullScreen {
                Rectangle().fill(Color.primary.opacity(0.08)).frame(width: 1).ignoresSafeArea()
            }
        }
        .modifier(ListGround(ground: ground, fromRight: true))
    }

    private var header: some View {
        HStack(spacing: 10) {
            // All of them told apart the same way in the room there is: by
            // icon and word, by word, by icon.
            let font: Font = fullScreen ? .subheadline : .footnote
            ViewThatFits(in: .horizontal) {
                tabs(font) { Label($0.label, systemImage: $0.symbol).labelStyle(FaceLabel()) }
                tabs(font) { Text($0.label) }
                tabs(fullScreen ? .footnote : .caption) { Text($0.label) }
                tabs(font) { Image(systemName: $0.symbol) }
            }
            .padding(4)
            .glassCapsule()
            Button(action: done) {
                DesktopIcon(name: "chevron-right")
                    .frame(width: 44, height: 44)
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .glassCircle()
            .accessibilityLabel(tr("close"))
        }
        .padding(.leading, max(fullScreen ? 14 : 10, fullScreen ? room.leading : 0))
        .padding(.trailing, max(fullScreen ? 14 : 10, room.trailing))
        .padding(.top, (fullScreen ? 6 : 4) + max(0, room.top))
        .padding(.bottom, fullScreen ? 8 : 4)
        .frame(maxWidth: ThreadsHome.readableWidth)
        .frame(maxWidth: .infinity)
    }

    /// Which panel: one piece of glass, the one on show lit. Each is as wide
    /// as the next, so each asks for the room of the widest.
    private func tabs<Mark: View>(_ font: Font, @ViewBuilder _ mark: @escaping (Face) -> Mark) -> some View {
        HStack(spacing: 4) {
            ForEach(faces) { item in
                Button {
                    picked = item
                    model.files.kept = item == .files
                } label: {
                    ZStack {
                        ForEach(faces) { mark($0).fontWeight(.semibold).hidden() }
                        mark(item).fontWeight(face == item ? .semibold : .regular)
                    }
                    .font(font)
                    .foregroundColor(face == item ? .primary : .secondary)
                    .lineLimit(1)
                    .padding(.horizontal, 4)
                    .frame(maxWidth: .infinity)
                    .frame(height: fullScreen ? 38 : 36)
                    .background(face == item ? Color.primary.opacity(0.14) : Color.clear, in: Capsule())
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .disabled(item == .snippets && !selection.snippetsReady)
                .accessibilityLabel(item.label)
                .accessibilityAddTraits(face == item ? .isSelected : [])
            }
        }
    }

    private struct FaceLabel: LabelStyle {
        func makeBody(configuration: Configuration) -> some View {
            HStack(spacing: 6) {
                configuration.icon.imageScale(.small)
                configuration.title
            }
        }
    }

    /// The mark a state of an agent or a sub-task is drawn with.
    static func status(_ state: String) -> String {
        switch state {
        case "working": return "Running"
        case "blocked": return "NeedsAttention"
        // Stopped on an error: the desktop's red cross, not a wait's amber.
        case "error": return "Failed"
        case "done": return "Done"
        default: return "Idle"
        }
    }

    // MARK: snippets

    @ViewBuilder
    private var snippetRows: some View {
        Label(model.host?.display ?? tr("thismac"), systemImage: model.host?.iconSymbol ?? "desktopcomputer")
            .font(.subheadline.weight(.semibold))
            .lineLimit(1)
            .padding(.horizontal, 12)
            .padding(.top, 16)
            .padding(.bottom, 6)
        ForEach(snippets.items) { snippet in
            Button {
                guard model.canSendSnippet else { return }
                model.text(snippet.text)
                if snippet.runs { model.key("Enter") }
                KeyHistory.shared.record(snippet.text)
                KeyCaps.tap()
                done()
            } label: {
                HStack(spacing: 10) {
                    Image(systemName: "terminal")
                        .foregroundStyle(.secondary)
                        .frame(width: 32, height: 32)
                        .background(Color.primary.opacity(0.06), in: RoundedRectangle(cornerRadius: 9))
                    Text(snippet.text)
                        .font(.system(size: 14, design: .monospaced))
                        .lineLimit(2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if snippet.runs {
                        Text(tr("p.run")).font(.footnote).foregroundColor(.accentColor)
                    }
                }
                .padding(.horizontal, 12)
                .frame(minHeight: 54)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(!selection.snippetsReady)
        }
    }
}

/// Pane numbers are local to a server. Keep each row with its session,
/// including while the first-tap question is up.
private struct PanelAgent: Identifiable {
    struct ID: Hashable {
        let session: ObjectIdentifier
        let connection: UInt64
        let pane: Int
    }
    let model: TerminalModel
    let connection: UInt64
    let machine: String
    let row: AgentRow
    var id: ID { ID(session: ObjectIdentifier(model), connection: connection, pane: row.pane) }
    var hostID: UUID { model.host?.id ?? Sessions.probeId }

    func resolve(in sessions: Sessions) -> AgentRow? {
        guard sessions.existing(hostID) === model else { return nil }
        model.refreshViews()
        guard let listing = model.currentAgents, listing.connection == connection else { return nil }
        return listing.rows.first {
            $0.pane == row.pane && $0.agent_id == row.agent_id && $0.thread == row.thread
        }
    }
}

/// Watch the listings and connection changes, not each terminal's screen.
private final class AgentListWatch: ObservableObject {
    let objectWillChange = ObservableObjectPublisher()
    private var watched: [ObjectIdentifier] = []
    private var subscription: AnyCancellable?

    func watch(_ models: [TerminalModel]) {
        let ids = models.map(ObjectIdentifier.init)
        guard ids != watched else { return }
        watched = ids
        subscription = Publishers.MergeMany(models.flatMap { model -> [AnyPublisher<Void, Never>] in
            [
                model.$agents.dropFirst().map { _ in () }.eraseToAnyPublisher(),
                model.$connection.removeDuplicates().dropFirst().map { _ in () }.eraseToAnyPublisher(),
                model.$reconnecting.dropFirst().map { _ in () }.eraseToAnyPublisher(),
                model.$iconsRevision.dropFirst().map { _ in () }.eraseToAnyPublisher(),
            ]
        })
        .receive(on: RunLoop.main)
        .sink { [weak self] in self?.objectWillChange.send() }
    }
}

private struct AgentList: View {
    let current: TerminalModel
    let selection: RightPanel.Selection
    let onHost: ((UUID, Bool) -> Void)?
    let compact: Bool
    let done: () -> Void

    @EnvironmentObject private var store: HostStore
    @EnvironmentObject private var sessions: Sessions
    @StateObject private var watch = AgentListWatch()
    @State private var chatAsk: (() -> Void)?

    private static let order = ["blocked", "error", "done", "working", "idle", "unknown"]

    var body: some View {
        let models = onHost == nil ? [current] : listedHosts(store).compactMap { sessions.existing($0.id) }
        let _ = watch.watch(models)
        let rows = models.flatMap { model -> [PanelAgent] in
            guard let listing = model.currentAgents, let connection = listing.connection else { return [] }
            let machine = model.host?.display ?? tr("thismac")
            return listing.rows.map { PanelAgent(model: model, connection: connection, machine: machine, row: $0) }
        }
        let groups = Dictionary(grouping: rows) { $0.row.state }
        LazyVStack(alignment: .leading, spacing: compact ? 1 : 2) {
            if rows.isEmpty {
                ContentUnavailableView(tr("home.agents.none"), systemImage: "eye")
                    .padding(.top, 40)
            }
            ForEach(Self.order, id: \.self) { state in
                if let group = groups[state], let first = group.first {
                    HStack(spacing: compact ? 6 : 8) {
                        ThreadMark(status: RightPanel.status(state), dot: "Open", size: 8)
                            .accessibilityHidden(true)
                        Text(first.row.state_label)
                            .font(compact ? .footnote.weight(.semibold) : .subheadline.weight(.semibold))
                        Text(group.count, format: .number)
                            .font(.footnote.monospacedDigit())
                            .foregroundStyle(.secondary)
                        Rectangle()
                            .fill(Color.primary.opacity(0.12))
                            .frame(height: 1)
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityAddTraits(.isHeader)
                    .padding(.horizontal, compact ? 8 : 12)
                    .padding(.top, compact ? 10 : 18)
                    .padding(.bottom, compact ? 2 : 4)
                    ForEach(group) { item in agentRow(item) }
                }
            }
        }
        .background {
            // Share the off-screen readers with Threads and release them
            // when the panel closes or switches to snippets.
            ForEach(models, id: \.host?.id) { model in
                if model !== current && model.isConnected {
                    Color.clear.task(id: ObjectIdentifier(model)) { await keepViewsListed(model) }
                }
            }
        }
        .modifier(ChatFirstAsk(then: $chatAsk))
    }

    private func open(_ item: PanelAgent, chat: Bool) {
        let model = item.model
        guard let row = item.resolve(in: sessions), model === current || onHost != nil else { return }
        if model === current, chat, row.chat == true, let shown = model.chatWith,
           shown.pane == row.pane, shown.agent == row.agent_id {
            done()
            return
        }
        if let thread = row.thread, let space = model.tree?.thread(where: { $0.id == thread })?.space, !space.current {
            model.setSpace(space.id)
        }
        if chat && row.chat == true {
            model.openChat(row)
        } else {
            model.closeChat()
            model.chromeClick("pane", pane: row.pane)
        }
        done()
        if model !== current { onHost?(item.hostID, false) }
    }

    private func agentRow(_ item: PanelAgent) -> some View {
        let model = item.model
        let row = item.row
        let said = [row.kind, row.said].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        let title = row.place.isEmpty ? row.name : row.place
        let subtitle = row.place.isEmpty ? item.machine : "\(item.machine) · \(row.name)"
        let detail = said.isEmpty ? (row.title == title ? "" : row.title) : said
        let more = !detail.isEmpty || row.progress != nil || !row.subtasks_summary.isEmpty
        let chats = row.chat == true
        let iconSize: CGFloat = compact ? 26 : 34
        let selected = model === current && row.pane == selection.pane
            && (selection.chatAgent == nil || row.agent_id == selection.chatAgent)
        return SidebarRow(
            lead: AnyView(AgentIcon(core: model.core, paneCard: row.pane_card, agent: row.agent_id,
                                    revision: model.iconsRevision, size: iconSize)),
            title: title,
            subtitle: subtitle,
            compact: compact,
            titleColor: selected ? .accentColor : nil,
            trailing: chats ? AnyView(chatButton(item)) : nil,
            below: more ? AnyView(agentMore(item, detail: detail)) : nil
        ) {
            let tap = { open(item, chat: AppSettings.shared.chatFirst) }
            if chats && !AppSettings.shared.chatFirstAsked {
                chatAsk = tap
            } else {
                tap()
            }
        }
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityActions {
            if chats { Button(tr("chat.open")) { open(item, chat: true) } }
            if !row.subtasks_summary.isEmpty {
                Button(row.subtasks_summary) { toggleSubtasks(item) }
            }
        }
        .padding(.vertical, compact ? 0 : (more ? 1 : 5))
    }

    private func toggleSubtasks(_ item: PanelAgent) {
        guard let row = item.resolve(in: sessions) else { return }
        item.model.toggleSubtasks(pane: row.pane)
    }

    /// The round button that opens an agent's chat, lit while it waits on you.
    private func chatButton(_ item: PanelAgent) -> some View {
        let row = item.row
        let waiting = row.state == "blocked"
        return Button {
            open(item, chat: true)
        } label: {
            Image(systemName: "bubble.left")
                .font(.system(size: compact ? 13 : 14, weight: .medium))
                .foregroundStyle(waiting ? Color.accentColor : Color.secondary)
                .frame(width: compact ? 28 : 34, height: compact ? 28 : 34)
                .background((waiting ? Color.accentColor : Color.secondary).opacity(waiting ? 0.16 : 0.1), in: Circle())
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(tr("chat.open"))
    }

    /// What an agent said of its progress under its row, as the web's
    /// panel shows it: how far it got, and its sub-tasks folded into one
    /// line that a tap opens into the list.
    private func agentMore(_ item: PanelAgent, detail: String) -> some View {
        let row = item.row
        return VStack(alignment: .leading, spacing: compact ? 1 : 4) {
            if !detail.isEmpty {
                Text(detail)
                    .font(compact ? .caption.leading(.tight) : .footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .padding(.top, compact ? -3.5 : 0)
            }
            if let progress = row.progress {
                let fraction = Double(min(max(progress, 0), 100)) / 100
                HStack(spacing: 10) {
                    ProgressView(value: fraction)
                        .progressViewStyle(.linear)
                        .tint(.accentColor)
                    Text(fraction, format: .percent)
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(.secondary)
                        .accessibilityHidden(true)
                }
            }
            if !row.subtasks_summary.isEmpty {
                // A target of its own inside the row: it opens or folds the
                // list rather than showing the pane.
                Button {
                    toggleSubtasks(item)
                } label: {
                    HStack(spacing: 6) {
                        DesktopIcon(name: "chevron-right", size: 12)
                            .foregroundColor(.secondary)
                            .rotationEffect(.degrees(row.subtasks_open ? 90 : 0))
                        Text(row.subtasks_summary)
                            .font(.footnote)
                            .foregroundColor(.secondary)
                            .lineLimit(2)
                            .multilineTextAlignment(.leading)
                        Spacer(minLength: 0)
                    }
                    .frame(minHeight: 32)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                if row.subtasks_open {
                    VStack(alignment: .leading, spacing: compact ? 4 : 6) {
                        ForEach(Array(row.subtasks.enumerated()), id: \.offset) { _, sub in
                            HStack(spacing: 6) {
                                ThreadMark(status: RightPanel.status(sub.state), dot: "Open", size: 7)
                                Text(sub.label)
                                    .font(.footnote)
                                    .foregroundColor(.secondary)
                                    .lineLimit(1)
                            }
                        }
                        if row.more_subtasks > 0 {
                            Text(tr("agents.more", row.more_subtasks))
                                .font(.footnote)
                                .foregroundColor(.secondary)
                        }
                    }
                    .padding(.leading, 18)
                    .padding(.bottom, 8)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
