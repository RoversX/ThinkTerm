import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// A Space's rows put in another order by hand, as on the desktop's
/// sidebar: a project among its Space's projects, a thread among its
/// project's unpinned threads. A long press is still the row's menu, as
/// ever; dragged on from there, the system puts the menu away and lifts
/// the row, and the others make room as it passes them; let go, it stays
/// where it landed and the server is told. A row moves only among its
/// siblings: let go past the first or the last, it is first or last.
///
/// One per Space's list. The rows say where they are (`placeRow`,
/// `placeBlock`) and what a drag of them carries (`provider`); the list
/// is the one place they are dropped (`ReorderDrop`), draws them in
/// `ordered`'s order, and the one in the hand as a gap.
@MainActor final class ListReorder: ObservableObject {
    /// A row in the hand, and the siblings it moves among: "p:" + its
    /// Space for a project, "t:" + its project for a thread.
    struct Carried: Equatable {
        var kind: String
        var id: String
        var group: String
    }

    /// Let go, the order kept on show until the list's own says the server
    /// took it -- or refused it, after a while.
    struct Held: Equatable {
        var group: String
        var order: [String]
        var before: [String]
    }

    /// What a drag of a row carries: nothing another app can read.
    static let type = RowDrag.type
    /// The list's coordinate space, where its rows are and the finger is.
    static let space = RowDrag.space
    /// How long a dropped order shows with no word from the server.
    private static let heldFor: Duration = .seconds(4)

    /// The row being dragged, once the drag is over the list: drawn as a
    /// gap, a project's threads folded away under it.
    @Published private(set) var carried: Carried?
    /// Its siblings as they stand now, the held one where it would land.
    @Published private(set) var draft: [String] = []
    @Published private var held: Held?

    /// The row a drag began from: the system asks for what it carries as
    /// the row lifts, before any move, and the menu may be all it was.
    private var lifted: Carried?
    private var picked: [String] = []
    private var every: [String] = []
    /// The settled gap in list coordinates. A swap advances it by the
    /// neighbour's height, independent of where that row is in its animation.
    private var gapTop: CGFloat = 0
    private var gapHeight: CGFloat = 0
    private var gapIndex = 0
    /// Where each row is, by "kind:id", and each project with its threads.
    private var rows: [String: CGRect] = [:]
    private var blocks: [String: CGRect] = [:]
    private let selection = UISelectionFeedbackGenerator()

    func placeRow(_ kind: String, _ id: String, _ frame: CGRect) {
        rows[kind + ":" + id] = frame
    }

    func placeBlock(_ id: String, _ frame: CGRect) {
        blocks[id] = frame
    }

    func isCarried(_ kind: String, _ id: String) -> Bool {
        carried?.kind == kind && carried?.id == id
    }

    /// What a drag of a row carries, kept to this app.
    func provider(_ kind: String, _ id: String, group: String, siblings: RowDrag.Siblings) -> NSItemProvider {
        if carried != nil { leave() }
        lifted = Carried(kind: kind, id: id, group: group)
        picked = siblings.shown
        every = siblings.all
        let provider = NSItemProvider()
        provider.registerDataRepresentation(forTypeIdentifier: Self.type.identifier, visibility: .ownProcess) { done in
            done(Data((kind + ":" + id).utf8), nil)
            return nil
        }
        return provider
    }

    /// `items` in the order on show: as the hand has them while one is
    /// held, as it left them until the server says, as they are otherwise.
    /// Only the siblings in play change places, in the places they hold.
    func ordered<T>(_ group: String, _ items: [T], id: (T) -> String) -> [T] {
        let order: [String]
        if carried?.group == group {
            order = draft
        } else if let held, held.group == group {
            let members = Set(held.order)
            guard items.map(id).filter(members.contains) == held.before else { return items }
            order = held.order
        } else {
            return items
        }
        var byId: [String: T] = [:]
        for item in items { byId[id(item)] = item }
        let members = order.filter { byId[$0] != nil }
        let inPlay = Set(members)
        var next = members.makeIterator()
        return items.map { item in
            guard inPlay.contains(id(item)), let other = next.next(), let moved = byId[other] else { return item }
            return moved
        }
    }

    // MARK: the drop

    fileprivate func accepts(_ info: DropInfo) -> Bool {
        lifted != nil && info.hasItemsConforming(to: [Self.type])
    }

    /// The drag came over the list: the row leaves a gap.
    fileprivate func enter() {
        guard carried == nil, let lifted, picked.count > 1, let source = picked.firstIndex(of: lifted.id),
              let row = rows[lifted.kind + ":" + lifted.id], row.height > 0 else { return }
        // A carried project folds to its header. Its neighbours keep their threads.
        gapTop = row.minY
        gapHeight = row.height
        gapIndex = source
        selection.prepare()
        withAnimation(.easeOut(duration: 0.18)) {
            draft = picked
            carried = lifted
        }
    }

    /// Only cross a neighbour once the finger passes its settled centre.
    /// Neighbours below the gap are one gap further down the list.
    fileprivate func follow(_ y: CGFloat) {
        guard let carried else { return }
        func height(at index: Int) -> CGFloat? {
            let id = draft[index]
            let frame = carried.kind == "project" ? blocks[id] : rows[carried.kind + ":" + id]
            return frame?.height
        }
        var landing = gapIndex
        if y > gapTop + gapHeight {
            while landing + 1 < draft.count, let h = height(at: landing + 1), h > 0,
                  y > gapTop + gapHeight + RowDrag.spacing + h / 2 {
                gapTop += h + RowDrag.spacing
                landing += 1
            }
        } else if y < gapTop {
            while landing > 0, let h = height(at: landing - 1), h > 0,
                  y < gapTop - RowDrag.spacing - h / 2 {
                gapTop -= h + RowDrag.spacing
                landing -= 1
            }
        }
        guard landing != gapIndex else { return }
        var next = draft
        let row = next.remove(at: gapIndex)
        next.insert(row, at: landing)
        gapIndex = landing
        selection.selectionChanged()
        withAnimation(.easeOut(duration: 0.16)) { draft = next }
    }

    /// Gone off the list: back as it was, unless it comes back.
    fileprivate func leave() {
        withAnimation(.easeOut(duration: 0.18)) {
            carried = nil
            draft = []
        }
    }

    fileprivate func drop(_ model: TerminalModel) -> Bool {
        guard let carried else { return false }
        let order = draft
        lifted = nil
        if order != picked {
            send(model, carried, order, before: picked, all: every)
        }
        withAnimation(.easeOut(duration: 0.18)) {
            self.carried = nil
            draft = []
        }
        return true
    }

    /// One place up or down, for a screen reader.
    func step(_ model: TerminalModel, _ kind: String, _ id: String, group: String, by: Int, siblings: RowDrag.Siblings) {
        guard carried == nil, let n = siblings.shown.firstIndex(of: id) else { return }
        let to = n + by
        guard siblings.shown.indices.contains(to) else { return }
        var order = siblings.shown
        order.insert(order.remove(at: n), at: to)
        send(model, Carried(kind: kind, id: id, group: group), order, before: siblings.shown, all: siblings.all)
    }

    /// Tell the server, as the desktop does: before the sibling after it
    /// on show, or -- last on show -- straight after the one before it,
    /// so the ones not on show keep their places.
    private func send(_ model: TerminalModel, _ row: Carried, _ order: [String], before: [String], all: [String]) {
        guard let n = order.firstIndex(of: row.id) else { return }
        let anchor: String?
        if n < order.count - 1 {
            anchor = order[n + 1]
        } else if n > 0, let after = all.firstIndex(of: order[n - 1]) {
            anchor = all[(after + 1)...].first { $0 != row.id }
        } else {
            anchor = nil
        }
        let kept = Held(group: row.group, order: order, before: before)
        held = kept
        model.moveRow(row.kind, id: row.id, before: anchor)
        Task { [weak self] in
            try? await Task.sleep(for: Self.heldFor)
            if self?.held == kept { self?.held = nil }
        }
    }
}

/// What a dragged row carries and where, apart from any actor: read in
/// the geometry closures SwiftUI may run anywhere.
enum RowDrag {
    typealias Siblings = (shown: [String], all: [String])
    static let type = UTType(exportedAs: "com.roversx.thinkterm.list-row")
    static let space = "reorder"
    static let spacing: CGFloat = 2
}

/// The list, the one place its rows are dropped: where the finger is
/// over it says where the held row lands.
@MainActor
struct ReorderDrop: DropDelegate {
    let reorder: ListReorder
    let model: TerminalModel

    func validateDrop(info: DropInfo) -> Bool {
        reorder.accepts(info)
    }

    func dropEntered(info: DropInfo) {
        reorder.enter()
        reorder.follow(info.location.y)
    }

    func dropUpdated(info: DropInfo) -> DropProposal? {
        // Layout may still have been measuring the source on entry.
        reorder.enter()
        reorder.follow(info.location.y)
        return DropProposal(operation: .move)
    }

    func dropExited(info: DropInfo) {
        reorder.leave()
    }

    func performDrop(info: DropInfo) -> Bool {
        reorder.drop(model)
    }
}

extension View {
    /// A row of a Space's list that can be moved by hand among its
    /// siblings: lifted from its menu's long press, a gap while it is
    /// held, and moved up or down by a screen reader. Without a list, the
    /// row as it is.
    @ViewBuilder
    func reorderRow(
        _ reorder: ListReorder?, model: TerminalModel, kind: String, id: String, group: String,
        siblings: RowDrag.Siblings?
    ) -> some View {
        if let reorder, let siblings {
            modifier(ReorderRow(reorder: reorder, model: model, kind: kind, id: id, group: group, siblings: siblings))
        } else {
            self
        }
    }
}

private struct ReorderRow: ViewModifier {
    @ObservedObject var reorder: ListReorder
    let model: TerminalModel
    let kind: String
    let id: String
    let group: String
    let siblings: RowDrag.Siblings

    func body(content: Content) -> some View {
        content
            .opacity(reorder.isCarried(kind, id) ? 0 : 1)
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(RowDrag.space)) } action: { frame in
                reorder.placeRow(kind, id, frame)
            }
            .onDrag { reorder.provider(kind, id, group: group, siblings: siblings) }
            .accessibilityActions {
                if siblings.shown.first != id {
                    Button(tr("move.up")) { reorder.step(model, kind, id, group: group, by: -1, siblings: siblings) }
                }
                if siblings.shown.last != id {
                    Button(tr("move.down")) { reorder.step(model, kind, id, group: group, by: 1, siblings: siblings) }
                }
            }
    }
}

/// Drawn again as the list's hand moves: a project folding its threads
/// away while it is carried, its threads taking their new places.
struct ReorderWatch<Content: View>: View {
    @ObservedObject var reorder: ListReorder
    @ViewBuilder var content: () -> Content

    var body: some View { content() }
}
