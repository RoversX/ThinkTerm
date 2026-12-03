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
    /// How long a dropped order shows with no word from the server.
    private static let heldFor: Duration = .seconds(4)

    /// The row being dragged, once the drag is over the list: drawn as a
    /// gap, a project's threads folded away under it.
    @Published private(set) var carried: Carried?
    /// Its siblings as they stand now, the held one where it would land.
    @Published private(set) var draft: [String] = []
    @Published private var held: Held?

    /// SwiftUI can ask every row for a provider again while the rows animate.
    /// Only the item in UIKit's local drag session may start or finish a move.
    @MainActor fileprivate final class Source {
        let row: Carried
        let siblings: RowDrag.Siblings

        init(row: Carried, siblings: RowDrag.Siblings) {
            self.row = row
            self.siblings = siblings
        }
    }

    private let sources = NSMapTable<NSUUID, Source>.weakToWeakObjects()
    private var activeSource: Source?
    /// A preview can move the source view before the drop target is entered again.
    private var liftFrame: CGRect?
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
        let source = Source(row: Carried(kind: kind, id: id, group: group),
                            siblings: siblings)
        let token = NSUUID()
        sources.setObject(source, forKey: token)
        let provider = NSItemProvider()
        provider.suggestedName = token.uuidString
        // The provider owns its lookup entry for as long as UIKit holds the drag item.
        provider.registerDataRepresentation(forTypeIdentifier: Self.type.identifier, visibility: .ownProcess) { [source] done in
            withExtendedLifetime(source) { done(Data(token.uuidString.utf8), nil) }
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

    fileprivate func source(for provider: NSItemProvider?) -> Source? {
        guard let name = provider?.suggestedName, let token = NSUUID(uuidString: name) else { return nil }
        return sources.object(forKey: token)
    }

    fileprivate func begin(_ source: Source) {
        guard activeSource !== source else { return }
        if carried != nil { leave() }
        activeSource = source
        picked = source.siblings.shown
        every = source.siblings.all
        liftFrame = nil
    }

    fileprivate func end(_ source: Source) {
        guard activeSource === source else { return }
        if carried != nil { leave() }
        activeSource = nil
    }

    private func startGap(for lifted: Carried) -> Bool {
        guard picked.count > 1, let source = picked.firstIndex(of: lifted.id),
              let row = liftFrame ?? rows[lifted.kind + ":" + lifted.id],
              row.height > 0 else { return false }
        liftFrame = row
        // A carried project folds to its header. Its neighbours keep their threads.
        gapTop = row.minY
        gapHeight = row.height
        gapIndex = source
        return true
    }

    /// The drag came over the list: the row leaves a gap.
    fileprivate func enter() {
        guard carried == nil, let lifted = activeSource?.row, startGap(for: lifted) else { return }
        selection.prepare()
        withAnimation(.easeOut(duration: 0.18)) {
            draft = picked
            carried = lifted
        }
    }

    /// Cross a neighbour when the finger reaches its settled centre.
    /// Neighbours below the gap are one gap further down the list.
    private func moveGap(to y: CGFloat, kind: String, in order: [String]) -> [String]? {
        func height(at index: Int) -> CGFloat? {
            let id = order[index]
            let frame = kind == "project" ? blocks[id] : rows[kind + ":" + id]
            return frame?.height
        }
        var landing = gapIndex
        if y > gapTop + gapHeight {
            while landing + 1 < order.count, let h = height(at: landing + 1), h > 0,
                  y >= gapTop + gapHeight + RowDrag.spacing + h / 2 {
                gapTop += h + RowDrag.spacing
                landing += 1
            }
        } else if y < gapTop {
            while landing > 0, let h = height(at: landing - 1), h > 0,
                  y <= gapTop - RowDrag.spacing - h / 2 {
                gapTop -= h + RowDrag.spacing
                landing -= 1
            }
        }
        guard landing != gapIndex else { return nil }
        var next = order
        let row = next.remove(at: gapIndex)
        next.insert(row, at: landing)
        gapIndex = landing
        return next
    }

    fileprivate func follow(_ y: CGFloat) {
        guard let carried, let next = moveGap(to: y, kind: carried.kind, in: draft) else { return }
        selection.selectionChanged()
        withAnimation(.easeOut(duration: 0.16)) { draft = next }
    }

    /// Gone off the list: back as it was, unless it comes back.
    fileprivate func leave() {
        guard carried != nil else { return }
        withAnimation(.easeOut(duration: 0.18)) {
            carried = nil
            draft = []
        }
    }

    fileprivate func drop(_ model: TerminalModel, at y: CGFloat) -> Bool {
        // The release can cross a row after the last hover update, or re-enter the list.
        guard let source = activeSource else { return false }
        let row = source.row
        activeSource = nil
        if carried == nil && !startGap(for: row) {
            return false
        }
        let current = carried == nil ? picked : draft
        let order = moveGap(to: y, kind: row.kind, in: current) ?? current
        if order != picked {
            send(model, row, order, before: picked, all: every)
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
            guard let self, self.held == kept else { return }
            self.held = nil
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

/// Keep one drop interaction on the scroll view as SwiftUI moves its rows.
struct ReorderDrop: UIViewRepresentable {
    let reorder: ListReorder
    let model: TerminalModel

    func makeUIView(context: Context) -> Target {
        let target = Target()
        target.isUserInteractionEnabled = false
        return target
    }

    func updateUIView(_ target: Target, context: Context) {
        target.reorder = reorder
        target.model = model
    }

    static func dismantleUIView(_ target: Target, coordinator: ()) { target.detach() }

    final class Target: UIView, UIDropInteractionDelegate {
        weak var reorder: ListReorder?
        weak var model: TerminalModel?
        private lazy var interaction = UIDropInteraction(delegate: self)
        private weak var currentSession: UIDropSession?
        private weak var completedSession: UIDropSession?
        private var currentSource: ListReorder.Source?

        override func didMoveToWindow() {
            super.didMoveToWindow()
            var ancestor = window == nil ? nil : superview
            while let view = ancestor, !(view is UIScrollView) { ancestor = view.superview }
            guard interaction.view !== ancestor else { return }
            detach()
            ancestor?.addInteraction(interaction)
        }

        fileprivate func detach() {
            if let source = currentSource { reorder?.end(source) }
            currentSource = nil
            currentSession = nil
            interaction.view?.removeInteraction(interaction)
        }

        private func source(_ session: UIDropSession) -> ListReorder.Source? {
            guard session !== completedSession, let items = session.localDragSession?.items, items.count == 1 else { return nil }
            return reorder?.source(for: items[0].itemProvider)
        }

        private func track(_ session: UIDropSession, source: ListReorder.Source, in reorder: ListReorder) {
            if currentSession !== session, let previous = currentSource { reorder.end(previous) }
            currentSession = session
            currentSource = source
            reorder.begin(source)
        }

        func dropInteraction(_ interaction: UIDropInteraction, canHandle session: UIDropSession) -> Bool {
            source(session) != nil
        }

        func dropInteraction(_ interaction: UIDropInteraction, sessionDidUpdate session: UIDropSession) -> UIDropProposal {
            guard let reorder, let source = source(session) else { return UIDropProposal(operation: .cancel) }
            let point = session.location(in: self)
            guard bounds.contains(point) else {
                reorder.leave()
                return UIDropProposal(operation: .cancel)
            }
            track(session, source: source, in: reorder)
            reorder.enter()
            reorder.follow(point.y)
            return UIDropProposal(operation: .move)
        }

        func dropInteraction(_ interaction: UIDropInteraction, sessionDidExit session: UIDropSession) {
            if currentSession === session { reorder?.leave() }
        }

        func dropInteraction(_ interaction: UIDropInteraction, performDrop session: UIDropSession) {
            let point = session.location(in: self)
            guard bounds.contains(point), let reorder, let model, let source = source(session) else { return }
            track(session, source: source, in: reorder)
            completedSession = session
            _ = reorder.drop(model, at: point.y)
        }

        func dropInteraction(_ interaction: UIDropInteraction, sessionDidEnd session: UIDropSession) {
            guard currentSession === session else { return }
            if let source = currentSource { reorder?.end(source) }
            currentSource = nil
            currentSession = nil
            completedSession = session
        }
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
            .onDrag {
                reorder.provider(kind, id, group: group, siblings: siblings)
            }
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
