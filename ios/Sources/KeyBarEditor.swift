import SwiftUI
import UIKit

/// Where the editor measures the finger and every key it may lift or land
/// among.
private let editorSpace = "keybar.editor"

extension EnvironmentValues {
    /// The background of the terminal Settings was opened from, for a page
    /// that draws what shows over it (the key bar's editor); nil from
    /// anywhere else.
    @Entry var terminalBackground: Color? = nil
    /// Settings opened from a terminal edits the same rows the bar displays.
    @Entry var terminalKeyColumns: Int? = nil
}

/// The key bar as the user wants it, in Settings: one row or two, and the
/// bar itself on the terminal's colour to arrange by hand — a key held and
/// dragged to its place, or off the bar to take it away, or tapped and
/// stepped along — with every key there is below it, a tap putting one on
/// the bar or taking it off, a hold carrying it to its place. Each change
/// is the bar's at once. As android/.../KeyBarEditor.kt.
struct KeyBarEditor: View {
    @Environment(\.terminalKeyColumns) private var columns
    @State private var measuredColumns = 7
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var store = SnippetStore.shared
    @ObservedObject private var lang = AppLanguage.shared
    @Environment(\.terminalBackground) private var terminalBackground
    @State private var carry = KeyCarry()
    @State private var carried: Carried?
    /// The finger while a key is carried: apart from `carried`, so the key
    /// in the hand keeps up with it while the bar's keys slide aside.
    @State private var hand: CGPoint = .zero
    @State private var picked: KeySpot?
    @State private var asksReset = false
    @State private var positions = [ScrollPosition(), ScrollPosition()]

    /// The key in the hand.
    private struct Carried {
        var id: String
        /// Where it stands on the bar, if it does: out of its place while
        /// it is carried.
        var from: KeySpot?
        /// Lifted from the bar, not the list: let go off the bar, it comes
        /// off.
        var fromBar: Bool
        /// Where it would land if let go now; nil, off the bar.
        var to: KeySpot?
        /// How far from the key's middle the finger holds it.
        var grip: CGSize
        var size: CGSize
        /// The room it takes in a row that scrolls; nil, a key's share.
        var gap: CGFloat?
    }

    private var two: Bool { settings.keyBarRows == 2 }

    /// The bar's keys as they stand, without what no longer stands for a
    /// key (a snippet since deleted).
    private var rows: [[String]] {
        KeyBarLayout.known(settings.keyBar(two: two, columns: columns ?? measuredColumns)) { KeyCaps.cap($0, snippets: store.items) != nil }
    }

    /// The bar drawn as it is under a terminal: on the one open, else on
    /// the chosen scheme's background.
    private var background: Color {
        terminalBackground ?? Schemes.background(of: settings.schemeName) ?? Color(white: 0.11)
    }

    private static let slide = Animation.spring(duration: 0.28, bounce: 0.15)
    /// The corners of the list's cards, as the system's grouped lists have
    /// them.
    private static var cardCorner: CGFloat {
        if #available(iOS 26.0, *) { return 24 }
        return 10
    }

    var body: some View {
        let rows = self.rows
        VStack(spacing: 0) {
            Picker(tr("k.keybar"), selection: $settings.keyBarRows) {
                Text(tr("k.rows.one")).tag(1)
                Text(tr("k.rows.two")).tag(2)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .padding(.horizontal, 16)
            .padding(.vertical, 10)

            editBar(shownRows(without(carried, rows)))

            pickedBar(rows)

            ScrollView { list(rows) }
                .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(editorSpace)) } action: { carry.listArea = $0 }
        }
        .overlay(alignment: .topLeading) { carriedKey }
        .gesture(HoldToCarry(liftable: { liftable($0) != nil }, lift: lift, move: move, drop: drop, cancel: cancel))
        // Round the hold as well as the keys: the hold's finger is found in
        // a space it is inside of.
        .coordinateSpace(.named(editorSpace))
        .onGeometryChange(for: Int.self) { KeyBarLayout.columns(for: $0.size.width) } action: { measuredColumns = $0 }
        .background(Color.pageBackdrop.ignoresSafeArea())
        .navigationTitle(tr("k.keybar"))
        .navigationBarTitleDisplayMode(.inline)
        // A key carried down the sheet is not the sheet pulled away.
        .interactiveDismissDisabled(carried != nil)
        .onChange(of: two) {
            picked = nil
            positions = [ScrollPosition(x: 0), ScrollPosition(x: 0)]
        }
        .task(id: carried != nil) { await scrollAlong() }
        .alert(tr("k.bar.reset.ask"), isPresented: $asksReset) {
            Button(tr("k.bar.reset"), role: .destructive) {
                settings.setKeyBar(two: two, nil)
                picked = nil
            }
            Button(tr("cancel"), role: .cancel) {}
        }
    }

    // MARK: the bar

    /// The bar as the terminal draws it, on the terminal's colour, its keys
    /// laid out to be picked and carried: the glass, the keys, the panel's
    /// button and the two beside it, which only show.
    private func editBar(_ shown: [[KeySlot]]) -> some View {
        let ink = TerminalModel.ink(over: background)
        return KeyBarFrame(two: two) {
            editRows(shown, ink: ink)
            BarEnd(two: two) { size in
                MoreFace(open: false, ink: ink, size: size)
            } paste: { size in
                PasteFace(ink: ink, size: size)
            }
            .accessibilityHidden(true)
        } side: { height in
            SideFace(symbol: "paperclip", ink: ink, height: height)
            SideFace(symbol: "keyboard", ink: ink, height: height)
        }
        .padding(.vertical, 14)
        .frame(maxWidth: .infinity)
        .background(background)
        .environment(\.colorScheme, ink == .white ? .dark : .light)
    }

    @ViewBuilder
    private func editRows(_ shown: [[KeySlot]], ink: Color) -> some View {
        if two {
            VStack(spacing: 0) {
                ForEach(0..<2, id: \.self) { r in
                    let row = r < shown.count ? shown[r] : []
                    GeometryReader { geo in
                        let width = KeyBar.keyWidth(row, in: geo.size.width)
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 0) {
                                ForEach(Array(row.enumerated()), id: \.element.id) { i, slot in
                                    editSlot(slot, width: width, spot: KeySpot(row: r, index: i), ink: ink)
                                }
                            }
                            .padding(.horizontal, 4)
                            .frame(height: KeyBar.rowHeight)
                        }
                        .scrollPosition($positions[r])
                        .onScrollGeometryChange(for: CGPoint.self, of: Self.scrollRoom) { _, room in
                            carry.scrolled[r] = room.x
                            carry.scrollable[r] = room.y
                        }
                        .fadesAtEnds()
                    }
                    .frame(height: KeyBar.rowHeight)
                    .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(editorSpace)) } action: { carry.rows[r] = $0 }
                }
            }
            .padding(.vertical, KeyBar.rowsPadding)
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(editorSpace)) } action: { carry.bar = $0 }
        } else {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    ForEach(Array((shown.first ?? []).enumerated()), id: \.element.id) { i, slot in
                        editSlot(slot, width: nil, spot: KeySpot(row: 0, index: i), ink: ink)
                    }
                }
                .padding(.horizontal, 8)
            }
            .scrollPosition($positions[0])
            .onScrollGeometryChange(for: CGPoint.self, of: Self.scrollRoom) { _, room in
                carry.scrolled[0] = room.x
                carry.scrollable[0] = room.y
            }
            .fadesAtEnds()
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(editorSpace)) } action: { frame in
                carry.rows[0] = frame
                carry.bar = frame
            }
        }
    }

    /// How far along a row is scrolled (x), and how far it can go (y).
    private static func scrollRoom(_ g: ScrollGeometry) -> CGPoint {
        CGPoint(x: g.visibleRect.minX, y: max(0, g.contentSize.width - g.visibleRect.width))
    }

    /// One place of the bar in the editor: a key or a line that says where
    /// it is and slides to where it goes, or the room for the one in the
    /// hand.
    @ViewBuilder
    private func editSlot(_ slot: KeySlot, width: CGFloat?, spot: KeySpot, ink: Color) -> some View {
        let ringed = carried == nil && spot == picked
        switch slot {
        case .gap(let room):
            Color.clear.frame(width: room ?? width ?? KeyBar.narrowestKey, height: 34)
        case .key(let id, let cap):
            Button { tap(spot) } label: {
                BarKeyFace(cap: cap, width: width, ink: ink, ringed: ringed)
            }
            .buttonStyle(.plain)
            .accessibilityAddTraits(ringed ? .isSelected : [])
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(editorSpace)) } action: { carry.keys[id] = $0 }
        case .line(let id):
            Button { tap(spot) } label: {
                BarLine(ink: ink, shared: width != nil)
                    .frame(height: 34)
                    .overlay {
                        if ringed { Capsule().strokeBorder(Color.accentColor, lineWidth: 1.5) }
                    }
                    // A finger is wider than the line: in a row that
                    // scrolls, the room beside it is the line's to tap.
                    .padding(.horizontal, width == nil ? 6 : 0)
                    .contentShape(Rectangle())
                    .padding(.horizontal, width == nil ? -6 : 0)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(tr("k.line"))
            .accessibilityAddTraits(ringed ? .isSelected : [])
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(editorSpace)) } action: { carry.keys[id] = $0 }
        }
    }

    /// The bar's rows as drawn: the room for the key in the hand where it
    /// would land.
    private func shownRows(_ base: [[String]]) -> [[KeySlot]] {
        var slots = KeySlot.rows(base, snippets: store.items)
        if let c = carried, let to = c.to, to.row < slots.count {
            slots[to.row].insert(.gap(width: c.gap), at: min(max(to.index, 0), slots[to.row].count))
        }
        return slots
    }

    private func tap(_ spot: KeySpot) {
        picked = picked == spot ? nil : spot
        UISelectionFeedbackGenerator().selectionChanged()
    }

    // MARK: the key a tap picked

    /// The step buttons for the key a tap picked, or what the bar is for
    /// while none is.
    private func pickedBar(_ rows: [[String]]) -> some View {
        HStack(spacing: 8) {
            if let spot = picked, spot.row < rows.count, spot.index < rows[spot.row].count {
                let count = rows[spot.row].count
                Text(label(rows[spot.row][spot.index]))
                    .font(.system(size: 15, design: .monospaced))
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                stepButton("chevron.left", tr("k.bar.left"), enabled: spot.index > 0) {
                    step(spot, to: KeySpot(row: spot.row, index: spot.index - 1))
                }
                stepButton("chevron.right", tr("k.bar.right"), enabled: spot.index < count - 1) {
                    step(spot, to: KeySpot(row: spot.row, index: spot.index + 1))
                }
                if two, rows.count == 2 {
                    stepButton("arrow.up.arrow.down", tr("k.bar.otherrow"), enabled: true) {
                        step(spot, to: KeySpot(row: 1 - spot.row, index: min(spot.index, rows[1 - spot.row].count)))
                    }
                }
                stepButton("trash", tr("k.bar.remove"), enabled: true, tint: .red) {
                    step(spot, to: nil)
                }
            } else {
                Text(tr("k.bar.hint"))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 6)
        .frame(minHeight: 60)
    }

    private func stepButton(_ symbol: String, _ label: String, enabled: Bool, tint: Color = .primary,
                            action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 17, weight: .medium))
                .frame(width: 44, height: 44)
                .background(Color(.tertiarySystemFill), in: Circle())
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(enabled ? tint : Color(.tertiaryLabel))
        .disabled(!enabled)
        .accessibilityLabel(label)
    }

    /// The picked key taken out and put back at `to`, or taken off the bar
    /// (nil); it stays picked where it went.
    private func step(_ spot: KeySpot, to: KeySpot?) {
        let rows = self.rows
        guard spot.row < rows.count, spot.index < rows[spot.row].count else { return }
        let id = rows[spot.row][spot.index]
        let base = KeyBarLayout.removing(rows, at: spot)
        withAnimation(Self.slide) {
            guard let to else {
                keep(base)
                picked = nil
                return
            }
            let next = KeyBarLayout.inserting(id, base, at: to)
            keep(next)
            if id != KeyBarLayout.line, let at = KeyBarLayout.find(id, in: next) {
                picked = at
            } else if to.row < next.count {
                picked = KeySpot(row: to.row, index: min(max(to.index, 0), next[to.row].count - 1))
            }
        }
    }

    // MARK: every key there is

    private func list(_ rows: [[String]]) -> some View {
        let lifted = carried.flatMap { $0.fromBar ? nil : $0.id }
        return VStack(alignment: .leading, spacing: 0) {
            Text(tr("k.bar.add"))
                .font(.headline)
                .padding(.horizontal, 20)
                .padding(.top, 18)
            Text(tr("k.bar.add.foot"))
                .font(.footnote)
                .foregroundStyle(.secondary)
                .padding(.horizontal, 20)
                .padding(.top, 4)
            ForEach(addable(rows), id: \.title) { group in
                header(group.title)
                card {
                    VStack(spacing: 0) {
                        ForEach(Array(group.ids.enumerated()), id: \.element) { i, id in
                            if i > 0 { Divider().padding(.leading, 16) }
                            choice(id, lifted: id == lifted)
                        }
                    }
                }
            }
            card {
                Button(role: .destructive) {
                    asksReset = true
                } label: {
                    Text(tr("k.bar.reset"))
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 16)
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(.red)
            }
            .padding(.top, 28)
            Text(tr("k.keybar.foot"))
                .font(.footnote)
                .foregroundStyle(.secondary)
                .padding(.horizontal, 20)
                .padding(.top, 7)
        }
        .padding(.horizontal, 16)
        .padding(.bottom, 32)
    }

    /// The groups of keys the bar has not got yet, the line always among
    /// them (there may be any number of lines); a group with none left is
    /// not shown. A key on the bar comes back here when it is taken off.
    private func addable(_ rows: [[String]]) -> [(title: String, ids: [String])] {
        let onBar = Set(rows.joined())
        return KeyCaps.barGroups(snippets: store.items).compactMap { group in
            let ids = group.ids.filter { $0 == KeyBarLayout.line || !onBar.contains($0) }
            return ids.isEmpty ? nil : (group.title, ids)
        }
    }

    private func header(_ title: String) -> some View {
        Text(title)
            .font(.footnote)
            .foregroundStyle(.secondary)
            .textCase(.uppercase)
            .padding(.horizontal, 20)
            .padding(.top, 22)
            .padding(.bottom, 7)
    }

    private func card<Content: View>(@ViewBuilder _ content: () -> Content) -> some View {
        content()
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: Self.cardCorner, style: .continuous))
    }

    /// A key the bar has not got, on a line of the list of its own: what it
    /// says on the bar, and a tap puts it there. Faint while a hold carries
    /// it.
    private func choice(_ id: String, lifted: Bool) -> some View {
        Button {
            add(id)
        } label: {
            HStack(spacing: 10) {
                face(id)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Image(systemName: "plus")
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(.secondary)
            }
            .padding(.horizontal, 16)
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .opacity(lifted ? 0.35 : 1)
        .accessibilityLabel(label(id))
        .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(editorSpace)) } action: { carry.list[id] = $0 }
        .onDisappear { carry.list[id] = nil }
    }

    /// A key in the list as the bar shows it: an arrow as its symbol, a
    /// snippet by its words. The line goes by its name: drawn as it shows,
    /// it looks like the "|" key.
    @ViewBuilder
    private func face(_ id: String) -> some View {
        if id == KeyBarLayout.line {
            Text(label(id))
                .font(.system(size: 15))
        } else if let arrow = KeyBar.arrowSymbol(label(id)) {
            Image(systemName: arrow)
                .font(.system(size: 16, weight: .medium))
        } else {
            Text(label(id))
                .font(.system(size: 15, design: .monospaced))
                .lineLimit(1)
                .truncationMode(.middle)
        }
    }

    /// A key from the list put on the bar, at the end of the shorter row;
    /// one already there (a second tap while the first one's tile goes)
    /// stays as it is.
    private func add(_ id: String) {
        guard id == KeyBarLayout.line || KeyBarLayout.find(id, in: rows) == nil else { return }
        withAnimation(Self.slide) {
            keep(KeyBarLayout.toggling(id, rows))
            picked = nil
        }
        UISelectionFeedbackGenerator().selectionChanged()
    }

    /// What a key says, in the editor's words: a line by its name.
    private func label(_ id: String) -> String {
        id == KeyBarLayout.line ? tr("k.line") : (KeyCaps.cap(id, snippets: store.items)?.label ?? id)
    }

    /// About as wide as the bar draws a key of one row: its word in the
    /// monospace face, and its padding.
    private func naturalWidth(_ id: String) -> CGFloat {
        if id == KeyBarLayout.line { return 5 }
        let word = label(id)
        if KeyBar.arrowSymbol(word) != nil { return 40 }
        return min(max(9 * CGFloat(word.count) + 16, 40), 156)
    }

    // MARK: carrying a key

    /// The key in the hand, over everything, where the finger has it: red
    /// while letting go would take it off the bar, faint while letting go
    /// would put it back in the list.
    @ViewBuilder
    private var carriedKey: some View {
        if let c = carried {
            let off = c.to == nil
            let goes = off && c.fromBar
            let ink = goes ? Color.white : TerminalModel.ink(over: background)
            Group {
                if c.id == KeyBarLayout.line {
                    Rectangle().fill(ink.opacity(0.6)).frame(width: 1.5, height: 20)
                } else if let arrow = KeyBar.arrowSymbol(label(c.id)) {
                    Image(systemName: arrow).font(.system(size: 15, weight: .medium))
                } else {
                    Text(label(c.id))
                        .font(.system(size: 14, design: .monospaced))
                        .lineLimit(1)
                        .minimumScaleFactor(0.6)
                        .padding(.horizontal, 4)
                }
            }
            .foregroundStyle(ink)
            .frame(width: max(c.size.width, 28), height: c.size.height)
            .background(goes ? Color.red : background, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .shadow(color: .black.opacity(0.3), radius: 10, y: 4)
            .scaleEffect(1.12)
            .opacity(off && !goes ? 0.75 : 1)
            .position(x: hand.x - c.grip.width, y: hand.y - c.grip.height)
            .allowsHitTesting(false)
            .transaction { $0.animation = nil }
        }
    }

    /// The rows without the key in the hand, where it is taken from.
    private func without(_ c: Carried?, _ rows: [[String]]) -> [[String]] {
        guard let from = c?.from else { return rows }
        return KeyBarLayout.removing(rows, at: from)
    }

    /// The key a hold at `at` would lift: on the bar where it shows, or in
    /// the list where it shows.
    private func liftable(_ at: CGPoint) -> (id: String, from: KeySpot?, fromBar: Bool, frame: CGRect)? {
        let rows = self.rows
        for (r, row) in KeySlot.rows(rows, snippets: store.items).enumerated() where r < carry.rows.count && carry.rows[r].contains(at) {
            for (i, slot) in row.enumerated() {
                guard let frame = carry.keys[slot.id] else { continue }
                // A line is thinner than a finger.
                if frame.insetBy(dx: slot.isLine ? -6 : 0, dy: 0).contains(at) {
                    return (rows[r][i], KeySpot(row: r, index: i), true, frame)
                }
            }
        }
        guard carry.listArea.contains(at) else { return nil }
        // Only what the list shows: a key on the bar is not in it.
        for group in addable(rows) {
            for id in group.ids {
                guard let frame = carry.list[id], frame.contains(at) else { continue }
                return (id, nil, false, frame)
            }
        }
        return nil
    }

    /// Where the key in the hand would land with the finger at `at`: among
    /// the keys of the row it is over, or nowhere, off the bar.
    private func target(_ at: CGPoint, base: [[String]]) -> KeySpot? {
        let bar = carry.bar
        guard !bar.isEmpty, bar.insetBy(dx: -24, dy: -40).contains(at) else { return nil }
        let r = two && abs(at.y - carry.rows[1].midY) < abs(at.y - carry.rows[0].midY) ? 1 : 0
        let slots = KeySlot.rows(base, snippets: store.items)
        let middles = (r < slots.count ? slots[r] : []).map { carry.keys[$0.id]?.midX ?? .greatestFiniteMagnitude }
        return KeySpot(row: r, index: KeyBarLayout.landing(at.x, middles: middles))
    }

    private func lift(_ at: CGPoint) {
        guard let found = liftable(at) else { return }
        // One from the list leaves its line as a key, under the finger.
        var c = Carried(
            id: found.id,
            from: found.from,
            fromBar: found.fromBar,
            to: found.fromBar ? found.from : nil,
            grip: found.fromBar ? CGSize(width: at.x - found.frame.midX, height: at.y - found.frame.midY) : .zero,
            size: found.fromBar ? found.frame.size : CGSize(width: max(naturalWidth(found.id), 40), height: 38),
            gap: two ? nil : (found.fromBar ? found.frame.width : naturalWidth(found.id))
        )
        if !found.fromBar { c.to = target(at, base: without(c, rows)) }
        hand = at
        picked = nil
        carried = c
        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
    }

    private func move(_ at: CGPoint) {
        hand = at
        guard var c = carried else { return }
        let to = target(at, base: without(c, rows))
        guard to != c.to else { return }
        c.to = to
        UISelectionFeedbackGenerator().selectionChanged()
        withAnimation(Self.slide) { carried = c }
    }

    private func drop() {
        guard let c = carried else { return }
        let base = without(c, rows)
        withAnimation(Self.slide) {
            carried = nil
            if let to = c.to {
                keep(KeyBarLayout.inserting(c.id, base, at: to))
            } else if c.fromBar {
                // Off the bar: one lifted from it comes off; one from the
                // list goes back.
                keep(base)
            }
        }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
    }

    /// Taken away mid-drag (the page left, a call came): nothing moves.
    private func cancel() {
        withAnimation(Self.slide) { carried = nil }
    }

    private func keep(_ next: [[String]]) {
        guard next != rows else { return }
        // A snippet on the bar is found by its id: the starter list's are
        // only kept once written down.
        if next.joined().contains(where: { $0.hasPrefix("snippet:") }) { store.keep() }
        settings.setKeyBar(two: two, next)
    }

    /// Near an end of a row that has more past it, the row scrolls on
    /// under the key in the hand, faster the nearer the finger is to the
    /// end.
    private func scrollAlong() async {
        let edge: CGFloat = 40
        let fastest: CGFloat = 10
        while !Task.isCancelled {
            guard let c = carried else { return }
            try? await Task.sleep(for: .milliseconds(16))
            guard let r = c.to?.row, r < carry.rows.count else { continue }
            let area = carry.rows[r]
            let at = carry.scrolled[r]
            let most = carry.scrollable[r]
            var pull: CGFloat = 0
            if hand.x < area.minX + edge, at > 0 {
                pull = -(area.minX + edge - hand.x) / edge
            } else if hand.x > area.maxX - edge, at < most {
                pull = (hand.x - area.maxX + edge) / edge
            }
            guard pull != 0 else { continue }
            let next = min(max(at + min(max(pull, -1), 1) * fastest, 0), most)
            carry.scrolled[r] = next
            positions[r].scrollTo(x: next)
            move(hand)
        }
    }
}

/// Where everything a key may land on or be lifted from is, in the
/// editor's space, as last laid out: read as the finger moves, never drawn
/// from.
private final class KeyCarry {
    /// The bar's keys and lines by their slot's id, and the list's keys.
    var keys: [String: CGRect] = [:]
    var list: [String: CGRect] = [:]
    var listArea: CGRect = .zero
    var rows: [CGRect] = [.zero, .zero]
    var bar: CGRect = .zero
    /// Each row's scroll: how far along it is, and how far it can go.
    var scrolled: [CGFloat] = [0, 0]
    var scrollable: [CGFloat] = [0, 0]
}

/// A round piece of glass beside the keys, as it shows: the editor's
/// paperclip and keyboard.
private struct SideFace: View {
    let symbol: String
    let ink: Color
    let height: CGFloat

    var body: some View {
        Image(systemName: symbol)
            .font(.system(size: 16, weight: .medium))
            .foregroundColor(ink)
            .frame(width: height, height: height)
            .glassCapsule()
            .accessibilityHidden(true)
    }
}

/// A hold on a key, on the bar or in the list, lifts it; from then the
/// finger is the key's alone — nothing under it scrolls or is tapped —
/// until it lets go. A hold anywhere else is not this one's.
private struct HoldToCarry: UIGestureRecognizerRepresentable {
    let liftable: (CGPoint) -> Bool
    let lift: (CGPoint) -> Void
    let move: (CGPoint) -> Void
    let drop: () -> Void
    let cancel: () -> Void

    func makeCoordinator(converter: CoordinateSpaceConverter) -> Coordinator {
        Coordinator(self, converter: converter)
    }

    func makeUIGestureRecognizer(context: Context) -> UILongPressGestureRecognizer {
        let hold = UILongPressGestureRecognizer()
        hold.minimumPressDuration = 0.4
        hold.delegate = context.coordinator
        return hold
    }

    func updateUIGestureRecognizer(_ hold: UILongPressGestureRecognizer, context: Context) {
        context.coordinator.owner = self
    }

    func handleUIGestureRecognizerAction(_ hold: UILongPressGestureRecognizer, context: Context) {
        let at = context.converter.location(in: .named(editorSpace))
        switch hold.state {
        case .began: lift(at)
        case .changed: move(at)
        case .ended: drop()
        case .cancelled, .failed: cancel()
        default: break
        }
    }

    @MainActor final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var owner: HoldToCarry
        let converter: HoldToCarry.CoordinateSpaceConverter

        init(_ owner: HoldToCarry, converter: HoldToCarry.CoordinateSpaceConverter) {
            self.owner = owner
            self.converter = converter
        }

        /// Only over a key: a hold on anything else leaves the touch to
        /// the list's scroll and the page's buttons.
        func gestureRecognizerShouldBegin(_ recognizer: UIGestureRecognizer) -> Bool {
            owner.liftable(converter.location(in: .named(editorSpace)))
        }
    }
}
