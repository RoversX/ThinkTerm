import Foundation

/// Where a key sits on the bar: its row (0, or 1 of two) and its place in
/// that row.
struct KeySpot: Equatable {
    var row: Int
    var index: Int
}

/// The key bar's keys by row, as the user arranged them in Settings: ids
/// of `KeyCaps.cap`, and `line` for a thin line between two. The bar of
/// one row and the bar of two each keep their own. The same ids, defaults
/// and rules as android/.../KeyBarLayout.kt.
enum KeyBarLayout {
    /// A thin line between two keys; there may be any number of them.
    static let line = "line"

    /// One row, scrolling along: the keys a soft keyboard has not got,
    /// the four a terminal asks for all the time first, a line, the
    /// arrows, then the rest a swipe along the bar away.
    static let one: [[String]] = [[
        "esc", "tab", "ctrl", "alt", line, "left", "up", "down", "right",
        "home", "end", "pgup", "pgdn", "text:-", "text:/", "text:|", "text:~",
        "^c", "^d", "^l", "^z", "backspace", "paste",
    ]]

    /// Two rows, every key in sight: seven to a row, the arrows an
    /// upside-down T at the right.
    static let two: [[String]] = [
        ["esc", "ctrl", "alt", "tab", "text:-", "up", "text:/"],
        ["^c", "home", "end", "backspace", "left", "down", "right"],
    ]

    // Keep the arrow T together at the right. Only the unsaved layout
    // adapts to the space left by the two columns.
    static func columns(for width: CGFloat) -> Int {
        min(15, max(7, Int((width - 150) / 64)))
    }

    static func defaults(two: Bool, columns: Int = 7) -> [[String]] {
        guard two else { return one }
        let extra = [
            ["pgup", "backtab", "text:|", "text:~", "text:[", "text:]", "text:(", "text:)"],
            ["pgdn", "delete", "text:_", "text:=", "text:{", "text:}", "text::", "text:;"],
        ]
        var rows = Self.two
        for i in rows.indices {
            rows[i].insert(contentsOf: extra[i].prefix(max(0, columns - 7)), at: 4)
        }
        return rows
    }

    /// What the preferences hold, in the bar's shape; empty or unreadable,
    /// the keys it comes with.
    static func decode(_ stored: String, two: Bool, columns: Int = 7) -> [[String]] {
        guard !stored.isEmpty, let data = stored.data(using: .utf8),
              let outer = (try? JSONSerialization.jsonObject(with: data)) as? [Any] else { return defaults(two: two, columns: columns) }
        let rows = outer.map { row in
            ((row as? [Any]) ?? []).compactMap { $0 as? String }.filter { !$0.isEmpty }
        }
        return shaped(rows, two: two)
    }

    static func encode(_ rows: [[String]]) -> String {
        guard let data = try? JSONSerialization.data(withJSONObject: rows),
              let text = String(data: data, encoding: .utf8) else { return "" }
        return text
    }

    /// `rows` as the bar takes them: one row, or two, each key once.
    static func shaped(_ rows: [[String]], two: Bool) -> [[String]] {
        var seen = Set<String>()
        let once = rows.map { row in row.filter { $0 == line || seen.insert($0).inserted } }
        if !two { return [once.flatMap { $0 }] }
        switch once.count {
        case 0:
            return [[], []]
        case 1:
            let half = (once[0].count + 1) / 2
            return [Array(once[0].prefix(half)), Array(once[0].dropFirst(half))]
        default:
            return [once[0], once.dropFirst().flatMap { $0 }]
        }
    }

    /// Only the keys `known` knows: a snippet since deleted, or a key of
    /// a later version, is left out.
    static func known(_ rows: [[String]], _ known: (String) -> Bool) -> [[String]] {
        rows.map { row in row.filter { $0 == line || known($0) } }
    }

    static func find(_ id: String, in rows: [[String]]) -> KeySpot? {
        for (r, row) in rows.enumerated() {
            if let i = row.firstIndex(of: id) { return KeySpot(row: r, index: i) }
        }
        return nil
    }

    static func removing(_ rows: [[String]], at spot: KeySpot) -> [[String]] {
        guard rows.indices.contains(spot.row), rows[spot.row].indices.contains(spot.index) else { return rows }
        var next = rows
        next[spot.row].remove(at: spot.index)
        return next
    }

    /// `id` put in at `spot`, its place held to the row's ends.
    static func inserting(_ id: String, _ rows: [[String]], at spot: KeySpot) -> [[String]] {
        guard rows.indices.contains(spot.row) else { return rows }
        var next = rows
        next[spot.row].insert(id, at: min(max(spot.index, 0), rows[spot.row].count))
        return next
    }

    /// Put on the bar if it is not, at the end of the shorter row (the
    /// last, of two as long); taken off if it is. A line is always another.
    static func toggling(_ id: String, _ rows: [[String]]) -> [[String]] {
        if id != line, let spot = find(id, in: rows) { return removing(rows, at: spot) }
        guard !rows.isEmpty else { return [[id]] }
        var row = rows.count - 1
        for r in rows.indices.reversed() where rows[r].count < rows[row].count { row = r }
        return inserting(id, rows, at: KeySpot(row: row, index: rows[row].count))
    }

    /// Where a key let go at `x` lands among a row's other items, given
    /// their middles in order: before the first whose middle is past it.
    static func landing(_ x: CGFloat, middles: [CGFloat]) -> Int {
        middles.firstIndex { $0 >= x } ?? middles.count
    }
}
