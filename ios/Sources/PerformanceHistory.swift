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
        var workerGroups: [String: PerformanceThreads.Interval]?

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
        if let timer, let sessions {
            baseline = Reading()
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
        if !value { pages.removeAll() }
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
        setPerformanceRecording(enabled: true)
        observePower()
        baseline = Reading()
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
        stopObservingPower()
        moments.removeAll()
        setPerformanceRecording(enabled: false)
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
        if let before = previous.mainCPU, let after = next.mainCPU, after >= before {
            row.mainCPUSeconds = after - before
        }
        if let before = previous.workers, let after = next.workers {
            row.workerGroups = Dictionary(uniqueKeysWithValues: after.since(before).map { ($0.key.rawValue, $0.value) })
        }
        row.connectedSessions = models.filter { $0.listReady && !$0.reconnecting }.count
        row.reconnectingSessions = models.filter(\.reconnecting).count
        row.visibleSessionReconnecting = visible?.reconnecting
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
                if let data = try? JSONEncoder().encode(rows) { try? data.write(to: url, options: .atomic) }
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
            "Mux bytes include payloads over SSH or QUIC. Chat and upload bytes are SSH channel payloads. All byte counts exclude transport overhead.",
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
        }
        let compact = references * 16 > legend.utf8.count + 3 + samples.count * 5
        let times = samples.map { stamp.string(from: $0.time) }
        let ids = compact ? samples.indices.map { "#\($0 + 1)" } : times
        let key = compact ? "#" : "interval_end_UTC"
        if compact { lines.append(legend) }
        var intervals = PerformanceTable((compact ? "#," : "") + "time,seconds,cpu_percent,footprint_MiB,thermal,page_at_end,reconnecting,tailnet_enabled,terminal_frames,mux_rx_B,mux_tx_B,app_build,chat_rx_B,chat_tx_B,upload_tx_B,chat_snapshots,reply_updates,chat_rows,low_power,memory_warnings,interval,main_thread_cpu_percent,foreground_segment_start,interval_end_reason,connected_sessions_at_end,reconnecting_sessions_at_end,visible_session_reconnecting_at_end")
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
                                    row.visibleSessionReconnecting.map { String($0) } ?? "NA"]
            intervals.rows.append((compact ? [ids[index]] : []) + measured + transfers + counts + status)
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
        return lines.joined(separator: "\n")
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
