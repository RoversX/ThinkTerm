import Darwin
import Foundation

/// A snapshot of this process only. Thread identities exist only until the next sample.
struct PerformanceThreads {
    enum Role: String, CaseIterable, Codable {
        case tailnet, holder, ssh, core, quic, asyncIO = "async_io"
    }

    private static func classify(_ name: UnsafeRawBufferPointer) -> (Role, UInt64?)? {
        let bytes = name.prefix { $0 != 0 }
        if bytes.elementsEqual("tailnet".utf8) { return (.tailnet, nil) }
        if bytes.elementsEqual("tailnet-holder".utf8) { return (.holder, nil) }
        if bytes.elementsEqual("thinkterm-net".utf8) { return (.ssh, nil) }
        if bytes.elementsEqual("thinkterm-core".utf8) { return (.core, nil) }
        // thinkterm_quic::runtime starts at most two workers. The async I/O
        // driver is shared, so its time is counted separately.
        if bytes.elementsEqual("quic-0".utf8) || bytes.elementsEqual("quic-1".utf8) { return (.quic, nil) }
        if bytes.elementsEqual("async-io".utf8) { return (.asyncIO, nil) }
        let prefix = "tailnet-".utf8
        guard bytes.starts(with: prefix) else { return nil }
        let digits = bytes.dropFirst(prefix.count)
        guard !digits.isEmpty, digits.allSatisfy({ (48...57).contains($0) }),
              let generation = UInt64(String(decoding: digits, as: UTF8.self)) else { return nil }
        return (.tailnet, generation)
    }

    struct Interval: Codable {
        var cpuSeconds = 0.0
        var liveAtEnd = 0
        var appeared = 0
        var disappeared = 0
        var liveGenerations: Int?
        var olderThreads: Int?
        var olderCPUSeconds: Double?
    }

    private struct ThreadReading {
        let role: Role
        let generation: UInt64?
        let nanoseconds: UInt64
    }

    private var threads: [UInt64: ThreadReading] = [:]
    private static let maxThreads = 2048

    init?() {
        var ports: thread_act_array_t?
        var count: mach_msg_type_number_t = 0
        guard task_threads(mach_task_self_, &ports, &count) == KERN_SUCCESS, let ports else { return nil }
        let all = UnsafeBufferPointer(start: ports, count: Int(count))
        defer {
            for port in all { mach_port_deallocate(mach_task_self_, port) }
            vm_deallocate(mach_task_self_, vm_address_t(UInt(bitPattern: ports)),
                          vm_size_t(all.count * MemoryLayout<thread_act_t>.stride))
        }
        guard all.count <= Self.maxThreads else { return nil }
        for port in all {
            var info = thread_extended_info_data_t()
            guard Self.read(port, flavor: THREAD_EXTENDED_INFO, into: &info) else { continue }
            guard let (role, generation) = withUnsafeBytes(of: &info.pth_name, Self.classify) else { continue }
            var identity = thread_identifier_info_data_t()
            guard Self.read(port, flavor: THREAD_IDENTIFIER_INFO, into: &identity) else { continue }
            threads[identity.thread_id] = ThreadReading(role: role, generation: generation, nanoseconds: info.pth_user_time + info.pth_system_time)
        }
    }

    private static func read<T>(_ port: thread_act_t, flavor: Int32, into info: inout T) -> Bool {
        let words = MemoryLayout<T>.size / MemoryLayout<integer_t>.stride
        var count = mach_msg_type_number_t(words)
        let result = withUnsafeMutablePointer(to: &info) { output in
            output.withMemoryRebound(to: integer_t.self, capacity: words) {
                thread_info(port, thread_flavor_t(flavor), $0, &count)
            }
        }
        return result == KERN_SUCCESS && Int(count) == words
    }

    /// Attribute time only if the same named thread was read at both ends.
    /// CPU from workers that exited, started or changed name stays in the process residual.
    func since(_ earlier: Self) -> [Role: Interval] {
        var groups = Dictionary(uniqueKeysWithValues: Role.allCases.map { ($0, Interval()) })
        let runtime = threads.values.filter { $0.role == .tailnet }
        let tagged = runtime.allSatisfy { $0.generation != nil }
        let generations = Set(runtime.compactMap(\.generation))
        let newest = generations.max()
        var olderThreads = 0
        var olderSeconds = 0.0
        for (id, current) in threads {
            let older = tagged && current.generation.map { $0 < (newest ?? 0) } == true
            if older { olderThreads += 1 }
            groups[current.role, default: Interval()].liveAtEnd += 1
            if let before = earlier.threads[id], current.role == before.role, current.generation == before.generation {
                if current.nanoseconds >= before.nanoseconds {
                    let seconds = Double(current.nanoseconds - before.nanoseconds) / 1e9
                    groups[current.role, default: Interval()].cpuSeconds += seconds
                    if older { olderSeconds += seconds }
                }
            } else {
                groups[current.role, default: Interval()].appeared += 1
            }
        }
        for (id, before) in earlier.threads where threads[id]?.role != before.role || threads[id]?.generation != before.generation {
            groups[before.role, default: Interval()].disappeared += 1
        }
        if tagged {
            groups[.tailnet]?.liveGenerations = generations.count
            groups[.tailnet]?.olderThreads = olderThreads
            groups[.tailnet]?.olderCPUSeconds = olderSeconds
        }
        return groups
    }
}
