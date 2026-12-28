import SwiftUI

/// Fixed categories only. Names shown by a host, agent, or file never enter a report.
enum PerformancePage: String {
    case launch, repositories, threads, search, spacePicker, hosts, hostDetails, hostEditor, terminal, chat, sidebar, rightPanel, overview, paneMap
    case hostApproval, connection, keyboardPanel, settings, diagnostics, timeline, tailscale, onboarding, lock, menu, media, files, subtasks, serverStatus

    var title: String {
        switch self {
        case .launch: return tr("perf.launch")
        case .repositories: return tr("home.view.repos")
        case .threads: return tr("threads")
        case .search: return tr("search")
        case .spacePicker: return tr("home.view.pick")
        case .hosts: return tr("hosts")
        case .hostDetails: return tr("f.host")
        case .hostEditor: return tr("edithost")
        case .terminal: return tr("sec.terminal")
        case .chat: return tr("chat.open")
        case .sidebar: return tr("sidebar")
        case .rightPanel: return tr("panel.right")
        case .overview: return tr("overview")
        case .paneMap: return tr("panes.title")
        case .hostApproval: return tr("f.hostkey")
        case .connection: return tr("sec.connection")
        case .keyboardPanel: return tr("sec.keyboard")
        case .settings: return tr("settings")
        case .diagnostics: return tr("diagnostics")
        case .timeline: return tr("perf.timeline")
        case .tailscale: return "Tailscale"
        case .onboarding: return tr("ob.welcome")
        case .lock: return tr("lock.locked")
        case .menu: return tr("perf.menu")
        case .media: return tr("perf.media")
        case .files: return tr("perf.files")
        case .subtasks: return tr("perf.subtasks")
        case .serverStatus: return tr("monitor.title")
        }
    }

    var level: Int {
        switch self {
        case .threads, .search, .repositories: return 0
        case .hosts: return 1
        case .hostDetails: return 2
        case .terminal, .chat, .sidebar, .rightPanel, .overview, .paneMap, .connection, .keyboardPanel: return 3
        case .onboarding, .launch, .serverStatus: return 4
        case .spacePicker, .hostApproval, .menu, .media, .files, .subtasks: return 5
        case .settings: return 6
        case .diagnostics, .tailscale, .hostEditor: return 7
        case .timeline: return 8
        case .lock: return 9
        }
    }
}

private struct PerformancePageMarker: ViewModifier {
    let page: PerformancePage?
    @AppStorage(PerformanceHistory.preference) private var enabled = false
    @State private var owner = UUID()
    @State private var appeared = false
    func body(content: Content) -> some View {
        content
            .onAppear {
                appeared = true
                if enabled { PerformanceHistory.shared.show(page, owner: owner) }
            }
            .onChange(of: enabled ? page : nil) { _, value in
                if appeared { PerformanceHistory.shared.show(value, owner: owner) }
            }
            .onDisappear {
                appeared = false
                PerformanceHistory.shared.show(nil, owner: owner)
            }
    }
}

extension View {
    func performancePage(_ page: PerformancePage?) -> some View {
        modifier(PerformancePageMarker(page: page))
    }
}
