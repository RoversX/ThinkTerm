import Darwin
import Foundation
import Combine
#if os(iOS)
import UIKit
#endif

/// Foreground intervals from this process. Sampling reads counters without asking a
/// terminal to render, serialising its layout, or polling the tailnet.
@MainActor final class PerformanceHistory: ObservableObject {
    struct Context: Codable, Equatable {
        var page: String
        var agent: String
        var network: String
        var reconnecting: Bool
        var tailnetEnabled: Bool
        var thermal: Int
        var lowPower: Bool
        var tailnetState: String
        var keyboardVisible: Bool?
        var charging: String
    }

    struct Moment: Codable {
        let offset: Double
        let context: Context
    }

    struct NetworkEvent: Codable {
        let age_ms: Int
        let kind: String
        let detail: String
        let duration_ms: Int?
    }

    /// Only numeric counters and fixed categories cross from the network
    /// recorder. The key used to find the model never enters a sample.
    struct NetworkReading: Codable {
        let transport, route, ssh_route: String?
        let readiness, chat: String
        let waiting_ms, opening_ms, last_reply_ms: Int?
        let reconnects, replies, timeouts: Int
        let reply_us, max_reply_us: UInt64
        let mux_rx, mux_tx, chat_rx, chat_tx, upload_tx: UInt64
        let push_rx, lines_rx: UInt64?
        let layout_rx, layout_replies, session_rx, session_replies: UInt64?
        let hidden_layout_requests, hidden_session_requests: UInt64?
        let rtt_us, sent, lost: UInt64?
        var omitted: Int
        var events: [NetworkEvent]

        var meanMS: Double? { replies > 0 ? Double(reply_us) / Double(replies) / 1000 : nil }
        var maxMS: Double? { replies > 0 ? Double(max_reply_us) / 1000 : nil }
        var rttMS: Double? { rtt_us.map { Double($0) / 1000 } }
        var loss: Double? {
            guard let sent, sent > 0, let lost else { return nil }
            return 100 * Double(lost) / Double(sent)
        }
    }

    struct HostSample: Codable {
        let number: Int
        let capturedMS: Int
        let visible: Bool
        let dot: String
        let network: NetworkReading

        var label: String {
            var n = number, result = ""
            repeat {
                result = String(UnicodeScalar(65 + n % 26)!) + result
                n = n / 26 - 1
            } while n >= 0
            return result
        }

        func offset(_ event: NetworkEvent) -> Double {
            Double(max(0, capturedMS - event.age_ms)) / 1000
        }
    }

    /// In memory only, scoped to a model. Keep the last transition when
    /// many hosts or menus have been visited in rapid succession.
    private struct Trace {
        let number: Int
        var dot: String?
        var visible: Bool?
        var changes: [(ContinuousClock.Instant, String, String)] = []
        var omitted = 0

        mutating func record(_ kind: String, _ detail: String) {
            let change = (ContinuousClock.Instant.now, kind, detail)
            if changes.count < 16 { changes.append(change) }
            else { changes[15] = change; omitted += 1 }
        }

        mutating func observe(_ model: TerminalModel) {
            let color = HostDot(model).rawValue
            if dot != color { record("dot", color); dot = color }
            if visible != model.isOnScreen {
                if visible != nil || model.isOnScreen { record("visible", model.isOnScreen ? "yes" : "no") }
                visible = model.isOnScreen
            }
        }
    }

    struct Sample: Codable {
        let time: Date
        let seconds: Double
        let cpuSeconds: Double
        let footprintMiB: Int?
        let thermal: Int
        let scene: String
        let reconnecting: Bool
        let tailnetEnabled: Bool
        let frames: UInt64
        let received: UInt64
        let sent: UInt64
        let build: String

        // Optional fields keep reports written by the previous sampler readable.
        var timeline: [Moment]?
        var omittedChanges: Int?
        var snapshots: Int?
        var replyUpdates: Int?
        var chatRows: Int?
        var chatRx: UInt64?
        var chatTx: UInt64?
        var uploadTx: UInt64?
        var lowPower: Bool?
        var memoryWarnings: Int?
        var mainCPUSeconds: Double?
        var segmentStart: Bool?
        var intervalEnd: String?
        var connectedSessions: Int?
        var reconnectingSessions: Int?
        var visibleSessionReconnecting: Bool?
        var readySessions: Int?
        var visibleSessionReady: Bool?
        var hosts: [HostSample]?
        var hostsOmitted: Int?
        var workerGroups: [String: PerformanceThreads.Interval]?
        var quicSocketStops: UInt64?
        var chatScrollMS: Int?
        var viewRefreshes: Int?

        var intervalLabel: String {
            guard let timeline, let first = timeline.first else { return "legacy/" + scene }
            guard omittedChanges == 0, timeline.allSatisfy({ $0.context.page == first.context.page &&
                ($0.context.page != "chat" || $0.context.agent == first.context.agent) }) else { return "mixed" }
            return first.context.page == "chat" ? "chat/" + first.context.agent : first.context.page
        }

        var cpu: Double { 100 * cpuSeconds / seconds }
    }

    private struct Reading {
        let clock: ContinuousClock.Instant
        let cpu: Double
        let mainCPU: Double?
        let counters: PerformanceCounters
        let workers: PerformanceThreads?

        init?() {
            var usage = rusage()
            guard getrusage(RUSAGE_SELF, &usage) == 0 else { return nil }
            clock = .now
            cpu = Double(usage.ru_utime.tv_sec) + Double(usage.ru_stime.tv_sec)
                + (Double(usage.ru_utime.tv_usec) + Double(usage.ru_stime.tv_usec)) / 1_000_000
            var threadTime = timespec()
            mainCPU = clock_gettime(CLOCK_THREAD_CPUTIME_ID, &threadTime) == 0
                ? Double(threadTime.tv_sec) + Double(threadTime.tv_nsec) / 1e9 : nil
            counters = performanceCounters()
            workers = PerformanceThreads()
        }
    }

    static let shared = PerformanceHistory()
    static let limit = 240
    private static let lifetime: TimeInterval = 24 * 3600
    @Published private(set) var enabled: Bool
    @Published private(set) var samples: [Sample] = []
    private let defaults: UserDefaults
    nonisolated static let preference = "diagnostics.performanceRecording"
    private var loaded = false
    private let file: URL
    private let writer = DispatchQueue(label: "thinkterm.performance.history", qos: .utility)
    private weak var sessions: Sessions?
    private var baseline: Reading?
    private var timer: Timer?
    private var unsaved = 0
    private var pages: [(id: UUID, page: PerformancePage)] = []
    private var moments: [Moment] = []
    private var firstInterval = true
    private var omitted = 0
    private var snapshots = 0
    private var replies = 0
    private var warnings = 0
    private var viewRefreshes = 0
    private var scrollOwner: ObjectIdentifier?
    private var scrollingSince: ContinuousClock.Instant?
    private var scrolled: Duration = .zero
    private var traces: [ObjectIdentifier: Trace] = [:]
    private var nextHost = 0
    private var closed: [HostSample] = []
    private var hostsOmitted = 0
    private static let hostLimit = 32
    private var pageRefreshPending = false
    private var keyboardVisible: Bool?
    private var powerObservers: [NSObjectProtocol] = []
    #if os(iOS)
    private var enabledBatteryMonitor = false
    #endif

    private var charging: String {
        #if os(iOS)
        switch UIDevice.current.batteryState {
        case .unplugged: return "unplugged"
        case .charging: return "charging"
        case .full: return "full"
        default: return "unknown"
        }
        #else
        return "unknown"
        #endif
    }

    private func observePower() {
        var names = [ProcessInfo.thermalStateDidChangeNotification, Notification.Name.NSProcessInfoPowerStateDidChange]
        #if os(iOS)
        enabledBatteryMonitor = !UIDevice.current.isBatteryMonitoringEnabled
        if enabledBatteryMonitor { UIDevice.current.isBatteryMonitoringEnabled = true }
        names.append(UIDevice.batteryStateDidChangeNotification)
        #endif
        powerObservers = names.map { name in
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.contextChanged() }
            }
        }
        #if os(iOS)
        keyboardVisible = nil
        for (name, visible) in [(UIResponder.keyboardDidShowNotification, true), (UIResponder.keyboardDidHideNotification, false)] {
            powerObservers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated {
                    self?.keyboardVisible = visible
                    self?.contextChanged()
                }
            })
        }
        #endif
    }

    private func stopObservingPower() {
        for observer in powerObservers { NotificationCenter.default.removeObserver(observer) }
        powerObservers.removeAll()
        #if os(iOS)
        if enabledBatteryMonitor { UIDevice.current.isBatteryMonitoringEnabled = false }
        #endif
    }

    func show(_ page: PerformancePage?, owner: UUID) {
        if let page, enabled {
            if let i = pages.firstIndex(where: { $0.id == owner }) {
                guard pages[i].page != page else { return }
                pages[i].page = page
            } else {
                pages.append((owner, page))
            }
        } else {
            guard let i = pages.firstIndex(where: { $0.id == owner }) else { return }
            pages.remove(at: i)
        }
        // Navigation can present one view and dismiss another in the same pass.
        guard timer != nil, !pageRefreshPending else { return }
        pageRefreshPending = true
        DispatchQueue.main.async { [weak self] in
            self?.pageRefreshPending = false
            self?.contextChanged()
        }
    }

    private static func agentState(_ chat: ChatState?) -> String {
        guard let chat else { return "connecting" }
        if chat.writing?.isEmpty == false { return "streaming" }
        switch chat.state {
        case "idle", "working", "connecting", "blocked", "problem": return chat.state
        default: return "unknown"
        }
    }

    func chatApplied(previous: ChatState?, next: ChatState, reply: Bool) {
        guard timer != nil else { return }
        if reply { replies += 1 } else { snapshots += 1 }
        if Self.agentState(previous) != Self.agentState(next) { contextChanged() }
    }

    func memoryWarning() {
        if timer != nil { warnings += 1 }
    }

    func viewsRefreshed() {
        if timer != nil { viewRefreshes += 1 }
    }

    /// Count a scroll that crosses a sample boundary in both intervals.
    /// A departing transcript cannot stop a newer one's scroll.
    func chatScroll(_ active: Bool, owner: AnyObject) {
        guard timer != nil else { return }
        if active {
            scrollOwner = ObjectIdentifier(owner)
            if scrollingSince == nil { scrollingSince = .now }
        } else if scrollOwner == ObjectIdentifier(owner), let since = scrollingSince {
            scrolled += ContinuousClock.now - since
            scrollingSince = nil
            scrollOwner = nil
        }
    }

    private func startNetwork(_ sessions: Sessions) {
        closed.removeAll()
        hostsOmitted = 0
        let ids = Set(sessions.all.map(ObjectIdentifier.init))
        traces = traces.filter { ids.contains($0.key) }
        for model in sessions.all {
            _ = model.core.view(name: "network_reset")
            let id = ObjectIdentifier(model)
            if let number = traces[id]?.number { traces[id] = Trace(number: number) }
            networkChanged(model)
        }
    }

    func networkChanged(_ model: TerminalModel) {
        guard baseline != nil, let sessions,
              sessions.existing(model.host?.id ?? Sessions.probeId) === model else { return }
        let id = ObjectIdentifier(model)
        if traces[id] == nil {
            traces[id] = Trace(number: nextHost)
            nextHost += 1
        }
        traces[id]?.observe(model)
    }

    func networkClosed(_ model: TerminalModel) {
        let id = ObjectIdentifier(model)
        defer { traces[id] = nil }
        guard let baseline, traces[id] != nil else { return }
        traces[id]?.record("removed", "")
        if let host = readNetwork(model, start: baseline.clock) {
            if closed.count < Self.hostLimit { closed.append(host) }
            else { hostsOmitted += 1 }
        }
    }

    private func readNetwork(_ model: TerminalModel, start: ContinuousClock.Instant,
                             captured: ContinuousClock.Instant = .now) -> HostSample? {
        let id = ObjectIdentifier(model)
        guard var trace = traces[id] else { return nil }
        let raw = model.core.view(name: "network_interval")
        defer {
            trace.changes.removeAll(keepingCapacity: true)
            trace.omitted = 0
            traces[id] = trace
        }
        guard var reading = try? JSONDecoder().decode(NetworkReading.self, from: Data(raw.utf8)) else {
            hostsOmitted += 1
            return nil
        }
        func milliseconds(_ duration: Duration) -> Int {
            let parts = duration.components
            return max(0, Int(parts.seconds * 1000 + parts.attoseconds / 1_000_000_000_000_000))
        }
        reading.omitted += trace.omitted
        reading.events += trace.changes.map { at, kind, detail in
            NetworkEvent(age_ms: milliseconds(captured - at), kind: kind, detail: detail, duration_ms: nil)
        }
        reading.events.sort { $0.age_ms > $1.age_ms }
        return HostSample(number: trace.number, capturedMS: milliseconds(captured - start),
                          visible: model.isOnScreen, dot: HostDot(model).rawValue, network: reading)
    }

    private func context(_ sessions: Sessions) -> Context {
        let models = sessions.all
        let visible = models.first(where: \.isOnScreen)
        let topLevel = pages.map { $0.page.level }.max()
        let page = pages.last { $0.page.level == topLevel }?.page.rawValue ?? "unclassified"
        let agent = visible?.chatWith == nil ? "none" : Self.agentState(visible?.chatFeed.chat)
        return Context(page: page, agent: agent, network: sessions.performanceNetwork,
                       reconnecting: models.contains(where: \.reconnecting), tailnetEnabled: TailnetStore.shared.enabled,
                       thermal: ProcessInfo.processInfo.thermalState.rawValue,
                       lowPower: ProcessInfo.processInfo.isLowPowerModeEnabled, tailnetState: TailnetStore.shared.performanceState,
                       keyboardVisible: keyboardVisible, charging: charging)
    }

    func contextChanged() {
        guard let sessions, let baseline, timer != nil else { return }
        let current = context(sessions)
        guard moments.last?.context != current else { return }
        let elapsed = (ContinuousClock.now - baseline.clock).components
        let offset = Double(elapsed.seconds) + Double(elapsed.attoseconds) / 1e18
        let event = Moment(offset: offset, context: current)
        if moments.count < 16 { moments.append(event) }
        else { moments[moments.count - 1] = event; omitted += 1 }
    }

    private func beginInterval(_ context: Context) {
        moments = [Moment(offset: 0, context: context)]
        omitted = 0
        snapshots = 0
        replies = 0
        warnings = 0
        viewRefreshes = 0
        scrolled = .zero
        if scrollOwner != nil { scrollingSince = baseline?.clock }
    }

    init(file: URL = URL.cachesDirectory.appendingPathComponent("performance-history-v1.json"), defaults: UserDefaults = .standard) {
        self.file = file
        self.defaults = defaults
        enabled = defaults.bool(forKey: Self.preference)
    }

    func loadHistory() {
        let now = Date()
        if loaded {
            samples.removeAll { !Self.isRecent($0.time, now: now) }
            return
        }
        loaded = true
        if let size = try? file.resourceValues(forKeys: [.fileSizeKey]).fileSize, size <= 2 * 1024 * 1024,
           let data = try? Data(contentsOf: file), let saved = try? JSONDecoder().decode([Sample].self, from: data) {
            samples = Array(saved.filter { Self.isRecent($0.time, now: now) && $0.seconds > 0 && $0.cpuSeconds >= 0 }.suffix(Self.limit))
            nextHost = (samples.flatMap { $0.hosts ?? [] }.map(\.number).max() ?? -1) + 1
        } else {
            samples = []
        }
    }

    private static func isRecent(_ time: Date, now: Date) -> Bool {
        (0...lifetime).contains(now.timeIntervalSince(time))
    }

    func clearHistory() throws {
        let url = file
        // Delete after any queued checkpoint so it cannot restore the old samples.
        try writer.sync {
            do { try FileManager.default.removeItem(at: url) }
            catch CocoaError.fileNoSuchFile { }
        }
        loaded = true
        unsaved = 0
        samples.removeAll()
        traces.removeAll()
        nextHost = 0
        if let timer, let sessions {
            baseline = Reading()
            startNetwork(sessions)
            firstInterval = true
            beginInterval(context(sessions))
            timer.fireDate = Date(timeIntervalSinceNow: timer.timeInterval)
        }
    }

    func setEnabled(_ value: Bool) {
        guard value != enabled else { return }
        defaults.set(value, forKey: Self.preference)
        enabled = value
        if let sessions { updateRecording(sessions) }
        if !value {
            pages.removeAll()
            traces.removeAll()
        }
    }

    func foreground(_ sessions: Sessions) {
        self.sessions = sessions
        updateRecording(sessions)
    }

    func pause() {
        if let sessions { stop(sessions, reason: "inactive") }
        sessions = nil
    }

    private func updateRecording(_ sessions: Sessions) {
        guard enabled else { stop(sessions, reason: "recording_off"); return }
        guard timer == nil else { return }
        loadHistory()
        observePower()
        baseline = Reading()
        startNetwork(sessions)
        setPerformanceRecording(enabled: true)
        firstInterval = true
        beginInterval(context(sessions))
        let timer = Timer(timeInterval: 30, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, let sessions = self.sessions else { return }
                self.sample(sessions)
            }
        }
        timer.tolerance = 5
        self.timer = timer
        RunLoop.main.add(timer, forMode: .common)
    }

    private func stop(_ sessions: Sessions, reason: String) {
        guard let timer else { return }
        timer.invalidate()
        sample(sessions, end: reason)
        self.timer = nil
        scrollOwner = nil
        scrollingSince = nil
        stopObservingPower()
        moments.removeAll()
        setPerformanceRecording(enabled: false)
        closed.removeAll()
        baseline = nil
        save(flush: true)
    }

    private func sample(_ sessions: Sessions, end: String = "timer") {
        contextChanged()
        let current = context(sessions)
        defer { beginInterval(current) }
        let previous = baseline
        baseline = Reading()
        guard let previous, let next = baseline else { return }
        let elapsed = (next.clock - previous.clock).components
        let seconds = Double(elapsed.seconds) + Double(elapsed.attoseconds) / 1e18
        guard seconds >= 1, next.cpu >= previous.cpu else { return }
        let models = sessions.all
        let visible = models.first(where: \.isOnScreen)
        let scene = current.page
        let now = Date()
        var row = Sample(time: now, seconds: seconds, cpuSeconds: next.cpu - previous.cpu,
                         footprintMiB: Self.footprintMiB(), thermal: ProcessInfo.processInfo.thermalState.rawValue,
                         scene: scene, reconnecting: models.contains(where: \.reconnecting),
                         tailnetEnabled: TailnetStore.shared.enabled,
                         frames: next.counters.frames &- previous.counters.frames,
                         received: next.counters.muxRx &- previous.counters.muxRx,
                         sent: next.counters.muxTx &- previous.counters.muxTx,
                         build: "\(About.version) (\(About.build))",
                         timeline: moments, omittedChanges: omitted, snapshots: snapshots, replyUpdates: replies,
                         chatRows: visible?.chatFeed.chat?.rows.count, chatRx: next.counters.chatRx &- previous.counters.chatRx,
                         chatTx: next.counters.chatTx &- previous.counters.chatTx,
                         uploadTx: next.counters.uploadTx &- previous.counters.uploadTx,
                         lowPower: ProcessInfo.processInfo.isLowPowerModeEnabled, memoryWarnings: warnings)
        row.quicSocketStops = next.counters.quicSocketStops &- previous.counters.quicSocketStops
        row.viewRefreshes = viewRefreshes
        let scroll = (scrolled + (scrollingSince.map { next.clock - $0 } ?? .zero)).components
        row.chatScrollMS = Int(scroll.seconds * 1000 + scroll.attoseconds / 1_000_000_000_000_000)
        if let before = previous.mainCPU, let after = next.mainCPU, after >= before {
            row.mainCPUSeconds = after - before
        }
        if let before = previous.workers, let after = next.workers {
            row.workerGroups = Dictionary(uniqueKeysWithValues: after.since(before).map { ($0.key.rawValue, $0.value) })
        }
        row.connectedSessions = models.filter { $0.listReady && !$0.reconnecting }.count
        row.reconnectingSessions = models.filter(\.reconnecting).count
        row.visibleSessionReconnecting = visible?.reconnecting
        row.readySessions = models.filter { HostDot($0) == .up }.count
        row.visibleSessionReady = visible.map { HostDot($0) == .up }
        var hosts = closed
        closed.removeAll()
        for model in models {
            networkChanged(model)
            if let host = readNetwork(model, start: previous.clock, captured: next.clock) { hosts.append(host) }
        }
        hosts.sort { a, b in
            a.visible != b.visible ? a.visible : a.number < b.number
        }
        row.hosts = Array(hosts.prefix(Self.hostLimit))
        row.hostsOmitted = hostsOmitted + max(0, hosts.count - Self.hostLimit)
        hostsOmitted = 0
        row.segmentStart = firstInterval
        row.intervalEnd = end
        firstInterval = false
        samples.removeAll { !Self.isRecent($0.time, now: now) }
        if samples.count == Self.limit { samples.removeFirst() }
        samples.append(row)
        unsaved += 1
        if timer != nil && (unsaved >= 4 || samples.count == 1) { save(flush: false) }
    }

    private static func footprintMiB() -> Int? {
        // task_info returns a count of 32-bit words. Read only the published
        // phys_footprint field, including on kernels returning a shorter revision.
        let stride = MemoryLayout<integer_t>.stride
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / stride)
        var words = [integer_t](repeating: 0, count: Int(count))
        guard task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), &words, &count) == KERN_SUCCESS,
              let offset = MemoryLayout<task_vm_info_data_t>.offset(of: \.phys_footprint),
              offset + MemoryLayout<UInt64>.size <= Int(count) * stride else { return nil }
        var footprint: UInt64 = 0
        NSData(bytes: words, length: Int(count) * stride).getBytes(&footprint, range: NSRange(location: offset, length: MemoryLayout<UInt64>.size))
        return Int(footprint / 1_048_576)
    }

    private func save(flush: Bool) {
        if unsaved > 0 {
            unsaved = 0
            let rows = samples, url = file
            writer.async {
                // Many hosts can outgrow the reader's file limit. Keep
                // the newest complete intervals instead of losing all.
                var keep = rows.count
                let limit = 2 * 1024 * 1024
                while keep > 0, let data = try? JSONEncoder().encode(rows.suffix(keep)) {
                    if data.count <= limit {
                        try? data.write(to: url, options: .atomic)
                        break
                    }
                    keep = min(keep - 1, keep * limit / data.count)
                }
            }
        }
        // Finish a queued checkpoint before iOS suspends the app.
        if flush { writer.sync {} }
    }

    var averageCPU: Double {
        let seconds = samples.reduce(0) { $0 + $1.seconds }
        return seconds > 0 ? 100 * samples.reduce(0) { $0 + $1.cpuSeconds } / seconds : 0
    }

    nonisolated static func thermalName(_ level: Int) -> String {
        switch ProcessInfo.ThermalState(rawValue: level) {
        case .nominal: return "nominal"
        case .fair: return "fair"
        case .serious: return "serious"
        case .critical: return "critical"
        default: return "unknown"
        }
    }

    func report() async -> String {
        let rows = samples, mean = averageCPU, platform = About.platform
        return await Task.detached(priority: .userInitiated) {
            Self.report(rows, averageCPU: mean, platform: platform)
        }.value
    }

    nonisolated private static func report(_ samples: [Sample], averageCPU: Double, platform: String) -> String {
        guard let peak = samples.max(by: { $0.cpu < $1.cpu }) else { return "" }
        let stamp = ISO8601DateFormatter()
        func number(_ value: Double) -> String { String(format: "%.1f", locale: Locale(identifier: "en_US_POSIX"), value) }
        let memory = samples.compactMap(\.footprintMiB).max().map(String.init) ?? "NA"
        let worst = Self.thermalName(samples.map { max($0.thermal, $0.timeline?.map { $0.context.thermal }.max() ?? -1) }.max() ?? -1)
        var lines = [
            "ThinkTerm iOS foreground performance | \(platform)",
            "CPU (100% = one core): mean \(number(averageCPU))%, peak interval \(number(peak.cpu))% at \(stamp.string(from: peak.time)) (\(peak.intervalLabel))",
            "Peak footprint: \(memory) MiB | Highest sampled system thermal state: \(worst)",
            "UTC times mark interval ends. Timeline offsets are seconds from interval start. Mixed intervals have no per-page CPU attribution.",
            "Chat scroll time includes animated scrolling. View refreshes count new core view revisions read by the UI across all sessions.",
            "Mux bytes include payloads over SSH or QUIC. Chat and upload bytes are SSH channel payloads. All byte counts exclude transport overhead.",
            "QUIC socket stops count system UDP sockets stopped after two consecutive invalid reads or empty batches, including during handshakes.",
            "Reconnecting covers any session. Current rows count connected sessions after mux attach and exclude lost links. Older rows without a reconnecting-session count could include a session still dialing.",
        ]
        for scene in Set(samples.map(\.intervalLabel)).sorted() {
            let group = samples.filter { $0.intervalLabel == scene }
            guard !group.isEmpty else { continue }
            let seconds = group.reduce(0) { $0 + $1.seconds }
            let cpu = 100 * group.reduce(0) { $0 + $1.cpuSeconds } / seconds
            let fps = group.reduce(0.0) { $0 + Double($1.frames) } / seconds
            let rx = group.reduce(0.0) { $0 + Double($1.received) } / seconds / 1024
            let tx = group.reduce(0.0) { $0 + Double($1.sent) } / seconds / 1024
            lines.append("\(scene): \(number(seconds)) s, CPU \(number(cpu))%, \(number(fps)) terminal fps, mux RX/TX \(number(rx))/\(number(tx)) KiB/s")
        }
        // A 20-byte timestamp becomes at most four bytes (#240). Use
        // references only when they alone pay for the legend and IDs.
        let legend = "Compact v1. # identifies an interval by its UTC end in the first table. Read CSV columns before |. After | headers give defaults (1-based position.name=value including #), rows override them (name=value). No carryover between rows. NA means unavailable."
        var references = 0
        for sample in samples {
            references += sample.timeline?.count ?? 0
            if sample.workerGroups != nil { references += 1 }
            for host in sample.hosts ?? [] { references += 1 + host.network.events.count }
        }
        let compact = references * 16 > legend.utf8.count + 3 + samples.count * 5
        let times = samples.map { stamp.string(from: $0.time) }
        let ids = compact ? samples.indices.map { "#\($0 + 1)" } : times
        let key = compact ? "#" : "interval_end_UTC"
        if compact { lines.append(legend) }
        var intervals = PerformanceTable((compact ? "#," : "") + "time,seconds,cpu_percent,footprint_MiB,thermal,page_at_end,reconnecting,tailnet_enabled,terminal_frames,mux_rx_B,mux_tx_B,app_build,chat_rx_B,chat_tx_B,upload_tx_B,chat_snapshots,reply_updates,chat_rows,low_power,memory_warnings,interval,main_thread_cpu_percent,foreground_segment_start,interval_end_reason,connected_sessions_at_end,reconnecting_sessions_at_end,visible_session_reconnecting_at_end,ready_sessions_at_end,visible_session_ready_at_end,network_hosts_omitted,quic_socket_stops,chat_scroll_ms,view_refreshes")
        for (index, row) in samples.enumerated() {
            let measured = [times[index], number(row.seconds), number(row.cpu),
                            row.footprintMiB.map(String.init) ?? "NA", Self.thermalName(row.thermal), row.scene,
                            String(row.reconnecting), String(row.tailnetEnabled), String(row.frames),
                            String(row.received), String(row.sent), row.build]
            let transfers = [row.chatRx, row.chatTx, row.uploadTx].map { $0.map(String.init) ?? "NA" }
            let counts = [row.snapshots, row.replyUpdates, row.chatRows].map { $0.map(String.init) ?? "NA" }
            let mainCPU = row.mainCPUSeconds.map { number(100.0 * $0 / row.seconds) }
            let status: [String] = [row.lowPower.map { String($0) } ?? "NA",
                                    row.memoryWarnings.map { String($0) } ?? "NA", row.intervalLabel,
                                    mainCPU ?? "NA", row.segmentStart.map { String($0) } ?? "NA",
                                    row.intervalEnd ?? "NA", row.connectedSessions.map { String($0) } ?? "NA",
                                    row.reconnectingSessions.map { String($0) } ?? "NA",
                                    row.visibleSessionReconnecting.map { String($0) } ?? "NA",
                                    row.readySessions.map { String($0) } ?? "NA",
                                    row.visibleSessionReady.map { String($0) } ?? "NA",
                                    row.hostsOmitted.map { String($0) } ?? "NA",
                                    row.quicSocketStops.map { String($0) } ?? "NA"]
            let activity = [row.chatScrollMS, row.viewRefreshes].map { $0.map(String.init) ?? "NA" }
            intervals.rows.append((compact ? [ids[index]] : []) + measured + transfers + counts + status + activity)
        }
        intervals.write(to: &lines, keep: ["time", "seconds", "cpu_percent", "footprint_MiB", "page_at_end", "interval", "main_thread_cpu_percent"])
        var timeline = PerformanceTable(key + ",+seconds,page,agent_state,network,reconnecting,tailnet_enabled,thermal,low_power,charging,tailnet_state,keyboard_visible")
        for (index, row) in samples.enumerated() {
            for event in row.timeline ?? [] {
                let c = event.context
                timeline.rows.append([ids[index], "+" + number(event.offset), c.page, c.agent, c.network,
                                      String(c.reconnecting), String(c.tailnetEnabled), Self.thermalName(c.thermal),
                                      String(c.lowPower), c.charging, c.tailnetState, c.keyboardVisible.map { String($0) } ?? "NA"])
            }
            if let n = row.omittedChanges, n > 0 { timeline.rows.append(["  \(n) intermediate transitions omitted"]) }
        }
        timeline.write(to: &lines, keep: ["+seconds", "page", "agent_state"], prefix: "Timeline: ")
        if samples.contains(where: { $0.workerGroups != nil }) {
            lines.append("Worker CPU: only threads seen at both interval endpoints are attributed. Residual includes short-lived and unclassified work. "
                + "ssh counts session threads, quic counts dedicated QUIC workers, and async_io counts the shared I/O driver. "
                + "Groups missing from older samples are marked NA and their CPU remains in residual. "
                + "Older tailnet CPU is a subset of tailnet CPU when an earlier node overlaps a newer node.")
            let columns = PerformanceThreads.Role.allCases.flatMap { role in
                ["cpu_percent", "seen_at_end", "newly_seen", "no_longer_seen"].map { role.rawValue + "_" + $0 }
            }
            var workers = PerformanceTable(([key, "residual_cpu_percent"] + columns + ["tailnet_generations_seen_at_end", "older_tailnet_threads_seen_at_end", "older_tailnet_cpu_percent"]).joined(separator: ","))
            for (index, row) in samples.enumerated() {
                guard let groups = row.workerGroups else { continue }
                let named = groups.values.reduce(0.0) { $0 + $1.cpuSeconds }
                let residual = row.mainCPUSeconds.map { number(100 * max(0, row.cpuSeconds - $0 - named) / row.seconds) }
                var values = [ids[index], residual ?? "NA"]
                for role in PerformanceThreads.Role.allCases {
                    if let group = groups[role.rawValue] {
                        values += [number(100 * group.cpuSeconds / row.seconds), String(group.liveAtEnd),
                                   String(group.appeared), String(group.disappeared)]
                    } else {
                        values += ["NA", "NA", "NA", "NA"]
                    }
                }
                let node = groups[PerformanceThreads.Role.tailnet.rawValue]
                values.append(node?.liveGenerations.map { String($0) } ?? "NA")
                values.append(node?.olderThreads.map { String($0) } ?? "NA")
                values.append(node?.olderCPUSeconds.map { number(100 * $0 / row.seconds) } ?? "NA")
                workers.rows.append(values)
            }
            workers.write(to: &lines, keep: ["residual_cpu_percent"])
        }
        if samples.contains(where: { $0.hosts != nil }) {
            lines += networkReport(samples, ids: ids, key: key)
        }
        return lines.joined(separator: "\n")
    }

    nonisolated private static func networkReport(_ samples: [Sample], ids: [String], key: String) -> [String] {
        let locale = Locale(identifier: "en_US_POSIX")
        func decimal(_ value: Double?) -> String {
            value.map { String(format: "%.3f", locale: locale, $0) } ?? "NA"
        }
        var rows = [
            "Network by anonymous host. Letters identify sessions within a run. Ready counts use the green sidebar dot. Unobserved hosts have no active readiness check. Older samples have no host rows.",
            "Transport and route describe the mux at capture. System may include a system VPN. The SSH route can differ for chat and uploads. QUIC RTT describes the current path. Packet counts and loss are cumulative for this connection across network changes. Payloads and successful terminal replies cover the interval across dials. Last reply age is for the current connection in this foreground segment. Timeouts count mux connections abandoned for no reply."
        ]
        rows.append("Push, GetLines, ListPanes and session state bytes count whole mux frames when decoded. Push excludes pings and pongs. Reply columns exclude pushes.")
        rows.append("Hidden requests count ListPanes and session state queries queued while neither the terminal nor its list was visible.")
        var hosts = PerformanceTable(key + ",host,captured_at_s,visible,dot,core_readiness,unready_ms,transport,route,ssh_route,redials,mux_rx_B,mux_tx_B,chat_rx_B,chat_tx_B,upload_tx_B,terminal_replies,terminal_mean_ms,terminal_max_ms,last_terminal_reply_age_ms,mux_timeouts,chat,chat_opening_ms,quic_rtt_ms,quic_sent_packets,quic_lost_packets,quic_loss_percent,events_omitted,push_rx_B,get_lines_rx_B,list_panes_rx_B,list_panes_replies,session_state_rx_B,session_state_replies,hidden_list_panes_requests,hidden_session_state_requests")
        var events = [
            "Network events use seconds from interval start. Transport and attach timings start at dial. Chat timings start at opening and mark the queued SSH command, first valid event, history, failure or close. Readiness durations cover observed waits. A missing start is NA.",
            key + ",+seconds,host,event,detail,duration_ms"
        ]
        for (index, sample) in samples.enumerated() {
            let id = ids[index]
            for host in sample.hosts ?? [] {
                let n = host.network
                let state = [id, host.label, decimal(Double(host.capturedMS) / 1000), String(host.visible),
                             host.dot, n.readiness.isEmpty ? "NA" : n.readiness, n.waiting_ms.map(String.init) ?? "NA",
                             n.transport ?? "NA", n.route ?? "NA", n.ssh_route ?? "NA", String(n.reconnects)]
                let bytes = [n.mux_rx, n.mux_tx, n.chat_rx, n.chat_tx, n.upload_tx].map(String.init)
                let timing = [String(n.replies), decimal(n.meanMS), decimal(n.maxMS),
                              n.last_reply_ms.map(String.init) ?? "NA", String(n.timeouts),
                              n.chat.isEmpty ? "none" : n.chat, n.opening_ms.map(String.init) ?? "NA"]
                let quic = [decimal(n.rttMS), n.sent.map(String.init) ?? "NA", n.lost.map(String.init) ?? "NA",
                            decimal(n.loss), String(n.omitted)]
                let frames = [n.push_rx, n.lines_rx, n.layout_rx, n.layout_replies, n.session_rx, n.session_replies,
                              n.hidden_layout_requests, n.hidden_session_requests]
                    .map { $0.map(String.init) ?? "NA" }
                hosts.rows.append(state + bytes + timing + quic + frames)
                for event in n.events {
                    events.append([id, "+" + decimal(host.offset(event)), host.label, event.kind,
                                   event.detail, event.duration_ms.map(String.init) ?? "NA"].joined(separator: ","))
                }
            }
        }
        hosts.write(to: &rows, keep: ["host", "dot", "core_readiness", "transport", "route"])
        return rows + events
    }
}

/// Keep each pasted row readable with its header alone. Only move a
/// column to the header when its exceptions still cost less in UTF-8.
private struct PerformanceTable {
    let columns: [String]
    var rows: [[String]] = []

    init(_ header: String) {
        columns = header.components(separatedBy: ",")
    }

    func write(to lines: inout [String], keep: Set<String>, prefix: String = "") {
        guard columns.first == "#" else {
            lines.append(prefix + columns.joined(separator: ","))
            for row in rows { lines.append(row.joined(separator: ",")) }
            return
        }
        // Single-field lines are the timeline's omission notices.
        let data = rows.filter { $0.count == columns.count }
        var fixed: [(index: Int, value: String)] = []
        var varying: [Int] = []
        for (index, key) in columns.enumerated() {
            if index != 0, !keep.contains(key), let value = commonValue(index, in: data) {
                fixed.append((index, value))
            } else {
                varying.append(index)
            }
        }
        func line(_ fields: [String], _ extras: [String]) -> String {
            fields.joined(separator: ",") + (extras.isEmpty ? "" : " | " + extras.joined(separator: ","))
        }
        let defaults = fixed.map { "\($0.index + 1).\(columns[$0.index])=\($0.value)" }
        lines.append(prefix + line(varying.map { columns[$0] }, defaults))
        for row in rows {
            if row.count == 1 { lines.append(row[0]); continue }
            let overrides = fixed.compactMap { i, value in
                row[i] == value ? nil : columns[i] + "=" + row[i]
            }
            lines.append(line(varying.map { row[$0] }, overrides))
        }
    }

    private func commonValue(_ index: Int, in data: [[String]]) -> String? {
        guard data.count > 1 else { return nil }
        var counts: [String: Int] = [:]
        for row in data {
            let value = row[index]
            if value.contains("|") || value.contains(",") { return nil }
            counts[value, default: 0] += 1
        }
        guard let (value, count) = counts.first(where: { $0.value > data.count / 2 }) else { return nil }
        let saved = (count - 1) * (value.utf8.count + 1)
        let cost = 6 + (data.count - count) * (columns[index].utf8.count + 3)
        return saved > cost ? value : nil
    }
}
