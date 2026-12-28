import SwiftUI
import Charts

private let defaultMonitorInterval = 5
private let monitorIntervals = [3, defaultMonitorInterval, 7]

// MARK: - What the core publishes ("monitor", "monitor_processes")

struct MonitorSnapshot: Decodable {
    let revision: UInt64
    /// "waiting", "starting", "live", "unsupported", "failed", "disconnected".
    let state: String
    let reason: String?
    let interval: Int
    let latency_ms: Int?
    let system: MonitorSystem?
    let now: MonitorNow?
    let history: MonitorHistory
    let load_history: MonitorLoadHistory
    /// When the charts' `t` was 0, milliseconds since 1970.
    let started_ms: Double

    func date(_ t: Double) -> Date {
        Date(timeIntervalSince1970: started_ms / 1000 + t)
    }
}

struct MonitorSystem: Decodable, Equatable {
    let kind: String
    let host: String
    let os: String
    let kernel: String
    let arch: String
    let cpu_model: String
    let cores: Int
    let container: String?
    let cpu_limit: Double?
    let os_id: String
    let gpu_driver: String?
    let cuda: String?
}

struct MonitorNow: Decodable {
    let rates_pending: Bool
    let uptime: Double?
    let load: [Double]?
    let cpu: MonitorCPU?
    let memory: MonitorMemory?
    let network: MonitorNetwork?
    let disk: MonitorDisk?
    let gpus: [MonitorGPU]
    let temps: [MonitorTemp]
}

struct MonitorCPU: Decodable {
    let total: Double
    let user: Double
    let system: Double
    let nice: Double?
    let iowait: Double?
    let steal: Double?
    /// Each core's user, system, nice, I/O wait and steal, in percent.
    let cores: [[Double]]
}

struct MonitorMemory: Decodable {
    let total: Double
    let used: Double
    let cache: Double
    let free: Double
    let swap_total: Double
    let swap_used: Double
    let limited: Bool
}

struct MonitorInterface: Decodable, Identifiable {
    let name: String
    let rx: Double
    let tx: Double
    let ip: String?
    var id: String { name }
}

struct MonitorNetwork: Decodable {
    let rx: Double
    let tx: Double
    let interfaces: [MonitorInterface]
}

struct MonitorMount: Decodable, Identifiable {
    let path: String
    let used: Double
    let total: Double
    var id: String { path }
}

struct MonitorDisk: Decodable {
    let read: Double
    let write: Double
    let combined: Bool
    let mounts: [MonitorMount]
}

struct MonitorGPU: Decodable {
    let name: String
    let util: Double?
    let mem_used: Double?
    let mem_total: Double?
    let temp: Double?
    let fan: Double?
    let power: Double?
    let power_limit: Double?
    let processes: [MonitorGPUProcess]
}

struct MonitorGPUProcess: Decodable, Identifiable {
    let pid: Int
    let name: String
    /// None where the driver does not say, as on Windows.
    let mem: Double?
    var id: Int { pid }
}

struct MonitorTemp: Decodable, Identifiable {
    let name: String
    let celsius: Double
    var id: String { name }
}

struct MonitorHistory: Decodable {
    /// The first sample's number, counted from the page's start.
    let first: Int
    let t: [Double]
    let rx: [Double]
    let tx: [Double]
    let read: [Double]
    let write: [Double]
    /// Each GPU's chart, in `MonitorNow.gpus`' order.
    let gpus: [MonitorGPUHistory]
}

/// A GPU's use and how full its memory is, in percent, one per `t`; none
/// where the card did not say, or had not been seen yet.
struct MonitorGPUHistory: Decodable {
    let util: [Double?]
    let mem: [Double?]
}

struct MonitorLoadHistory: Decodable {
    let t: [Double]
    let one: [Double]
    let five: [Double]
    let fifteen: [Double]
}

struct MonitorProcesses: Decodable {
    let revision: UInt64
    let state: String
    let reason: String?
    let query: String
    let matched: Int
    let total: Int
    let rows: [MonitorProcess]
}

struct MonitorProcess: Decodable, Identifiable, Equatable {
    let pid: Int
    let name: String
    let user: String
    let cpu: Double?
    let mem: Double
    var id: Int { pid }
}

/// The page's numbers, published apart from the terminal's model: a
/// sample every few seconds redraws this page and nothing else. Once the
/// page has let go, a sample still on its way is dropped. Main thread
/// only.
final class ServerMonitorFeed: ObservableObject {
    @Published private(set) var snapshot: MonitorSnapshot?
    private var stopped = true

    func take(_ snapshot: MonitorSnapshot) {
        guard !stopped, snapshot.revision > (self.snapshot?.revision ?? 0) else { return }
        self.snapshot = snapshot
    }

    func resume() { stopped = false }

    func stop() {
        stopped = true
        snapshot = nil
    }
}

/// The process list's, apart from the page's: the list is not drawn
/// again for each of the page's samples, nor the page for the list's.
final class ServerProcessFeed: ObservableObject {
    @Published private(set) var list: MonitorProcesses?
    private var stopped = true

    func take(_ list: MonitorProcesses) {
        guard !stopped, list.revision > (self.list?.revision ?? 0) else { return }
        self.list = list
    }

    func resume() { stopped = false }

    func stop() {
        stopped = true
        list = nil
    }

    /// No list has come for this search yet: the host is still reading.
    var waiting: Bool {
        guard let list else { return true }
        return list.total == 0 && !["failed", "unsupported", "live"].contains(list.state)
    }
}

// MARK: - Colours and numbers

/// The page's colours: grey for everything that is not data, and for each
/// card one hue, running from one shade to the next across its title, its
/// lines, rings and bars. Red is kept for warnings. The light mode's
/// shades are a step deeper, to read on white.
private enum Ink {
    static let cpu = pair(dark: (0x22D3EE, 0x0EA5E9), light: (0x0891B2, 0x0284C7))
    static let load = pair(dark: (0xFBBF24, 0xF97316), light: (0xD97706, 0xC2410C))
    static let memory = pair(dark: (0xC084FC, 0xF0ABFC), light: (0x9333EA, 0xC026D3))
    static let network = pair(dark: (0x60A5FA, 0x818CF8), light: (0x2563EB, 0x4F46E5))
    static let networkSoft = pair(dark: (0x93C5FD, 0xC7D2FE), light: (0x60A5FA, 0x818CF8))
    static let disk = pair(dark: (0x34D399, 0x2DD4BF), light: (0x059669, 0x0D9488))
    static let diskSoft = pair(dark: (0x6EE7B7, 0x99F6E4), light: (0x34D399, 0x2DD4BF))
    static let gpu = pair(dark: (0xA3E635, 0x4ADE80), light: (0x65A30D, 0x16A34A))
    /// A GPU's use in its bars: the card's green without the lime, which
    /// reads harsh in filled bars. Its memory takes the memory card's
    /// purple.
    static let gpuUse = pair(dark: (0x22C55E, 0x4ADE80), light: (0x16A34A, 0x22C55E))
    static let temps = pair(dark: (0xFDBA74, 0xFB7185), light: (0xEA580C, 0xE11D48))
    static let processes = pair(dark: (0xFB7185, 0xF472B6), light: (0xE11D48, 0xDB2777))
    /// Cool to hot, for a temperature.
    static let heat = [Color(hex: 0x22C55E), Color(hex: 0xEAB308), Color(hex: 0xF97316), Color(hex: 0xEF4444)]

    /// Processor time: user, system, steal, I/O wait, nice, in the
    /// system's own colours and an order whose neighbours stay apart for
    /// colour-blind eyes (red never beside green).
    static let user = dynamic(light: 0x32ADE6, dark: 0x64D2FF)
    static let system = dynamic(light: 0xFF3B30, dark: 0xFF453A)
    static let steal = dynamic(light: 0xFF9500, dark: 0xFF9F0A)
    static let iowait = dynamic(light: 0x5856D6, dark: 0x5E5CE6)
    static let nice = dynamic(light: 0x34C759, dark: 0x30D158)

    /// The load's lines, a warm ramp from the quickest to the slowest
    /// (validated to stay apart).
    static let one = dynamic(light: 0x9A3412, dark: 0xF97316)
    static let five = dynamic(light: 0xEA580C, dark: 0xFBBF24)
    static let fifteen = dynamic(light: 0xF59E0B, dark: 0xFEF3C7)

    /// The ground black in the dark, the cards a grey off it, as iOS's own
    /// pages of cards are; in the light the grouped grey under white.
    static let page = dynamic(light: 0xF2F2F7, dark: 0x000000)
    static let card = dynamic(light: 0xFFFFFF, dark: 0x1C1C1E)
    /// What is not in use: a pill off, a ring's rest, a bar's track.
    static let off = dynamic(light: 0xE5E5EA, dark: 0x3A3A3C)
    static let good = Color(hex: 0x22C55E)
    static let serious = Color(hex: 0xF59E0B)
    static let critical = Color(hex: 0xEF4444)
    static let grid = Color.primary.opacity(0.08)

    static func dynamic(light: UInt32, dark: UInt32) -> Color {
        Color(UIColor { traits in
            UIColor(rgb: traits.userInterfaceStyle == .dark ? dark : light)
        })
    }

    static func pair(dark: (UInt32, UInt32), light: (UInt32, UInt32)) -> [Color] {
        [dynamic(light: light.0, dark: dark.0), dynamic(light: light.1, dark: dark.1)]
    }

    /// A hue's gradient, left to right.
    static func across(_ colors: [Color]) -> LinearGradient {
        LinearGradient(colors: colors, startPoint: .leading, endPoint: .trailing)
    }

    /// A meter's fill by how full it is: its own hue, amber near full, red
    /// full.
    static func fill(_ share: Double, _ base: [Color]) -> [Color] {
        share >= 0.9 ? [critical, critical] : share >= 0.8 ? [serious, serious] : base
    }
}

private extension UIColor {
    convenience init(rgb: UInt32) {
        self.init(
            red: CGFloat((rgb >> 16) & 0xff) / 255,
            green: CGFloat((rgb >> 8) & 0xff) / 255,
            blue: CGFloat(rgb & 0xff) / 255,
            alpha: 1
        )
    }
}

private extension Color {
    init(hex: UInt32) {
        self.init(UIColor(rgb: hex))
    }
}

enum MonitorFormat {
    private static let fileBytes: ByteCountFormatter = {
        let f = ByteCountFormatter()
        f.countStyle = .file
        f.allowedUnits = [.useKB, .useMB, .useGB, .useTB]
        return f
    }()

    private static let memoryBytes: ByteCountFormatter = {
        let f = ByteCountFormatter()
        f.countStyle = .memory
        f.allowedUnits = [.useKB, .useMB, .useGB, .useTB]
        return f
    }()

    static func bytes(_ value: Double) -> String {
        fileBytes.string(fromByteCount: Int64(max(0, value)))
    }

    static func memory(_ value: Double) -> String {
        memoryBytes.string(fromByteCount: Int64(max(0, value)))
    }

    static func rate(_ value: Double) -> String {
        tr("monitor.rate", bytes(value))
    }

    static func percent(_ value: Double) -> String {
        value < 10 && value > 0 ? String(format: "%.1f%%", value) : String(format: "%.0f%%", value)
    }

    /// "3d 4h", "5h 12m", "8m".
    static func duration(_ seconds: Double) -> String {
        let s = Int(max(0, seconds))
        let (d, h, m) = (s / 86400, s % 86400 / 3600, s % 3600 / 60)
        if d > 0 { return tr("monitor.d", d) + " " + tr("monitor.h", h) }
        if h > 0 { return tr("monitor.h", h) + " " + tr("monitor.m", m) }
        return tr("monitor.m", max(m, 0))
    }

    static func celsius(_ value: Double) -> String {
        String(format: "%.0f°C", value)
    }
}

// MARK: - The page

/// A computer's Server Status as a page to go to: its host's id, and the
/// name its page carries.
struct ServerStatusRoute: Hashable, Identifiable {
    let id: UUID
    let name: String
}

/// A connected computer's Server Status, from its menu or the sidebar's
/// row: what the host is doing, read every few seconds over the
/// connection's own session. The charts keep running for one minute
/// on return to the app, never in the background. Its
/// busiest programs are read with it while the table at its foot is
/// unfolded or their full list is on show.
struct ServerStatusPage: View {
    @ObservedObject var feed: ServerMonitorFeed
    /// Not watched: only told when the page comes and goes.
    let model: TerminalModel
    let hostName: String
    @ObservedObject private var lang = AppLanguage.shared
    @Environment(\.scenePhase) private var scenePhase
    @AppStorage("monitor.interval") private var savedInterval = defaultMonitorInterval
    @AppStorage("monitor.sort") private var sort = "cpu"
    @AppStorage(Folded.key) private var folded = Folded.initial
    @State private var shown = false
    @State private var processesOpen = false
    /// The full list's search; none for the table here.
    @State private var query = ""
    @State private var asked: Task<Void, Never>?

    private var snapshot: MonitorSnapshot? { feed.snapshot }
    private var interval: Int { monitorIntervals.contains(savedInterval) ? savedInterval : defaultMonitorInterval }

    /// From this width on the cards stand in two columns, each still as
    /// wide as a phone's one: an iPad, a phone on its side.
    static let twoColumnsAt: CGFloat = 760
    /// The widest the cards run in one column, and in two: past these
    /// they would only stretch.
    static let oneColumnWidth: CGFloat = 720
    static let twoColumnsWidth: CGFloat = 1100

    var body: some View {
        // The page's own width, not the screen's: a window beside another
        // app's, a phone turned, each gets the columns that fit it.
        GeometryReader { geo in
            let wide = geo.size.width >= Self.twoColumnsAt
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    HostHead(snapshot: snapshot, hostName: hostName, wide: wide)
                    StateNote(snapshot: snapshot) { start() }
                    if let snapshot, let now = snapshot.now {
                        // Shares and rates need a second sample: till it
                        // comes, their cards stand ready with dashes, so the
                        // page does not jump down when they fill.
                        let pending = now.rates_pending
                        if wide {
                            // The processors and their load on the left,
                            // where the eye starts; memory, network, disks
                            // and temperatures on the right.
                            HStack(alignment: .top, spacing: 18) {
                                VStack(spacing: 18) {
                                    processorCards(snapshot, now: now, pending: pending)
                                }
                                .frame(maxWidth: .infinity, alignment: .top)
                                VStack(spacing: 18) {
                                    otherCards(snapshot, now: now, pending: pending)
                                }
                                .frame(maxWidth: .infinity, alignment: .top)
                            }
                        } else {
                            processorCards(snapshot, now: now, pending: pending)
                            otherCards(snapshot, now: now, pending: pending)
                        }
                        // Under both columns, the whole width: room for
                        // more of each program.
                        ProcessesCard(
                            feed: model.serverProcesses,
                            sort: $sort,
                            memoryTotal: now.memory?.total,
                            retry: { model.monitorProcesses(wantsProcesses, query: query) }
                        ) { processesOpen = true }
                        Text(tr("monitor.foot"))
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 6)
                    }
                }
                .padding(.horizontal, 16)
                .padding(.top, 4)
                .padding(.bottom, 28)
                .frame(maxWidth: wide ? Self.twoColumnsWidth : Self.oneColumnWidth)
                .frame(maxWidth: .infinity)
            }
        }
        // Black in the dark, as iOS's own pages of cards are, so the cards
        // stand off it; the grouped grey in the light.
        .background(Ink.page.ignoresSafeArea())
        .navigationTitle(hostName)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Menu {
                    Picker(tr("monitor.interval"), selection: Binding(get: { interval }, set: { savedInterval = $0 })) {
                        ForEach(monitorIntervals, id: \.self) { seconds in
                            Text(tr("monitor.seconds", seconds)).tag(seconds)
                        }
                    }
                } label: {
                    Label(tr("monitor.seconds", interval), systemImage: "timer")
                        .labelStyle(.titleAndIcon)
                        .font(.subheadline.weight(.medium))
                        .monospacedDigit()
                }
            }
        }
        .sheet(isPresented: $processesOpen, onDismiss: { query = "" }) {
            ProcessListSheet(feed: model.serverProcesses, query: $query, sort: $sort, memoryTotal: snapshot?.now?.memory?.total)
        }
        .performancePage(.serverStatus)
        // The programs are read while their table is open or their list
        // is on show, and not otherwise.
        .onChange(of: wantsProcesses) { _, _ in
            if shown { model.monitorProcesses(wantsProcesses, query: query) }
        }
        .onAppear {
            if savedInterval != interval { savedInterval = interval }
            shown = true
            start()
        }
        .onDisappear {
            shown = false
            asked?.cancel()
            model.monitorLeave()
        }
        .onChange(of: interval) { _, _ in
            if shown { start() }
        }
        .onChange(of: query) { _, _ in
            // Asked once typing pauses: each search is a new run on the host.
            asked?.cancel()
            asked = Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(400))
                if !Task.isCancelled && shown { model.monitorProcesses(wantsProcesses, query: query) }
            }
        }
        // The session stops sampling on background, including when the
        // page is no longer here. Resume only a page still on show.
        .onChange(of: scenePhase) { _, phase in
            if shown && phase == .active { start() }
        }
    }

    private var wantsProcesses: Bool {
        processesOpen || !Folded.has(folded, "processes")
    }

    /// The processors' cards: their shares, their load, a GPU's. One
    /// column's top, or the left one of two.
    @ViewBuilder
    private func processorCards(_ snapshot: MonitorSnapshot, now: MonitorNow, pending: Bool) -> some View {
        if now.cpu != nil || pending {
            CPUCard(cpu: now.cpu, system: snapshot.system, temp: now.temps.first { $0.name == "CPU" }?.celsius)
        }
        if let load = now.load, !snapshot.load_history.t.isEmpty {
            LoadCard(load: load, snapshot: snapshot, cores: snapshot.system?.cores ?? 0)
        }
        if !now.gpus.isEmpty {
            GPUCard(gpus: now.gpus, system: snapshot.system, snapshot: snapshot)
        }
    }

    /// The rest: memory, network, disks, temperatures. Under the
    /// processors' in one column, beside them in two.
    @ViewBuilder
    private func otherCards(_ snapshot: MonitorSnapshot, now: MonitorNow, pending: Bool) -> some View {
        if let memory = now.memory {
            MemoryCard(memory: memory)
        }
        if now.network != nil || pending {
            NetworkCard(network: now.network, snapshot: snapshot)
        }
        if let disk = now.disk {
            DiskCard(disk: disk, snapshot: snapshot)
        }
        if !now.temps.isEmpty {
            TempsCard(temps: now.temps)
        }
    }

    private func start() {
        model.monitorStart(interval: interval)
        model.monitorProcesses(wantsProcesses, query: query)
    }

    /// How far back the rate charts reach: about 90 samples, at most 5
    /// minutes.
    static func window(interval: Int) -> Double {
        min(300, Double(max(interval, 1)) * 90)
    }
}

// MARK: - Head

/// The computer: its system's mark, its name and its system, and a line
/// of what it is -- processors, memory, disk, how long it has been up --
/// with how quickly it answers.
private struct HostHead: View {
    let snapshot: MonitorSnapshot?
    let hostName: String
    /// The page has two columns of cards: the figures go in one row.
    var wide = false

    var body: some View {
        let system = snapshot?.system
        VStack(alignment: .leading, spacing: 14) {
            HStack(alignment: .center, spacing: 14) {
                OSMark(id: system?.os_id ?? "", kind: system?.kind ?? "")
                VStack(alignment: .leading, spacing: 6) {
                    Text(hostName)
                        .font(.title.weight(.bold))
                        .lineLimit(1)
                        .minimumScaleFactor(0.6)
                    if let os = system?.os.nonEmpty ?? system?.kernel.nonEmpty {
                        let brand = OSMark.mark(id: system?.os_id ?? "", kind: system?.kind ?? "").color
                        Text(os)
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(Color(UIColor { traits in
                                // The mark's colour, lighter on the black.
                                UIColor(traits.userInterfaceStyle == .dark ? brand.mix(with: .white, by: 0.4) : brand.mix(with: .black, by: 0.1))
                            }))
                            .lineLimit(2)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                Spacer(minLength: 0)
            }
            if let snapshot, let now = snapshot.now, let system {
                Facts(snapshot: snapshot, system: system, now: now, wide: wide)
                if let container = system.container {
                    Label(tr("monitor.container", container), systemImage: "shippingbox")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            }
        }
        .padding(.horizontal, 4)
        .padding(.top, 4)
    }
}

/// What the computer is, a name over each figure, two to a row: how
/// quickly it answers, its processors, its memory, how long it has been
/// up. One to a row at the largest text sizes; on a wide page twice as
/// many. A figure too long for its column goes on to a second line, so
/// none is cut short.
private struct Facts: View {
    let snapshot: MonitorSnapshot
    let system: MonitorSystem
    let now: MonitorNow
    var wide = false
    @Environment(\.dynamicTypeSize) private var textSize

    private enum Figure {
        case latency
        case text(String)
    }

    private var facts: [(String, Figure)] {
        var facts: [(String, Figure)] = [
            (tr("monitor.latency.label"), .latency),
            (tr("monitor.cores.label"), .text("\(system.cores)")),
        ]
        if let memory = now.memory { facts.append((tr("monitor.memory.label"), .text(MonitorFormat.memory(memory.total)))) }
        if let uptime = now.uptime { facts.append((tr("monitor.uptime"), .text(MonitorFormat.duration(uptime)))) }
        return facts
    }

    var body: some View {
        let facts = facts
        let columns = (textSize.isAccessibilitySize ? 1 : 2) * (wide ? 2 : 1)
        Grid(alignment: .topLeading, horizontalSpacing: 16, verticalSpacing: 12) {
            ForEach(Array(stride(from: 0, to: facts.count, by: columns)), id: \.self) { start in
                GridRow {
                    ForEach(start..<min(start + columns, facts.count), id: \.self) { i in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(facts[i].0)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            switch facts[i].1 {
                            case .latency:
                                Latency(snapshot: snapshot)
                            case .text(let figure):
                                Text(figure).monospacedDigit()
                            }
                        }
                        .font(.subheadline.weight(.semibold))
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityElement(children: .combine)
                    }
                }
            }
        }
    }
}

/// How quickly the host answers: a dot green when quick, amber when slow,
/// red when very slow, beating once with each sample; grey, "paused",
/// while nothing comes.
private struct Latency: View {
    let snapshot: MonitorSnapshot

    private var dot: Color {
        guard snapshot.state == "live" else { return Color.secondary.opacity(0.5) }
        guard let ms = snapshot.latency_ms else { return Ink.good }
        return ms < 100 ? Ink.good : ms < 300 ? Ink.serious : Ink.critical
    }

    var body: some View {
        let live = snapshot.state == "live"
        HStack(spacing: 6) {
            Circle()
                .fill(dot)
                .frame(width: 7, height: 7)
                .keyframeAnimator(initialValue: 1.0, trigger: snapshot.revision) { dot, scale in
                    dot.scaleEffect(scale)
                } keyframes: { _ in
                    KeyframeTrack {
                        CubicKeyframe(1.6, duration: 0.15)
                        CubicKeyframe(1.0, duration: 0.35)
                    }
                }
            Text(live ? (snapshot.latency_ms.map { tr("monitor.ms", $0) } ?? tr("monitor.every", snapshot.interval)) : tr("monitor.paused"))
                .foregroundStyle(live ? Color.primary : .secondary)
                .monospacedDigit()
        }
    }
}

/// The system's mark on its colour; a plain rack for one there is no mark
/// of.
private struct OSMark: View {
    let id: String
    let kind: String

    private var mark: (name: String, brand: Bool, color: Color, ink: Color) { Self.mark(id: id, kind: kind) }

    static func mark(id: String, kind: String) -> (name: String, brand: Bool, color: Color, ink: Color) {
        switch kind == "macos" ? "macos" : id {
        case "macos": return ("apple.logo", false, Color(hex: 0x1c1c1e), .white)
        // The app carries no Windows mark.
        case "windows": return ("pc", false, Color(hex: 0x0078d4), .white)
        case "ubuntu": return ("ubuntu", true, Color(hex: 0xe95420), .white)
        case "debian": return ("debian", true, Color(hex: 0xa81d33), .white)
        case "raspbian": return ("raspberrypi", true, Color(hex: 0xa22846), .white)
        case "fedora": return ("fedora", true, Color(hex: 0x51a2da), .white)
        case "rhel": return ("redhat", true, Color(hex: 0xee0000), .white)
        case "centos": return ("centos", true, Color(hex: 0x262577), .white)
        case "nixos": return ("nixos", true, Color(hex: 0x5277c3), .white)
        case "almalinux": return ("almalinux", true, Color(hex: 0x1c1c1e), .white)
        case "linuxmint": return ("linuxmint", true, Color(hex: 0x86be43), .white)
        case "opensuse", "opensuse-leap", "opensuse-tumbleweed", "sles": return ("opensuse", true, Color(hex: 0x73ba25), .white)
        case "manjaro": return ("manjaro", true, Color(hex: 0x35bfa4), .white)
        case "pop": return ("popos", true, Color(hex: 0x48b9c7), .white)
        case "gentoo": return ("gentoo", true, Color(hex: 0x54487a), .white)
        case "": return ("server.rack", false, Color(.systemGray3), .white)
        // Some distribution IDs omit the Linux suffix used by the icon catalog.
        default:
            let brand = (id == "archarm" ? "arch" : id) + "linux"
            switch brand {
                case "archlinux": return (brand, true, Color(hex: 0x1793d1), .white)
                case "alpinelinux": return (brand, true, Color(hex: 0x0d597f), .white)
                case "rockylinux": return (brand, true, Color(hex: 0x10b981), .white)
                case "kalilinux": return (brand, true, Color(hex: 0x557c94), .white)
                default: return kind == "linux" ? ("linux", true, Color(hex: 0xfcc624), .black) : ("server.rack", false, Color(.systemGray3), .white)
            }
        }
    }

    var body: some View {
        let mark = mark
        // Its colour lit from the top left, as an app's icon is, and a
        // hairline edge, brighter where the light falls.
        RoundedRectangle(cornerRadius: 16, style: .continuous)
            .fill(LinearGradient(
                colors: [mark.color.mix(with: .white, by: 0.2), mark.color.mix(with: .black, by: 0.15)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            ))
            .overlay {
                RoundedRectangle(cornerRadius: 16, style: .continuous)
                    .strokeBorder(
                        LinearGradient(
                            colors: [Color.white.opacity(0.5), mark.color.mix(with: .white, by: 0.3).opacity(0.25)],
                            startPoint: .topLeading,
                            endPoint: .bottomTrailing
                        ),
                        lineWidth: 1
                    )
            }
            .frame(width: 64, height: 64)
            .overlay {
                Group {
                    if mark.brand {
                        BrandIcon(name: mark.name, size: 36)
                    } else {
                        Image(systemName: mark.name).font(.system(size: 30, weight: .medium))
                    }
                }
                .foregroundStyle(mark.ink)
            }
            .accessibilityHidden(true)
    }
}

/// How the page's channel stands, when it is anything but live with
/// numbers to show.
private struct StateNote: View {
    let snapshot: MonitorSnapshot?
    let retry: () -> Void

    var body: some View {
        switch snapshot?.state {
        case nil, "starting", "waiting":
            if snapshot?.now == nil {
                Panel {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text(tr(snapshot?.state == "waiting" ? "monitor.waiting" : "monitor.starting"))
                            .foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        case "disconnected":
            Label(tr("monitor.disconnected"), systemImage: "wifi.slash")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .padding(.horizontal, 6)
        case "unsupported":
            Panel {
                Label(tr("monitor.unsupported", snapshot?.reason ?? "?"), systemImage: "questionmark.circle")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        case "failed":
            Panel {
                VStack(alignment: .leading, spacing: 8) {
                    Label(tr("monitor.failed"), systemImage: "exclamationmark.triangle")
                        .font(.headline)
                    if let reason = snapshot?.reason, !reason.isEmpty {
                        Text(reason)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .textSelection(.enabled)
                    }
                    Button(tr("monitor.retry"), action: retry)
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        default:
            EmptyView()
        }
    }
}

// MARK: - Cards

/// A rounded card on the page's ground.
private struct Panel<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 14) { content }
            .padding(18)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: 28, style: .continuous).fill(Ink.card))
            // What folds away fades inside the card, not over the next.
            .clipShape(RoundedRectangle(cornerRadius: 28, style: .continuous))
    }
}

/// The cards folded to their heads, by name, comma between: the process
/// table's at first. Kept between visits and for every computer.
private enum Folded {
    static let key = "monitor.folded"
    static let initial = "processes"

    static func has(_ stored: String, _ card: String) -> Bool {
        stored.split(separator: ",").contains { $0 == card }
    }

    static func toggled(_ stored: String, _ card: String) -> String {
        var cards = stored.split(separator: ",").map(String.init)
        if let at = cards.firstIndex(of: card) { cards.remove(at: at) } else { cards.append(card) }
        return cards.joined(separator: ",")
    }
}

/// A card under its symbol and name in its own colour, and what it says
/// at the end of that line. A tap on that line folds the card to it, with
/// the card's figure of the moment (`summary`) at its end, and opens it
/// again.
private struct MonitorCard<Accessory: View, Content: View>: View {
    let symbol: String
    let title: String
    let tint: [Color]
    /// Its name among the folded cards (`Folded`).
    let fold: String
    var summary: String? = nil
    @ViewBuilder var accessory: Accessory
    @ViewBuilder var content: Content
    @AppStorage(Folded.key) private var foldedCards = Folded.initial

    var body: some View {
        let folded = Folded.has(foldedCards, fold)
        Panel {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Label {
                    Text(title).font(.headline)
                } icon: {
                    Image(systemName: symbol).font(.body.weight(.semibold))
                }
                .foregroundStyle(Ink.across(tint))
                .lineLimit(1)
                Spacer(minLength: 8)
                if folded {
                    if let summary {
                        Text(summary)
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(.secondary)
                            .monospacedDigit()
                            .lineLimit(1)
                            .contentTransition(.numericText())
                            .animation(.snappy, value: summary)
                            .transition(.opacity)
                    }
                } else {
                    accessory
                }
                Image(systemName: "chevron.down")
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(.tertiary)
                    .rotationEffect(.degrees(folded ? -90 : 0))
            }
            .contentShape(Rectangle())
            .onTapGesture { toggle() }
            .accessibilityElement(children: .combine)
            .accessibilityAddTraits(.isButton)
            .accessibilityValue(folded ? tr("monitor.folded") : "")
            .accessibilityAction { toggle() }
            if !folded {
                content
                    .transition(.opacity)
            }
        }
    }

    private func toggle() {
        withAnimation(.snappy(duration: 0.32)) {
            foldedCards = Folded.toggled(foldedCards, fold)
        }
    }
}

/// A large figure, its unit small beside it.
private struct BigFigure: View {
    let value: Double
    let text: String
    let unit: String

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 2) {
            Text(text)
                .font(.system(size: 40, weight: .semibold, design: .rounded))
                .monospacedDigit()
                .contentTransition(.numericText(value: value))
            Text(unit)
                .font(.title3)
                .foregroundStyle(.secondary)
        }
        .animation(.snappy, value: value)
    }
}

private struct CPUCard: View {
    /// None till the first share comes.
    let cpu: MonitorCPU?
    let system: MonitorSystem?
    let temp: Double?
    /// The host has had time stolen by its hypervisor since the page
    /// opened: a virtual machine's, shown from then on rather than coming
    /// and going with each sample.
    @State private var stealSeen = false

    var body: some View {
        MonitorCard(symbol: "cpu", title: tr("monitor.cpu.usage"), tint: Ink.cpu, fold: "cpu", summary: (cpu.map { String(format: "%.0f%%", $0.total) } ?? "–") + (temp.map { " · " + MonitorFormat.celsius($0) } ?? "")) {
            if let temp {
                Text(MonitorFormat.celsius(temp))
                    .font(.subheadline)
                    .foregroundStyle(Ink.cpu[0])
                    .monospacedDigit()
            }
        } content: {
            HStack(alignment: .firstTextBaseline) {
                BigFigure(value: cpu?.total ?? 0, text: cpu.map { String(format: "%.0f", $0.total) } ?? "–", unit: "%")
                Spacer(minLength: 8)
                if let model = system?.cpu_model.nonEmpty {
                    Text(cpuLine(model))
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            if let cpu, !cpu.cores.isEmpty {
                CoreRows(cores: cpu.cores, label: tr("monitor.cores", cpu.cores.count))
            } else if let cpu {
                CoreRows(cores: [[cpu.user, cpu.system, cpu.nice ?? 0, cpu.iowait ?? 0, cpu.steal ?? 0]], label: tr("monitor.cpu.usage"))
            } else {
                // As many rows as there will be, all off.
                let count = max(system?.cores ?? 1, 1)
                CoreRows(cores: Array(repeating: [], count: count), label: tr("monitor.cores", count), pending: true)
            }
            Divider()
            CPULegend(cpu: cpu, cores: system?.cores ?? cpu?.cores.count ?? 0, steal: stealSeen || (cpu?.steal ?? 0) > 0)
                .onChange(of: cpu?.steal ?? 0) { _, steal in
                    if steal > 0 { stealSeen = true }
                }
        }
    }

    private func cpuLine(_ model: String) -> String {
        guard let limit = system?.cpu_limit else { return model }
        return model + " · " + tr("monitor.limit.cpu", String(format: "%g", limit))
    }
}

/// The share of each kind of time, colour by colour, and the count of
/// processors before them.
private struct CPULegend: View {
    /// None till the first share comes: Linux's kinds, with dashes (a
    /// Mac's share comes with its first sample).
    let cpu: MonitorCPU?
    let cores: Int
    /// Steal is shown: none on a machine of its own, where it is always 0.
    let steal: Bool

    private var parts: [(String, Color?, String)] {
        guard let cpu else {
            return [
                (tr("monitor.cores.label"), nil, cores > 0 ? "\(cores)" : "–"),
                (tr("monitor.cpu.user"), Ink.user, "–"),
                (tr("monitor.cpu.system"), Ink.system, "–"),
                (tr("monitor.cpu.iowait"), Ink.iowait, "–"),
                (tr("monitor.cpu.nice"), Ink.nice, "–"),
            ]
        }
        var parts: [(String, Color?, String)] = [
            (tr("monitor.cores.label"), nil, "\(cores)"),
            (tr("monitor.cpu.user"), Ink.user, MonitorFormat.percent(cpu.user)),
            (tr("monitor.cpu.system"), Ink.system, MonitorFormat.percent(cpu.system)),
        ]
        if steal, let value = cpu.steal { parts.append((tr("monitor.cpu.steal"), Ink.steal, MonitorFormat.percent(value))) }
        if let iowait = cpu.iowait { parts.append((tr("monitor.cpu.iowait"), Ink.iowait, MonitorFormat.percent(iowait))) }
        if let nice = cpu.nice { parts.append((tr("monitor.cpu.nice"), Ink.nice, MonitorFormat.percent(nice))) }
        return parts
    }

    var body: some View {
        HStack(alignment: .top, spacing: 4) {
            ForEach(Array(parts.enumerated()), id: \.offset) { _, part in
                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 4) {
                        if let color = part.1 {
                            RoundedRectangle(cornerRadius: 2).fill(color).frame(width: 5, height: 11)
                        }
                        Text(part.0).lineLimit(1).minimumScaleFactor(0.7)
                    }
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    Text(part.2)
                        .font(.subheadline.weight(.semibold))
                        .monospacedDigit()
                        .lineLimit(1)
                        .minimumScaleFactor(0.7)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .accessibilityElement(children: .combine)
    }
}

/// Each processor a row of pills, lit from the left in the colour of what
/// its time went to, its share at the end; one row under another, however
/// many there are.
private struct CoreRows: View {
    let cores: [[Double]]
    /// What VoiceOver calls them: "8 cores", or the processor's use when
    /// the one row stands for all of it (macOS gives no core's own).
    let label: String
    /// No shares yet: every pill off, a dash for each figure.
    var pending = false

    private static let pitch: CGFloat = 16

    var body: some View {
        Canvas { context, size in
            let labelWidth: CGFloat = 38
            let pillPitch: CGFloat = 8.5
            let count = max(4, Int((size.width - labelWidth + 3.5) / pillPitch))
            let pill = CGSize(width: 4.5, height: 9)
            // user, system, steal, I/O wait, nice: the core's own order is
            // user, system, nice, I/O wait, steal.
            let order = [0, 1, 4, 3, 2]
            let colors = [Ink.user, Ink.system, Ink.steal, Ink.iowait, Ink.nice]
            for (row, core) in cores.enumerated() {
                let y = CGFloat(row) * Self.pitch + (Self.pitch - pill.height) / 2
                // How many pills each kind lights, from the left.
                var bounds: [Int] = []
                var sum = 0.0
                for k in order {
                    sum += core.count > k ? core[k] : 0
                    bounds.append(Int((min(sum, 100) / 100 * Double(count)).rounded()))
                }
                for p in 0..<count {
                    let kind = bounds.firstIndex { p < $0 }
                    let rect = CGRect(x: CGFloat(p) * pillPitch, y: y, width: pill.width, height: pill.height)
                    context.fill(Path(roundedRect: rect, cornerRadius: pill.width / 2), with: .color(kind.map { colors[$0] } ?? Ink.off))
                }
                let busy = min(core.reduce(0, +), 100)
                let text = pending
                    ? Text("–").font(.caption).foregroundColor(.secondary)
                    : Text(String(format: "%.0f", busy)).font(.caption.monospacedDigit()).foregroundColor(.primary)
                        + Text("%").font(.caption2).foregroundColor(.secondary)
                context.draw(text, at: CGPoint(x: size.width, y: CGFloat(row) * Self.pitch + Self.pitch / 2), anchor: .trailing)
            }
        }
        .frame(height: CGFloat(cores.count) * Self.pitch)
        .accessibilityElement()
        .accessibilityLabel(label)
        .accessibilityValue(pending ? "–" : cores.map { MonitorFormat.percent(min($0.reduce(0, +), 100)) }.joined(separator: ", "))
    }
}

private struct LoadCard: View {
    let load: [Double]
    let snapshot: MonitorSnapshot
    /// The processors: a load as high as this keeps every one busy.
    let cores: Int

    var body: some View {
        let h = snapshot.load_history
        MonitorCard(symbol: "waveform.path.ecg", title: tr("monitor.load.title"), tint: Ink.load, fold: "load", summary: load.prefix(3).map { String(format: "%.2f", $0) }.joined(separator: " · ")) {
            EmptyView()
        } content: {
            TimeChart(
                snapshot: snapshot,
                times: h.t,
                series: [
                    .init(id: "1", label: tr("monitor.load.1"), color: Ink.one, values: h.one),
                    .init(id: "5", label: tr("monitor.load.5"), color: Ink.five, values: h.five),
                    .init(id: "15", label: tr("monitor.load.15"), color: Ink.fifteen, values: h.fifteen),
                ],
                window: 3600,
                height: 150,
                guide: cores > 0 ? (Double(cores), tr("monitor.cores", cores)) : nil
            )
            HStack(alignment: .top) {
                LineKey(color: Ink.one, label: tr("monitor.load.1"), value: load.count > 0 ? load[0] : nil)
                LineKey(color: Ink.five, label: tr("monitor.load.5"), value: load.count > 1 ? load[1] : nil)
                LineKey(color: Ink.fifteen, label: tr("monitor.load.15"), value: load.count > 2 ? load[2] : nil)
            }
        }
    }
}

/// A line's key, and its latest value under it.
private struct LineKey: View {
    let color: Color
    let label: String
    let value: Double?

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                Capsule().fill(color).frame(width: 16, height: 3)
                Text(label).font(.caption).foregroundStyle(.secondary)
            }
            Text(value.map { String(format: "%.2f", $0) } ?? "–")
                .font(.system(size: 22, weight: .semibold, design: .rounded))
                .monospacedDigit()
                .contentTransition(.numericText(value: value ?? 0))
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .animation(.snappy, value: value)
        .accessibilityElement(children: .combine)
    }
}

private struct MemoryCard: View {
    let memory: MonitorMemory

    var body: some View {
        let total = max(memory.total, 1)
        // What a program could have now: the free and the cache given back.
        let available = max(0, memory.total - memory.used)
        let uncached = max(0, available - memory.cache)
        MonitorCard(symbol: "memorychip", title: tr("monitor.memory.title"), tint: Ink.memory, fold: "memory", summary: MonitorFormat.memory(memory.used) + " · " + MonitorFormat.percent(memory.used / total * 100)) {
            if memory.limited {
                Text(tr("monitor.limited"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        } content: {
            HStack(spacing: 22) {
                Ring(parts: [(memory.used / total, Ink.memory), (memory.cache / total, Ink.memory.map { $0.opacity(0.3) })], width: 14) {
                    VStack(spacing: 2) {
                        Text(tr("monitor.total")).font(.caption).foregroundStyle(.secondary)
                        Text(MonitorFormat.memory(memory.total)).font(.headline).monospacedDigit()
                    }
                }
                .frame(width: 124, height: 124)
                VStack(alignment: .leading, spacing: 12) {
                    Share(color: Ink.memory[0], value: MonitorFormat.memory(memory.used), share: memory.used / total, label: tr("monitor.memory.used"))
                    Share(color: Ink.memory[0].opacity(0.3), value: MonitorFormat.memory(memory.cache), share: memory.cache / total, label: tr("monitor.memory.cache"))
                    Share(color: Ink.off, value: MonitorFormat.memory(uncached), share: uncached / total, label: tr("monitor.memory.uncached"))
                }
                Spacer(minLength: 0)
            }
            HStack {
                Text(tr("monitor.memory.available"))
                Spacer()
                Text(MonitorFormat.memory(available)).monospacedDigit()
            }
            .font(.subheadline)
            if memory.swap_total > 0 {
                let share = memory.swap_used / memory.swap_total
                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        Text(tr("monitor.swap"))
                        Spacer()
                        Text(tr("monitor.used.of", MonitorFormat.memory(memory.swap_used), MonitorFormat.memory(memory.swap_total))
                             + " · " + MonitorFormat.percent(share * 100))
                            .foregroundStyle(.secondary)
                            .monospacedDigit()
                    }
                    .font(.subheadline)
                    Meter(share: share, tint: Ink.memory, height: 8)
                }
            }
        }
    }
}

/// A figure, its share, and what it is, by its colour.
private struct Share: View {
    let color: Color
    let value: String
    let share: Double
    let label: String

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Circle().fill(color).frame(width: 9, height: 9)
            VStack(alignment: .leading, spacing: 1) {
                Text(value).font(.subheadline.weight(.semibold)).monospacedDigit()
                Text(MonitorFormat.percent(share * 100) + " " + label)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .combine)
    }
}

/// A ring of parts, each its share of the whole from the top, round at the
/// ends, the rest the track, something in the middle; or, as a gauge,
/// three quarters of one, open at the foot. A part's colours run along
/// it; on a scale (`whole`) they run along the whole ring instead, so the
/// colour where it ends says where on the scale it is.
private struct Ring<Middle: View>: View {
    let parts: [(Double, [Color])]
    let width: CGFloat
    var gauge = false
    var whole = false
    @ViewBuilder var middle: Middle

    var body: some View {
        let span = gauge ? 0.75 : 1.0
        let starts = starts
        ZStack {
            ZStack {
                Circle()
                    .trim(from: 0, to: span)
                    .stroke(Ink.off, style: StrokeStyle(lineWidth: width, lineCap: .round))
                ForEach(Array(starts.enumerated()), id: \.offset) { i, start in
                    let from = start * span
                    let to = min(start + max(parts[i].0, 0), 1) * span
                    let colors = parts[i].1
                    Circle()
                        .trim(from: from, to: to)
                        .stroke(
                            AngularGradient(colors: colors, center: .center, startAngle: .degrees(from * 360), endAngle: .degrees((whole ? span : max(to, from + 0.001)) * 360)),
                            style: StrokeStyle(lineWidth: width, lineCap: .butt)
                        )
                    // One part ends round, each end a dot of its own colour:
                    // a gradient round a ring has one colour where a nearly
                    // full ring's two ends meet. Parts side by side meet flat.
                    if parts.count == 1, to > from {
                        Circle()
                            .trim(from: from, to: from + 0.0001)
                            .stroke(colors.first ?? .clear, style: StrokeStyle(lineWidth: width, lineCap: .round))
                        Circle()
                            .trim(from: to - 0.0001, to: to)
                            .stroke(whole ? Self.color(colors, at: to / span) : colors.last ?? .clear, style: StrokeStyle(lineWidth: width, lineCap: .round))
                    }
                }
            }
            .rotationEffect(.degrees(gauge ? 135 : -90))
            .padding(width / 2)
            middle
        }
        .animation(.easeOut(duration: 0.4), value: parts.map { $0.0 })
    }

    /// The colour `share` of the way along colours spread evenly, as a
    /// gradient blends them.
    static func color(_ colors: [Color], at share: Double) -> Color {
        guard colors.count > 1 else { return colors.first ?? .clear }
        let p = min(max(share, 0), 1) * Double(colors.count - 1)
        let k = min(Int(p), colors.count - 2)
        return colors[k].mix(with: colors[k + 1], by: p - Double(k), in: .device)
    }

    private var starts: [Double] {
        var at = 0.0
        return parts.map { part in
            defer { at += max(part.0, 0) }
            return at
        }
    }
}

private struct NetworkCard: View {
    /// None till the first rates come.
    let network: MonitorNetwork?
    let snapshot: MonitorSnapshot

    var body: some View {
        let history = snapshot.history
        let interfaces = network?.interfaces ?? []
        let primary = interfaces.first { $0.ip != nil } ?? interfaces.first
        MonitorCard(symbol: "network", title: tr("monitor.network.title"), tint: Ink.network, fold: "network", summary: network.map { "↑ " + MonitorFormat.rate($0.tx) + "  ↓ " + MonitorFormat.rate($0.rx) } ?? "–") {
            EmptyView()
        } content: {
            if let primary {
                HStack {
                    // "wlan0", "wlp3s0"; on Windows "Wi-Fi", "WLAN".
                    Image(systemName: primary.name.lowercased().hasPrefix("w") ? "wifi" : "cable.connector")
                        .foregroundStyle(.secondary)
                    Text(primary.name).font(.subheadline.monospaced())
                    Spacer()
                    if let ip = primary.ip {
                        Text(ip).font(.subheadline.monospaced()).foregroundStyle(.secondary)
                    }
                }
            }
            HStack(alignment: .top) {
                Rate(symbol: "arrow.up.circle", color: Ink.network[0], label: tr("monitor.up"), value: network?.tx)
                Rate(symbol: "arrow.down.circle", color: Ink.networkSoft[0], label: tr("monitor.down"), value: network?.rx)
            }
            RateBars(
                snapshot: snapshot,
                first: history.first,
                times: history.t,
                upper: .init(label: tr("monitor.up"), mark: "↑", colors: Ink.network, values: history.tx),
                lower: .init(label: tr("monitor.down"), mark: "↓", colors: Ink.networkSoft, values: history.rx),
                height: 120
            )
            if interfaces.count > 1 {
                VStack(spacing: 8) {
                    ForEach(interfaces.filter { $0.id != primary?.id }) { nic in
                        HStack {
                            // Windows gives an interface a name of several
                            // words: the rates keep their place, and an
                            // address with no room beside the name goes
                            // under it.
                            ViewThatFits(in: .horizontal) {
                                HStack { nameAndAddress(nic) }
                                VStack(alignment: .leading, spacing: 0) { nameAndAddress(nic) }
                            }
                            Spacer()
                            Text("↑ " + MonitorFormat.rate(nic.tx) + "  ↓ " + MonitorFormat.rate(nic.rx))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .monospacedDigit()
                                .layoutPriority(1)
                        }
                        .lineLimit(1)
                    }
                }
            }
        }
    }

    @ViewBuilder
    private func nameAndAddress(_ nic: MonitorInterface) -> some View {
        Text(nic.name).font(.footnote.monospaced()).truncationMode(.middle)
        if let ip = nic.ip {
            Text(ip).font(.caption.monospaced()).foregroundStyle(.tertiary)
        }
    }
}

/// A rate under its symbol, its colour the chart's.
private struct Rate: View {
    let symbol: String
    let color: Color
    let label: String
    /// None till the first rate comes: a dash.
    let value: Double?

    var body: some View {
        HStack(alignment: .center, spacing: 8) {
            Image(systemName: symbol)
                .font(.title3)
                .foregroundStyle(color)
            VStack(alignment: .leading, spacing: 0) {
                Text(label).font(.caption).foregroundStyle(.secondary)
                Text(value.map(MonitorFormat.rate) ?? "–")
                    .font(.system(size: 22, weight: .semibold, design: .rounded))
                    .monospacedDigit()
                    .contentTransition(.numericText(value: value ?? 0))
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .animation(.snappy, value: value)
        .accessibilityElement(children: .combine)
    }
}

private struct DiskCard: View {
    let disk: MonitorDisk
    let snapshot: MonitorSnapshot

    private var summary: String {
        disk.combined
            ? MonitorFormat.rate(disk.read)
            : tr("monitor.read") + " " + MonitorFormat.rate(disk.read) + "  " + tr("monitor.write") + " " + MonitorFormat.rate(disk.write)
    }

    var body: some View {
        let history = snapshot.history
        MonitorCard(symbol: "internaldrive", title: tr("monitor.disk.title"), tint: Ink.disk, fold: "disk", summary: summary) {
            EmptyView()
        } content: {
            if disk.combined {
                Rate(symbol: "arrow.left.arrow.right.circle", color: Ink.disk[0], label: tr("monitor.disk.io"), value: disk.read)
                RateBars(
                    snapshot: snapshot,
                    first: history.first,
                    times: history.t,
                    upper: .init(label: tr("monitor.disk.io"), mark: "", colors: Ink.disk, values: history.read),
                    height: 100
                )
            } else {
                HStack(alignment: .top) {
                    Rate(symbol: "r.circle", color: Ink.disk[0], label: tr("monitor.read"), value: disk.read)
                    Rate(symbol: "w.circle", color: Ink.diskSoft[0], label: tr("monitor.write"), value: disk.write)
                }
                RateBars(
                    snapshot: snapshot,
                    first: history.first,
                    times: history.t,
                    upper: .init(label: tr("monitor.read"), mark: tr("monitor.read"), colors: Ink.disk, values: history.read),
                    lower: .init(label: tr("monitor.write"), mark: tr("monitor.write"), colors: Ink.diskSoft, values: history.write),
                    height: 120
                )
            }
            if !disk.mounts.isEmpty {
                VStack(spacing: 14) {
                    ForEach(disk.mounts) { mount in
                        MeterRow(
                            label: mount.path,
                            detail: tr("monitor.used.of", MonitorFormat.bytes(mount.used), MonitorFormat.bytes(mount.total))
                                + " · " + MonitorFormat.percent(mount.total > 0 ? mount.used / mount.total * 100 : 0),
                            share: mount.total > 0 ? mount.used / mount.total : 0,
                            tint: Ink.disk
                        )
                    }
                }
            }
        }
    }
}

private struct GPUCard: View {
    let gpus: [MonitorGPU]
    let system: MonitorSystem?
    /// The charts' samples.
    let snapshot: MonitorSnapshot

    /// Their use on average, and the warmest.
    private var summary: String {
        let use = gpus.compactMap(\.util)
        let parts = [
            use.isEmpty ? nil : String(format: "%.0f%%", use.reduce(0, +) / Double(use.count)),
            gpus.compactMap(\.temp).max().map(MonitorFormat.celsius),
        ]
        return parts.compactMap { $0 }.joined(separator: " · ")
    }

    var body: some View {
        MonitorCard(symbol: "cpu.fill", title: tr("monitor.gpu.title"), tint: Ink.gpu, fold: "gpu", summary: summary) {
            EmptyView()
        } content: {
            if system?.gpu_driver != nil || system?.cuda != nil {
                HStack {
                    if let driver = system?.gpu_driver {
                        Text(tr("monitor.gpu.driver") + ": ") + Text(driver).foregroundColor(.secondary)
                    }
                    Spacer()
                    if let cuda = system?.cuda {
                        Text("CUDA: ") + Text(cuda).foregroundColor(.secondary)
                    }
                }
                .font(.subheadline)
                .monospacedDigit()
            }
            ForEach(Array(gpus.enumerated()), id: \.offset) { index, gpu in
                if index > 0 { Divider() }
                GPUBox(index: index, gpu: gpu, snapshot: snapshot)
            }
        }
    }
}

/// One GPU: four rings, its use and memory over the last few minutes,
/// then its memory, its power and the programs on it.
private struct GPUBox: View {
    let index: Int
    let gpu: MonitorGPU
    let snapshot: MonitorSnapshot

    private var memShare: Double {
        guard let used = gpu.mem_used, let total = gpu.mem_total, total > 0 else { return 0 }
        return used / total
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("GPU \(index)").fontWeight(.semibold).foregroundColor(Ink.gpu[1])
                Spacer()
                Text(gpu.name).foregroundStyle(.secondary).lineLimit(1)
            }
            .font(.subheadline)
            HStack(alignment: .top) {
                Dial(label: tr("monitor.gpu.util"), share: (gpu.util ?? 0) / 100, text: gpu.util.map { String(format: "%.0f%%", $0) } ?? "–", colors: Ink.gpu)
                Dial(label: tr("monitor.gpu.mem"), share: memShare, text: String(format: "%.0f%%", memShare * 100), colors: Ink.gpu)
                Dial(label: tr("monitor.gpu.fan"), share: (gpu.fan ?? 0) / 100, text: gpu.fan.map { String(format: "%.0f%%", $0) } ?? "–", colors: Ink.gpu)
                // On the temperature card's scale, 20 °C to 100 °C, in its
                // colours: a cool GPU is green, not red at its tip.
                Dial(label: tr("monitor.gpu.temp"), share: gpu.temp.map { min(max(($0 - 20) / 80, 0.03), 1) } ?? 0, text: gpu.temp.map { String(format: "%.0f°C", $0) } ?? "–", colors: Ink.heat, gauge: true)
            }
            GPUBars(snapshot: snapshot, gpu: gpu, chart: index < snapshot.history.gpus.count ? snapshot.history.gpus[index] : nil)
            Divider()
            VStack(spacing: 6) {
                if let used = gpu.mem_used, let total = gpu.mem_total {
                    Pair(label: tr("monitor.gpu.vram"), value: MonitorFormat.memory(used) + " / " + MonitorFormat.memory(total))
                }
                if let power = gpu.power {
                    Pair(label: tr("monitor.gpu.power"), value: String(format: "%.0f W", power) + (gpu.power_limit.map { String(format: " / %.0f W", $0) } ?? ""))
                }
                Pair(label: tr("monitor.gpu.procs"), value: "\(gpu.processes.count)")
            }
            .font(.subheadline)
            if !gpu.processes.isEmpty {
                VStack(spacing: 6) {
                    HStack {
                        Text(tr("monitor.pid")).frame(width: 64, alignment: .leading)
                        Text(tr("monitor.process"))
                        Spacer()
                        Text(tr("monitor.gpu.mem"))
                    }
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(Ink.gpu[1])
                    ForEach(gpu.processes) { app in
                        HStack {
                            Text("\(app.pid)").frame(width: 64, alignment: .leading).monospacedDigit()
                            // nvidia-smi says "[Not Found]" of a program it
                            // cannot see (another namespace's).
                            Text(app.name.hasPrefix("[") ? "—" : app.name).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                            Spacer()
                            Text(app.mem.map(MonitorFormat.memory) ?? "—").fontWeight(.semibold).monospacedDigit()
                        }
                        .font(.footnote)
                    }
                }
            }
        }
    }
}

/// A GPU's use rising over the middle and how full its memory is falling
/// under it, as bars over the minutes the network's cover, each half to
/// 100 %. A half the card gives no figure for ("[N/A]") is left out.
private struct GPUBars: View {
    let snapshot: MonitorSnapshot
    let gpu: MonitorGPU
    let chart: MonitorGPUHistory?

    private var use: RateBars.Series? {
        guard let now = gpu.util else { return nil }
        return RateBars.Series(label: tr("monitor.gpu.util"), mark: tr("monitor.gpu.util"), colors: Ink.gpuUse, values: (chart?.util ?? []).map { $0 ?? .nan }, now: now)
    }

    private var memory: RateBars.Series? {
        guard let used = gpu.mem_used, let total = gpu.mem_total, total > 0 else { return nil }
        return RateBars.Series(label: tr("monitor.gpu.mem"), mark: tr("monitor.gpu.mem"), colors: Ink.memory, values: (chart?.mem ?? []).map { $0 ?? .nan }, now: min(used / total * 100, 100))
    }

    var body: some View {
        let use = self.use
        let memory = self.memory
        if let upper = use ?? memory {
            let lower = use == nil ? nil : memory
            RateBars(snapshot: snapshot, first: snapshot.history.first, times: snapshot.history.t, upper: upper, lower: lower, height: lower == nil ? 100 : 120, percent: true)
        }
    }
}

private struct Pair: View {
    let label: String
    let value: String

    var body: some View {
        HStack {
            Text(label)
            Spacer()
            Text(value).foregroundStyle(.secondary).monospacedDigit()
        }
    }
}

/// A ring with its figure in it and its name over it.
private struct Dial: View {
    let label: String
    let share: Double
    let text: String
    let colors: [Color]
    /// A temperature's gauge: open at the foot, its colours the scale's.
    var gauge = false

    var body: some View {
        VStack(spacing: 8) {
            Text(label).font(.caption).foregroundStyle(.secondary).lineLimit(1)
            Ring(parts: [(min(max(share, 0), 1), colors)], width: 7, gauge: gauge, whole: gauge) {
                Text(text)
                    .font(.system(.footnote, design: .rounded).weight(.bold))
                    .monospacedDigit()
                    .minimumScaleFactor(0.6)
                    .lineLimit(1)
                    .padding(.horizontal, 4)
            }
            .frame(width: 62, height: 62)
        }
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .combine)
    }
}

private struct TempsCard: View {
    let temps: [MonitorTemp]

    var body: some View {
        MonitorCard(symbol: "thermometer.medium", title: tr("monitor.temps"), tint: Ink.temps, fold: "temps", summary: temps.map(\.celsius).max().map(MonitorFormat.celsius)) {
            EmptyView()
        } content: {
            VStack(spacing: 12) {
                ForEach(temps) { temp in
                    HStack(spacing: 12) {
                        Text(temp.name)
                            .lineLimit(1)
                            .frame(width: 76, alignment: .leading)
                        TempScale(celsius: temp.celsius)
                        HStack(spacing: 4) {
                            if temp.celsius >= 85 {
                                Image(systemName: "exclamationmark.triangle.fill")
                                    .foregroundStyle(Ink.critical)
                                    .accessibilityLabel(tr("monitor.hot"))
                            }
                            Text(MonitorFormat.celsius(temp.celsius))
                                .foregroundStyle(temp.celsius >= 90 ? Ink.critical : temp.celsius >= 80 ? Ink.serious : .secondary)
                                .monospacedDigit()
                                .contentTransition(.numericText(value: temp.celsius))
                        }
                        .frame(width: 64, alignment: .trailing)
                    }
                    .animation(.snappy, value: temp.celsius)
                }
            }
        }
    }
}

// MARK: - Marks

/// A temperature on a scale from 20 °C to 100 °C, coloured from cool to
/// hot along it, so the colour at its end says how warm it is.
private struct TempScale: View {
    let celsius: Double

    var body: some View {
        GeometryReader { geo in
            let share = min(max((celsius - 20) / 80, 0.03), 1)
            ZStack(alignment: .leading) {
                Capsule().fill(Ink.off)
                Capsule()
                    .fill(Ink.across(Ink.heat))
                    .mask(alignment: .leading) {
                        Capsule().frame(width: geo.size.width * share)
                    }
            }
        }
        .frame(height: 6)
        .animation(.easeOut(duration: 0.35), value: celsius)
        .accessibilityHidden(true)
    }
}

/// A label, how full, and a meter for it.
private struct MeterRow: View {
    let label: String
    let detail: String
    let share: Double
    let tint: [Color]

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline) {
                Text(label)
                    .font(.subheadline.monospaced())
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer(minLength: 8)
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
                    .lineLimit(1)
            }
            Meter(share: share, tint: tint, height: 6)
        }
        .accessibilityElement(children: .combine)
        .accessibilityValue(MonitorFormat.percent(share * 100))
    }
}

private struct Meter: View {
    let share: Double
    let tint: [Color]
    let height: CGFloat

    var body: some View {
        GeometryReader { geo in
            let clamped = min(max(share, 0), 1)
            ZStack(alignment: .leading) {
                Capsule().fill(Ink.off)
                Capsule()
                    .fill(Ink.across(Ink.fill(clamped, tint)))
                    .frame(width: max(clamped > 0 ? height : 0, geo.size.width * clamped))
            }
        }
        .frame(height: height)
        .animation(.easeOut(duration: 0.35), value: share)
    }
}

// MARK: - Chart

struct MonitorSeries: Identifiable {
    let id: String
    let label: String
    let color: Color
    let values: [Double]
}

private struct ChartPoint: Identifiable {
    let date: Date
    let v: Double
    var id: Date { date }
}

private struct SeriesPoints: Identifiable {
    let series: MonitorSeries
    let points: [ChartPoint]
    var id: String { series.id }
}

/// The load over the time of day: thin lines over a faint wash, the
/// latest point marked, the hours under it, a scale at the side, and a
/// finger on it says the values then. New samples slide in at the right.
private struct TimeChart: View {
    let snapshot: MonitorSnapshot
    let times: [Double]
    let series: [MonitorSeries]
    let window: Double
    let height: CGFloat
    /// A level drawn across, and what it is ("8 cores"): shown once the
    /// values come near it.
    var guide: (Double, String)? = nil
    @State private var picked: Date?

    private var last: Double { times.last ?? 0 }

    /// As wide as what there is, until there is the whole window: a page
    /// just opened draws across the chart, not in a corner of it.
    private var reach: Double { min(window, max(last - (times.first ?? 0), 1)) }

    private var start: Double { last - reach }

    /// Each series' points in the window.
    private var shown: [SeriesPoints] {
        let from = times.lastIndex(where: { $0 < start }) ?? 0
        return series.map { s in
            let count = min(times.count, s.values.count)
            guard from < count else { return SeriesPoints(series: s, points: []) }
            return SeriesPoints(series: s, points: (from..<count).map { ChartPoint(date: snapshot.date(times[$0]), v: s.values[$0]) })
        }
    }

    /// The guide, once the values come near it.
    private func guideShown(peak: Double) -> (Double, String)? {
        guard let guide, peak >= guide.0 * 0.6 else { return nil }
        return guide
    }

    /// The top of the scale and its step: a round step, at most four of
    /// them.
    private func scale(of shown: [SeriesPoints]) -> (top: Double, step: Double) {
        let peak = shown.flatMap { $0.points.map(\.v) }.max() ?? 0
        let want = max(max(peak, guideShown(peak: peak)?.0 ?? 0) * 1.1, 0.5)
        let step = [0.25, 0.5, 1, 2, 5, 10, 20, 50, 100, 200, 500].first { ceil(want / $0) <= 4 } ?? 1000
        return (ceil(want / step) * step, step)
    }

    private func label(_ v: Double, step: Double) -> String {
        String(format: step < 1 ? "%.2f" : "%.0f", v)
    }

    private func value(_ v: Double) -> String {
        String(format: "%.2f", v)
    }

    var body: some View {
        let shown = shown
        let (top, step) = scale(of: shown)
        let ticks = stride(from: 0, through: top + step / 2, by: step).map { $0 }
        let guide = guideShown(peak: shown.flatMap { $0.points.map(\.v) }.max() ?? 0)
        let from = snapshot.date(start)
        let to = snapshot.date(last + reach * 0.025)
        Chart {
            if let guide {
                RuleMark(y: .value("Guide", guide.0))
                    .foregroundStyle(Color.secondary.opacity(0.6))
                    .lineStyle(StrokeStyle(lineWidth: 1, dash: [4, 3]))
                    .annotation(position: .top, alignment: .leading, spacing: 2) {
                        Text(guide.1).font(.caption2).foregroundStyle(.secondary)
                    }
            }
            ForEach(shown) { line in
                let s = line.series
                ForEach(line.points) { p in
                    AreaMark(
                        x: .value("Time", p.date),
                        yStart: .value("Value", 0),
                        yEnd: .value("Value", min(max(p.v, 0), top)),
                        series: .value("Series", s.id)
                    )
                    .foregroundStyle(LinearGradient(
                        colors: [s.color.opacity(0.1), s.color.opacity(0)],
                        startPoint: .top,
                        endPoint: .bottom
                    ))
                    .interpolationMethod(.monotone)
                    LineMark(
                        x: .value("Time", p.date),
                        y: .value("Value", min(max(p.v, 0), top)),
                        series: .value("Series", s.id)
                    )
                    .foregroundStyle(s.color)
                    .lineStyle(StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))
                    .interpolationMethod(.monotone)
                }
                if let end = line.points.last {
                    PointMark(x: .value("Time", end.date), y: .value("Value", min(max(end.v, 0), top)))
                        .symbol {
                            Circle()
                                .fill(s.color)
                                .frame(width: 8, height: 8)
                                .overlay(Circle().stroke(Ink.card, lineWidth: 2))
                        }
                }
            }
            if let at = pickedIndex {
                RuleMark(x: .value("Time", snapshot.date(times[at])))
                    .foregroundStyle(Color.secondary.opacity(0.35))
                    .lineStyle(StrokeStyle(lineWidth: 1))
                    .annotation(position: .top, spacing: 4, overflowResolution: .init(x: .fit(to: .plot), y: .fit(to: .plot))) {
                        Tooltip(date: snapshot.date(times[at]), rows: series.map { s in
                            (s.color, s.label, at < s.values.count ? value(s.values[at]) : "–")
                        })
                    }
            }
        }
        .chartXScale(domain: from...to)
        .chartYScale(domain: 0...top)
        .chartXAxis {
            AxisMarks(values: .automatic(desiredCount: 3)) { _ in
                AxisGridLine(stroke: StrokeStyle(lineWidth: 0.5, dash: [3, 3]))
                    .foregroundStyle(Ink.grid)
                AxisValueLabel(format: .dateTime.hour().minute())
                    .foregroundStyle(.secondary)
            }
        }
        .chartYAxis {
            AxisMarks(position: .trailing, values: ticks) { value in
                AxisGridLine(stroke: StrokeStyle(lineWidth: 0.5))
                    .foregroundStyle(Ink.grid)
                AxisValueLabel {
                    if let v = value.as(Double.self) {
                        Text(label(v, step: step)).font(.caption2).foregroundStyle(.secondary)
                    }
                }
            }
        }
        .chartLegend(.hidden)
        .chartPlotStyle { $0.clipped() }
        .chartXSelection(value: $picked)
        .frame(height: height)
        .animation(.easeOut(duration: 0.3), value: last)
        .accessibilityElement()
        .accessibilityLabel(series.map(\.label).joined(separator: ", "))
        .accessibilityValue(series.map { s in s.values.last.map(value) ?? "–" }.joined(separator: ", "))
    }

    /// The sample nearest the finger.
    private var pickedIndex: Int? {
        guard let picked, !times.isEmpty else { return nil }
        let t = picked.timeIntervalSince1970 - snapshot.started_ms / 1000
        var best = 0
        for (i, at) in times.enumerated() where abs(at - t) < abs(times[best] - t) { best = i }
        return times[best] >= start ? best : nil
    }
}

private struct Tooltip: View {
    let date: Date
    let rows: [(Color, String, String)]

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(date, format: .dateTime.hour().minute().second())
                .font(.caption2)
                .foregroundStyle(.secondary)
            ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                HStack(spacing: 5) {
                    Circle().fill(row.0).frame(width: 6, height: 6)
                    Text(row.1).foregroundStyle(.secondary)
                    Text(row.2).fontWeight(.semibold).monospacedDigit()
                }
                .font(.caption)
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .background(RoundedRectangle(cornerRadius: 8).fill(.regularMaterial))
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(Color.primary.opacity(0.08), lineWidth: 0.5))
    }
}

/// A rate as bars over the last few minutes, a few samples to a bar (as
/// many as fit the width): the first series rising over the middle and the
/// second, if there is one, falling under it, each half to its own scale,
/// whose top the chip at its left says. Each bar has a track behind it, so
/// the minutes still to come show empty; new bars come in at the right. A
/// finger on it frames a bar, and the chips say its values and the foot
/// its time. Shares (`percent`, a GPU's) stand each half on 100 %, and
/// their chips say the figure now.
private struct RateBars: View {
    struct Series {
        let label: String
        /// Before its figure in the chip: "↑", "Read", or nothing.
        let mark: String
        let colors: [Color]
        /// One per sample; a share not known is `.nan`.
        let values: [Double]
        /// What its chip says with no bar framed, if not its half's top.
        var now: Double? = nil
    }

    private struct Bar: Identifiable {
        let id: Int
        let up: Double
        let down: Double
        /// Its latest sample's time.
        let t: Double
    }

    /// The bars across, the samples in each, and what they hold.
    private struct Layout {
        let count: Int
        let per: Int
        let newest: Int
        let bars: [Bar]
        let peakUp: Double
        let peakDown: Double
    }

    let snapshot: MonitorSnapshot
    /// The first sample's number (`MonitorHistory.first`).
    let first: Int
    let times: [Double]
    let upper: Series
    var lower: Series? = nil
    let height: CGFloat
    var percent = false
    @State private var picked: Double?

    private static let foot: CGFloat = 20

    var body: some View {
        GeometryReader { geo in
            content(width: geo.size.width)
        }
        .frame(height: height + Self.foot)
        .accessibilityElement()
        .accessibilityLabel(([upper] + (lower.map { [$0] } ?? [])).map(\.label).joined(separator: ", "))
        .accessibilityValue(([upper] + (lower.map { [$0] } ?? [])).map { s in (s.now ?? s.values.last).flatMap { $0.isNaN ? nil : figure($0) } ?? "–" }.joined(separator: ", "))
    }

    private func figure(_ value: Double) -> String {
        value.isNaN ? "–" : percent ? MonitorFormat.percent(value) : MonitorFormat.rate(value)
    }

    /// A bar is `per` samples, `per` the least that fits the window's
    /// samples into bars at least 9 points apart. Bars go by the samples'
    /// numbers, not their times, so each holds `per` of them however far
    /// apart they came, and a sample stays in its bar as new ones come.
    private func layout(width: CGFloat) -> Layout {
        let interval = Double(max(snapshot.interval, 1))
        let capacity = max(1, Int((ServerStatusPage.window(interval: snapshot.interval) / interval).rounded()))
        let fit = max(8, Int(width / 9))
        let per = max(1, (capacity + fit - 1) / fit)
        let count = (capacity + per - 1) / per
        let newest = times.isEmpty ? 0 : (first + times.count - 1) / per
        // Each half's sum and how many samples it has: a share not known
        // counts for neither.
        var sums: [Int: (up: Double, ups: Double, down: Double, downs: Double, t: Double)] = [:]
        for (i, t) in times.enumerated() {
            let b = (first + i) / per
            guard b > newest - count else { continue }
            var sum = sums[b] ?? (0, 0, 0, 0, 0)
            if i < upper.values.count, !upper.values[i].isNaN {
                sum.up += upper.values[i]
                sum.ups += 1
            }
            if let lower, i < lower.values.count, !lower.values[i].isNaN {
                sum.down += lower.values[i]
                sum.downs += 1
            }
            sum.t = t
            sums[b] = sum
        }
        // A half with nothing known in its bar is `.nan`; a bar with
        // nothing known at all is its track alone, as one still to come.
        let bars = sums.keys.sorted().compactMap { b -> Bar? in
            let sum = sums[b]!
            guard sum.ups > 0 || sum.downs > 0 else { return nil }
            return Bar(id: b, up: sum.ups > 0 ? sum.up / sum.ups : .nan, down: sum.downs > 0 ? sum.down / sum.downs : .nan, t: sum.t)
        }
        return Layout(
            count: count,
            per: per,
            newest: newest,
            bars: bars,
            peakUp: bars.map(\.up).filter { !$0.isNaN }.max() ?? 0,
            peakDown: bars.map(\.down).filter { !$0.isNaN }.max() ?? 0
        )
    }

    @ViewBuilder
    private func content(width: CGFloat) -> some View {
        let l = layout(width: width)
        let pitch = width / CGFloat(l.count)
        let barWidth = max(2, (pitch * 0.56).rounded())
        let mirror = lower != nil
        let bottom: Double = mirror ? -1 : 0
        // In the scale's units: a point is 1 / half the height mirrored.
        let unit = 1 / Double(mirror ? height / 2 : height)
        let gap = mirror ? 1.5 * unit : 0
        // A bar is no shorter than it is wide: a little shows as a dot.
        let least = Double(barWidth) * unit
        // Each half to its own top; a kilobyte a second at least, so an
        // idle line's few bytes stay small. A share's is the whole.
        let topUp = percent ? 100 : max(l.peakUp, 1024)
        let topDown = percent ? 100 : max(l.peakDown, 1024)
        let selected = picked.flatMap { at in l.bars.first { $0.id == Int(at.rounded()) } }
        VStack(spacing: 0) {
            Chart {
                ForEach(Array((l.newest - l.count)...l.newest), id: \.self) { b in
                    BarMark(x: .value("Bar", Double(b)), yStart: .value("Value", bottom), yEnd: .value("Value", 1), width: .fixed(barWidth))
                        .foregroundStyle(Ink.off.opacity(0.55))
                        .cornerRadius(barWidth / 2)
                }
                ForEach(l.bars) { bar in
                    if bar.up > 0 {
                        BarMark(
                            x: .value("Bar", Double(bar.id)),
                            yStart: .value("Value", gap),
                            yEnd: .value("Value", min(1, gap + max(least, (1 - gap) * bar.up / topUp))),
                            width: .fixed(barWidth)
                        )
                        .foregroundStyle(LinearGradient(colors: [upper.colors.last ?? .accentColor, upper.colors.first ?? .accentColor], startPoint: .top, endPoint: .bottom))
                        .cornerRadius(barWidth / 2)
                    }
                    if let lower, bar.down > 0 {
                        BarMark(
                            x: .value("Bar", Double(bar.id)),
                            yStart: .value("Value", -gap),
                            yEnd: .value("Value", -min(1, gap + max(least, (1 - gap) * bar.down / topDown))),
                            width: .fixed(barWidth)
                        )
                        .foregroundStyle(LinearGradient(colors: [lower.colors.first ?? .accentColor, lower.colors.last ?? .accentColor], startPoint: .top, endPoint: .bottom))
                        .cornerRadius(barWidth / 2)
                    }
                }
            }
            .chartXScale(domain: Double(l.newest - l.count) + 0.5...Double(l.newest) + 0.5)
            .chartYScale(domain: bottom...1)
            .chartXAxis(.hidden)
            .chartYAxis(.hidden)
            .chartLegend(.hidden)
            .chartPlotStyle { $0.clipped() }
            .chartXSelection(value: $picked)
            .chartOverlay { proxy in
                GeometryReader { geo in
                    if let selected, let plot = proxy.plotFrame, let x = proxy.position(forX: Double(selected.id)) {
                        let frame = geo[plot]
                        RoundedRectangle(cornerRadius: (barWidth + 6) / 2, style: .continuous)
                            .strokeBorder(Color.primary.opacity(0.85), lineWidth: 2)
                            .background(RoundedRectangle(cornerRadius: (barWidth + 6) / 2, style: .continuous).fill(Color.primary.opacity(0.06)))
                            .frame(width: barWidth + 8, height: frame.height + 6)
                            .position(x: frame.minX + x, y: frame.midY)
                        Text(snapshot.date(selected.t), format: .dateTime.hour().minute().second())
                            .font(.caption2.weight(.medium))
                            .monospacedDigit()
                            .fixedSize()
                            .position(x: min(max(frame.minX + x, frame.minX + 32), frame.maxX - 32), y: frame.maxY + Self.foot / 2 + 1)
                    }
                }
                .allowsHitTesting(false)
            }
            // No chips over an empty chart: no scale yet to say.
            .overlay(alignment: .topLeading) {
                if !l.bars.isEmpty {
                    chip(upper, selected.map(\.up) ?? upper.now ?? topUp)
                }
            }
            .overlay(alignment: .bottomLeading) {
                if let lower, !l.bars.isEmpty {
                    chip(lower, selected.map(\.down) ?? lower.now ?? topDown)
                }
            }
            .frame(height: height)
            .animation(.easeOut(duration: 0.3), value: times.last)
            // Bars of another size are other bars: no sliding between them.
            .id(l.per)
            // How far back it reaches, and now; the framed bar's time
            // over them instead.
            HStack {
                Text(Self.ago(Double(l.count * l.per) * Double(max(snapshot.interval, 1))))
                Spacer()
                Text(tr("monitor.now"))
            }
            .font(.caption2)
            .foregroundStyle(.secondary)
            .opacity(selected == nil ? 1 : 0)
            .frame(height: Self.foot, alignment: .bottom)
        }
    }

    /// A half's figure, over its bars at the left.
    private func chip(_ series: Series, _ value: Double) -> some View {
        Text((series.mark.isEmpty ? "" : series.mark + " ") + figure(value))
            .font(.caption.weight(.semibold))
            .monospacedDigit()
            .contentTransition(.numericText(value: value.isNaN ? 0 : value))
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .background(
                Capsule()
                    .fill((series.colors.first ?? .accentColor).opacity(0.22))
                    .background(Capsule().fill(Ink.card.opacity(0.92)))
            )
            .padding(4)
            .allowsHitTesting(false)
    }

    /// "3 min ago", "90 s ago".
    static func ago(_ seconds: Double) -> String {
        let s = Int(seconds.rounded())
        return s < 120 ? tr("monitor.ago.s", s) : tr("monitor.ago.m", s / 60)
    }
}

// MARK: - Processes

/// The busiest programs, a table at the page's foot, and a row under it
/// that opens the full list. Folded, as it is at first, the host is not
/// asked for them.
private struct ProcessesCard: View {
    @ObservedObject var feed: ServerProcessFeed
    @Binding var sort: String
    /// The computer's memory, for each program's share of it.
    let memoryTotal: Double?
    /// Asks for the list again, after it failed.
    let retry: () -> Void
    let open: () -> Void

    var body: some View {
        MonitorCard(symbol: "slider.vertical.3", title: tr("monitor.processes"), tint: Ink.processes, fold: "processes") {
            EmptyView()
        } content: {
            let list = feed.list
            let failed = list.map { ["failed", "unsupported"].contains($0.state) } ?? false
            ProcessTable(
                rows: Array(sorted(list?.rows ?? [], by: sort).prefix(8)),
                sort: $sort,
                waiting: feed.waiting,
                memoryTotal: memoryTotal,
                failure: failed ? list?.reason ?? "" : nil,
                retry: list?.state == "failed" ? retry : nil
            )
            Button(action: open) {
                HStack {
                    Text(tr("monitor.all"))
                    Spacer()
                    Image(systemName: "chevron.right").font(.footnote.weight(.semibold))
                }
                .font(.subheadline.weight(.medium))
                .foregroundStyle(Ink.processes[0])
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
    }
}

private func sorted(_ rows: [MonitorProcess], by sort: String) -> [MonitorProcess] {
    if sort == "memory" { return rows.sorted { $0.mem > $1.mem } }
    return rows.sorted { ($0.cpu ?? -1, $0.mem) > ($1.cpu ?? -1, $1.mem) }
}

/// PID, name, user, processor and memory, the sorted column's head marked
/// and a tap on a head sorting by it. Given the room (`roomyAt`), the
/// user's name has more of it and each program's share of the memory
/// has a column too.
private struct ProcessTable: View {
    let rows: [MonitorProcess]
    @Binding var sort: String
    let waiting: Bool
    /// The computer's memory, for each program's share of it.
    var memoryTotal: Double? = nil
    /// The list could not be read: the computer's reason, if it gave one.
    var failure: String? = nil
    var retry: (() -> Void)? = nil
    /// The table is at least `roomyAt` wide.
    @State private var roomy = false

    static let pid: CGFloat = 58
    static let user: CGFloat = 64
    static let roomyUser: CGFloat = 110
    static let cpu: CGFloat = 54
    static let share: CGFloat = 66
    static let mem: CGFloat = 66
    static let roomyAt: CGFloat = 560

    private var userWidth: CGFloat { roomy ? Self.roomyUser : Self.user }
    /// The memory's total, when the shares have a column.
    private var sharesOf: Double? {
        guard roomy, let memoryTotal, memoryTotal > 0 else { return nil }
        return memoryTotal
    }

    var body: some View {
        let sharesOf = sharesOf
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Text(tr("monitor.pid")).frame(width: Self.pid, alignment: .leading)
                Text(tr("monitor.process")).frame(maxWidth: .infinity, alignment: .leading)
                Text(tr("monitor.user")).frame(width: userWidth, alignment: .leading)
                head("cpu", tr("monitor.cpu.col"), width: Self.cpu)
                if sharesOf != nil {
                    Text(tr("monitor.memshare.col")).frame(width: Self.share, alignment: .trailing)
                }
                head("memory", tr("monitor.mem.col"), width: Self.mem)
            }
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(Ink.processes[0])
            .lineLimit(1)
            .padding(.bottom, 8)
            Divider()
            if waiting {
                HStack(spacing: 8) {
                    ProgressView()
                    Text(tr("monitor.starting")).foregroundStyle(.secondary)
                }
                .font(.subheadline)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.vertical, 10)
            } else if let failure {
                VStack(alignment: .leading, spacing: 6) {
                    Label(tr("monitor.failed"), systemImage: "exclamationmark.triangle.fill")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(Ink.serious)
                    if !failure.isEmpty {
                        Text(failure)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .lineLimit(3)
                    }
                    if let retry {
                        Button(tr("monitor.retry"), action: retry)
                            .font(.subheadline.weight(.medium))
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.vertical, 10)
            } else if rows.isEmpty {
                Text(tr("monitor.processes.none"))
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.vertical, 10)
            }
            ForEach(rows) { row in
                HStack(spacing: 8) {
                    Text("\(row.pid)").frame(width: Self.pid, alignment: .leading)
                    Text(row.name).frame(maxWidth: .infinity, alignment: .leading).truncationMode(.middle)
                    Text(row.user).foregroundStyle(.secondary).frame(width: userWidth, alignment: .leading).truncationMode(.tail)
                    Text(row.cpu.map { String(format: "%.1f", $0) } ?? "–")
                        .fontWeight(sort == "cpu" ? .semibold : .regular)
                        .frame(width: Self.cpu, alignment: .trailing)
                    if let sharesOf {
                        Text(String(format: "%.1f", row.mem / sharesOf * 100))
                            .frame(width: Self.share, alignment: .trailing)
                    }
                    Text(MonitorFormat.memory(row.mem))
                        .fontWeight(sort == "memory" ? .semibold : .regular)
                        .frame(width: Self.mem, alignment: .trailing)
                }
                .font(.subheadline)
                .monospacedDigit()
                .lineLimit(1)
                .padding(.vertical, 7)
                .accessibilityElement(children: .combine)
            }
        }
        .animation(.easeInOut(duration: 0.25), value: rows.map(\.pid))
        .onGeometryChange(for: Bool.self) { $0.size.width >= Self.roomyAt } action: { roomy = $0 }
    }

    private func head(_ key: String, _ title: String, width: CGFloat) -> some View {
        Button {
            sort = key
        } label: {
            HStack(spacing: 2) {
                Text(title)
                if sort == key {
                    Image(systemName: "chevron.down").font(.caption2.weight(.bold))
                }
            }
            .frame(width: width, alignment: .trailing)
        }
        .buttonStyle(.plain)
    }
}

/// Every one of the busiest programs, searched by name; the search goes
/// to the host with the page's own reading.
private struct ProcessListSheet: View {
    @ObservedObject var feed: ServerProcessFeed
    @Binding var query: String
    @Binding var sort: String
    /// The computer's memory, for each program's share of it.
    let memoryTotal: Double?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    Panel {
                        ProcessTable(rows: sorted(feed.list?.rows ?? [], by: sort), sort: $sort, waiting: feed.waiting, memoryTotal: memoryTotal)
                    }
                    if let list = feed.list, !feed.waiting {
                        Group {
                            if list.state == "failed", let reason = list.reason {
                                Text(reason)
                            } else if list.total > 0 {
                                Text(list.query.isEmpty
                                     ? tr("monitor.processes.shown", list.rows.count, list.total)
                                     : tr("monitor.processes.matched", list.matched))
                            }
                        }
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 8)
                    }
                }
                .padding(16)
            }
            .background(Ink.page.ignoresSafeArea())
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: tr("monitor.search"))
            .autocorrectionDisabled()
            .textInputAutocapitalization(.never)
            .navigationTitle(tr("monitor.processes"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(tr("done")) { dismiss() }
                }
            }
        }
        .presentationDragIndicator(.visible)
    }
}

private extension String {
    var nonEmpty: String? { isEmpty ? nil : self }
}
