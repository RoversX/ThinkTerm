import Combine
import GameController
import PhotosUI
import SwiftUI

// MARK: the chat as the core makes it (thinkterm_agent_chat::view::ChatView)

struct ChatState: Decodable {
    var binding: String?
    var session_key: String?
    /// The pane the chat is with: a view of a chat shown before is told
    /// from one of the chat on show by it.
    var pane: Int
    var agent: String
    var title: String
    /// "connecting", "working", "idle", "blocked" or "problem".
    var state: String
    var state_label: String
    var since: Int64?
    var busy: String?
    /// While it works: words said one after another instead of `busy`.
    var busy_words: [String]?
    var guessed: String?
    var rows: [ChatRow]
    var more: Bool
    var more_label: String
    var loading_older: Bool
    var ask: ChatAsk?
    var problem: ChatProblem?
    var notice: ChatNotice?
    var placeholder: String
    var can_send: Bool
    var can_stop: Bool
    /// Files and pictures can be sent along.
    var can_attach: Bool
    /// The model in use and the others; nil when the agent does not say.
    var model: ChatModelMenu?
    /// What a `/` (or `$`) typed in the field offers.
    var commands: [ChatCommand]?
    /// How full the model's context is: the ring in the bar and its sheet;
    /// nil when the agent does not say.
    var context: ChatContext?
    /// The agent runs an older ThinkTerm extension than the one in its
    /// folder: said over the field, with the button that loads the new one.
    var outdated: ChatOutdated?
    /// The replies still being written, by row id.
    var writing: [String]?
    /// The line that opens the background tasks; nil while there are none.
    var tasks: ChatTasksLine?
}

/// The subscription changes on every open, including a return to the same pane.
struct ChatPublication<Value: Decodable>: Decodable {
    let subscription: UInt64
    var revision: UInt64
    var value: Value
}

struct ChatReplyUpdate: Decodable {
    let row: ChatRow
    let writing: Bool
    let limits: [ChatLimit]?
}

extension ChatPublication where Value == ChatState {
    func replacingReply(with update: ChatPublication<ChatReplyUpdate>) -> Self? {
        guard subscription == update.subscription, update.revision > revision,
              update.revision - revision == 1,
              case let .text(id, _, _)? = value.rows.last,
              case let .text(newID, _, _) = update.value.row, id == newID else { return nil }
        var next = self
        next.revision = update.revision
        next.value.rows[value.rows.count - 1] = update.value.row
        if update.value.writing != (value.writing?.contains(id) == true) {
            var writing = value.writing ?? []
            if update.value.writing { writing.append(id) } else { writing.removeAll { $0 == id } }
            next.value.writing = writing
        }
        if let limits = update.value.limits { next.value.context?.limits = limits }
        return next
    }
}

/// The agent runs an older ThinkTerm extension than the one in its
/// folder: what is said, and the button that loads the new one.
struct ChatOutdated: Decodable, Equatable {
    var text: String
    var action: ChatOutdatedAction
}

struct ChatOutdatedAction: Decodable, Equatable {
    var id: String
    var label: String
}

/// How full the context is (`fill` 0 to 1, nil while not known; `level`
/// "ok", "high" or "full"), what fills it, and the session's totals.
struct ChatContext: Decodable, Equatable {
    var fill: Double?
    var level: String
    var percent: String
    var heading: String
    var amount: String
    var parts: [ChatContextPart]
    var breakdown: String
    var compacts_at: String?
    var note: String?
    var totals_heading: String
    var totals: [ChatStat]
    /// The plan's usage limits: a window, and how much of it is used.
    var limits_heading: String
    var limits: [ChatLimit]
    var compact: String?
}

/// One part of the context: what it is ("system", "user", ... "free"), as
/// said, how much, and its share of the window.
struct ChatContextPart: Decodable, Equatable, Identifiable {
    var kind: String
    var label: String
    var amount: String
    var share: Double
    var percent: String
    var id: String { kind }
}

struct ChatStat: Decodable, Equatable, Identifiable {
    var label: String
    var value: String
    var id: String { label }
}

/// One of the plan's usage limits: as said, how much is used (`fill` 0 to
/// 1), and `level` "ok", "high" or "full" for the bar's colour.
struct ChatLimit: Decodable, Equatable, Identifiable {
    var label: String
    var value: String
    var fill: Double
    var level: String
    var id: String { label }
}

/// A command the field offers: as typed (`/compact`), what it does, what
/// may follow it (a pick then puts it in the field rather than run it),
/// `here` for one the app does itself ("model": the model menu), what it
/// is ("skill", "command", "prompt") and the heading of its group.
struct ChatCommand: Decodable, Hashable, Identifiable {
    var name: String
    var description: String
    var args: String?
    var here: String?
    var kind: String
    var group: String
    var id: String { name }

    private enum Key: String, CodingKey { case name, description, args, here, kind, group }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Key.self)
        name = try c.decode(String.self, forKey: .name)
        description = (try? c.decode(String.self, forKey: .description)) ?? ""
        args = try? c.decode(String.self, forKey: .args)
        here = try? c.decode(String.self, forKey: .here)
        // An older core says no kind: the name tells a skill.
        kind = (try? c.decode(String.self, forKey: .kind)) ?? (name.hasPrefix("$") || name.hasPrefix("/skill:") ? "skill" : "command")
        group = (try? c.decode(String.self, forKey: .group)) ?? ""
    }
}

/// The model button: what it says, and what it opens on -- the models,
/// each opening on how hard it can think.
struct ChatModelMenu: Decodable, Equatable {
    var label: String
    var models_heading: String
    var models: [ChatModelChoice]
    var efforts_heading: String
}

/// A model; `efforts` empty for one picked as it is; `description`, what
/// it is for, in the agent's words, when it says.
struct ChatModelChoice: Decodable, Equatable, Identifiable {
    var id: String
    var label: String
    var current: Bool
    var efforts: [ChatModelOption]
    var description: String?
}

struct ChatModelOption: Decodable, Equatable, Identifiable {
    var id: String
    var label: String
    var current: Bool
}

/// A picture or file sent with what was said: the key of its small
/// picture (`TerminalModel.chatThumbs`) when the host made one, and where
/// it is on the host.
struct ChatSent: Decodable, Hashable {
    var name: String
    var image: Bool
    var picture: String?
    var path: String?
}

enum ChatRow: Decodable, Identifiable {
    /// `sending`: "sending" until the agent takes it, shown faded, or
    /// "failed", with `failed` under it and a tap sending it again. `note`:
    /// said while the agent worked, whether it joined the turn under way.
    case user(id: String, text: String, attachments: [ChatSent], sending: String?, failed: String?, note: String?)
    /// `copy`: the words as written, for the last reply of a turn.
    case text(id: String, blocks: [MdBlock], copy: String?)
    case fold(ChatFold)
    /// `aside`: said at the side, small, as the end of a turn is; `done`:
    /// when that turn was done (unix seconds), where known.
    case note(id: String, text: String, aside: Bool, done: Int64?)
    case group(ChatGroup)

    var id: String {
        switch self {
        case let .user(id, _, _, _, _, _): return id
        case let .text(id, _, _): return id
        case let .note(id, _, _, _): return id
        case let .fold(fold): return fold.id
        case let .group(group): return group.id
        }
    }

    private enum Key: String, CodingKey { case kind, id, text, blocks, attachments, copy, aside, done, sending, failed, note }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Key.self)
        let id = try c.decode(String.self, forKey: .id)
        switch try c.decode(String.self, forKey: .kind) {
        case "user":
            self = .user(
                id: id,
                text: try c.decode(String.self, forKey: .text),
                attachments: (try? c.decode([ChatSent].self, forKey: .attachments)) ?? [],
                sending: try? c.decode(String.self, forKey: .sending),
                failed: try? c.decode(String.self, forKey: .failed),
                note: try? c.decode(String.self, forKey: .note)
            )
        case "text": self = .text(id: id, blocks: try c.decode([MdBlock].self, forKey: .blocks), copy: try? c.decode(String.self, forKey: .copy))
        case "fold": self = .fold(try ChatFold(from: decoder))
        case "group": self = .group(try ChatGroup(from: decoder))
        default:
            self = .note(
                id: id,
                text: (try? c.decode(String.self, forKey: .text)) ?? "",
                aside: (try? c.decode(Bool.self, forKey: .aside)) ?? false,
                done: try? c.decode(Int64.self, forKey: .done)
            )
        }
    }
}

/// What the agent did between two things said, as one line ("Ran 3
/// commands") that opens on its folds; `rows` only while open.
struct ChatGroup: Decodable {
    var id: String
    var earlier_item: String?
    var icon: String
    var label: String
    /// For one change done, the lines it added and took out.
    var added: Int?
    var removed: Int?
    /// "running", "stopped", "done".
    var state: String
    var badge: String?
    var open: Bool
    var rows: [ChatRow]
    /// Its folds' pictures, under its line while it is closed.
    var pictures: [ChatSent]?
}

struct ChatFold: Decodable {
    var id: String
    var earlier_item: String?
    /// "think", "look", "run", "edit", "tool".
    var icon: String
    var label: String
    /// "running", "done", "failed", "declined", "stopped".
    var state: String
    var badge: String?
    var added: Int?
    var removed: Int?
    var open: Bool
    /// There is something to show when it opens; `body` is that, sent only
    /// while it is open.
    var can_open: Bool
    var body: FoldBody?
    /// The pictures it looked at, under its line.
    var pictures: [ChatSent]?
}

enum FoldBody: Decodable {
    case blocks([MdBlock])
    case output(String)
    /// `paths`: the file each line opens, empty for one that opens none.
    case list([String], paths: [String])
    case diff([DiffFile])

    private enum Key: String, CodingKey { case t, blocks, text, lines, paths, files }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Key.self)
        switch try c.decode(String.self, forKey: .t) {
        case "text": self = .blocks(try c.decode([MdBlock].self, forKey: .blocks))
        case "list": self = .list(try c.decode([String].self, forKey: .lines), paths: (try? c.decode([String].self, forKey: .paths)) ?? [])
        case "diff": self = .diff(try c.decode([DiffFile].self, forKey: .files))
        default: self = .output((try? c.decode(String.self, forKey: .text)) ?? "")
        }
    }
}

struct DiffFile: Decodable, Hashable {
    var path: String
    var lines: [DiffLine]
}

/// A file the host showed (`TerminalModel.chatOpenFile`): code in lines of
/// coloured runs, Markdown laid out, a picture, or why it is not shown.
struct ChatShownFile {
    var path: String
    var name: String
    var size: String
    /// "code", "markdown", "picture" or "none".
    var kind: String
    var lines: [[ChatCodeRun]]
    var blocks: [MdBlock]
    var image: UIImage?
    /// Why it is not shown, or that only its start is.
    var note: String?
}

extension ChatShownFile: Decodable {
    private enum Key: String, CodingKey { case path, name, size, kind, lines, blocks, picture, note }

    /// As the core tells it ("chat_file", "files"): read off the main thread,
    /// as its picture is decoded here.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Key.self)
        path = try c.decode(String.self, forKey: .path)
        name = try c.decode(String.self, forKey: .name)
        size = try c.decode(String.self, forKey: .size)
        kind = try c.decode(String.self, forKey: .kind)
        lines = try c.decodeIfPresent([[ChatCodeRun]].self, forKey: .lines) ?? []
        blocks = try c.decodeIfPresent([MdBlock].self, forKey: .blocks) ?? []
        image = try c.decodeIfPresent(String.self, forKey: .picture).flatMap { Data(base64Encoded: $0) }.flatMap { UIImage(data: $0) }
        note = try c.decodeIfPresent(String.self, forKey: .note)
    }
}

/// A run of code in one colour; `k` what it is ("keyword", "string",
/// "comment" ...), none for plain.
struct ChatCodeRun: Decodable, Hashable {
    var t: String
    var k: String?
}

/// `t`: "add", "del", "ctx" or "hunk".
struct DiffLine: Decodable, Hashable {
    var t: String
    var s: String
}

enum MdBlock: Decodable, Hashable {
    case para([MdSpan])
    case heading(Int, [MdSpan])
    case item(depth: Int, mark: String, [MdSpan])
    case quote([MdSpan])
    case code(lang: String, text: String)
    case rule
    /// How each column lines up ("left", "center", "right", "none"), the
    /// header's cells, then the rows'.
    case table(align: [String], head: [[MdSpan]], rows: [[[MdSpan]]])

    private enum Key: String, CodingKey { case t, spans, level, depth, mark, lang, text, align, head, rows }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Key.self)
        let spans = { (try? c.decode([MdSpan].self, forKey: .spans)) ?? [] }
        switch try c.decode(String.self, forKey: .t) {
        case "heading": self = .heading((try? c.decode(Int.self, forKey: .level)) ?? 1, spans())
        case "item":
            self = .item(
                depth: (try? c.decode(Int.self, forKey: .depth)) ?? 0,
                mark: (try? c.decode(String.self, forKey: .mark)) ?? "•",
                spans()
            )
        case "quote": self = .quote(spans())
        case "code":
            self = .code(lang: (try? c.decode(String.self, forKey: .lang)) ?? "", text: (try? c.decode(String.self, forKey: .text)) ?? "")
        case "rule": self = .rule
        case "table":
            self = .table(
                align: (try? c.decode([String].self, forKey: .align)) ?? [],
                head: (try? c.decode([[MdSpan]].self, forKey: .head)) ?? [],
                rows: (try? c.decode([[[MdSpan]]].self, forKey: .rows)) ?? []
            )
        default: self = .para(spans())
        }
    }
}

struct MdSpan: Decodable, Hashable {
    var text: String
    var bold: Bool?
    var italic: Bool?
    var code: Bool?
    var strike: Bool?
    var link: String?
}

struct ChatAsk: Decodable {
    var id: String
    var label: String
    var question: String
    var body: String
    var reason: String?
    var place: String?
    var choices: [ChatChoice]
    /// With no choices: the label of the way to the terminal, where the
    /// agent takes its answer.
    var terminal: String?
    /// What a question asks; picks are sent with `chatAnswerQuestions`.
    var questions: [ChatQuestion]?
}

/// `multi`: several of its options may be picked.
struct ChatQuestion: Decodable, Hashable {
    var question: String
    var header: String
    var multi: Bool
    var options: [ChatQuestionOption]
}

struct ChatQuestionOption: Decodable, Hashable {
    var label: String
    var description: String
}

struct ChatChoice: Decodable, Hashable {
    var id: String
    var label: String
    var lead: Bool
}

struct ChatProblem: Decodable {
    var text: String
    var detail: String
    var action: ChatAction?
}

struct ChatAction: Decodable {
    var id: String
    var label: String
}

struct ChatNotice: Decodable, Equatable {
    var seq: Int64
    var text: String
    /// What was typed and not sent: back in the field, to be put right.
    var kept: String?
}

// MARK: the page

/// How large the chat's text is drawn, as its setting says.
func chatTextScale(_ setting: String) -> CGFloat {
    switch setting {
    case "s": return 0.9
    case "l": return 1.12
    case "xl": return 1.25
    default: return 1
    }
}

/// The chat's text scale: its own setting, times what the system's text
/// size (Dynamic Type) makes of body text -- kept within twice, past which
/// a phone's width holds too few words.
func chatTextScale(_ setting: String, _ size: DynamicTypeSize) -> CGFloat {
    let traits = UITraitCollection(preferredContentSizeCategory: UIContentSizeCategory(size))
    let system = UIFontMetrics(forTextStyle: .body).scaledValue(for: 17, compatibleWith: traits) / 17
    return chatTextScale(setting) * min(max(system, 0.85), 2)
}

private struct ChatTextScaleKey: EnvironmentKey {
    static let defaultValue: CGFloat = 1
}

extension EnvironmentValues {
    /// How large the chat's text is drawn (`chatTextScale`).
    var chatTextScale: CGFloat {
        get { self[ChatTextScaleKey.self] }
        set { self[ChatTextScaleKey.self] = newValue }
    }
}

/// Text selection and horizontal scrolling inside a row take priority
/// over dragging the sidebar into view.
final class ChatGestureState: NSObject, @unchecked Sendable {
    var scrollingSideways = false
    @MainActor fileprivate weak var transcriptContent: UIView?
    @MainActor private weak var selectedItem: UITextView?
    let selectionBegan = PassthroughSubject<Void, Never>()

    @MainActor private var transcriptScroll: UIScrollView? {
        var ancestor = transcriptContent?.superview
        while let view = ancestor {
            if let scroll = view as? UIScrollView { return scroll }
            ancestor = view.superview
        }
        return nil
    }

    @MainActor func stopTranscriptScroll() {
        transcriptScroll?.stopScrollingAndZooming()
    }

    @MainActor var selecting: Bool {
        // SwiftUI Text has its own text input. A selection handle can be
        // outside that input, so the touch's ancestors alone aren't enough.
        guard let scroll = transcriptScroll, scroll.window != nil else { return false }
        func hasSelection(_ view: UIView) -> Bool {
            if view.isFirstResponder, let input = view as? UITextInput {
                return input.selectedTextRange?.isEmpty == false
            }
            return view.subviews.contains(where: hasSelection)
        }
        return hasSelection(scroll)
    }

    @MainActor func selectionChanged(in item: UITextView) {
        if item.selectedRange.length > 0 {
            if selectedItem !== item {
                selectedItem = item
                selectionBegan.send()
            }
        } else if selectedItem === item {
            selectedItem = nil
        }
    }
}

private struct ChatGestureStateKey: EnvironmentKey {
    static let defaultValue = ChatGestureState()
}

extension EnvironmentValues {
    var chatGestures: ChatGestureState {
        get { self[ChatGestureStateKey.self] }
        set { self[ChatGestureStateKey.self] = newValue }
    }
}

/// Inside the transcript, outside any horizontal scroll views in its rows.
private struct TranscriptScrollAnchor: UIViewRepresentable {
    let gestures: ChatGestureState

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.isUserInteractionEnabled = false
        gestures.transcriptContent = view
        return view
    }

    func updateUIView(_ view: UIView, context: Context) {}
}

/// A sideways scroll inside a row keeps the sidebar gesture out of the way.
private struct SaysSidewaysScroll: ViewModifier {
    @Environment(\.chatGestures) private var chatGestures

    func body(content: Content) -> some View {
        content.onScrollPhaseChange { _, phase in chatGestures.scrollingSideways = phase != .idle }
    }
}

private let working = Color(red: 0.20, green: 0.78, blue: 0.35)
private let waiting = Color(red: 1.0, green: 0.62, blue: 0.04)

/// Whose rows the window holds back. The chat opened again, or another
/// conversation bound to the pane (Soul's `/new`, `/resume`), starts it over:
/// row ids from one conversation can come again in the next.
private struct ChatHistoryScope: Hashable {
    let subscription: UInt64?
    let binding: String?
}

/// A cached transcript can arrive all at once. Measure one page initially;
/// the existing Earlier button reveals the rest before asking the host.
private struct ChatHistoryWindow {
    static let pageSize = 60
    private var scope: ChatHistoryScope?
    private var hidden: Set<String> = []
    private var known: Set<String> = []

    func displayed(_ rows: [ChatRow], scope: ChatHistoryScope) -> ArraySlice<ChatRow> {
        // A reconnect can replace the transcript with rows that were all
        // hidden. Only a row we actually displayed can anchor the new page.
        guard self.scope == scope, !known.isEmpty,
              let kept = rows.firstIndex(where: { known.contains($0.id) && !hidden.contains($0.id) })
        else { return rows.suffix(Self.pageSize) }
        let start = hidden.isEmpty ? 0 : (rows[..<kept].lastIndex(where: { hidden.contains($0.id) }).map { $0 + 1 } ?? 0)
        // A host can deliver more than one display page in a single prepend.
        return rows[max(start, kept - Self.pageSize)...]
    }

    mutating func prime(_ rows: [ChatRow], scope: ChatHistoryScope) {
        let start = displayed(rows, scope: scope).startIndex
        self.scope = scope
        hidden = Set(rows[..<start].map(\.id))
        known = Set(rows.map(\.id))
    }

    mutating func earlier(_ rows: ArraySlice<ChatRow>) {
        hidden.subtract(rows.suffix(Self.pageSize).map(\.id))
    }
}

private struct ChatHistoryAnchor {
    let first: String
    let row: String?
    let last: String
    let offset: CGFloat
    let y: CGFloat?
    let end: CGFloat?
    /// The bottom of the old tool run excludes replies appended while waiting.
    /// A prepend can change the run's ID, including when it joins older tools.
    func endRow(in rows: ArraySlice<ChatRow>) -> String? {
        if rows.contains(where: { $0.id == last }) { return last }
        return rows.first { row in
            let item: String? = switch row {
            case let .fold(fold): fold.earlier_item
            case let .group(group): group.earlier_item
            default: nil
            }
            guard let item else { return false }
            return last == item || last == "group:" + item
        }?.id
    }
}

private extension ChatRow {
    var isWork: Bool {
        switch self {
        case .fold, .group: true
        default: false
        }
    }
}

/// Only the first ordinary message and the end need a measured position.
/// The end also survives a page consisting entirely of regrouped tool calls.
private final class ChatHistoryGeometry {
    static let space = "tt.transcript"
    enum Mark: Hashable {
        case top(String)
        case bottom(String)
    }
    var top: CGFloat = 0
    var positions: [Mark: CGFloat] = [:]

    func anchor(first: String, row: String?, last: String) -> ChatHistoryAnchor {
        let end = positions[.bottom(last)]
        let y = row.flatMap { positions[.top($0)] }
        return ChatHistoryAnchor(first: first, row: row, last: last, offset: top, y: y, end: end)
    }
}

private struct ChatBoundaryLocation: Equatable {
    let first: String?
    let y: CGFloat
}

private struct ChatScrollSample: Equatable {
    let atEnd: Bool
    let pastContent: Bool
    let top: CGFloat?
}

/// Leave a measured slot behind when rich content is more than a screen
/// away. A drag keeps that height until it comes to rest, even if an
/// offscreen reply received more text before it came back into view.
private struct ChatRowSlot<Content: View>: View {
    let scrolling: Bool
    @ViewBuilder let content: () -> Content
    @State private var near = true
    @State private var measured: CGFloat?
    @State private var pending: CGFloat?

    private struct Geometry: Equatable {
        var near: Bool
        var height: CGFloat
    }

    var body: some View {
        let placeholder = !near && measured != nil
        let pinned = scrolling ? measured : nil
        VStack(alignment: .leading, spacing: 0) {
            if let measured, placeholder {
                Color.clear.frame(height: measured).accessibilityHidden(true)
            } else {
                content()
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        // Measure natural height before pinning the slot. Both share a top
        // edge, so visibility uses the displayed height during a drag.
        .onGeometryChange(for: Geometry.self) { geo in
            let height = geo.size.height
            // The first layout can precede the scroll view's bounds.
            // Keep real content mounted until a usable measurement arrives.
            guard geo.size.width > 0, height.isFinite, height > 0,
                  let viewport = geo.bounds(of: .scrollView(axis: .vertical)),
                  !viewport.isEmpty, viewport.minY.isFinite, viewport.maxY.isFinite
            else { return Geometry(near: true, height: 0) }
            let buffer = viewport.insetBy(dx: 0, dy: -viewport.height)
            return Geometry(near: buffer.maxY >= 0 && buffer.minY <= (pinned ?? height), height: height)
        } action: { sample in
            if near != sample.near { near = sample.near }
            guard !placeholder, sample.height > 0 else { return }
            if scrolling && measured != nil {
                if pending != sample.height { pending = sample.height }
            } else {
                if measured != sample.height { measured = sample.height }
                if pending != nil { pending = nil }
            }
        }
        .frame(height: pinned, alignment: .top)
        .clipped()
        .onChange(of: scrolling) { _, dragging in
            if !dragging, let pending {
                measured = pending
                self.pending = nil
            }
        }
    }
}

/// The chat with the agent of a pane, over that pane's terminal: what it
/// said and did, what it asks, and a field to say something. A swipe in
/// from either side brings out the same sidebar as over the terminal.
///
/// It watches the chat's own state (`feed`), not the whole model, which
/// changes with every refresh of the terminal under it: the page is drawn
/// again when the chat changes, and the field only when what it shows does.
struct ChatPage: View {
    /// What is asked of the chat goes here; what is shown comes from `feed`.
    let model: TerminalModel
    @ObservedObject var feed: TerminalModel.ChatFeed
    /// The sidebar, out over the chat as over the terminal (or, beside it,
    /// shown and hidden): the chat is the thread's view as its terminal is.
    var onSidebar: () -> Void = {}
    var onAgents: (() -> Void)?
    var agentsOpen = false
    /// Full-screen panels start in the left half or the right quarter of the transcript.
    var fullScreenSidebar = false
    var fullScreenRight = false
    var onSwipeIn: (HorizontalEdge, ChatSidebarSwipe) -> Void = { _, _ in }
    @State private var notice: ChatNotice?
    @State private var noticeSeen: Int64 = 0
    /// An edge position follows the latest reply as its height changes.
    @State private var position = ScrollPosition(idType: String.self, edge: .bottom)
    @State private var atEnd = true
    @State private var dragging = false
    @State private var readingDisclosure = false
    /// The first message before an explicit request for earlier history.
    @State private var history = ChatHistoryWindow()
    @State private var historyGeometry = ChatHistoryGeometry()
    @State private var beforeEarlier: ChatHistoryAnchor?
    /// Pictures sent or looked at, shown big together.
    @State private var shownPictures: ShownPictures?
    /// The rows on show already: one not among them comes in as it is
    /// added, the first ones as they are.
    @State private var known: Set<String> = []
    /// The context's sheet, risen from the bottom.
    @State private var showContext = false
    /// The agent's sub-tasks in one line ("7 sub-tasks · 5 working"), kept
    /// from the agents as they change rather than read off the model,
    /// which the page does not watch; empty while it has none.
    @State private var subtasks = ""
    /// Every sub-task, risen from the bottom; shut when they run out.
    @State private var showSubtasks = false
    /// Every background task, risen from the bottom.
    @State private var showTasks = false
    /// The chat's text size is one of its settings.
    @ObservedObject private var settings = AppSettings.shared
    @Environment(\.colorScheme) private var scheme
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.accessibilityReduceMotion) private var still
    /// How many lines of each reply on its way are on show.
    @StateObject private var reveal = ChatReveal()
    @State private var chatGestures = ChatGestureState()
    /// The field out over the page, for a long message: up to just under
    /// the bar, what stands over it in the foot away meanwhile.
    @State private var fieldOut = false
    /// Where the bar ends and where the field's card ends, down the screen:
    /// the room the field comes out into.
    @State private var headerBottom: CGFloat = 0
    @State private var footBottom: CGFloat = 0

    var body: some View {
        let chat = feed.chat
        let scale = chatTextScale(settings.chatText, typeSize)
        return transcript(chat)
        // The chat's text, and the field's, as large as its setting and the
        // system's text size make it; the bars keep theirs.
        .environment(\.chatTextScale, scale)
        .background(Color.chromeBackdrop.ignoresSafeArea())
        // A full-screen composer also covers the ordinary chat notices.
        .overlay(alignment: .top) {
            if feed.cleanupWarning != nil {
                Text(tr("chat.cleanup_failed"))
                    .font(.footnote)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 18))
                    .padding(.horizontal, 12)
                    .padding(.top, 52)
                    .allowsHitTesting(false)
            }
        }
        .fullScreenCover(item: $shownPictures) { shown in
            PictureView(
                pages: shown.pictures.map { picture in
                    PicturePage(
                        file: picture,
                        thumb: picture.picture.flatMap { feed.thumbs[$0] },
                        local: picture.path.flatMap { feed.pictures[$0] },
                        sharp: picture.path.flatMap { feed.shown[$0]?.image },
                        // Not to be had whole, and no small one either:
                        // said so, not a blank screen.
                        failed: picture.path.map { feed.shownLate.contains($0) || (feed.shown[$0] != nil && feed.shown[$0]?.image == nil) } ?? true
                    )
                },
                start: shown.start,
                onShown: { at in
                    // One a call looked at: the host's whole one asked for.
                    guard shown.looked, let path = shown.pictures[at].path, feed.pictures[path] == nil else { return }
                    model.chatOpenFile(path, sheet: false)
                }
            ) { shownPictures = nil }
            .performancePage(.media)
        }
        .sheet(item: $feed.fileOpen) { open in
            FileSheet(
                path: open.path,
                file: feed.shown[open.path],
                refused: feed.shownLate.contains(open.path) ? tr("chat.file.failed") : nil
            )
            .performancePage(.files)
        }
        .sheet(isPresented: $showSubtasks) {
            if let pane = chat?.pane {
                SubtasksSheet(model: model, pane: pane)
                    .performancePage(.subtasks)
                    .presentationDetents([.medium, .large])
                    .presentationDragIndicator(.visible)
            }
        }
        .sheet(isPresented: $showTasks) {
            TasksSheet(model: model, revision: feed.tasksRevision)
                .performancePage(.subtasks)
                .presentationDetents([.medium, .large])
                .presentationDragIndicator(.visible)
        }
        .onReceive(model.$agents) { agents in noteSubtasks(agents, pane: feed.chat?.pane) }
        .onChange(of: chat?.pane) { _, pane in noteSubtasks(model.agents, pane: pane) }
        // Another pane's chat: its field in, as it was left.
        .onChange(of: feed.with?.pane) { _, _ in fieldOut = false }
        .onChange(of: chat?.notice) { _, new in
            guard let new, new.seq > noticeSeen else { return }
            noticeSeen = new.seq
            withAnimation { notice = new }
            Task {
                try? await Task.sleep(for: .seconds(4))
                withAnimation { if notice == new { notice = nil } }
            }
        }
    }

    private func transcript(_ chat: ChatState?) -> some View {
        // A reply on its way shows as it is written, a whole line at a time,
        // each fading in as the reply grows to hold it; or, set to blocks,
        // only once written whole.
        let streaming = settings.chatReveal != "blocks"
        let writing = Set(chat?.writing ?? [])
        // A reply new at the end comes in a line at a time, though it came
        // whole: marked before it is drawn, so it never shows whole first.
        if streaming && !still { reveal.note(chat?.rows ?? []) }
        let allRows = chat?.rows ?? []
        let available = streaming ? allRows : allRows.filter { row in
            if case .text = row { return !writing.contains(row.id) }
            return true
        }
        let historyScope = ChatHistoryScope(subscription: feed.snapshot?.subscription, binding: chat?.binding)
        let rows = history.displayed(available, scope: historyScope)
        let hasEarlier = rows.startIndex > 0 || chat?.more == true
        let first = rows.first?.id
        // Prepending more tool calls can replace the first fold or group.
        // An ordinary message keeps its identity on either side of that change.
        let boundary = hasEarlier || beforeEarlier != nil ? rows.first(where: { !$0.isWork })?.id : nil
        let anchor = beforeEarlier?.row.flatMap { id in rows.contains(where: { $0.id == id }) ? id : nil }
        let endRow = if let beforeEarlier { beforeEarlier.endRow(in: rows) } else { rows.last?.id }
        let replies: [RevealReply] = streaming && !still ? rows.compactMap { row in
            if case let .text(id, blocks, _) = row, reveal.tracks(id, writing: writing.contains(id)) {
                return RevealReply(id: id, length: mdLength(blocks))
            }
            return nil
        } : []
        return ScrollView {
            // Measure the loaded messages. Estimating unseen heights made the
            // native scroll indicator change size and position during a drag.
            VStack(alignment: .leading, spacing: 12) {
                if let chat, hasEarlier {
                    HStack {
                        Spacer()
                        if chat.loading_older {
                            ProgressView().controlSize(.small)
                        } else {
                            Button(chat.more_label) {
                                readHere()
                                readingDisclosure = false
                                if let first, let last = rows.last?.id {
                                    beforeEarlier = historyGeometry.anchor(first: first, row: boundary, last: last)
                                }
                                if rows.startIndex > 0 {
                                    history.earlier(available[..<rows.startIndex])
                                } else {
                                    model.chatOlder()
                                }
                            }
                            .font(.footnote)
                            .glassButton()
                        }
                        Spacer()
                    }
                }
                if let guessed = chat?.guessed {
                    Text(guessed)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: .infinity)
                }
                if chat == nil || (chat?.rows.isEmpty == true && chat?.state == "connecting") {
                    // And what it waits for, when the agent is being had
                    // to take ThinkTerm in.
                    VStack(spacing: 12) {
                        ProgressView()
                        if let label = chat?.state_label, !label.isEmpty {
                            Text(label)
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                                .multilineTextAlignment(.center)
                        }
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.top, 80)
                    .padding(.horizontal, 32)
                }
                // Nothing said yet: whom the chat is with, where the words
                // will be.
                if let chat, chat.rows.isEmpty, chat.state != "connecting", chat.problem == nil, !chat.more {
                    VStack(spacing: 4) {
                        Image(systemName: "bubble.left.and.bubble.right")
                            .font(.system(size: 22))
                            .foregroundStyle(.secondary)
                            .frame(width: 52, height: 52)
                            .background(Circle().fill(Color.primary.opacity(0.06)))
                            .padding(.bottom, 8)
                        Text(chat.agent.isEmpty ? (feed.with?.agent ?? "") : chat.agent)
                            .font(.system(size: 18, weight: .semibold))
                        Text(feed.with?.place ?? "")
                            .font(.system(size: 13))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.top, 180)
                    .transition(.opacity)
                }
                ForEach(rows) { row in
                    ChatRowSlot(scrolling: dragging) {
                        rowView(row, reveal: streaming && !still ? reveal : nil, writing: writing)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .modifier(Entrance(fresh: !known.isEmpty && !known.contains(row.id)))
                    .background {
                        if row.id == boundary || row.id == anchor {
                            historyMarker(.top(row.id), first: first, anchor: anchor)
                        }
                    }
                    .background(alignment: .bottom) {
                        if (hasEarlier || beforeEarlier != nil) && row.id == endRow {
                            historyMarker(.bottom(row.id), first: first, anchor: anchor).frame(height: 1)
                        }
                    }
                    .id(row.id)
                }
                if let busy = chat?.busy {
                    BusyLine(text: busy, words: chat?.busy_words ?? [], since: chat?.since)
                }
                if !subtasks.isEmpty {
                    SubtasksLine(summary: subtasks) { showSubtasks = true }
                }
                if let tasks = feed.tasksShown {
                    TasksLineView(line: tasks) { showTasks = true }
                }
                Color.clear.frame(height: 1)
            }
            .scrollTargetLayout()
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            // An iPad's: the rows keep to a readable width, in the
            // middle, and so does the field below them.
            .frame(maxWidth: ThreadsHome.readableWidth)
            .frame(maxWidth: .infinity)
            .coordinateSpace(name: ChatHistoryGeometry.space)
            .background { TranscriptScrollAnchor(gestures: chatGestures) }
        }
        .scrollPosition($position)
        .defaultScrollAnchor(.bottom, for: .initialOffset)
        // Keep new rows above the field only while following the reply.
        .defaultScrollAnchor(position.edge == .bottom && !dragging ? .bottom : nil, for: .sizeChanges)
        .defaultScrollAnchor(.bottom, for: .alignment)
        // A pane can be reopened with the same row IDs. Its old scroll
        // offset and measured placeholders belong to the old transcript.
        .id(historyScope)
        .transaction { transaction in
            if readingDisclosure || beforeEarlier != nil { transaction.scrollContentOffsetAdjustmentBehavior = .disabled }
        }
        .onScrollGeometryChange(for: ChatScrollSample.self) { geometry in
            let top = geometry.visibleRect.minY
            let height = geometry.contentSize.height
            return ChatScrollSample(atEnd: Self.isAtEnd(geometry),
                                    pastContent: height > 0 && geometry.containerSize.height > 0 && top >= height,
                                    top: hasEarlier && top <= geometry.visibleRect.height ? top : nil)
        } action: { _, sample in
            // A shorter replacement can leave the entire viewport past
            // the last row. A normal bottom bounce still overlaps content.
            if sample.pastContent && !dragging && beforeEarlier == nil { followLatest() }
            if atEnd != sample.atEnd { atEnd = sample.atEnd }
            if let top = sample.top { historyGeometry.top = max(0, top) }
        }
        .onScrollPhaseChange { _, phase, context in
            PerformanceHistory.shared.chatScroll(phase.isScrolling, owner: chatGestures)
            scrollPhase(phase, geometry: context.geometry)
        }
        .onDisappear { PerformanceHistory.shared.chatScroll(false, owner: chatGestures) }
        .contentShape(Rectangle())
        .gesture(ChatSidebarPan(chatGestures: chatGestures, leftHalf: fullScreenSidebar,
                                rightQuarter: fullScreenRight, sidebar: onSwipeIn))
        .environment(\.chatGestures, chatGestures)
        .onReceive(chatGestures.selectionBegan) { readHere() }
        .scrollDismissesKeyboard(.interactively)
        // What scrolls under the bars blurs and fades into them, softly:
        // a hard edge drew a line across and a band of frost over the
        // field.
        .softScrollEdges()
        // Scrolled up to read: a way back down to what comes now. Over
        // the list, inside the bars, where a tap reaches it -- pushed
        // out of the foot's bar, it was drawn but not tapped.
        .overlay(alignment: .bottom) {
            ZStack {
                if !fieldOut && !atEnd && position.edge != .bottom && chat?.rows.isEmpty == false {
                    Button {
                        // Stop the fling before handing the position to SwiftUI.
                        chatGestures.stopTranscriptScroll()
                        withAnimation(.smooth(duration: 0.3)) { followLatest() }
                    } label: {
                        Image(systemName: "arrow.down")
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundStyle(.primary)
                            .frame(width: 40, height: 40)
                            .glassCircle()
                            .frame(width: 46, height: 46)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(tr("chat.latest"))
                    .padding(.bottom, 4)
                    .transition(.scale(scale: 0.8).combined(with: .opacity))
                }
            }
            .animation(.snappy(duration: 0.16), value: atEnd)
        }
        .glassBar(edge: .top, spacing: 0, fading: Color.chromeBackdrop) { header(chat) }
        .glassBar(edge: .bottom, spacing: 0, fading: Color.chromeBackdrop) { foot(chat) }
        .onChange(of: chat?.rows.map(\.id) ?? []) { _, ids in
            known.formUnion(ids)
            history.prime(available, scope: historyScope)
            reveal.prime(chat?.rows ?? [])
            reveal.prune(Set(ids))
            if let saved = beforeEarlier, saved.first != first, anchor == nil && endRow == nil {
                beforeEarlier = nil
            }
        }
        .onChange(of: chat?.loading_older) { _, loading in
            if loading == false && beforeEarlier?.first == first { beforeEarlier = nil }
        }
        .onChange(of: historyScope) { _, scope in
            history.prime(available, scope: scope)
            if scope.subscription != nil { followLatest() }
        }
        .onChange(of: available.isEmpty) { wasEmpty, empty in
            if wasEmpty && !empty { followLatest() }
        }
        .task(id: RevealWanted(replies: replies, writing: writing, wakes: reveal.wakes, paused: dragging)) {
            guard !replies.isEmpty, !dragging else { return }
            var spare = revealSpare
            while spare > 0 {
                try? await Task.sleep(for: .milliseconds(16))
                if Task.isCancelled || dragging { return }
                if reveal.step(replies, writing: writing, now: Date()) {
                    spare = revealSpare
                } else {
                    spare -= 1
                }
            }
            reveal.rest()
        }
        .onAppear {
            history.prime(available, scope: historyScope)
            known.formUnion(chat?.rows.map(\.id) ?? [])
            reveal.prime(chat?.rows ?? [])
        }
    }

    nonisolated private static func isAtEnd(_ geometry: ScrollGeometry) -> Bool {
        // The scroll view extends behind the composer and the home indicator.
        // Only the part above them counts, allowing for pixel rounding.
        geometry.visibleRect.maxY - geometry.contentInsets.bottom >= geometry.contentSize.height - 0.5
    }

    private func historyMarker(_ mark: ChatHistoryGeometry.Mark, first: String?, anchor: String?) -> some View {
        Color.clear
            .onGeometryChange(for: ChatBoundaryLocation.self) { geo in
                ChatBoundaryLocation(first: first, y: geo.frame(in: .named(ChatHistoryGeometry.space)).minY)
            } action: { location in
                historyGeometry.positions[mark] = location.y
                let id: String? = switch mark {
                case let .top(row): row
                case .bottom: nil
                }
                guard let saved = beforeEarlier, saved.first != location.first, id == anchor else { return }
                beforeEarlier = nil
                if let before = id == nil ? saved.end : saved.y {
                    position.scrollTo(y: max(0, saved.offset + location.y - before))
                } else if let id {
                    position.scrollTo(id: id, anchor: .top)
                }
            }
            .onDisappear { historyGeometry.positions.removeValue(forKey: mark) }
            .allowsHitTesting(false)
    }

    private func scrollPhase(_ phase: ScrollPhase, geometry: ScrollGeometry) {
        switch phase {
        case .interacting:
            // Coasting continues this drag. It cannot start a new one
            // after the button has taken over.
            if !dragging {
                readHere()
                dragging = true
            }
        case .idle:
            guard dragging else { return }
            dragging = false
            readingDisclosure = false
            // A small reversal on release should not pull the reader back down.
            if !chatGestures.selecting && Self.isAtEnd(geometry) { followLatest() }
        default:
            break
        }
    }

    private func followLatest() {
        beforeEarlier = nil
        dragging = false
        readingDisclosure = false
        position.scrollTo(edge: .bottom)
    }

    /// A tap on a disclosure is an intent to read here, even at the bottom.
    /// Release the edge before the core publishes the expanded body.
    private func readHere() {
        beforeEarlier = nil
        dragging = false
        if !position.isPositionedByUser { position = ScrollPosition(idType: String.self) }
    }

    private func toggleFold(_ id: String) {
        readHere()
        readingDisclosure = true
        model.chatToggle(id)
    }

    // MARK: the bar

    private func header(_ chat: ChatState?) -> some View {
        let target = feed.with
        let dot: Color = switch chat?.state {
        case "working": working
        case "blocked": waiting
        default: .gray
        }
        let who = (chat?.agent).flatMap { $0.isEmpty ? nil : $0 } ?? target?.agent ?? ""
        // The conversation's own name when the agent gives one, with where
        // it is under it; else where it is.
        let named = (chat?.title).flatMap { $0.isEmpty ? nil : $0 }
        let place = target?.place ?? ""
        let headline = named ?? place
        let said = [who, chat?.state_label ?? "", named == nil ? "" : place].filter { !$0.isEmpty }.joined(separator: " · ")
        return HStack(spacing: 8) {
            // Drawn small; a finger's room around it all the same. The
            // sidebar's, as the terminal's bar has it.
            Button {
                onSidebar()
            } label: {
                Image(systemName: "sidebar.left")
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.primary)
                    .frame(width: 40, height: 40)
                    .glassBackground(in: .circle, interactive: true, lifted: true)
                    .frame(width: 46, height: 46)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(tr("sidebar"))
            // The other agents of its thread a chat can be had with: the
            // title then switches between them.
            let others = chatSiblings(target)
            if others.count > 1 {
                Menu {
                    ForEach(others) { row in
                        let shown = row.pane == target?.pane && row.agent_id == target?.agent
                        Button {
                            if !shown { model.openChat(row) }
                        } label: {
                            if shown {
                                Label(row.name, systemImage: "checkmark")
                            } else {
                                Text(row.name)
                            }
                            Text([row.state_label, row.title].filter { !$0.isEmpty }.joined(separator: " · "))
                        }
                    }
                } label: {
                    title(headline, said: said, dot: dot, switchable: true)
                }
                .menuStyle(.button)
                .buttonStyle(.plain)
            } else {
                title(headline, said: said, dot: dot, switchable: false)
            }
            Spacer(minLength: 0)
            if let context = chat?.context {
                contextRing(context)
            }
            // The terminal under the chat.
            Button {
                model.closeChat()
            } label: {
                Image(systemName: "apple.terminal")
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.primary)
                    .frame(width: 40, height: 40)
                    .glassBackground(in: .circle, interactive: true, lifted: true)
                    .frame(width: 46, height: 46)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(tr("chat.terminal"))
            if let onAgents {
                Button(action: onAgents) {
                    Image(systemName: "sidebar.right")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(.primary)
                        .frame(width: 40, height: 40)
                        .glassBackground(in: .circle, interactive: true, lifted: true)
                        .frame(width: 46, height: 46)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(tr("panel.agents"))
                .accessibilityAddTraits(agentsOpen ? .isSelected : [])
            }
        }
        .padding(.horizontal, 8)
        .padding(.bottom, 6)
        .onGeometryChange(for: CGFloat.self) { $0.frame(in: .global).maxY } action: { headerBottom = $0 }
    }

    /// Whom the chat is with: the thread, then the agent and how it is.
    /// One its title switches between agents with says so.
    private func title(_ place: String, said: String, dot: Color, switchable: Bool) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            HStack(spacing: 4) {
                // Smaller as it grows longer, to a point; past that, cut.
                Text(place)
                    .font(.system(size: 16, weight: .semibold))
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
                    .allowsTightening(true)
                if switchable {
                    Image(systemName: "chevron.up.chevron.down")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.secondary)
                }
            }
            HStack(spacing: 5) {
                Circle().fill(dot).frame(width: 6, height: 6)
                Text(said)
                    .font(.system(size: 12.5))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
        }
        .foregroundStyle(.primary)
        .contentShape(Rectangle())
    }

    /// The agents a chat can be had with in the thread of the one on
    /// show, that one among them, in the Agents panel's order; none when
    /// the thread is not known.
    private func chatSiblings(_ target: TerminalModel.ChatTarget?) -> [AgentRow] {
        guard let target, let rows = model.agents?.rows,
              let thread = rows.first(where: { $0.pane == target.pane })?.thread
        else { return [] }
        return rows.filter { $0.chat == true && $0.thread == thread }
    }

    /// How full the context is: a ring in a glass circle. A tap raises
    /// what it is made of.
    private func contextRing(_ context: ChatContext) -> some View {
        let fill = context.fill ?? 0
        return Button {
            showContext = true
        } label: {
            // A whole ring under the part filled, and how full in its
            // middle: a gauge, not a spinner.
            ZStack {
                Circle().stroke(Color.primary.opacity(0.26), lineWidth: 2.4)
                Circle()
                    .trim(from: 0, to: fill > 0 ? max(fill, 0.02) : 0)
                    .stroke(contextLevelColor(context.level), style: StrokeStyle(lineWidth: 2.4, lineCap: .round))
                    .rotationEffect(.degrees(-90))
                Text({ let digits = context.percent.filter(\.isNumber); return digits.isEmpty ? "–" : digits }())
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(.primary.opacity(0.85))
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
            }
            .frame(width: 28, height: 28)
            .animation(.smooth(duration: 0.5), value: fill)
            .frame(width: 40, height: 40)
            .glassBackground(in: .circle, interactive: true, lifted: true)
            .frame(width: 46, height: 46)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(context.heading): \(context.percent)")
        .sheet(isPresented: $showContext) {
            ContextSheet(feed: feed) {
                showContext = false
                model.chatCommand("/compact", binding: feed.chat?.binding)
            }
            .performancePage(.menu)
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
        }
    }

    /// The sub-tasks' line for the agent of `pane`, from `agents`: the
    /// sheet goes with them when they run out, rather than come back by
    /// itself with the next ones.
    private func noteSubtasks(_ agents: AgentsView?, pane: Int?) {
        let summary = agents?.rows.first { $0.pane == pane }?.subtasks_summary ?? ""
        if summary != subtasks { subtasks = summary }
        if summary.isEmpty && showSubtasks { showSubtasks = false }
    }

    // MARK: what it said and did

    /// Pictures a call looked at, shown big from the one tapped: each its
    /// small one at once, the host's whole one asked for meanwhile.
    private func showLooked(_ pictures: [ChatSent], _ at: Int) {
        shownPictures = ShownPictures(pictures: pictures, start: at, looked: true)
    }

    @ViewBuilder
    private func rowView(_ row: ChatRow, reveal: ChatReveal? = nil, writing: Set<String> = []) -> some View {
        switch row {
        case let .user(id, text, attachments, sending, failed, note):
            VStack(alignment: .trailing, spacing: 6) {
                if !attachments.isEmpty {
                    SentFiles(files: attachments, pictures: feed.pictures, thumbs: feed.thumbs, open: { model.chatOpenFile($0) }) { shownPictures = ShownPictures(pictures: $0, start: $1, looked: false) }
                }
                if !text.isEmpty {
                    HStack {
                        Spacer(minLength: 48)
                        Text(filling: text, size: 16 * chatTextScale(settings.chatText, typeSize))
                            .font(.system(size: 16 * chatTextScale(settings.chatText, typeSize)))
                            .lineSpacing(3)
                            .textSelection(.enabled)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 9)
                            .background(
                                UnevenRoundedRectangle(topLeadingRadius: 20, bottomLeadingRadius: 20, bottomTrailingRadius: 6, topTrailingRadius: 20, style: .continuous)
                                    .fill(Color(uiColor: .secondarySystemFill))
                            )
                    }
                }
                // Keep a delivery warning separate from the retry button.
                if let note {
                    Text(note)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .padding(.trailing, 6)
                }
                if sending == "failed" {
                    let binding = feed.chat?.binding
                    Button { model.chatResend(id, binding: binding) } label: {
                        HStack(spacing: 6) {
                            DesktopIcon(name: "triangle-alert", size: 14)
                            Text(failed ?? "")
                                .font(.footnote)
                        }
                        .foregroundColor(.red)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 4)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
            // On its way, faint until the agent takes it.
            .opacity(sending == "sending" ? 0.55 : 1)
            .frame(maxWidth: .infinity, alignment: .trailing)
        case let .text(id, blocks, copy):
            // On its way, it grows a whole line at a time, each fading in.
            let message = MarkdownBlocks(blocks: blocks).equatable().textSelection(.enabled)
            VStack(alignment: .leading, spacing: 2) {
                if let reveal, let marks = reveal.marks(id, writing: writing.contains(id)) {
                    LineReveal(marks: marks, onReady: { reveal.wake(id) }) { message }
                } else {
                    message
                }
                // The answer whole, as written.
                if let copy {
                    CopyButton(size: 14) { UIPasteboard.general.string = copy }
                }
            }
        case let .fold(fold):
            FoldView(fold: fold, thumbs: feed.thumbs, show: showLooked, openFile: { model.chatOpenFile($0) }) { toggleFold(fold.id) }
        case let .group(group):
            GroupView(
                group: group,
                thumbs: feed.thumbs,
                show: showLooked,
                openFile: { model.chatOpenFile($0) },
                toggle: { toggleFold(group.id) },
                toggleFold: toggleFold
            )
        case let .note(_, text, aside, done):
            if aside {
                // The end of a turn, small at the side: how long it worked,
                // and when it was done.
                Text(done.map { "\(text) · " + tr("chat.note.done", chatTimeWords($0).replacingOccurrences(of: "\n", with: " ")) } ?? text)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
            } else {
                Text(text)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: .infinity)
            }
        }
    }

    // MARK: what it asks, and the field

    private func foot(_ chat: ChatState?) -> some View {
        // Glass pieces sample together, each keeping its own shape: the
        // commands over the field are two pieces, not one blob.
        GlassGroup(spacing: 2) {
            VStack(spacing: 10) {
                // Out over the page, the field is all there is down here.
                if !fieldOut {
                    if let notice {
                        Text(notice.text)
                            .font(.footnote)
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                            .glassBackground(in: .capsule, lifted: true)
                            .transition(.opacity)
                    }
                    // Cards over the field rise in and drop away.
                    if let outdated = chat?.outdated {
                        outdatedCard(outdated)
                            .transition(.move(edge: .bottom).combined(with: .opacity))
                    }
                    if let problem = chat?.problem {
                        problemCard(problem)
                            .transition(.move(edge: .bottom).combined(with: .opacity))
                    } else if let ask = chat?.ask {
                        askCard(ask)
                            .transition(.move(edge: .bottom).combined(with: .opacity))
                    }
                }
                // Drawn again only when what it shows changes: not as rows
                // come, nor as the list scrolls.
                ChatComposer(
                    model: model,
                    pane: feed.with?.pane ?? -1,
                    binding: chat?.binding,
                    draft: model.chatDraft,
                    placeholder: chat?.placeholder ?? "",
                    canSend: chat?.can_send == true && !feed.submitting,
                    // Not while what was said is on its way: the field
                    // empties at once, and send would turn into stop under
                    // a second tap.
                    canStop: chat?.can_stop == true && !feed.submitting,
                    canAttach: chat?.can_attach == true,
                    menu: chat?.model,
                    commands: chat?.commands ?? [],
                    files: feed.files,
                    notice: chat?.notice,
                    // Up to just under the bar, the foot's top margin kept.
                    out: fieldOut,
                    room: max(0, footBottom - headerBottom - 8),
                    setOut: setFieldOut,
                    onSent: followLatest
                )
                .equatable()
                .id(ObjectIdentifier(model.chatDraft))
            }
            .onGeometryChange(for: CGFloat.self) { $0.frame(in: .global).maxY } action: { footBottom = $0 }
            .animation(.snappy(duration: 0.24), value: chat?.ask?.id)
            .animation(.snappy(duration: 0.24), value: chat?.problem?.text)
            .animation(.snappy(duration: 0.24), value: chat?.outdated != nil)
        }
        .padding(.horizontal, 10)
        .padding(.top, 8)
        .padding(.bottom, 6)
        .frame(maxWidth: ThreadsHome.readableWidth)
        .frame(maxWidth: .infinity)
        // Out, the field takes the page's ground with it: nothing of the
        // chat shows beside it.
        .background(alignment: .bottom) {
            Color.chromeBackdrop
                .opacity(fieldOut ? 1 : 0)
                .ignoresSafeArea(edges: .bottom)
        }
    }

    /// The field out over the page and back: going out it springs a little
    /// past and back, coming in it settles without passing.
    private func setFieldOut(_ out: Bool) {
        guard out != fieldOut else { return }
        let motion: Animation = still
            ? .easeInOut(duration: 0.2)
            : out ? .spring(response: 0.42, dampingFraction: 0.82) : .spring(response: 0.34, dampingFraction: 1)
        withAnimation(motion) { fieldOut = out }
    }

    private func askCard(_ ask: ChatAsk) -> some View {
        let questions = ask.questions ?? []
        return VStack(alignment: .leading, spacing: 8) {
            Label(ask.label, systemImage: questions.isEmpty ? "exclamationmark.triangle" : "questionmark.bubble")
                .font(.caption.weight(.semibold))
                .foregroundStyle(waiting)
            // All it asks and all a yes lets pass, never cut short: where
            // the keyboard leaves too little room it scrolls, and the
            // buttons under it keep theirs. A new ask starts at its top.
            ViewThatFits(in: .vertical) {
                askWords(ask)
                ScrollView {
                    askWords(ask)
                }
                .scrollBounceBehavior(.basedOnSize)
                .scrollIndicatorsFlash(onAppear: true)
            }
            .id(ask.id)
            if !questions.isEmpty {
                QuestionPicks(ask: ask, questions: questions, model: model)
                    .id(ask.id)
            }
            // Answered only in the agent's terminal, which is under the chat.
            if let terminal = ask.terminal {
                Button {
                    model.closeChat()
                } label: {
                    Text(terminal)
                        .font(.body.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .frame(height: 36)
                }
                .glassButton(prominent: true)
                .padding(.top, 2)
            }
            if questions.isEmpty, let lead = ask.choices.first(where: { $0.lead }) {
                Button {
                    model.chatAnswer(ask: ask.id, choice: lead.id)
                } label: {
                    Text(lead.label)
                        .font(.body.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .frame(height: 36)
                }
                .glassButton(prominent: true)
                .padding(.top, 2)
            }
            let others = ask.choices.filter { !$0.lead }
            if !others.isEmpty {
                HStack(spacing: 10) {
                    ForEach(others, id: \.id) { choice in
                        Button {
                            model.chatAnswer(ask: ask.id, choice: choice.id)
                        } label: {
                            Text(choice.label)
                                .lineLimit(1)
                                .minimumScaleFactor(0.8)
                                .frame(maxWidth: .infinity)
                                .frame(height: 32)
                        }
                        .glassButton()
                    }
                }
            }
        }
        .padding(16)
        .glassBackground(in: RoundedRectangle(cornerRadius: 28, style: .continuous), lifted: true)
        .overlay {
            RoundedRectangle(cornerRadius: 28, style: .continuous)
                .strokeBorder(waiting.opacity(0.4), lineWidth: 1)
        }
    }

    /// What an ask says: the question, what it would run, why it is asked
    /// (for a yes for the session, all that yes lets pass), and where.
    private func askWords(_ ask: ChatAsk) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(filling: ask.question, style: .headline)
                .font(.headline)
            if !ask.body.isEmpty {
                ScrollView {
                    Text(filling: ask.body, size: 13)
                        .font(.system(size: 13, design: .monospaced))
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .textSelection(.enabled)
                }
                .frame(maxHeight: 140)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                .background(Color.black.opacity(scheme == .dark ? 0.36 : 0.06), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
            if let reason = ask.reason {
                Text(filling: reason, style: .footnote).font(.footnote).foregroundStyle(.secondary)
            }
            if let place = ask.place {
                Text(place).font(.caption).foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// The agent runs an older extension than the one in its folder: a
    /// line over the field, and the button that has it take the new one in.
    private func outdatedCard(_ outdated: ChatOutdated) -> some View {
        HStack(spacing: 10) {
            Text(outdated.text)
                .font(.system(size: 13))
                .foregroundStyle(.primary.opacity(0.85))
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
            Button(outdated.action.label) { model.chatAction(outdated.action.id) }
                .font(.system(size: 13.5, weight: .semibold))
                .glassButton(prominent: true)
        }
        .padding(.leading, 14)
        .padding(.trailing, 6)
        .padding(.vertical, 6)
        .glassBackground(in: RoundedRectangle(cornerRadius: 18, style: .continuous), lifted: true)
    }

    private func problemCard(_ problem: ChatProblem) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(problem.text)
                .font(.subheadline)
                .fixedSize(horizontal: false, vertical: true)
            if !problem.detail.isEmpty {
                // Whoever wants the detail can copy it.
                ScrollView {
                    Text(problem.detail)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .textSelection(.enabled)
                }
                .frame(maxHeight: 96)
                .fixedSize(horizontal: false, vertical: true)
            }
            if let action = problem.action {
                Button {
                    // The terminal is the app's to show; the rest the core's.
                    if action.id == "terminal" {
                        model.closeChat()
                    } else {
                        model.chatAction(action.id)
                    }
                } label: {
                    Text(action.label)
                        .font(.body.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .frame(height: 32)
                }
                .glassButton(prominent: true)
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .glassBackground(in: RoundedRectangle(cornerRadius: 24, style: .continuous), lifted: true)
    }
}

/// What each part of the context is drawn in.
private func contextPartColor(_ kind: String) -> Color {
    switch kind {
    case "system": return Color(red: 0.69, green: 0.32, blue: 0.87)
    case "tools": return Color(red: 0.37, green: 0.36, blue: 0.90)
    case "instructions": return Color(red: 0.39, green: 0.82, blue: 1.0)
    case "user", "messages": return Color(red: 0.04, green: 0.52, blue: 1.0)
    case "assistant": return Color(red: 0.19, green: 0.82, blue: 0.35)
    case "thinking": return Color(red: 1.0, green: 0.62, blue: 0.04)
    case "tool_use": return Color(red: 1.0, green: 0.22, blue: 0.37)
    case "summary": return Color(red: 1.0, green: 0.84, blue: 0.04)
    case "free": return Color.primary.opacity(0.1)
    default: return Color(red: 0.56, green: 0.56, blue: 0.58)
    }
}

/// The ring's colour: the ink while there is room, amber nearly full,
/// red full.
private func contextLevelColor(_ level: String) -> Color {
    switch level {
    case "full": return ChatColors.removed
    case "high": return ChatColors.waiting
    default: return Color.primary.opacity(0.85)
    }
}

/// A plan limit's bar colour: green while there is room, amber from 70%,
/// red from 90%.
private func limitLevelColor(_ level: String) -> Color {
    switch level {
    case "full": return ChatColors.removed
    case "high": return ChatColors.waiting
    default: return ChatColors.added
    }
}

/// How much of a plan limit is used: a thin bar on a faint track. A sliver
/// shows from the first percent, so a little used is not read as none.
private struct LimitBar: View {
    var fill: Double
    var color: Color

    var body: some View {
        GeometryReader { box in
            Capsule()
                .fill(color)
                .frame(width: fill > 0 ? max(6, box.size.width * min(fill, 1)) : 0)
                .animation(.smooth(duration: 0.5), value: fill)
        }
        .frame(height: 6)
        .background(Color.primary.opacity(0.08), in: Capsule())
        .clipShape(Capsule())
        .accessibilityHidden(true)
    }
}

/// How full the context is, risen from the bottom: a ring of its parts with
/// how full in its middle, when it compacts by itself, what the session has
/// used, and a way to compact now. Each part with how much opens on a tap
/// (of the ring, or the row that says so). It follows the chat while open.
private struct ContextSheet: View {
    @ObservedObject var feed: TerminalModel.ChatFeed
    let compact: () -> Void
    @State private var grown = false
    @State private var open = false

    var body: some View {
        if let context = feed.chat?.context {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    HStack(spacing: 18) {
                        ZStack {
                            Circle().stroke(Color.primary.opacity(0.08), lineWidth: 14)
                            ForEach(Array(segments(context).enumerated()), id: \.offset) { _, segment in
                                Circle()
                                    .trim(from: segment.from * (grown ? 1 : 0), to: segment.to * (grown ? 1 : 0))
                                    .stroke(contextPartColor(segment.kind), style: StrokeStyle(lineWidth: 14, lineCap: .butt))
                                    .rotationEffect(.degrees(-90))
                            }
                            Text(context.percent)
                                .font(.system(size: 24, weight: .semibold))
                                .foregroundStyle(contextLevelColor(context.level))
                        }
                        .frame(width: 112, height: 112)
                        .contentShape(Circle())
                        .onTapGesture {
                            guard !context.parts.isEmpty else { return }
                            withAnimation(.snappy(duration: 0.22)) { open.toggle() }
                        }
                        VStack(alignment: .leading, spacing: 3) {
                            Text(context.heading).font(.system(size: 20, weight: .semibold))
                            Text(context.amount).font(.system(size: 14)).foregroundStyle(.secondary)
                            if let at = context.compacts_at {
                                Text(at).font(.system(size: 13)).foregroundStyle(.secondary)
                            }
                        }
                        Spacer(minLength: 0)
                    }
                    if !context.parts.isEmpty {
                        VStack(spacing: 0) {
                            Button {
                                withAnimation(.snappy(duration: 0.22)) { open.toggle() }
                            } label: {
                                HStack {
                                    Text(context.breakdown).font(.system(size: 15))
                                    Spacer(minLength: 8)
                                    Image(systemName: "chevron.right")
                                        .font(.system(size: 13, weight: .semibold))
                                        .foregroundStyle(.secondary)
                                        .rotationEffect(.degrees(open ? 90 : 0))
                                }
                                .padding(.horizontal, 16)
                                .frame(minHeight: 48)
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            if open {
                                ForEach(Array(context.parts.enumerated()), id: \.element.id) { at, part in
                                Divider().padding(.leading, at > 0 ? 40 : 16)
                                HStack(spacing: 12) {
                                    Circle().fill(contextPartColor(part.kind)).frame(width: 10, height: 10)
                                    Text(part.label).font(.system(size: 15)).lineLimit(1)
                                    Spacer(minLength: 8)
                                    Text(part.amount).font(.system(size: 14)).foregroundStyle(.secondary)
                                    Text(part.percent)
                                        .font(.system(size: 14).monospacedDigit())
                                        .frame(width: 44, alignment: .trailing)
                                }
                                .padding(.horizontal, 16)
                                .frame(minHeight: 44)
                                .transition(.opacity)
                                }
                            }
                        }
                        .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                    }
                    if open, let note = context.note {
                        Text(note).font(.system(size: 12.5)).foregroundStyle(.secondary)
                    }
                    if !context.totals.isEmpty {
                        VStack(alignment: .leading, spacing: 8) {
                            Text(context.totals_heading)
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(.secondary)
                            LazyVGrid(columns: [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)], spacing: 8) {
                                ForEach(context.totals) { stat in
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(stat.label).font(.system(size: 12)).foregroundStyle(.secondary).lineLimit(1)
                                        Text(stat.value).font(.system(size: 18, weight: .semibold))
                                    }
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 10)
                                    .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                }
                            }
                        }
                    }
                    if !context.limits.isEmpty {
                        VStack(alignment: .leading, spacing: 8) {
                            Text(context.limits_heading)
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(.secondary)
                            // One a row: how much, and when it starts over, is long.
                            ForEach(context.limits) { limit in
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(limit.label).font(.system(size: 12)).foregroundStyle(.secondary).lineLimit(1)
                                    Text(limit.value).font(.system(size: 16, weight: .semibold))
                                    LimitBar(fill: grown ? limit.fill : 0, color: limitLevelColor(limit.level))
                                        .padding(.top, 6)
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.horizontal, 14)
                                .padding(.vertical, 10)
                                .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                            }
                        }
                    }
                    if let label = context.compact {
                        Button(action: compact) {
                            Text(label)
                                .font(.system(size: 16, weight: .semibold))
                                .frame(maxWidth: .infinity)
                                .frame(height: 44)
                        }
                        .glassButton()
                    }
                }
                .padding(.horizontal, 20)
                .padding(.top, 24)
                .padding(.bottom, 28)
            }
            .onAppear {
                withAnimation(.smooth(duration: 0.7)) { grown = true }
            }
        }
    }

    /// Where each part (not what is free) starts and ends round the ring.
    private func segments(_ context: ChatContext) -> [(kind: String, from: Double, to: Double)] {
        var at = 0.0
        var out: [(kind: String, from: Double, to: Double)] = []
        for part in context.parts where part.kind != "free" && part.share > 0 {
            // A hair's gap between parts.
            let end = min(1, at + part.share)
            out.append((part.kind, at, max(at, end - 0.003)))
            at = end
        }
        return out
    }
}

/// A multiline TextField can keep displaying its editing buffer until the
/// keyboard closes. Clear that buffer in place, scoped to this field.
private struct ComposerAnchor: UIViewRepresentable {
    final class Editor {
        weak var anchor: UIView?

        @MainActor func clear(_ draft: String) {
            guard let anchor, let window = anchor.window, !anchor.bounds.isEmpty else { return }
            let center = CGPoint(x: anchor.bounds.midX, y: anchor.bounds.midY)
            var hit = window.hitTest(anchor.convert(center, to: window), with: nil)
            while let view = hit {
                if view.isFirstResponder {
                    // Hardware Return may have already inserted its line break.
                    let textView = view as? UITextView
                    let textField = view as? UITextField
                    guard textView?.isSecureTextEntry != true, textField?.isSecureTextEntry != true,
                          let current = textView?.text ?? textField?.text,
                          current == draft || ChatComposer.returnTyped(draft, current) else { return }
                    if let input = view as? UITextInput, input.markedTextRange != nil { input.unmarkText() }
                    textView?.text = ""
                    textField?.text = ""
                    return
                }
                hit = view.superview
            }
        }
    }

    let editor: Editor

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.isUserInteractionEnabled = false
        editor.anchor = view
        return view
    }

    func updateUIView(_ view: UIView, context: Context) {}
}

/// The field to say something in, in one card with what goes with it:
/// the + for files and pictures, the model, and send -- or stop, while the
/// agent works and nothing is typed; with something typed, both. Over it,
/// as a `/` is typed, the commands the agent takes. Its draft is its own:
/// typing redraws the field, not the chat; and what is typed and not sent
/// is kept for the pane's chat, as it comes and goes. Grown to a few
/// lines, it offers to come out over the page (`out`), for a long
/// message, and back.
private struct ChatComposer: View, Equatable {
    let model: TerminalModel
    let pane: Int
    let binding: String?
    @ObservedObject var draft: TerminalModel.ChatDraft
    let placeholder: String
    let canSend: Bool
    let canStop: Bool
    let canAttach: Bool
    let menu: ChatModelMenu?
    let commands: [ChatCommand]
    let files: [TerminalModel.ChatFile]
    /// What the core did not send (a command only the terminal takes) comes
    /// back with its notice, to be put right or sent again as words.
    let notice: ChatNotice?
    /// Out over the page; the height there is for the card out there; and
    /// the way out and back (the page's, which hides what stands over the
    /// field meanwhile).
    let out: Bool
    let room: CGFloat
    let setOut: (Bool) -> Void
    /// Something was said: the chat follows what comes of it.
    let onSent: () -> Void

    private var text: String {
        get { draft.text }
        nonmutating set { draft.text = newValue }
    }
    private var maybeSent: String? {
        get { draft.maybeSent }
        nonmutating set { draft.maybeSent = newValue }
    }
    @State private var pickingPhotos = false
    /// The models' sheet is up.
    @State private var pickingModel = false
    @State private var pickingFiles = false
    @State private var photos: [PhotosPickerItem] = []
    /// Bumped on each thing said, for the tap felt.
    @State private var sent = 0
    @State private var editGeneration = 0
    @State private var editor = ComposerAnchor.Editor()
    @FocusState private var typing: Bool
    @Environment(\.chatTextScale) private var scale
    @Environment(\.accessibilityReduceMotion) private var still
    /// The field's height with its margins, and the card's, in: the lines
    /// it holds, and what of the card is not the field.
    @State private var fieldHeight: CGFloat = 0
    @State private var cardHeight: CGFloat = 0
    /// What of the card is not the field, as it was in: out, the field
    /// grows into the frame and the two heights no longer tell it.
    @State private var restHeight: CGFloat = 0
    /// The field and its buttons' height (`FieldRows`), whatever their rows.
    @State private var rowsHeight: CGFloat = 0

    static func == (a: ChatComposer, b: ChatComposer) -> Bool {
        a.model === b.model && a.pane == b.pane && a.binding == b.binding && a.draft === b.draft && a.placeholder == b.placeholder && a.canSend == b.canSend && a.canStop == b.canStop
            && a.canAttach == b.canAttach && a.menu == b.menu && a.commands == b.commands && a.files == b.files
            && a.notice == b.notice && a.out == b.out && a.room == b.room
    }

    /// The field's margins over and under its lines, and a line's height.
    private static let fieldTop: CGFloat = 11
    private static let fieldBottom: CGFloat = 3
    private static let fieldMargins = fieldTop + fieldBottom
    private var lineHeight: CGFloat { UIFont.systemFont(ofSize: 16 * scale).lineHeight }

    /// What is typed, on one line: its lines joined, for the field in one
    /// row. Its start is enough, the line being cut short anyway.
    private static func onOneLine(_ text: String) -> String {
        String(text.prefix(1000))
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: #"\s*\n\s*"#, with: " ", options: .regularExpression)
    }

    /// The circles grow half as fast as the text. Keep a full touch
    /// target around them even in the compact, single-line pill.
    private var circle: CGFloat { max(36, 26 + lineHeight / 2) }
    private var buttonFrame: CGFloat { max(44, circle + 4) }

    /// Lines as laid out, wrapped ones counted (six at most, in).
    private var lines: Int {
        max(1, Int(((fieldHeight - Self.fieldMargins) / lineHeight).rounded()))
    }

    /// What of the card is not the field: its other rows and margins, the
    /// field over its own row of buttons.
    private var rest: CGFloat { restHeight }

    /// Not typed in (the keyboard down) and not out: the field and its
    /// buttons in one row.
    private var oneRow: Bool { !typing && !out }

    /// Room enough over it to come out into, and lines enough in it: three.
    private var offersOut: Bool {
        out || (lines >= 3 && room > cardHeight + 4 * lineHeight)
    }

    /// The lines the field holds out over the page: what the room takes.
    private var outLines: Int {
        max(3, Int(((room - rest - Self.fieldMargins) / lineHeight).rounded(.down)))
    }

    var body: some View {
        field
            .onAppear { KeyboardReturn.watch() }
            .onChange(of: text) { was, now in
                guard now == text else { return }
                // Return on a keyboard sends, as on the desktop; Shift+Return
                // breaks the line. The field has put the line break in by
                // now: if the keyboard's Return put it there, it comes out
                // again and what was typed goes.
                if Self.returnTyped(was, now) && GCKeyboard.coalesced != nil {
                    sendOnReturn(was: was, now: now, tries: 4)
                }
                // Put right or taken away: no longer the words that came back.
                if let maybe = maybeSent, !now.contains(maybe) { forgetMaybeSent() }
            }
            .onChange(of: notice?.seq) { _, _ in
                if let kept = notice?.kept, text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { text = kept }
            }
            .sensoryFeedback(.impact(weight: .light), trigger: sent)
            .performancePage(pickingPhotos ? .media : pickingFiles ? .files : nil)
            .photosPicker(
                isPresented: $pickingPhotos, selection: $photos, maxSelectionCount: 5,
                matching: .images, preferredItemEncoding: .compatible
            )
            .onChange(of: photos) { _, picked in
                guard !picked.isEmpty else { return }
                photos = []
                for item in picked { attachPhoto(item) }
            }
            .fileImporter(isPresented: $pickingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
                guard case .success(let urls) = result else { return }
                guard model.chatWith?.pane == pane, model.chatDraft === draft else { return }
                for url in urls { model.chatAttach(copying: url) }
            }
    }

    /// Ignore late edits from the previous draft without replacing the field.
    private func inputText(_ generation: Int) -> Binding<String> {
        Binding(get: { text }, set: { value in
            if editGeneration == generation { text = value }
        })
    }

    /// The field to say something in, in one card with what goes with it:
    /// the + for files and pictures, the model, and send -- or stop, while
    /// the agent works and nothing is typed. Over it, as a `/` is typed,
    /// the commands the agent takes. Not typed in, it is one row, the +
    /// and send either side of the field (`FieldRows`).
    private var field: some View {
        let blank = text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let sendable = self.sendable
        let stop = canStop && blank && files.isEmpty
        let offer = commandOffer(commands, text: text)
        // A pill in one row of one line, a card's corners taller.
        let card = FieldCard(pill: FieldRows.pill(line: lineHeight, top: Self.fieldTop, row: buttonFrame))
        let offersOut = self.offersOut
        // Opaque out over the page, as a sheet is: a raised ground.
        let raised = Color(uiColor: UIColor { $0.userInterfaceStyle == .dark ? UIColor(red: 0.11, green: 0.11, blue: 0.118, alpha: 1) : .white })
        return VStack(spacing: 8) {
            // Over the field come out, they would stand over the bar.
            if let offer, !out {
                // `/model` raises the composer's own sheet: the palette goes
                // as the field is cleared, the sheet stays for how hard.
                CommandPalette(commands: offer.commands, menu: menu, pick: { pick($0, from: offer.from) }) {
                    text = ""
                    pickingModel = true
                }
                .transition(
                    .asymmetric(
                        insertion: .opacity.combined(with: .scale(scale: 0.96, anchor: .bottom)).combined(with: .offset(y: 6)),
                        removal: .opacity.combined(with: .scale(scale: 0.98, anchor: .bottom))
                    )
                )
            }
            VStack(alignment: .leading, spacing: 0) {
                if !files.isEmpty {
                    PickedFiles(files: files, retry: { model.chatRetry($0) }) { model.chatDetach($0) }
                        .disabled(model.chatFeed.submitting)
                        .padding(.horizontal, 10)
                        .padding(.top, 10)
                        .transition(.opacity.combined(with: .move(edge: .bottom)))
                }
                // Came back with no word whether it arrived: may be there.
                if files.contains(where: \.maybeSent) || maybeSent.map({ text.contains($0) }) == true {
                    Label(tr("chat.maybe_sent"), systemImage: "exclamationmark.circle")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 14)
                        .padding(.top, 10)
                        .transition(.opacity)
                }
                // Keyboard down, one row: the +, the field, send. Typing,
                // the field over a row of its own, with the model beside
                // the + -- as out over the page. The field slides from its
                // place in one to its place in the other.
                FieldRows(rows: oneRow ? 0 : 1, folds: !text.isEmpty && !out, line: lineHeight, top: Self.fieldTop, bottom: Self.fieldBottom) {
                    // In one row, what to type here on one line, cut short
                    // if long: the field's own would wrap, a long one making
                    // the narrow field two lines high. What is typed shows
                    // there on one line too, cut short, over the field's own
                    // lines, unseen: the field is a line high there
                    // (`FieldRows`) and opens to all of them when tapped.
                    // Typing, the field's own, which steps aside for letters
                    // still being put together into a word, before the text
                    // has them.
                    TextField(placeholder, text: inputText(editGeneration), prompt: Text(oneRow ? "" : placeholder), axis: .vertical)
                        .lineLimit(out ? outLines...outLines : 1...6)
                        .font(.system(size: 16 * scale))
                        // Hidden in one row by its colour, not its opacity:
                        // still there to tap.
                        .foregroundStyle(oneRow && !text.isEmpty ? AnyShapeStyle(Color.clear) : AnyShapeStyle(HierarchicalShapeStyle.primary))
                        .focused($typing)
                        .background { ComposerAnchor(editor: editor) }
                        .overlay(alignment: .topLeading) {
                            if oneRow && text.isEmpty {
                                Text(placeholder)
                                    .font(.system(size: 16 * scale))
                                    .foregroundStyle(Color(uiColor: .placeholderText))
                                    .lineLimit(1)
                                    .truncationMode(.tail)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .allowsHitTesting(false)
                                    .accessibilityHidden(true)
                            }
                        }
                        .padding(.leading, 14)
                        // Clear of the button to take it out, where that is.
                        .padding(.trailing, offersOut ? 44 : 14)
                        .padding(.top, Self.fieldTop)
                        .padding(.bottom, Self.fieldBottom)
                        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height in
                            fieldHeight = height
                        }
                        // Out over the page and back, beside the first line:
                        // not in one row, where the field shows one line.
                        .overlay(alignment: .topTrailing) {
                            if offersOut && !oneRow {
                                Button {
                                    setOut(!out)
                                    // Out to write more in: the keyboard comes with it.
                                    if !out { typing = true }
                                } label: {
                                    Image(systemName: out ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right")
                                        .font(.system(size: 14, weight: .semibold))
                                        .foregroundStyle(.secondary)
                                        .contentTransition(.symbolEffect(.replace))
                                        .frame(width: 34, height: 34)
                                        .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                                .accessibilityLabel(tr(out ? "chat.field.collapse" : "chat.field.expand"))
                                .padding(.top, 5)
                                .padding(.trailing, 6)
                                .transition(.scale(scale: 0.6).combined(with: .opacity))
                            }
                        }
                        .animation(.spring(response: 0.3, dampingFraction: 0.6), value: offersOut)
                        // All of its lines, whatever height it is given: in one
                        // row they lie as they do open, not scrolled to the
                        // cursor -- the first under the line shown over it, a
                        // tap landing where it shows -- and the room for the
                        // button is the same folded and open.
                        .fixedSize(horizontal: false, vertical: true)
                        .overlay(alignment: .topLeading) {
                            ZStack(alignment: .topLeading) {
                                if oneRow && !text.isEmpty {
                                    // Across the field: the button to take it
                                    // out is not there.
                                    Text(Self.onOneLine(text))
                                        .font(.system(size: 16 * scale))
                                        .lineLimit(1)
                                        .truncationMode(.tail)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .padding(.horizontal, 14)
                                        .padding(.top, Self.fieldTop)
                                        .allowsHitTesting(false)
                                        .accessibilityHidden(true)
                                }
                            }
                            // Gone the moment the field's own text shows, and
                            // back the moment it hides, not faded with the
                            // rows: never the two at once.
                            .animation(nil, value: oneRow)
                        }
                        // As high as `FieldRows` makes it, its lines cut there.
                        .frame(minHeight: 0, maxHeight: .infinity, alignment: .top)
                        .clipped()
                        .layoutValue(key: FieldRows.Role.self, value: .field)
                    if out {
                        // The room under the lines is the field's too.
                        Color.clear
                            .contentShape(Rectangle())
                            .onTapGesture { typing = true }
                            .layoutValue(key: FieldRows.Role.self, value: .room)
                    }
                    if canAttach {
                        attachMenu
                            .layoutValue(key: FieldRows.Role.self, value: .attach)
                    }
                    if let menu {
                        // In one row, not there to see or tap.
                        modelChip(menu)
                            .opacity(oneRow ? 0 : 1)
                            .allowsHitTesting(!oneRow)
                            .accessibilityHidden(oneRow)
                            .layoutValue(key: FieldRows.Role.self, value: .model)
                    }
                    // Something typed while it works: stopping stays at hand.
                    if canStop && !stop {
                        stopButton
                            .transition(.scale(scale: 0.8).combined(with: .opacity))
                            .layoutValue(key: FieldRows.Role.self, value: .stop)
                    }
                    sendButton(canSend: sendable, stop: stop)
                        .layoutValue(key: FieldRows.Role.self, value: .send)
                }
                .animation(.snappy(duration: 0.16), value: canStop && !stop)
                .animation(still ? nil : .smooth(duration: 0.25), value: oneRow)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height in
                    rowsHeight = height
                    if !out { restHeight = max(0, cardHeight - height + buttonFrame + FieldRows.under) }
                }
            }
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height in
                if !out {
                    cardHeight = height
                    restHeight = max(0, height - rowsHeight + buttonFrame + FieldRows.under)
                }
            }
            // Out, as tall as the room over it, following the keyboard.
            .frame(height: out ? max(room, cardHeight) : nil, alignment: .top)
            .animation(out ? .smooth(duration: 0.25) : nil, value: room)
            .background { card.fill(raised).opacity(out ? 1 : 0) }
            // Glass, floating over the chat: what passes under it is blurred
            // and faded by the scroll edge.
            .glassBackground(in: card, lifted: true)
            .overlay { card.strokeBorder(Color.primary.opacity(0.08), lineWidth: 0.5) }
        }
        .animation(.snappy(duration: 0.18), value: offer?.commands.map(\.name))
        .animation(.snappy(duration: 0.22), value: files.count)
    }

    /// Something to send, and the agent there to take it: what is picked
    /// goes when all of it is there.
    private var sendable: Bool {
        let blank = text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let waiting = files.contains { $0.path == nil && $0.error == nil }
        let ready = files.contains { $0.path != nil }
        return canSend && !waiting && (!blank || ready)
    }

    /// A refusal restores the text to this draft even if the editor has changed.
    private func takeDraft() -> String {
        setOut(false)
        let original = text
        forgetMaybeSent()
        if !original.isEmpty {
            // Keep the same first responder and its keyboard throughout.
            editGeneration += 1
            if typing { editor.clear(original) }
            text = ""
        }
        return original
    }

    private func send() {
        guard model.chatDraft === draft, model.chatWith?.pane == pane else { return }
        let original = takeDraft()
        model.chatSend(original.trimmingCharacters(in: .whitespacesAndNewlines), binding: binding) {
            sentDraft()
        } refused: { maybe in
            putBack(original, maybeSent: maybe)
        }
    }

    private func forgetMaybeSent() {
        maybeSent = nil
    }

    private func sentDraft() {
        onSent()
        sent += 1
    }

    /// What was said and did not go: in the field again, above whatever
    /// has been typed there since, and in the chat's draft should the
    /// field be gone meanwhile (a field there now takes it from the field).
    private func putBack(_ original: String, maybeSent maybe: Bool) {
        guard !original.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        if maybe {
            maybeSent = original
        }
        let typed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if typed.isEmpty {
            text = original
        } else if text != original {
            text = original + "\n" + text
        }
    }

    /// `now` is `was` with one line break put in where the caret was, or
    /// over what was selected: what Return does. A word a keyboard's
    /// language commits on Return puts in no line break.
    static func returnTyped(_ was: String, _ now: String) -> Bool {
        let w = Array(was)
        let n = Array(now)
        var head = 0
        while head < w.count, head < n.count, w[head] == n[head] { head += 1 }
        var tail = 0
        while tail < w.count - head, tail < n.count - head, w[w.count - 1 - tail] == n[n.count - 1 - tail] {
            tail += 1
        }
        return Array(n[head..<(n.count - tail)]) == ["\n"]
    }

    /// A line break came in with a keyboard attached: sent if the
    /// keyboard's own Return put it there -- the keyboard may say so a
    /// moment after the field took it. Shift+Return, a paste, and the
    /// screen's keyboard leave it in.
    private func sendOnReturn(was: String, now: String, tries: Int) {
        guard text == now else { return }
        switch KeyboardReturn.take() {
        case .some(false):
            text = was
            if sendable { send() }
        case .some(true):
            return
        case .none:
            guard tries > 0 else { return }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.03) {
                sendOnReturn(was: was, now: now, tries: tries - 1)
            }
        }
    }

    /// A command picked: one that runs as it is goes now, as typed; one
    /// followed by more is put in the field for it.
    private func pick(_ command: ChatCommand, from: String.Index) {
        guard model.chatDraft === draft, model.chatWith?.pane == pane else { return }
        if command.args == nil && from == text.startIndex {
            // Not while something said is on its way: it would be refused
            // at once, and the field put back over the one on its way.
            guard canSend else { return }
            let original = takeDraft()
            model.chatCommand(command.name, binding: binding) {
                sentDraft()
            } refused: { maybe in
                putBack(original, maybeSent: maybe)
            }
        } else {
            text = String(text[..<from]) + command.name + " "
            typing = true
        }
    }

    /// Stop, beside send while something is typed: the agent can be
    /// stopped without giving up what was typed.
    private var stopButton: some View {
        Button {
            model.chatInterrupt(binding: binding)
            sent += 1
        } label: {
            Image(systemName: "stop.fill")
                .font(.system(size: 12 * circle / 40, weight: .bold))
                .foregroundStyle(.primary)
                .frame(width: circle, height: circle)
                .background(Circle().fill(Color.primary.opacity(0.12)))
                .frame(width: buttonFrame, height: buttonFrame)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(tr("chat.stop"))
    }

    private func sendButton(canSend: Bool, stop: Bool) -> some View {
        Button {
            if stop {
                model.chatInterrupt(binding: binding)
                sent += 1
            } else {
                send()
            }
        } label: {
            Image(systemName: stop ? "stop.fill" : "arrow.up")
                .font(.system(size: (stop ? 12 : 15) * circle / 40, weight: .bold))
                .foregroundStyle(stop ? Color(uiColor: .systemBackground) : canSend ? .white : .secondary)
                .contentTransition(.symbolEffect(.replace))
                .frame(width: circle, height: circle)
                .background(
                    Circle().fill(stop ? Color.primary : canSend ? Color.accentColor : Color.primary.opacity(0.1))
                )
                .frame(width: buttonFrame, height: buttonFrame)
                .contentShape(Rectangle())
                .animation(.easeOut(duration: 0.16), value: canSend)
                .animation(.easeOut(duration: 0.16), value: stop)
        }
        .buttonStyle(.plain)
        .disabled(!(stop || canSend))
        .accessibilityLabel(tr(stop ? "chat.stop" : "chat.send"))
    }

    /// The + beside the field: a photo, a file, or the clipboard's picture,
    /// put on the host to go with what is said next.
    private var attachMenu: some View {
        Menu {
            Button { pickingPhotos = true } label: { Label(tr("attach.photo"), systemImage: "photo.on.rectangle") }
            Button { pickingFiles = true } label: { Label(tr("attach.file"), systemImage: "folder") }
            if UIPasteboard.general.hasImages {
                Button {
                    if let data = UIPasteboard.general.image?.pngData() {
                        model.chatAttach(name: KeyBar.stamped("Pasted", "png"), data: data, image: true)
                    }
                } label: { Label(tr("attach.paste"), systemImage: "doc.on.clipboard") }
            }
        } label: {
            Image(systemName: "plus")
                .font(.system(size: 16 * circle / 40, weight: .semibold))
                .foregroundStyle(.primary)
                .frame(width: circle, height: circle)
                .background(Circle().fill(Color.primary.opacity(0.07)))
                .frame(width: buttonFrame, height: buttonFrame)
                .contentShape(Rectangle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .accessibilityLabel(tr("chat.attach"))
    }

    private func attachPhoto(_ item: PhotosPickerItem) {
        Task {
            guard let data = try? await item.loadTransferable(type: Data.self) else {
                await MainActor.run { model.note(tr("upload.unread", tr("attach.photo"))) }
                return
            }
            let named = item.supportedContentTypes.first?.preferredFilenameExtension ?? "jpg"
            let name = KeyBar.stamped("Photo", KeyBar.pictureExtension(data, else: named))
            await MainActor.run {
                guard model.chatWith?.pane == pane, model.chatDraft === draft else { return }
                model.chatAttach(name: name, data: data, image: true)
            }
        }
    }

    /// The model in use, in the field beside send: a tap raises the
    /// models (`ModelSheet`).
    private func modelChip(_ menu: ChatModelMenu) -> some View {
        Button {
            pickingModel = true
        } label: {
            HStack(spacing: 4) {
                Text(menu.label)
                    .font(.system(size: 13.5))
                    .foregroundStyle(.primary.opacity(0.8))
                    .lineLimit(1)
                Image(systemName: "chevron.down")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(.secondary)
            }
            .padding(.horizontal, 8)
            .frame(maxWidth: 210, minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .sensoryFeedback(.selection, trigger: menu.label)
        .accessibilityLabel("\(tr("chat.model")): \(menu.label)")
        .sheet(isPresented: $pickingModel) {
            ModelSheet(menu: menu) { id, effort in model.chatSetModel(id, effort: effort, binding: binding) }.performancePage(.menu)
        }
    }
}

/// The composer's card: half its height round -- a pill, its ends half
/// circles -- while it stands one row of one line high, easing to a card's
/// 24-point corners as it grows past that into two rows. By its height
/// alone: one row of one line is `pill` (a point over, still that), two
/// rows are 30 more at least, at any text size.
private struct FieldCard: InsettableShape {
    /// One row of one line's height (`FieldRows.pill`).
    var pill: CGFloat
    var inset: CGFloat = 0

    func radius(_ tall: CGFloat) -> CGFloat {
        let round = pill + 1, rows = pill + 28, card: CGFloat = 24
        if tall <= round { return tall / 2 }
        if tall >= rows { return card }
        return round / 2 + (card - round / 2) * (tall - round) / (rows - round)
    }

    func path(in rect: CGRect) -> Path {
        let inner = rect.insetBy(dx: inset, dy: inset)
        let corner = max(0, radius(rect.height) - inset)
        // All round: true half circles, not the continuous curve, which
        // at half the height is not one.
        if corner >= inner.height / 2 - 0.01 { return Capsule(style: .circular).path(in: inner) }
        return RoundedRectangle(cornerRadius: corner, style: .continuous).path(in: inner)
    }

    func inset(by amount: CGFloat) -> FieldCard {
        var shape = self
        shape.inset += amount
        return shape
    }
}

/// The composer's field and what goes with it, two ways. In one row
/// (`rows` 0): the +, the field, then stop and send. Of one line, a pill
/// (`pill`), the line and the buttons in its middle, the + and send each in
/// the middle of an end's half circle; of more, the buttons beside the
/// middle of the field's last line. In two (1): the field across the card,
/// over a row of the +, the model, stop and send. Between the two, each is
/// where it is on its way. Out over the page, the field's room (`.room`)
/// takes what the field and the row leave of the height given.
private struct FieldRows: Layout {
    var rows: CGFloat
    /// Something is typed (and the field is not out over the page): in
    /// one row it shows on one line (`ChatComposer`), the field a line high
    /// there, opening to all of its lines on the way to two.
    var folds: Bool
    /// A line's height in the field, and the field's margins over and
    /// under its lines.
    var line: CGFloat
    var top: CGFloat
    var bottom: CGFloat

    enum Part { case field, room, attach, model, stop, send }
    struct Role: LayoutValueKey { static let defaultValue = Part.field }

    /// The row's margins at the sides and under it.
    static let side: CGFloat = 4
    static let under: CGFloat = 2
    /// How far into a button's frame the field reaches in one row: to just
    /// clear of its circle.
    static let reach: CGFloat = 3

    /// One row of one line's height: the line's middle level with the
    /// buttons' middle. The button frame already includes its margins.
    static func pill(line: CGFloat, top: CGFloat, row: CGFloat) -> CGFloat {
        max(row, 2 * top + line)
    }

    var animatableData: CGFloat {
        get { rows }
        set { rows = newValue }
    }

    private func arrange(width w: CGFloat, height: CGFloat?, _ subviews: Subviews) -> (CGFloat, [CGRect]) {
        let t = min(max(rows, 0), 1)
        var attach = CGSize.zero, stop = CGSize.zero, send = CGSize.zero
        for view in subviews {
            switch view[Role.self] {
            case .attach: attach = view.sizeThatFits(.unspecified)
            case .stop: stop = view.sizeThatFits(.unspecified)
            case .send: send = view.sizeThatFits(.unspecified)
            default: break
            }
        }
        let row = max(attach.height, stop.height, send.height)
        let trail = stop.width + send.width
        // In one row the field between the buttons, to just clear of
        // their circles, where they stand in one line's pill: its width
        // is what tells the lines.
        let pill = Self.pill(line: line, top: top, row: row)
        let inX = attach.width > 0 ? pill / 2 + attach.width / 2 - Self.reach : 0
        let inEnd = trail > 0 ? w - pill / 2 - send.width / 2 - stop.width + Self.reach : w
        let inWidth = max(0, inEnd - inX)
        let fieldX = inX * (1 - t)
        let fieldWidth = inWidth + (w - inWidth) * t
        let field = subviews.first { $0[Role.self] == .field }
        func measured(_ width: CGFloat) -> CGFloat {
            field?.sizeThatFits(ProposedViewSize(width: width, height: nil)).height ?? 0
        }
        // Folded in one row, a line high: one line is not cut at all.
        let oneHigh = top + bottom + line
        func folded(_ height: CGFloat) -> CGFloat {
            folds && height > top + bottom + line * 1.5 ? oneHigh : height
        }
        // As the keyboard leaves, text can wrap partway across the move.
        // Interpolate the two end heights, so each new line doesn't move
        // the whole card down and back up. At rest measure just once.
        let all = measured(fieldWidth)
        let fieldHeight = folded(all) + (all - folded(all)) * t
        let changing = t > 0 && t < 1
        let compact = folded(changing ? measured(inWidth) : all)
        let full = changing ? measured(w) : all
        // In one row: the field's last line's middle level with the
        // buttons' middle.
        let drop = compact - (bottom + line / 2) - row / 2
        let oneLine = compact < top + bottom + line * 1.5
        let oneFieldY, oneRowY, oneTall: CGFloat
        if oneLine {
            oneTall = max(pill, 2 * max(drop, 0) + row)
            oneRowY = (oneTall - row) / 2
            oneFieldY = oneRowY - drop
        } else {
            oneFieldY = max(-drop, 0)
            oneTall = max(oneFieldY + compact, max(drop, 0) + row) + Self.under
            oneRowY = oneTall - Self.under - row
        }
        // The middles of the ends' half circles, the + and send's in one
        // row -- where they were in one line, as the words wrap.
        let end = (oneLine ? oneTall : pill) / 2
        let twoTall = full + row + Self.under
        var tall = oneTall + (twoTall - oneTall) * t
        if let height, subviews.contains(where: { $0[Role.self] == .room }) { tall = max(tall, height) }
        let fieldY = oneFieldY * (1 - t)
        let oneUnder = oneTall - row - oneRowY
        let rowY = tall - row - (oneUnder + (Self.under - oneUnder) * t)
        let modelWidth = max(0, w - 2 * Self.side - attach.width - trail)
        func x(_ one: CGFloat, _ two: CGFloat) -> CGFloat { one + (two - one) * t }
        let frames = subviews.map { view -> CGRect in
            func inRow(_ x: CGFloat, _ size: CGSize) -> CGRect {
                CGRect(x: x, y: rowY + (row - size.height) / 2, width: size.width, height: size.height)
            }
            switch view[Role.self] {
            case .field: return CGRect(x: fieldX, y: fieldY, width: fieldWidth, height: fieldHeight)
            case .room: return CGRect(x: 0, y: fieldHeight, width: w, height: max(0, rowY - fieldHeight))
            case .attach: return inRow(x(end - attach.width / 2, Self.side), attach)
            case .model:
                let size = view.sizeThatFits(ProposedViewSize(width: modelWidth, height: row))
                return inRow(Self.side + attach.width, CGSize(width: min(size.width, modelWidth), height: size.height))
            case .stop: return inRow(x(w - end - send.width / 2 - stop.width, w - Self.side - trail), stop)
            case .send: return inRow(x(w - end - send.width / 2, w - Self.side - send.width), send)
            }
        }
        return (tall, frames)
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? 320
        return CGSize(width: width, height: arrange(width: width, height: proposal.height, subviews).0)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let (_, frames) = arrange(width: bounds.width, height: bounds.height, subviews)
        for (view, frame) in zip(subviews, frames) {
            view.place(at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY), proposal: ProposedViewSize(frame.size))
        }
    }
}

/// The model and how hard it thinks, risen from the bottom: two rows, the
/// model in use and how hard it thinks, each a tap away from its own page
/// -- the models with what each is for, the efforts one under another --
/// whose pick comes back here. What the model chip and `/model` raise.
private struct ModelSheet: View {
    let menu: ChatModelMenu
    let set: (String, String?) -> Void
    /// The model picked here, before the host says it is in use.
    @State private var picked: String?
    /// The effort picked here, likewise.
    @State private var pickedEffort: String?
    @State private var path: [Page] = []

    private enum Page: Hashable { case models, efforts }

    var body: some View {
        let using = menu.models.first { $0.current }
        let chosen = menu.models.first { $0.id == (picked ?? using?.id) } ?? using
        let effort = chosen.flatMap { model in
            model.efforts.first { $0.id == pickedEffort } ?? model.efforts.first(where: \.current)
        }
        NavigationStack(path: $path) {
            List {
                Section {
                    NavigationLink(value: Page.models) {
                        row(menu.models_heading, chosen?.label ?? "")
                    }
                    if let chosen, !chosen.efforts.isEmpty {
                        NavigationLink(value: Page.efforts) {
                            row(menu.efforts_heading, effort?.label ?? "")
                        }
                    }
                }
            }
            .navigationTitle(tr("chat.model.pick"))
            .navigationBarTitleDisplayMode(.inline)
            .navigationDestination(for: Page.self) { page in
                switch page {
                case .models: models(chosen: chosen, effort: effort)
                case .efforts: efforts(chosen: chosen, effort: effort)
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .sensoryFeedback(.selection, trigger: (picked ?? "") + (pickedEffort ?? ""))
    }

    /// A row of the first page: what it sets, and what it is set to.
    private func row(_ title: String, _ value: String) -> some View {
        HStack(spacing: 12) {
            Text(title)
            Spacer(minLength: 8)
            Text(value)
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
    }

    /// The models, each with what it is for, the one picked ticked; a pick
    /// keeps how hard it thinks where the new one can, and comes back.
    private func models(chosen: ChatModelChoice?, effort: ChatModelOption?) -> some View {
        List {
            ForEach(menu.models) { choice in
                Button {
                    // Another than the one picked last (the one in use, or
                    // one picked here not yet confirmed): how hard it thinks
                    // stays as it was, where it can.
                    if choice.id != chosen?.id {
                        let kept = choice.efforts.contains { $0.id == effort?.id } ? effort?.id : nil
                        picked = choice.id
                        pickedEffort = kept
                        set(choice.id, kept)
                    }
                    path.removeAll()
                } label: {
                    HStack(spacing: 12) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(choice.label)
                                .foregroundStyle(.primary)
                            if let words = choice.description, !words.isEmpty {
                                Text(words)
                                    .font(.footnote)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(2)
                            }
                        }
                        Spacer(minLength: 0)
                        if choice.id == chosen?.id {
                            Image(systemName: "checkmark")
                                .font(.body.weight(.semibold))
                                .foregroundStyle(.tint)
                        }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(choice.id == chosen?.id ? .isSelected : [])
            }
        }
        .navigationTitle(menu.models_heading)
        .navigationBarTitleDisplayMode(.inline)
    }

    /// How hard the model picked thinks, one under another, the one in use
    /// ticked; a pick comes back.
    private func efforts(chosen: ChatModelChoice?, effort: ChatModelOption?) -> some View {
        List {
            ForEach(chosen?.efforts ?? []) { option in
                Button {
                    if let chosen, option.id != effort?.id {
                        pickedEffort = option.id
                        set(chosen.id, option.id)
                    }
                    path.removeAll()
                } label: {
                    HStack {
                        Text(option.label)
                            .foregroundStyle(.primary)
                        Spacer(minLength: 0)
                        if option.id == effort?.id {
                            Image(systemName: "checkmark")
                                .font(.body.weight(.semibold))
                                .foregroundStyle(.tint)
                        }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(option.id == effort?.id ? .isSelected : [])
            }
        }
        .navigationTitle(menu.efforts_heading)
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// The word being typed, when it calls up commands: `/` at the start of
/// the field, which offers them all; or, anywhere, a word begun with a
/// skill's own sign (`$` for Codex, `@` for OpenCode), which offers those.
/// `from` is where the word begins: a pick takes its place.
private struct CommandOffer {
    let from: String.Index
    let commands: [ChatCommand]
}

/// A command's name without its sign: what is matched against what is
/// typed (`/skill:review` and `$review` are both "review").
private func bareName(_ name: String) -> String {
    var bare = name.dropFirst()
    if bare.hasPrefix("skill:") { bare = bare.dropFirst(6) }
    return bare.lowercased()
}

private func commandOffer(_ commands: [ChatCommand], text: String) -> CommandOffer? {
    guard !commands.isEmpty else { return nil }
    let from = text.hasPrefix("/") ? text.startIndex : (text.lastIndex(where: \.isWhitespace).map { text.index(after: $0) } ?? text.startIndex)
    let word = text[from...]
    guard let sign = word.first, !word.contains(where: \.isWhitespace) else { return nil }
    let signs = Set(commands.filter { $0.kind == "skill" }.compactMap(\.name.first)).subtracting(["/"])
    let offered: [ChatCommand]
    if sign == "/" && from == text.startIndex {
        offered = commands
    } else if signs.contains(sign) {
        offered = commands.filter { $0.name.first == sign }
    } else {
        return nil
    }
    let typed = String(word.dropFirst()).lowercased()
    // Those whose names begin with it, then those whose names hold it, then
    // those whose words on what they do hold it -- each group kept whole,
    // and in its place.
    func rank(_ command: ChatCommand) -> Int? {
        if typed.isEmpty { return 0 }
        let bare = bareName(command.name)
        if bare.hasPrefix(typed) || command.name.lowercased().hasPrefix(word.lowercased()) { return 0 }
        if bare.contains(typed) { return 1 }
        if command.description.lowercased().contains(typed) { return 2 }
        return nil
    }
    var groups: [String] = []
    for command in offered where !groups.contains(command.group) { groups.append(command.group) }
    let ranked = offered.enumerated().compactMap { at, command in rank(command).map { (command, $0, at) } }
    let all = ranked.sorted {
        let (a, b) = (groups.firstIndex(of: $0.0.group) ?? 0, groups.firstIndex(of: $1.0.group) ?? 0)
        return a != b ? a < b : $0.1 != $1.1 ? $0.1 < $1.1 : $0.2 < $1.2
    }.map(\.0)
    return all.isEmpty ? nil : CommandOffer(from: from, commands: all)
}

/// The commands the word typed may be, over the field, by group: a tap
/// runs one that runs as it is, or puts one in the field to be followed.
private struct CommandPalette: View {
    let commands: [ChatCommand]
    let menu: ChatModelMenu?
    let pick: (ChatCommand) -> Void
    /// `/model`: the models' sheet.
    let pickModel: () -> Void

    private let rowHeight: CGFloat = 54
    private let headingHeight: CGFloat = 30

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 22, style: .continuous)
        let headed = Set(commands.map(\.group)).count > 1
        let headings = headed ? Set(commands.map(\.group)).count : 0
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    ForEach(Array(commands.enumerated()), id: \.element.id) { at, command in
                        if headed && !command.group.isEmpty && (at == 0 || commands[at - 1].group != command.group) {
                            Text(command.group)
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 16)
                                .frame(height: headingHeight, alignment: .bottomLeading)
                                .accessibilityAddTraits(.isHeader)
                        }
                        if command.here == "model", menu != nil {
                            Button {
                                pickModel()
                            } label: {
                                CommandRow(command: command).frame(height: rowHeight)
                            }
                            .buttonStyle(.plain)
                        } else {
                            Button {
                                pick(command)
                            } label: {
                                CommandRow(command: command).frame(height: rowHeight)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
                .padding(.vertical, 6)
                .id("top")
            }
            .scrollBounceBehavior(.basedOnSize)
            .frame(height: min(CGFloat(commands.count) * rowHeight + CGFloat(headings) * headingHeight + 12, 300))
            // A new word offers from its top.
            .onChange(of: commands.first?.id) { proxy.scrollTo("top", anchor: .top) }
        }
        .glassBackground(in: shape, lifted: true)
        .overlay { shape.strokeBorder(Color.primary.opacity(0.08), lineWidth: 0.5) }
    }
}

private struct CommandRow: View {
    let command: ChatCommand

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: symbol)
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(.secondary)
                .frame(width: 30, height: 30)
                .background(RoundedRectangle(cornerRadius: 9, style: .continuous).fill(Color.primary.opacity(0.07)))
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 6) {
                    Text(command.name)
                        .font(.system(size: 14.5, weight: .semibold))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    if let args = command.args, !args.isEmpty {
                        Text(args)
                            .font(.system(size: 13))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
                if !command.description.isEmpty {
                    Text(command.description)
                        .font(.system(size: 12.5))
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 12)
        .contentShape(Rectangle())
    }

    private var symbol: String {
        if command.here == "model" { return "cpu" }
        if command.kind == "skill" { return "sparkles" }
        if command.kind == "prompt" { return "doc.text" }
        return "slash.circle"
    }
}

enum ChatSidebarSwipe {
    case moved(CGFloat)
    case ended(open: Bool, velocity: CGFloat)
}

/// A short flick can finish opening the sidebar. Lifting after holding
/// still goes by distance alone, even after a fast drag.
private struct ChatEdgePull {
    private(set) var distance: CGFloat = 0
    private var speed: CGFloat = 0
    private var last: TimeInterval

    init(at time: TimeInterval) { last = time }

    mutating func move(to x: CGFloat, at time: TimeInterval) {
        let dt = time - last
        if dt > 0 {
            let delta = x - distance
            // A deliberate reversal cancels the previous flick's momentum.
            if abs(delta) >= 2 && delta * speed < 0 { speed = 0 }
            let weight = min(dt / 0.04, 1)
            speed += (delta / dt - speed) * weight
        }
        distance = x
        last = time
    }

    static func scrolling(inward: CGFloat, vertical: CGFloat) -> Bool {
        abs(vertical) > 10 && abs(vertical) > inward
    }

    mutating func releaseVelocity(at x: CGFloat, time: TimeInterval) -> CGFloat {
        // A fast flick can travel a long way between the last move and lift.
        // Ignore small jitter so lifting after a pause can't revive velocity.
        if abs(x - distance) >= 2 { move(to: max(0, x), at: time) }
        let recent = max(0, 1 - (time - last) / 0.1)
        return speed * recent
    }
}

/// Stay possible until there has been a deliberate, nearly horizontal swipe.
/// A held touch belongs to text selection for the rest of that touch.
private final class ChatSidebarRecognizer: UIGestureRecognizer {
    var leftHalf = false
    var rightQuarter = false
    private(set) var side: HorizontalEdge = .leading
    private var direction: CGFloat { side == .trailing ? -1 : 1 }
    private var edge = ChatEdgePull(at: 0)
    var pull: CGFloat { edge.distance }
    private(set) var opensSidebar = false
    private(set) var releaseVelocity: CGFloat = 0
    private var start: CGPoint = .zero
    private var beganAt: TimeInterval = 0
    private var moving = false

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        guard touches.count == 1, numberOfTouches <= 1, let touch = touches.first else {
            state = state == .possible ? .failed : .cancelled
            return
        }
        guard let view else { state = .failed; return }
        // Lock the side at touch-down. Crossing the middle or reversing
        // a pull can only move the panel that started it.
        let x = touch.location(in: view).x
        if x < (leftHalf ? view.bounds.midX : view.bounds.minX + 28) {
            side = .leading
        } else if x >= view.bounds.maxX - (rightQuarter ? view.bounds.width / 4 : 28) {
            side = .trailing
        } else {
            state = .failed
            return
        }
        start = touch.location(in: view.window)
        edge = ChatEdgePull(at: touch.timestamp)
        opensSidebar = false
        releaseVelocity = 0
        beganAt = touch.timestamp
        moving = false
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
        guard let touch = touches.first else { return }
        let here = touch.location(in: view?.window)
        let inward = direction * (here.x - start.x)
        let vertical = abs(here.y - start.y)
        // An early sideways movement can turn into a transcript scroll.
        // The scroll view recognises it simultaneously, so let it continue.
        if ChatEdgePull.scrolling(inward: inward, vertical: vertical) {
            state = state == .possible ? .failed : .cancelled
            return
        }
        edge.move(to: max(0, inward), at: touch.timestamp)
        if state == .possible {
            if !moving && touch.timestamp - beganAt >= 0.35 {
                state = .failed
                return
            }
            if inward < -8 {
                state = .failed
                return
            }
            // Only a stationary press times out. Once moving, a slow drag
            // can take as long as it needs to open the sidebar.
            if inward >= 6 { moving = true }
            // Start tracking early. The distance to open is decided on
            // release, so the page follows a thumb that stops or reverses.
            if inward >= 8 && inward >= 1.75 * vertical {
                state = .began
            }
        } else if state == .began || state == .changed {
            state = .changed
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) {
        guard let touch = touches.first else {
            state = state == .possible ? .failed : .cancelled
            return
        }
        let end = touch.location(in: view?.window)
        let inward = direction * (end.x - start.x)
        let vertical = abs(end.y - start.y)
        if state == .possible {
            // A short flick can end before a qualifying move was delivered.
            guard (side == .trailing ? rightQuarter : leftHalf), touch.timestamp - beganAt < 0.15,
                  inward >= 24, inward >= 1.75 * vertical else {
                state = .failed
                return
            }
        }
        releaseVelocity = edge.releaseVelocity(at: inward, time: touch.timestamp)
        opensSidebar = !ChatEdgePull.scrolling(inward: inward, vertical: vertical)
            && CoverMotion.commits(inward, velocity: releaseVelocity)
        state = state == .possible && !opensSidebar ? .failed : .ended
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) {
        state = state == .possible ? .failed : .cancelled
    }

    override func canPrevent(_ other: UIGestureRecognizer) -> Bool { false }
}

private struct ChatSidebarPan: UIGestureRecognizerRepresentable {
    let chatGestures: ChatGestureState
    let leftHalf: Bool
    let rightQuarter: Bool
    let sidebar: (HorizontalEdge, ChatSidebarSwipe) -> Void

    func makeCoordinator(converter: CoordinateSpaceConverter) -> Coordinator {
        Coordinator(chatGestures: chatGestures)
    }

    func makeUIGestureRecognizer(context: Context) -> ChatSidebarRecognizer {
        let pan = ChatSidebarRecognizer()
        pan.leftHalf = leftHalf
        pan.rightQuarter = rightQuarter
        pan.delegate = context.coordinator
        pan.cancelsTouchesInView = false
        pan.delaysTouchesEnded = false
        return pan
    }

    func updateUIGestureRecognizer(_ pan: ChatSidebarRecognizer, context: Context) {
        pan.leftHalf = leftHalf
        pan.rightQuarter = rightQuarter
    }

    func handleUIGestureRecognizerAction(_ pan: ChatSidebarRecognizer, context: Context) {
        switch pan.state {
        case .began, .changed: sidebar(pan.side, .moved(pan.pull))
        case .ended where !chatGestures.selecting:
            sidebar(pan.side, .ended(open: pan.opensSidebar, velocity: pan.releaseVelocity))
        case .ended, .cancelled: sidebar(pan.side, .ended(open: false, velocity: 0))
        default: break
        }
    }

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        let chatGestures: ChatGestureState
        init(chatGestures: ChatGestureState) { self.chatGestures = chatGestures }

        func gestureRecognizer(_ recognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
            guard let view = recognizer.view,
                  !chatGestures.scrollingSideways, !chatGestures.selecting else { return false }
            var ancestor = touch.view
            while let current = ancestor {
                if let input = current as? UITextInput, let range = input.selectedTextRange, !range.isEmpty {
                    return false
                }
                if let scroll = current as? UIScrollView, scroll.isScrollEnabled,
                   scroll.contentSize.width > scroll.bounds.width + 1 { return false }
                if current === view { break }
                ancestor = current.superview
            }
            return true
        }

        func gestureRecognizerShouldBegin(_ recognizer: UIGestureRecognizer) -> Bool { !chatGestures.scrollingSideways && !chatGestures.selecting }

        func gestureRecognizer(_ recognizer: UIGestureRecognizer,
                               shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool { true }

        func gestureRecognizer(_ recognizer: UIGestureRecognizer,
                               shouldRequireFailureOf other: UIGestureRecognizer) -> Bool {
            if let scroll = other.view as? UIScrollView, other === scroll.panGestureRecognizer {
                return scroll.isScrollEnabled && scroll.contentSize.width > scroll.bounds.width + 1
            }
            return other.view?.interactions.compactMap { $0 as? UITextInteraction }.contains {
                $0.gesturesForFailureRequirements.contains(other)
            } == true
        }
    }
}

/// When something came about, as the app's language words it: the time,
/// and the day above it when not today.
private func chatTimeWords(_ at: Int64) -> String {
    let then = Date(timeIntervalSince1970: TimeInterval(at))
    let locale = Locale(identifier: L10n.currentTag)
    let time = then.formatted(Date.FormatStyle(date: .omitted, time: .shortened).locale(locale))
    let calendar = Calendar.current
    if calendar.isDateInToday(then) { return time }
    let sameYear = calendar.component(.year, from: then) == calendar.component(.year, from: Date())
    let day = sameYear
        ? then.formatted(Date.FormatStyle().month(.abbreviated).day().locale(locale))
        : then.formatted(Date.FormatStyle(date: .abbreviated, time: .omitted).locale(locale))
    return day + "\n" + time
}

/// The slowest a reply comes in, in lines a second; and, faster, all it is
/// behind over this many seconds, again each frame: a burst comes in
/// quickly at first and eases as it catches up.
private let linePace = 5.0
private let linesBehind = 0.8
/// How many frames the reveal goes on after nothing moved: what just came
/// is laid out, and where its lines end known, a little later.
private let revealSpare = 4

/// What the reveal follows: more of a reply on its way, another begun or
/// done being written, or one come on screen.
private struct RevealReply: Equatable {
    let id: String
    let length: Int
}

private struct RevealWanted: Equatable {
    let replies: [RevealReply]
    let writing: Set<String>
    let wakes: Int
    let paused: Bool
}

/// How many lines of each reply on its way are on show. Only one begun
/// while the chat is open is stepped (from nothing) -- one written whole
/// before a frame showed it, or sent whole, too -- or one being written
/// when it opened (from as far as it had come), until it has caught up and
/// is written whole; the rest show whole.
@MainActor
private final class ChatReveal: ObservableObject {
    private var held: [String: LineMarks] = [:]
    private var initial: Set<String> = []
    private var primed = false
    /// When it last stepped, kept while more comes (each time more comes
    /// the stepping starts over): no time is lost to the new start.
    private var lastStep: Date?
    /// Replies come on screen: one still coming in goes on where it was,
    /// though nothing more has come of it.
    @Published private(set) var wakes = 0
    /// The rows seen, how many and the last of them; and the replies new at
    /// the end since, which come in a line at a time though they came whole
    /// (sent so, or written whole before a frame showed them).
    private var seen: Set<String> = []
    private var seenCount = 0
    private var lastSeen: String?
    private var arrived: Set<String> = []

    /// The reply's visibility or its measured height changed.
    func wake(_ id: String) {
        if held[id]?.finished == false { wakes += 1 }
    }

    func prime(_ rows: [ChatRow]) {
        guard !primed, !rows.isEmpty else { return }
        primed = true
        initial = Set(rows.map(\.id))
        seen = initial
        seenCount = rows.count
        lastSeen = rows.last?.id
    }

    /// The rows now, read as they are drawn: replies new among the last few
    /// are to come in. Rows replaced whole (the conversation taken up again
    /// under new ids, another chat) and older ones loaded above come as
    /// they are.
    func note(_ rows: [ChatRow]) {
        guard primed, rows.count != seenCount || rows.last?.id != lastSeen else { return }
        defer {
            seen.formUnion(rows.map(\.id))
            seenCount = rows.count
            lastSeen = rows.last?.id
        }
        guard let before = lastSeen, rows.contains(where: { $0.id == before }),
              let firstKnown = rows.firstIndex(where: { seen.contains($0.id) }) else { return }
        for row in rows[firstKnown...].suffix(4) where !seen.contains(row.id) {
            if case .text = row { arrived.insert(row.id) }
        }
    }

    /// Nothing more to step: the next stepping starts afresh.
    func rest() {
        lastStep = nil
    }

    /// What the core let go of is let go here too.
    func prune(_ ids: Set<String>) {
        held = held.filter { ids.contains($0.key) }
        arrived.formIntersection(ids)
        seen.formIntersection(ids)
    }

    /// Settled history needs neither a line measurer nor a frame observer.
    func tracks(_ id: String, writing: Bool) -> Bool {
        if let marks = held[id] { return !marks.finished }
        return writing || arrived.contains(id)
    }

    func marks(_ id: String, writing: Bool) -> LineMarks? {
        if let marks = held[id] { return marks }
        guard tracks(id, writing: writing) else { return nil }
        let marks = LineMarks(lines: primed && !initial.contains(id) ? 0 : nil)
        held[id] = marks
        return marks
    }

    /// One frame on, at `now`: each reply behind the whole lines come of it
    /// catches up a little. False when none moved.
    func step(_ replies: [RevealReply], writing: Set<String>, now: Date) -> Bool {
        guard primed else { return false }
        let seconds = lastStep.map { min(0.1, max(0, now.timeIntervalSince($0))) } ?? 1.0 / 60
        lastStep = now
        var moved = false
        for reply in replies {
            let id = reply.id
            guard let marks = held[id], !marks.finished, let visible = marks.visible else { continue }
            let on = writing.contains(id)
            if !visible {
                if !on {
                    finish(id, marks: marks)
                } else if marks.lines != nil {
                    // Offscreen, reserve the reply's actual height immediately.
                    marks.lines = nil
                }
                continue
            }
            // The first measurements can arrive after the visibility change.
            guard marks.full > 0 else {
                if !on && reply.length == 0 { finish(id, marks: marks) }
                continue
            }
            let at = marks.lines ?? Double(marks.ends().count)
            let ready = marks.ready(writing: on)
            if at >= Double(ready) {
                if !on { finish(id, marks: marks) }
                else if marks.lines == nil { marks.lines = at }
                continue
            }
            let pace = max(linePace, (Double(ready) - at) / linesBehind)
            marks.lines = min(Double(ready), at + pace * seconds)
            moved = true
        }
        return moved
    }

    private func finish(_ id: String, marks: LineMarks) {
        arrived.remove(id)
        marks.finish()
    }
}

/// Where a reply's lines end, down from its top: what one on its way comes
/// in by. Its text views say where they are (`LineMarking`), and how tall a
/// line of theirs is; a table, how tall its rows are.
final class LineMarks: ObservableObject, @unchecked Sendable {
    static let space = "tt.reply"
    /// Only the view drawing this reply observes its fractional line count.
    @Published var lines: Double?
    /// How tall the reply is whole.
    @Published var full: CGFloat = 0
    /// Nil until the scroll view reports whether the reply is on screen.
    var visible: Bool?
    private(set) var finished = false
    private var parts: [Int: Part] = [:]

    init(lines: Double?) {
        self.lines = lines
    }

    /// Keep the text and its horizontal scroll views mounted when the last
    /// line finishes. Only the measurements and mask progress are retired.
    func finish() {
        finished = true
        parts.removeAll()
        lines = nil
    }

    private struct Part {
        var frame: CGRect
        /// A line and the space after it; the space alone.
        var pitch: CGFloat
        var gap: CGFloat
        /// A table's rows, how tall each.
        var rows: [CGFloat]? = nil
    }

    func put(_ key: Int, frame: CGRect, pitch: CGFloat, gap: CGFloat) {
        guard !finished else { return }
        parts[key, default: Part(frame: frame, pitch: pitch, gap: gap)].frame = frame
        parts[key]?.pitch = pitch
        parts[key]?.gap = gap
    }

    func rows(_ key: Int, _ heights: [CGFloat]) {
        guard !finished else { return }
        parts[key, default: Part(frame: .zero, pitch: 0, gap: 0)].rows = heights
    }

    func drop(_ key: Int) {
        parts[key] = nil
    }

    /// Each line's end, down from the reply's top, in order. A text view's
    /// lines are as many as its height holds, its height shared out among
    /// them: each end falls in the space under its line.
    func ends() -> [CGFloat] {
        var out: [CGFloat] = []
        for part in parts.values {
            if let rows = part.rows {
                var foot = part.frame.minY
                for row in rows {
                    foot += row
                    out.append(foot)
                }
            } else if part.pitch > 0, part.frame.height > 0 {
                let n = max(1, Int(((part.frame.height + part.gap) / part.pitch).rounded()))
                for i in 1...n { out.append(part.frame.minY + part.frame.height * CGFloat(i) / CGFloat(n)) }
            }
        }
        return out.sorted()
    }

    /// Where the reply may stop as it comes in: each line's end, and its
    /// own foot when below the last (a code block's margin).
    func stops() -> [CGFloat] {
        let ends = ends()
        guard let last = ends.last, full <= last + 0.5 else { return ends + [full] }
        return ends
    }

    /// How many stops may show: all of a reply written whole; of one still
    /// written, all its lines but the last, which may not be whole yet.
    func ready(writing: Bool) -> Int {
        writing ? max(0, ends().count - 1) : stops().count
    }
}

private struct LineMarksKey: EnvironmentKey {
    static let defaultValue: LineMarks? = nil
}

extension EnvironmentValues {
    /// The reply whose lines a text view is among, while it comes in.
    var lineMarks: LineMarks? {
        get { self[LineMarksKey.self] }
        set { self[LineMarksKey.self] = newValue }
    }
}

/// A text view's say in where its reply's lines end (`LineMarks`): where
/// it is, and how tall a line of its is with the space after it (none for
/// a table, which gives its rows).
private struct LineMarking: ViewModifier {
    let key: Int
    var pitch: CGFloat = 0
    var gap: CGFloat = 0
    @Environment(\.lineMarks) private var marks

    @ViewBuilder
    func body(content: Content) -> some View {
        if let marks {
            content
                .onGeometryChange(for: CGRect.self) { $0.frame(in: .named(LineMarks.space)) } action: { frame in
                    marks.put(key, frame: frame, pitch: pitch, gap: gap)
                }
                .onDisappear { marks.drop(key) }
        } else {
            content
        }
    }
}

extension View {
    /// A text view in `font` with `spacing` between its lines, marking
    /// where they end for the reply it is in.
    fileprivate func lineMark(_ key: Int, font: UIFont, spacing: CGFloat) -> some View {
        modifier(LineMarking(key: key, pitch: font.lineHeight + spacing, gap: spacing))
    }
}

/// Where `lines` leave a reply: all on show down to `solid`, then the line
/// coming in, `fade` of the way, down to `next`; the reply as tall as
/// `height` meanwhile, growing as the line fades in.
private struct LineCut {
    var solid: CGFloat
    var next: CGFloat
    var fade: Double
    var height: CGFloat
}

private func lineCut(_ stops: [CGFloat], _ lines: Double) -> LineCut {
    let whole = min(max(0, Int(lines.rounded(.down))), stops.count)
    let solid = whole == 0 ? 0 : stops[whole - 1]
    guard whole < stops.count else { return LineCut(solid: solid, next: solid, fade: 0, height: solid) }
    let next = stops[whole]
    // Quick at first, settling into its place.
    let left = 1 - (lines - Double(whole))
    let t = 1 - left * left * left
    return LineCut(solid: solid, next: next, fade: t, height: solid + (next - solid) * CGFloat(t))
}

/// A reply as much of it as `lines` says (nil: all), the line coming in
/// fading in, the reply growing to hold it: never past what it has grown
/// to, over what comes after it.
private struct LineReveal<Content: View>: View {
    @ObservedObject var marks: LineMarks
    let onReady: () -> Void
    @ViewBuilder let content: Content

    var body: some View {
        let cut = marks.lines.map { lineCut(marks.stops(), $0) }
        content
            .environment(\.lineMarks, marks)
            .coordinateSpace(.named(LineMarks.space))
            .fixedSize(horizontal: false, vertical: true)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height in
                guard !marks.finished else { return }
                marks.full = height
                if marks.visible == true { onReady() }
            }
            .mask(alignment: .top) {
                if let cut {
                    VStack(spacing: 0) {
                        Rectangle().frame(height: cut.solid)
                        Rectangle().opacity(cut.fade).frame(height: max(0, cut.height - cut.solid))
                        Spacer(minLength: 0)
                    }
                } else {
                    Rectangle()
                }
            }
            .frame(height: cut?.height, alignment: .top)
            // A new reply has no revealed lines yet. Give the scroll view a
            // point to detect so its first visible line can start growing.
            .frame(minHeight: 1, alignment: .top)
            .onGeometryChange(for: Bool.self) { row in
                guard let viewport = row.bounds(of: .scrollView(axis: .vertical)) else { return false }
                return viewport.intersection(CGRect(origin: .zero, size: row.size)).height > 0
            } action: { visible in
                guard !marks.finished else { return }
                marks.visible = visible
                onReady()
            }
            .onDisappear { marks.visible = false }
    }
}

/// How many characters `blocks` show: how much of a reply has come.
func mdLength(_ blocks: [MdBlock]) -> Int {
    blocks.reduce(0) { $0 + mdLength($1) }
}

private func spansLength(_ spans: [MdSpan]) -> Int {
    spans.reduce(0) { $0 + $1.text.count }
}

func mdLength(_ block: MdBlock) -> Int {
    switch block {
    case let .para(spans), let .heading(_, spans), let .item(_, _, spans), let .quote(spans): return spansLength(spans)
    case let .code(_, text): return text.count
    case .rule: return 1
    case let .table(_, head, rows): return ([head] + rows).reduce(0) { $0 + $1.reduce(0) { $0 + spansLength($1) } }
    }
}

/// A row added while the chat is on show comes in: up a little, from
/// nothing. Rows there already, and all under Reduce Motion, are as
/// they are.
private struct Entrance: ViewModifier {
    @State private var hidden: Bool
    @Environment(\.accessibilityReduceMotion) private var still

    init(fresh: Bool) {
        _hidden = State(initialValue: fresh)
    }

    func body(content: Content) -> some View {
        content
            .opacity(hidden ? 0 : 1)
            .offset(y: hidden && !still ? 8 : 0)
            .onAppear {
                guard hidden else { return }
                withAnimation(.smooth(duration: 0.3)) { hidden = false }
            }
    }
}

/// What is picked to go next, over the field: pictures small, files by
/// name and size; each on its way shows how far, and each can be taken off.
private struct PickedFiles: View {
    let files: [TerminalModel.ChatFile]
    /// A file that did not go: sent again, and why said.
    let retry: (TerminalModel.ChatFile) -> Void
    let remove: (TerminalModel.ChatFile) -> Void

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 10) {
                ForEach(files) { file in
                    ZStack(alignment: .topTrailing) {
                        card(file)
                            // Over the card only, as large as it is: laid
                            // beside it, the shade and the progress took all
                            // the width the row would give them.
                            .overlay {
                                if let error = file.error {
                                    Button { retry(file) } label: {
                                        ZStack {
                                            RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.red.opacity(0.45))
                                            Image(systemName: "arrow.clockwise").font(.system(size: 16, weight: .semibold)).foregroundStyle(.white)
                                        }
                                    }
                                    .buttonStyle(.plain)
                                    .accessibilityLabel("\(file.name): \(error)")
                                    .accessibilityHint(tr("chat.attach.retry"))
                                } else if file.path == nil {
                                    ZStack {
                                        RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color.black.opacity(0.35))
                                        UploadRing(fraction: file.total > 0 ? Double(file.sent) / Double(file.total) : nil)
                                    }
                                }
                            }
                        Button { remove(file) } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 10, weight: .bold))
                                .frame(width: 22, height: 22)
                                .background(Circle().fill(Color(uiColor: .systemGray3)))
                        }
                        .buttonStyle(.plain)
                        .offset(x: 8, y: -8)
                        .accessibilityLabel(tr("chat.attach.remove"))
                    }
                    .padding(.top, 8)
                    .padding(.trailing, 8)
                }
            }
        }
    }

    /// A picture, small; another file, as a card.
    @ViewBuilder
    private func card(_ file: TerminalModel.ChatFile) -> some View {
        if let preview = file.preview {
            Image(uiImage: preview)
                .resizable()
                .scaledToFill()
                .frame(width: 64, height: 64)
                .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        } else {
            FileCard(name: file.name, under: ByteCountFormatter.string(fromByteCount: file.size, countStyle: .file), image: file.image)
                .frame(height: 64)
        }
    }
}

/// How much of an upload has gone, as a small ring; a spinner while that
/// is not known yet.
private struct UploadRing: View {
    let fraction: Double?

    var body: some View {
        if let fraction {
            ZStack {
                Circle().stroke(Color.white.opacity(0.3), lineWidth: 2.5)
                Circle()
                    .trim(from: 0, to: max(0.02, min(fraction, 1)))
                    .stroke(Color.white, style: StrokeStyle(lineWidth: 2.5, lineCap: .round))
                    .rotationEffect(.degrees(-90))
                    .animation(.linear(duration: 0.2), value: fraction)
            }
            .frame(width: 22, height: 22)
        } else {
            ProgressView()
                .tint(.white)
        }
    }
}

/// A file as a card: its kind, its name, and a word under it (its size).
private struct FileCard: View {
    let name: String
    let under: String?
    let image: Bool

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: image ? "photo" : "doc.text")
                .foregroundStyle(.secondary)
            VStack(alignment: .leading, spacing: 2) {
                Text(name).font(.footnote).lineLimit(1).truncationMode(.middle)
                if let under { Text(under).font(.caption).foregroundStyle(.secondary) }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .frame(minWidth: 120, maxWidth: 220, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Color(uiColor: .secondarySystemFill)))
    }
}

/// What was sent with something said: its pictures, small, a tap showing
/// one big; its files as cards.
private struct SentFiles: View {
    let files: [ChatSent]
    let pictures: [String: URL]
    let thumbs: [String: UIImage]
    /// A file's path: what it holds, from the host.
    let open: (String) -> Void
    /// The pictures among them, shown big from the one tapped.
    let show: ([ChatSent], Int) -> Void
    @State private var visible = false

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(Array(files.enumerated()), id: \.offset) { _, file in
                    let local = file.path.flatMap { pictures[$0] }
                    let thumb = file.picture.flatMap { thumbs[$0] }
                    // The tile has a known size. Decode a local photo only when
                    // its strip is visible, even though the transcript is measured.
                    let picture = file.image ? chatPicture(thumb: thumb, local: visible ? local : nil, side: 480) : nil
                    if file.image, thumb != nil || local != nil {
                        Button {
                            if visible, picture == nil, let path = file.path {
                                open(path)
                                return
                            }
                            let shown = files.filter { $0.image && ($0.picture.flatMap { thumbs[$0] } != nil || $0.path.flatMap { pictures[$0] } != nil) }
                            show(shown, shown.firstIndex { $0 == file } ?? 0)
                        } label: {
                            Group {
                                if let picture {
                                    Image(uiImage: picture).resizable().scaledToFill()
                                } else if visible {
                                    FileCard(name: file.name, under: nil, image: true)
                                } else {
                                    Color.clear
                                }
                            }
                            .frame(width: 132, height: 132)
                            .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(file.name)
                    } else if let path = file.path {
                        // What it holds, from the host, on a tap.
                        Button { open(path) } label: {
                            FileCard(name: file.name, under: nil, image: file.image)
                        }
                        .buttonStyle(.plain)
                    } else {
                        FileCard(name: file.name, under: nil, image: file.image)
                    }
                }
            }
        }
        .defaultScrollAnchor(.trailing)
        .modifier(SaysSidewaysScroll())
        .onScrollVisibilityChange(threshold: 0.01) { visible = $0 }
    }
}

/// A picture to show: the phone's own copy when it sent it, else the
/// host's small one.
private func chatPicture(thumb: UIImage?, local: URL?, side: CGFloat) -> UIImage? {
    if let local, let image = UIImage(contentsOfFile: local.path) {
        return image.preparingThumbnail(of: CGSize(width: side, height: side)) ?? image
    }
    return thumb
}

extension ChatSent: Identifiable {
    var id: String { (path ?? "") + name + (picture ?? "") }
}

/// A small copy button: its symbol turns to a check for a moment once it
/// has copied.
struct CopyButton: View {
    let size: CGFloat
    let copy: () -> Void
    @State private var done = false

    var body: some View {
        Button {
            copy()
            done = true
            Task {
                try? await Task.sleep(for: .seconds(1.5))
                done = false
            }
        } label: {
            Image(systemName: done ? "checkmark" : "doc.on.doc")
                .font(.system(size: size, weight: .medium))
                .foregroundStyle(done ? AnyShapeStyle(Color.green) : AnyShapeStyle(.secondary))
                .contentTransition(.symbolEffect(.replace))
                .frame(width: size + 22, height: size + 22)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .sensoryFeedback(.success, trigger: done) { _, now in now }
        .accessibilityLabel(tr(done ? "copied" : "copy"))
    }
}

/// Pictures shown big together, as they were when one was tapped:
/// `looked` those a call looked at, whose whole ones the host is asked for.
private struct ShownPictures: Identifiable {
    let id = UUID()
    let pictures: [ChatSent]
    let start: Int
    let looked: Bool
}

/// One of the pictures shown big together, and what is had of it.
private struct PicturePage {
    let file: ChatSent
    let thumb: UIImage?
    /// The phone's own copy, when it sent it.
    let local: URL?
    /// The host's whole picture, once it came.
    var sharp: UIImage? = nil
    /// It could not be had: said so where it would be.
    var failed = false
}

/// Pictures over everything, each as large as it fits, a swipe going to
/// the one beside it. Two fingers zoom one, a double tap zooms in or back;
/// a tap puts them away. Share hands the one on show to another app (to
/// save it, or send it on). `onShown` hears of each the first time it is on
/// show.
private struct PictureView: View {
    let pages: [PicturePage]
    let onShown: (Int) -> Void
    let close: () -> Void
    /// The one on show.
    @State private var at: Int?
    /// A zoomed picture's drag moves it about, not to the next one.
    @State private var zoomed = false
    @State private var told: Set<Int> = []
    /// The phone's own copies, made ready once each: not again with each
    /// step of a pinch.
    @State private var owns: [Int: UIImage] = [:]

    init(pages: [PicturePage], start: Int = 0, onShown: @escaping (Int) -> Void = { _ in }, close: @escaping () -> Void) {
        self.pages = pages
        self.onShown = onShown
        self.close = close
        _at = State(initialValue: min(max(start, 0), max(pages.count - 1, 0)))
    }

    var body: some View {
        let current = min(max(at ?? 0, 0), max(pages.count - 1, 0))
        ZStack(alignment: .top) {
            Color.black.ignoresSafeArea()
            ScrollView(.horizontal) {
                LazyHStack(spacing: 0) {
                    ForEach(pages.indices, id: \.self) { i in
                        PicturePane(page: pages[i], own: owns[i], zoomed: { if i == current { zoomed = $0 } }, close: close)
                            .containerRelativeFrame([.horizontal, .vertical])
                            .id(i)
                            .onAppear {
                                if owns[i] == nil, pages[i].sharp == nil, let local = pages[i].local { owns[i] = chatPicture(thumb: nil, local: local, side: 2048) }
                            }
                    }
                }
                .scrollTargetLayout()
            }
            .scrollTargetBehavior(.paging)
            .scrollPosition(id: $at)
            .scrollIndicators(.hidden)
            .scrollDisabled(zoomed)
            .ignoresSafeArea()
            HStack {
                // The way out, where a page's is: a tap anywhere puts it
                // away too, but a button says so.
                Button(action: close) {
                    Image(systemName: "xmark")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 44, height: 44)
                        .glassBackground(in: .circle, interactive: true, fallback: overPicture)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(tr("close"))
                Spacer()
                if pages.count > 1 {
                    Text("\(current + 1) / \(pages.count)")
                        .font(.system(size: 15, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(.white.opacity(0.85))
                }
                Spacer()
                if let page = pages.indices.contains(current) ? pages[current] : nil, let picture = owns[current] ?? page.sharp ?? page.thumb {
                    // The phone's own file as it is, else the one shown.
                    Group {
                        if let local = page.local {
                            ShareLink(item: local, preview: SharePreview(page.file.name, image: Image(uiImage: picture))) { shareLabel }
                        } else {
                            ShareLink(item: Image(uiImage: picture), preview: SharePreview(page.file.name, image: Image(uiImage: picture))) { shareLabel }
                        }
                    }
                    .accessibilityLabel(tr("chat.share"))
                } else {
                    Color.clear.frame(width: 44, height: 44)
                }
            }
            .padding(12)
        }
        .onChange(of: current, initial: true) { _, now in
            if told.insert(now).inserted { onShown(now) }
        }
    }

    private var shareLabel: some View {
        Image(systemName: "square.and.arrow.up")
            .font(.system(size: 16, weight: .semibold))
            .foregroundStyle(.white)
            .frame(width: 44, height: 44)
            .glassBackground(in: .circle, interactive: true, fallback: overPicture)
    }

    /// The buttons' round before iOS 26, faint over the black page: a
    /// material there would be pale under their white symbols.
    private var overPicture: AnyShapeStyle {
        AnyShapeStyle(Color.white.opacity(0.16))
    }
}

/// One picture of `PictureView`, as large as it fits, zoomed by itself.
/// One finger on it at its size is left to the pages, to swipe on.
private struct PicturePane: View {
    let page: PicturePage
    let own: UIImage?
    let zoomed: (Bool) -> Void
    let close: () -> Void
    @State private var zoom: CGFloat = 1
    @GestureState private var pinch: CGFloat = 1
    @State private var offset: CGSize = .zero
    @GestureState private var drag: CGSize = .zero

    var body: some View {
        let picture = own ?? page.sharp ?? page.thumb
        let scale = max(1, min(zoom * pinch, 6))
        ZStack {
            if let picture {
                Image(uiImage: picture)
                    .resizable()
                    .scaledToFit()
                    .scaleEffect(scale)
                    .offset(x: offset.width + drag.width, y: offset.height + drag.height)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .gesture(gestures)
            } else {
                Group {
                    if page.failed {
                        Text(tr("chat.file.failed")).foregroundStyle(.white.opacity(0.8))
                    } else {
                        ProgressView().tint(.white)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .clipped()
        .contentShape(Rectangle())
        .onTapGesture(count: 2) {
            withAnimation(.snappy(duration: 0.25)) {
                if zoom > 1 {
                    zoom = 1
                    offset = .zero
                } else {
                    zoom = 2.5
                }
            }
        }
        .onTapGesture(perform: close)
        .onChange(of: zoom > 1) { _, now in zoomed(now) }
        .accessibilityAddTraits(.isButton)
        .accessibilityLabel(page.file.name)
    }

    /// Two fingers zoom it; once zoomed, one moves it about. At its size
    /// there is no drag of its own, which would hold the pages still.
    private var gestures: AnyGesture<Void> {
        let magnify = MagnifyGesture()
            .updating($pinch) { value, state, _ in state = value.magnification }
            .onEnded { value in
                zoom = max(1, min(zoom * value.magnification, 6))
                if zoom == 1 { offset = .zero }
            }
        guard zoom > 1 else { return AnyGesture(magnify.map { _ in }) }
        let move = DragGesture()
            .updating($drag) { value, state, _ in state = value.translation }
            .onEnded { value in
                offset = CGSize(width: offset.width + value.translation.width, height: offset.height + value.translation.height)
            }
        return AnyGesture(magnify.simultaneously(with: move).map { _ in })
    }
}

/// The pictures a call looked at, small under its line, each as wide as
/// its shape: a tap shows one big.
private struct ToolPictures: View {
    let pictures: [ChatSent]
    let thumbs: [String: UIImage]
    /// Those to be had, shown big from the one tapped.
    let show: ([ChatSent], Int) -> Void

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(Array(pictures.enumerated()), id: \.offset) { _, picture in
                    let thumb = picture.picture.flatMap { thumbs[$0] }
                    let ratio = thumb.map { min(max($0.size.width / max($0.size.height, 1), 0.5), 2.2) } ?? 1.4
                    Button {
                        let open = pictures.filter { $0.path != nil || $0.picture.flatMap { thumbs[$0] } != nil }
                        show(open, open.firstIndex { $0 == picture } ?? 0)
                    } label: {
                        ZStack {
                            Color.secondary.opacity(0.12)
                            if let thumb {
                                Image(uiImage: thumb)
                                    .resizable()
                                    .scaledToFill()
                            } else {
                                Image(systemName: "photo")
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .frame(width: 104 * ratio, height: 104)
                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .disabled(thumb == nil && picture.path == nil)
                    .accessibilityLabel(picture.name)
                }
            }
        }
        .modifier(SaysSidewaysScroll())
    }
}

/// A file the chat named, or one of the files page's, risen from the bottom:
/// its name, size and place over it, then what it holds -- code coloured,
/// Markdown laid out, a picture (a tap shows it big) -- or why not
/// (`refused`, while there is no `file`). What came of it before shows while
/// it is asked for again.
struct FileSheet: View {
    let path: String
    let file: ChatShownFile?
    let refused: String?
    /// How much of it is here, where that is known.
    var progress: Double?
    /// The file itself, on this device, which a picture shown big is shared
    /// as; and that it is shown so.
    var original: URL?
    var onBig: (() -> Void)?
    /// What can be done with it, under it.
    var foot: AnyView?
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var scheme
    @State private var big = false

    var body: some View {
        NavigationStack {
            Group {
                if let file, let foot {
                    shown(file).glassBar(edge: .bottom, spacing: 0, fading: Color(uiColor: .systemBackground)) { foot }
                } else if let file {
                    shown(file)
                } else if let refused {
                    waiting(refused, busy: false)
                } else {
                    waiting(tr("chat.file.loading") + (progress.map { " \(Int($0 * 100))%" } ?? ""), busy: true)
                }
            }
            .safeAreaInset(edge: .top, spacing: 0) {
                Text([file.flatMap { $0.kind == "none" ? nil : $0.size }, legible(path)].compactMap { $0 }.joined(separator: " · "))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .padding(.horizontal, 20)
                    .padding(.bottom, 8)
                    .frame(maxWidth: .infinity)
            }
            // One of a Windows computer's may have no slash.
            .navigationTitle(legible(file?.name ?? path.split(separator: path.contains("/") ? "/" : "\\").last.map(String.init) ?? path))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button { UIPasteboard.general.string = path } label: { Image(systemName: "doc.on.doc") }
                        .accessibilityLabel(tr("chat.file.copy_path"))
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button(tr("done")) { dismiss() }
                }
            }
        }
        .presentationDetents([.large])
        .presentationDragIndicator(.visible)
        .fullScreenCover(isPresented: $big) {
            if let file, let image = file.image {
                PictureView(pages: [PicturePage(file: ChatSent(name: file.name, image: true, picture: nil, path: path), thumb: nil, local: original, sharp: image)]) { big = false }
            }
        }
    }

    @ViewBuilder
    private func shown(_ file: ChatShownFile) -> some View {
        switch file.kind {
        case "picture" where file.image != nil:
            ScrollView {
                Image(uiImage: file.image!)
                    .resizable()
                    .scaledToFit()
                    .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .padding(16)
                    .onTapGesture {
                        onBig?()
                        big = true
                    }
                    .accessibilityAddTraits(.isButton)
            }
        case "markdown":
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if let note = file.note { noteText(note) }
                    MarkdownBlocks(blocks: file.blocks)
                        .textSelection(.enabled)
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 14)
            }
        case "code":
            CodeLines(file: file, dark: scheme == .dark)
        default:
            waiting(file.note ?? tr("chat.file.failed"), busy: false)
        }
    }

    private func noteText(_ text: String) -> some View {
        Text(text).font(.footnote).foregroundStyle(.secondary)
    }

    private func waiting(_ words: String, busy: Bool) -> some View {
        VStack(spacing: 12) {
            if busy { ProgressView() }
            Text(words)
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 24)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .padding(.top, 48)
    }
}

/// A file's code, a line each, numbered in a gutter, long lines wrapped
/// under their start, coloured as the host told.
private struct CodeLines: View {
    let file: ChatShownFile
    let dark: Bool

    var body: some View {
        let gutter = CGFloat(String(file.lines.count).count) * 8 + 6
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                if let note = file.note {
                    Text(note).font(.footnote).foregroundStyle(.secondary).padding(.horizontal, 16).padding(.vertical, 6)
                }
                ForEach(Array(file.lines.enumerated()), id: \.offset) { n, runs in
                    HStack(alignment: .firstTextBaseline, spacing: 10) {
                        Text("\(n + 1)")
                            .font(.system(size: 12, design: .monospaced))
                            .foregroundStyle(.secondary.opacity(0.6))
                            .frame(width: gutter, alignment: .trailing)
                        Text(line(runs))
                            .font(.system(size: 12.5, design: .monospaced))
                            .fixedSize(horizontal: false, vertical: true)
                        Spacer(minLength: 0)
                    }
                    .padding(.trailing, 12)
                    .padding(.vertical, 1)
                }
            }
            .padding(.vertical, 10)
            .textSelection(.enabled)
        }
    }

    private func line(_ runs: [ChatCodeRun]) -> AttributedString {
        var out = AttributedString()
        for run in runs {
            var piece = AttributedString(run.t)
            if let colour = codeColour(run.k, dark: dark) { piece.foregroundColor = colour }
            if run.k == "comment" { piece.font = .system(size: 12.5, design: .monospaced).italic() }
            out.append(piece)
        }
        return out
    }
}

/// The colour of a run of code by what it is, as Xcode's default themes
/// colour it; none for what keeps the text's own.
private func codeColour(_ kind: String?, dark: Bool) -> Color? {
    func rgb(_ hex: UInt32) -> Color {
        Color(red: Double((hex >> 16) & 0xFF) / 255, green: Double((hex >> 8) & 0xFF) / 255, blue: Double(hex & 0xFF) / 255)
    }
    switch kind {
    case "keyword": return rgb(dark ? 0xFF7AB2 : 0xAD3DA4)
    case "string": return rgb(dark ? 0xFF8170 : 0xC41A16)
    case "comment": return rgb(dark ? 0x7F8C98 : 0x5D6C79)
    case "number", "constant": return rgb(dark ? 0xD9C97C : 0x1C00CF)
    case "function", "constructor": return rgb(dark ? 0x67B7A4 : 0x326D74)
    case "type", "module": return rgb(dark ? 0x5DD8FF : 0x0B4F79)
    case "property", "attribute", "label", "tag": return rgb(dark ? 0xA167E6 : 0x6C36A9)
    default: return nil
    }
}

/// A keyboard's Return as the keyboard itself reports it going down:
/// what tells a Return typed from a line break pasted, or put in by the
/// screen's keyboard, which reports nothing here.
enum KeyboardReturn {
    private static var downAt: TimeInterval = -1
    private static var shifted = false
    private static var watching = false

    /// Watch the keyboard there is, and any connected later.
    static func watch() {
        guard !watching else { return }
        watching = true
        hook(GCKeyboard.coalesced)
        NotificationCenter.default.addObserver(forName: .GCKeyboardDidConnect, object: nil, queue: .main) { note in
            hook(note.object as? GCKeyboard)
        }
    }

    private static func hook(_ keyboard: GCKeyboard?) {
        keyboard?.keyboardInput?.keyChangedHandler = { input, _, key, pressed in
            guard pressed, key == .returnOrEnter || key == .keypadEnter else { return }
            downAt = ProcessInfo.processInfo.systemUptime
            shifted = [GCKeyCode.leftShift, .rightShift].contains { input.button(forKeyCode: $0)?.isPressed == true }
        }
    }

    /// Whether Shift was down with a Return that went down just now; nil
    /// when none did. Taken once.
    static func take() -> Bool? {
        guard downAt >= 0, ProcessInfo.processInfo.systemUptime - downAt < 0.5 else { return nil }
        downAt = -1
        return shifted
    }
}

/// A word coming onto a picker's wheel, or going off it: tilted and below
/// the middle as it comes, above as it goes, blurred and faded at either
/// end. Only while it moves: in place the blur is 0, which draws nothing
/// more, so a word at rest costs what plain text costs.
private struct WheelTransition: Transition {
    func body(content: Content, phase: TransitionPhase) -> some View {
        let side: Double = phase == .willAppear ? 1 : phase == .didDisappear ? -1 : 0
        content
            .rotation3DEffect(.degrees(-62 * side), axis: (x: 1, y: 0, z: 0), perspective: 0.6)
            .offset(y: 11 * side)
            .blur(radius: 3.5 * abs(side))
            .opacity(phase.isIdentity ? 1 : 0)
    }
}

/// While it works: a word for it, the next one every few seconds (`words`)
/// rolling in as on a picker's wheel, each in its colour in turn (the
/// text's, orange, blue); how long it has been at it at the end.
/// Without words -- while it reconnects -- what it is doing, by dots.
private struct BusyLine: View {
    let text: String
    var words: [String] = []
    let since: Int64?
    @Environment(\.accessibilityReduceMotion) private var still
    @State private var visible = false

    /// How long each word is said.
    private static let wordFor: Double = 4
    private static let dotInterval: TimeInterval = 0.4
    /// Each word's two colours, across it, in turn: sunset, sea, mint,
    /// berry, dusk. The system's own, so each fits a light page and a
    /// dark one.
    private static let gradients: [[Color]] = [
        [.orange, .pink],
        [.blue, .cyan],
        [.green, .teal],
        [.purple, .pink],
        [.indigo, .purple],
    ]

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if !visible || (still && since == nil) {
                line(at: .now)
            } else {
                // Only the dots and elapsed time need SwiftUI updates.
                TimelineView(.periodic(from: Date(timeIntervalSince1970: 0), by: words.isEmpty && !still ? Self.dotInterval : 1)) {
                    line(at: $0.date)
                }
            }
        }
        .onScrollVisibilityChange(threshold: 0.01) { visible = $0 }
    }

    @ViewBuilder
    private func line(at date: Date) -> some View {
        if words.isEmpty { dotted(date) } else { playful(date) }
    }

    @ViewBuilder
    private func playful(_ date: Date) -> some View {
        let now = date.timeIntervalSince1970
        // Counted from when it started, so that each turn starts on a
        // word of its own and keeps to its order.
        let start = since.map(Double.init) ?? 0
        let elapsed = max(0, now - start)
        let step = Int(elapsed / Self.wordFor)
        let first = Int((since ?? 0) % Int64(words.count))
        let turn = still ? 0 : step
        let word = words[(first + turn) % words.count]
        HStack(spacing: 6) {
            // The next word rolls in whole, as on a picker's wheel: up from
            // below, turning towards the eye, as the last one turns away
            // above; and its colours with it. The slot it rolls through is the
            // line's own height.
            ZStack(alignment: .leading) {
                Text(word + "…")
                    .font(.subheadline.weight(.medium))
                    .lineLimit(1)
                    .fixedSize()
                    .busyHighlight(visible && !still, opacity: 0.6)
                    .foregroundStyle(Self.gradient(of: turn))
                    .id(word)
                    .transition(WheelTransition())
            }
            .animation(still ? nil : .smooth(duration: 0.5), value: word)
            .clipped()
            Spacer(minLength: 8)
            if since != nil {
                Text(Self.clock(Int(elapsed)))
                    .font(.subheadline.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
        }
    }

    /// The `turn`th word's colours, from its start to its end.
    private static func gradient(of turn: Int) -> LinearGradient {
        let colors = gradients[((turn % gradients.count) + gradients.count) % gradients.count]
        return LinearGradient(colors: colors, startPoint: .leading, endPoint: .trailing)
    }

    /// "0:42", "12:05", "1:02:03".
    private static func clock(_ secs: Int) -> String {
        let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60)
        return h > 0 ? String(format: "%d:%02d:%02d", h, m, s) : String(format: "%d:%02d", m, s)
    }

    @ViewBuilder
    private func dotted(_ date: Date) -> some View {
        // A scheduled date may fall a fraction of a millisecond either side of its tick.
        let lit = still ? 0 : Int((date.timeIntervalSince1970 / Self.dotInterval).rounded()) % 3
        HStack(spacing: 9) {
            HStack(spacing: 4) {
                ForEach(0..<3, id: \.self) { i in
                    Circle()
                        .fill(Color.secondary.opacity(i == lit ? 0.9 : 0.35))
                        .frame(width: 6, height: 6)
                }
            }
            Text(said(at: date))
                .font(.subheadline)
                .lineLimit(1)
                .busyHighlight(visible && !still, opacity: 0.75)
                .foregroundStyle(.secondary)
        }
    }

    private func said(at date: Date) -> String {
        guard let since else { return text }
        let secs = max(0, Int64(date.timeIntervalSince1970) - since)
        return "\(text) · \(tr("chat.secs", Int(secs)))"
    }
}

private extension View {
    func busyHighlight(_ active: Bool, opacity: Double) -> some View {
        overlay {
            if active {
                BusyHighlight()
                    .opacity(opacity)
                    .mask { self.foregroundStyle(.white) }
                    .allowsHitTesting(false)
                    .accessibilityHidden(true)
            }
        }
    }
}

/// SwiftUI supplies the glyph mask. Core Animation only moves the light.
private struct BusyHighlight: UIViewRepresentable {
    func makeUIView(context: Context) -> BandView { BandView() }
    func updateUIView(_ view: BandView, context: Context) {}

    final class BandView: UIView {
        private let band = CAGradientLayer()

        override init(frame: CGRect) {
            super.init(frame: frame)
            band.colors = [UIColor.clear.cgColor, UIColor.white.cgColor, UIColor.clear.cgColor]
            band.startPoint = CGPoint(x: 0, y: 0.5)
            band.endPoint = CGPoint(x: 1, y: 0.5)
            isOpaque = false
            clipsToBounds = true
            isUserInteractionEnabled = false
            layer.addSublayer(band)
        }

        required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if window == nil { band.removeAnimation(forKey: "sweep") }
            else { setNeedsLayout() }
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            guard window != nil, bounds.width > 0 else { return }
            let frame = CGRect(x: -0.6 * bounds.width, y: 0, width: 0.5 * bounds.width, height: bounds.height)
            guard band.frame != frame || band.animation(forKey: "sweep") == nil else { return }
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            band.frame = frame
            let sweep = CABasicAnimation(keyPath: "transform.translation.x")
            sweep.fromValue = 0
            sweep.toValue = 1.8 * bounds.width
            sweep.duration = 1.8
            sweep.repeatCount = .infinity
            band.add(sweep, forKey: "sweep")
            CATransaction.commit()
        }
    }
}

/// The agent's sub-tasks, at the very end of the chat: the one line the
/// Agents panel folds them into, which raises every one of them
/// (`SubtasksSheet`).
private struct SubtasksLine: View {
    let summary: String
    let open: () -> Void

    var body: some View {
        Button(action: open) {
            HStack(spacing: 6) {
                Text(summary)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                DesktopIcon(name: "chevron-right", size: 12)
                    .foregroundColor(.secondary)
                Spacer(minLength: 0)
            }
            .frame(minHeight: 32)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

/// Every sub-task of the agent, risen from the bottom as the models are:
/// each with its mark, as they go. Asked of the core as it opens and as
/// the agents change, not at every redraw.
private struct SubtasksSheet: View {
    let model: TerminalModel
    let pane: Int
    @State private var summary = ""
    @State private var subtasks: [AgentSubtask] = []

    var body: some View {
        NavigationStack {
            List {
                ForEach(Array(subtasks.enumerated()), id: \.offset) { _, sub in
                    HStack(spacing: 10) {
                        ThreadMark(status: RightPanel.status(sub.state), dot: "Open", size: 9)
                        Text(filling: sub.label, style: .body)
                            .lineLimit(2)
                    }
                }
            }
            .navigationTitle(summary)
            .navigationBarTitleDisplayMode(.inline)
        }
        .onReceive(model.$agents) { agents in load(agents) }
    }

    private func load(_ agents: AgentsView?) {
        summary = agents?.rows.first { $0.pane == pane }?.subtasks_summary ?? ""
        let listed = model.core.view(name: "subtasks:\(pane)")
        subtasks = (try? JSONDecoder().decode([AgentSubtask].self, from: Data(listed.utf8))) ?? []
    }
}

/// What the agent did, folded into one line that opens on a tap; the
/// pictures it looked at small under it.
private struct FoldView: View {
    let fold: ChatFold
    let thumbs: [String: UIImage]
    /// Pictures it looked at, shown big from the one tapped.
    let show: ([ChatSent], Int) -> Void
    /// A file it names, shown in the sheet.
    let openFile: (String) -> Void
    let toggle: () -> Void
    /// Turned at the tap, before the core's view comes back with what
    /// opens; following that view when it says otherwise.
    @State private var turned: Bool?

    private var open: Bool { turned ?? fold.open }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button {
                turned = !open
                toggle()
            } label: {
                HStack(spacing: 7) {
                    if fold.state == "running" {
                        ProgressView().controlSize(.mini)
                    } else {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 11, weight: .semibold))
                            .rotationEffect(.degrees(open ? 90 : 0))
                            .animation(.snappy(duration: 0.2), value: open)
                            .frame(width: 12)
                    }
                    Image(systemName: symbol)
                        .font(.system(size: 13))
                    Text(filling: fold.label, style: .subheadline)
                        .font(.subheadline)
                        .lineLimit(open && fold.icon == "note" ? nil : 1)
                        .fixedSize(horizontal: false, vertical: true)
                    if let added = fold.added, added > 0 {
                        Text("+\(added)").font(.footnote).foregroundStyle(ChatColors.added)
                    }
                    if let removed = fold.removed, removed > 0 {
                        Text("−\(removed)").font(.footnote).foregroundStyle(ChatColors.removed)
                    }
                    switch fold.state {
                    case "failed": Text(fold.badge ?? "✕").font(.caption).foregroundStyle(ChatColors.removed)
                    case "declined": Text(fold.badge ?? "").font(.caption).foregroundStyle(ChatColors.waiting)
                    case "done" where fold.icon == "run":
                        Image(systemName: "checkmark").font(.caption2.weight(.bold)).foregroundStyle(ChatColors.added)
                    default: EmptyView()
                    }
                }
                .foregroundStyle(.secondary)
                .frame(minHeight: 26, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(!fold.can_open)
            if let pictures = fold.pictures, !pictures.isEmpty {
                ToolPictures(pictures: pictures, thumbs: thumbs, show: show)
                    .padding(.leading, 20)
                    .padding(.vertical, 2)
            }
            if fold.open, let body = fold.body {
                FoldBodyView(shown: body, open: openFile)
                    .padding(.leading, 20)
            }
        }
        .clipped()
        // A long thought changes the transcript height in one layout pass.
        .animation(nil, value: fold.open)
        .onChange(of: fold.open) { turned = nil }
    }

    private var symbol: String { foldSymbol(fold.icon) }
}

private func foldSymbol(_ icon: String) -> String {
    switch icon {
    case "think": return "lightbulb"
    case "look": return "doc.text"
    case "run": return "terminal"
    case "edit": return "pencil"
    case "group": return "square.stack"
    // Something other than the person put in the conversation: a report.
    case "note": return "scroll"
    default: return "wrench.and.screwdriver"
    }
}

/// Work done between two things said, as one line; open, its folds;
/// closed, their pictures small under it.
private struct GroupView: View {
    let group: ChatGroup
    let thumbs: [String: UIImage]
    let show: ([ChatSent], Int) -> Void
    let openFile: (String) -> Void
    let toggle: () -> Void
    let toggleFold: (String) -> Void
    /// Turned at the tap, before the core's view comes back.
    @State private var turned: Bool?

    private var open: Bool { turned ?? group.open }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button {
                turned = !open
                toggle()
            } label: {
                HStack(spacing: 7) {
                    if group.state == "running" {
                        ProgressView().controlSize(.mini)
                    } else {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 11, weight: .semibold))
                            .rotationEffect(.degrees(open ? 90 : 0))
                            .animation(.snappy(duration: 0.2), value: open)
                            .frame(width: 12)
                    }
                    Image(systemName: foldSymbol(group.icon))
                        .font(.system(size: 13))
                    Text(filling: group.label, style: .subheadline)
                        .font(.subheadline)
                        .lineLimit(1)
                    if let added = group.added, added > 0 {
                        Text("+\(added)").font(.footnote).foregroundStyle(ChatColors.added)
                    }
                    if let removed = group.removed, removed > 0 {
                        Text("−\(removed)").font(.footnote).foregroundStyle(ChatColors.removed)
                    }
                    if let badge = group.badge {
                        Text(badge).font(.caption)
                            .foregroundStyle(group.state == "declined" ? ChatColors.waiting : ChatColors.removed)
                    }
                }
                .foregroundStyle(.secondary)
                .frame(minHeight: 26, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if !group.open, let pictures = group.pictures, !pictures.isEmpty {
                ToolPictures(pictures: pictures, thumbs: thumbs, show: show)
                    .padding(.leading, 20)
                    .padding(.vertical, 2)
            }
            if group.open {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(group.rows) { row in
                        if case let .fold(fold) = row {
                            FoldView(fold: fold, thumbs: thumbs, show: show, openFile: openFile) { toggleFold(fold.id) }
                        }
                    }
                }
                .padding(.leading, 20)
            }
        }
        .clipped()
        .animation(nil, value: group.open)
        .onChange(of: group.open) { turned = nil }
    }
}

private enum ChatColors {
    static let added = Color(red: 0.19, green: 0.82, blue: 0.35)
    static let removed = Color(red: 1.0, green: 0.41, blue: 0.38)
    static let waiting = Color(red: 1.0, green: 0.62, blue: 0.04)
}

private struct FoldBodyView: View {
    let shown: FoldBody
    /// A file a line names, shown in the sheet.
    var open: (String) -> Void = { _ in }
    @Environment(\.colorScheme) private var scheme
    /// Output, lists and diffs grow with the chat's text; the boxes
    /// around them do not.
    @Environment(\.chatTextScale) private var scale

    var body: some View {
        switch shown {
        case let .blocks(blocks):
            MarkdownBlocks(blocks: blocks, copies: false).foregroundStyle(.secondary)
        case let .output(text):
            ScrollView(.horizontal, showsIndicators: false) {
                Text(filling: text, size: 12 * scale)
                    .font(.system(size: 12 * scale, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .fixedSize()
                    .textSelection(.enabled)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
            }
            .modifier(SaysSidewaysScroll())
            .background(codeGround, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        case let .list(lines, paths):
            VStack(alignment: .leading, spacing: 2) {
                ForEach(Array(lines.enumerated()), id: \.offset) { n, line in
                    // A file read opens on a tap; a search or a folder does not.
                    let path = n < paths.count ? paths[n] : ""
                    if path.isEmpty {
                        Text(filling: line, size: 12.5 * scale)
                            .font(.system(size: 12.5 * scale, design: .monospaced))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    } else {
                        Button { open(path) } label: {
                            Text(filling: line, size: 12.5 * scale)
                                .font(.system(size: 12.5 * scale, design: .monospaced))
                                .foregroundStyle(.tint)
                                .lineLimit(1)
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
        case let .diff(files):
            VStack(alignment: .leading, spacing: 8) {
                ForEach(files, id: \.self) { file in
                    VStack(alignment: .leading, spacing: 0) {
                        // The file as it is now, on a tap.
                        Button { open(file.path) } label: {
                            HStack(spacing: 6) {
                                Text(filling: file.path, size: 11.5 * scale)
                                    .font(.system(size: 11.5 * scale, design: .monospaced))
                                    .lineLimit(1)
                                Image(systemName: "eye")
                                    .font(.system(size: 11))
                                    .opacity(0.7)
                            }
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        ScrollView(.horizontal, showsIndicators: false) {
                            VStack(alignment: .leading, spacing: 0) {
                                ForEach(Array(file.lines.enumerated()), id: \.offset) { _, line in
                                    diffLine(line)
                                }
                            }
                        }
                        .modifier(SaysSidewaysScroll())
                    }
                    .background(codeGround, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                }
            }
        }
    }

    private var codeGround: Color {
        scheme == .dark ? Color(red: 0.09, green: 0.094, blue: 0.106) : Color(red: 0.95, green: 0.95, blue: 0.96)
    }

    private func diffLine(_ line: DiffLine) -> some View {
        let (ground, ink, mark): (Color, Color, String) = switch line.t {
        case "add": (ChatColors.added.opacity(0.14), scheme == .dark ? Color(red: 0.75, green: 0.97, blue: 0.80) : Color(red: 0.08, green: 0.41, blue: 0.18), "+ ")
        case "del": (ChatColors.removed.opacity(0.14), scheme == .dark ? Color(red: 1.0, green: 0.77, blue: 0.75) : Color(red: 0.62, green: 0.11, blue: 0.09), "- ")
        case "hunk": (.clear, Color(red: 0.5, green: 0.55, blue: 1.0), "")
        default: (.clear, .secondary, "  ")
        }
        return Text(filling: mark + line.s, size: 11.5 * scale)
            .font(.system(size: 11.5 * scale, design: .monospaced))
            .foregroundStyle(ink)
            .fixedSize()
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 10)
            .background(ground)
    }
}

/// A table as a phone shows one: the header bold, a thin line under each
/// row, each column as wide as its widest cell (a longer one wraps), the
/// whole sliding sideways when wider than the screen.
private struct TableBlock: View {
    let align: [String]
    let head: [[MdSpan]]
    let rows: [[[MdSpan]]]
    /// Told how tall its rows are, each time they are laid out.
    var onRows: (([CGFloat]) -> Void)? = nil
    @Environment(\.chatTextScale) private var scale

    var body: some View {
        let columns = max(head.count, rows.map(\.count).max() ?? 0)
        let all = [head] + rows
        ScrollView(.horizontal, showsIndicators: false) {
            TableLayout(columns: columns, widest: 240, onRows: onRows) {
                ForEach(0..<(all.count * columns), id: \.self) { at in
                    let (r, c) = (at / columns, at % columns)
                    cell(c < all[r].count ? all[r][c] : [], column: c, row: r, last: r == all.count - 1)
                }
            }
        }
        .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
        .modifier(SaysSidewaysScroll())
    }

    private func cell(_ spans: [MdSpan], column: Int, row: Int, last: Bool) -> some View {
        let lines = column < align.count ? align[column] : "none"
        let (frame, text): (Alignment, TextAlignment) = switch lines {
        case "center": (.top, .center)
        case "right": (.topTrailing, .trailing)
        default: (.topLeading, .leading)
        }
        return Text(MarkdownBlocks.attributed(spans, size: 14.5 * scale, weight: row == 0 ? .semibold : .regular))
            .lineSpacing(2)
            .multilineTextAlignment(text)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: frame)
            .overlay(alignment: .bottom) {
                if !last {
                    Rectangle()
                        .fill(Color.primary.opacity(row == 0 ? 0.22 : 0.1))
                        .frame(height: row == 0 ? 1 : 0.5)
                }
            }
    }
}

/// A table's cells, row by row: each column as wide as its widest cell up
/// to `widest` (past which a cell wraps), each row as tall as its tallest.
private struct TableLayout: Layout {
    let columns: Int
    let widest: CGFloat
    var onRows: (([CGFloat]) -> Void)? = nil

    struct Measure {
        var widths: [CGFloat] = []
        var heights: [CGFloat] = []
    }

    private func measure(_ subviews: Subviews) -> Measure {
        guard columns > 0 else { return Measure() }
        var widths = Array(repeating: CGFloat(0), count: columns)
        for (i, view) in subviews.enumerated() {
            widths[i % columns] = max(widths[i % columns], min(view.sizeThatFits(.unspecified).width, widest))
        }
        var heights = Array(repeating: CGFloat(0), count: (subviews.count + columns - 1) / columns)
        for (i, view) in subviews.enumerated() {
            let height = view.sizeThatFits(ProposedViewSize(width: widths[i % columns], height: nil)).height
            heights[i / columns] = max(heights[i / columns], height)
        }
        return Measure(widths: widths, heights: heights)
    }

    func makeCache(subviews: Subviews) -> Measure { measure(subviews) }

    func updateCache(_ cache: inout Measure, subviews: Subviews) { cache = measure(subviews) }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout Measure) -> CGSize {
        CGSize(width: cache.widths.reduce(0, +), height: cache.heights.reduce(0, +))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout Measure) {
        onRows?(cache.heights)
        var y = bounds.minY
        for r in cache.heights.indices {
            var x = bounds.minX
            for c in 0..<columns {
                let i = r * columns + c
                guard i < subviews.count else { break }
                subviews[i].place(
                    at: CGPoint(x: x, y: y), anchor: .topLeading,
                    proposal: ProposedViewSize(width: cache.widths[c], height: cache.heights[r])
                )
                x += cache.widths[c]
            }
            y += cache.heights[r]
        }
    }
}

/// Keep the marker and all inline runs in one selectable text layout.
private struct SelectableListItem: UIViewRepresentable, Equatable {
    let mark: String
    let spans: [MdSpan]
    let size: CGFloat
    let secondary: Bool

    let gestures: ChatGestureState

    final class Coordinator: NSObject, UITextViewDelegate {
        var item: SelectableListItem?
        func textViewDidChangeSelection(_ textView: UITextView) {
            item?.gestures.selectionChanged(in: textView)
        }
    }
    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> UITextView {
        let view = UITextView()
        view.delegate = context.coordinator
        view.isEditable = false
        view.isSelectable = true
        view.isScrollEnabled = false
        view.backgroundColor = .clear
        view.textContainerInset = .zero
        view.textContainer.lineFragmentPadding = 0
        view.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        return view
    }

    func updateUIView(_ view: UITextView, context: Context) {
        guard context.coordinator.item != self else { return }
        context.coordinator.item = self
        let base = UIFont.systemFont(ofSize: size)
        let paragraph = NSMutableParagraphStyle()
        paragraph.lineSpacing = 4
        paragraph.headIndent = max(16, ceil((mark as NSString).size(withAttributes: [.font: base]).width)) + 6
        paragraph.tabStops = [NSTextTab(textAlignment: .natural, location: paragraph.headIndent)]
        let result = NSMutableAttributedString(string: mark + "\t", attributes: [
            .font: base, .foregroundColor: UIColor.secondaryLabel.withAlphaComponent(0.8),
        ])
        for span in spans {
            let weight: UIFont.Weight = span.bold == true ? .semibold : .regular
            var font = span.code == true ? UIFont.monospacedSystemFont(ofSize: size - 2, weight: weight)
                                        : UIFont.systemFont(ofSize: size, weight: weight)
            if span.italic == true, let italic = font.fontDescriptor.withSymbolicTraits(font.fontDescriptor.symbolicTraits.union(.traitItalic)) {
                font = UIFont(descriptor: italic, size: font.pointSize)
            }
            var attributes: [NSAttributedString.Key: Any] = [
                .font: font, .foregroundColor: secondary ? UIColor.secondaryLabel : UIColor.label,
            ]
            if span.code == true { attributes[.backgroundColor] = UIColor.label.withAlphaComponent(0.08) }
            if span.strike == true { attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
            if let link = span.link, let url = URL(string: link) { attributes[.link] = url }
            let piece = NSMutableAttributedString(string: span.text, attributes: attributes)
            piece.setSymbolsFont(size: font.pointSize, on: PhoneGlyphs.runs(in: span.text), of: span.text)
            result.append(piece)
        }
        result.addAttribute(.paragraphStyle, value: paragraph, range: NSRange(location: 0, length: result.length))
        // Appending streamed words or changing the font must keep a selection
        // over the same characters. A replacement elsewhere can invalidate it.
        let range = view.selectedRange
        let previous = view.attributedText
        view.attributedText = result
        if let previous, range.location != NSNotFound, range.length > 0, NSMaxRange(range) <= min(previous.length, result.length),
           (previous.string as NSString).substring(with: range) == (result.string as NSString).substring(with: range) {
            view.selectedRange = range
        }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: UITextView, context: Context) -> CGSize? {
        guard let width = proposal.width, width.isFinite, width > 0 else { return nil }
        return CGSize(width: width, height: ceil(uiView.sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude)).height))
    }
}

/// Markdown's blocks as text views. In a reply coming in a line at a time
/// (`LineMarks`), each says where its lines are.
struct MarkdownBlocks: View, Equatable {
    let blocks: [MdBlock]
    /// Code blocks carry a copy button (what the agent said, not a fold's).
    var copies = true
    @Environment(\.colorScheme) private var scheme
    @Environment(\.chatGestures) private var chatGestures
    @Environment(\.chatTextScale) private var scale
    @Environment(\.lineMarks) private var marks

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.copies == rhs.copies && lhs.blocks == rhs.blocks
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { at, block in
                blockView(block, at: at)
            }
        }
    }

    @ViewBuilder
    private func blockView(_ block: MdBlock, at: Int) -> some View {
        let first = at == 0
        switch block {
        case let .para(spans):
            Text(Self.attributed(spans, size: 16 * scale))
                .lineSpacing(4)
                .fixedSize(horizontal: false, vertical: true)
                .lineMark(at, font: .systemFont(ofSize: 16 * scale), spacing: 4)
        case let .heading(level, spans):
            let size = (level == 1 ? 20 : level == 2 ? 18 : 16.5) * scale
            Text(Self.attributed(spans, size: size, weight: .semibold))
                .lineSpacing(3)
                .fixedSize(horizontal: false, vertical: true)
                .lineMark(at, font: .systemFont(ofSize: size, weight: .semibold), spacing: 3)
                .padding(.top, !first && level <= 2 ? 6 : 0)
        case let .item(depth, mark, spans):
            SelectableListItem(mark: mark, spans: spans, size: 16 * scale, secondary: !copies, gestures: chatGestures)
                .textSelection(.disabled) // The text view owns its selection and edit menu.
                .lineMark(at, font: .systemFont(ofSize: 16 * scale), spacing: 4)
                .padding(.leading, CGFloat(depth) * 18)
        case let .quote(spans):
            HStack(spacing: 12) {
                Capsule().fill(Color.secondary.opacity(0.3)).frame(width: 3)
                Text(Self.attributed(spans, size: 16 * scale))
                    .lineSpacing(4)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .lineMark(at, font: .systemFont(ofSize: 16 * scale), spacing: 4)
            }
            .fixedSize(horizontal: false, vertical: true)
        case let .code(lang, text):
            let named = !lang.trimmingCharacters(in: .whitespaces).isEmpty
            VStack(alignment: .leading, spacing: copies ? 0 : 4) {
                // Its language, and a way to copy it whole.
                if named || copies {
                    HStack(spacing: 0) {
                        Text(lang)
                            .font(.system(size: 11.5 * scale))
                            .foregroundStyle(.secondary)
                        Spacer(minLength: 0)
                        if copies {
                            CopyButton(size: 12) { UIPasteboard.general.string = text }
                        }
                    }
                    .padding(.leading, 12)
                    .padding(.trailing, 2)
                    .padding(.top, copies ? 0 : 8)
                }
                ScrollView(.horizontal, showsIndicators: false) {
                    Text(filling: text, size: 13 * scale)
                        .font(.system(size: 13 * scale, design: .monospaced))
                        .lineSpacing(2)
                        .fixedSize()
                        .lineMark(at, font: .monospacedSystemFont(ofSize: 13 * scale, weight: .regular), spacing: 2)
                        .padding(.horizontal, 12)
                        .padding(.top, named || copies ? 0 : 10)
                        .padding(.bottom, 10)
                }
                .onScrollPhaseChange { _, phase in chatGestures.scrollingSideways = phase != .idle }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                scheme == .dark ? Color(red: 0.09, green: 0.094, blue: 0.106) : Color(red: 0.95, green: 0.95, blue: 0.96),
                in: RoundedRectangle(cornerRadius: 12, style: .continuous)
            )
        case .rule:
            Divider()
        case let .table(align, head, rows):
            // A reply coming in a line at a time takes it a row at a time.
            TableBlock(align: align, head: head, rows: rows, onRows: marks.map { marks in { marks.rows(at, $0) } })
                .modifier(LineMarking(key: at))
        }
    }

    static func attributed(_ spans: [MdSpan], size: CGFloat, weight: Font.Weight = .regular) -> AttributedString {
        var out = AttributedString()
        for span in spans {
            var piece = AttributedString(span.text)
            var font: Font = span.code == true ? .system(size: size - 2, design: .monospaced) : .system(size: size)
            font = font.weight(span.bold == true ? .semibold : weight)
            if span.italic == true { font = font.italic() }
            piece.font = font
            piece.setFont(PhoneGlyphs.font(size: span.code == true ? size - 2 : size),
                          on: PhoneGlyphs.runs(in: span.text), of: span.text)
            if span.code == true { piece.backgroundColor = Color.primary.opacity(0.08) }
            if span.strike == true { piece.strikethroughStyle = .single }
            if let link = span.link, let url = URL(string: link) {
                piece.link = url
                piece.underlineStyle = .single
            }
            out.append(piece)
        }
        return out
    }
}

/// A question's options: one question that takes one pick is answered by
/// tapping it; else the picks are sent with the lead choice's button.
struct QuestionPicks: View {
    let ask: ChatAsk
    let questions: [ChatQuestion]
    let model: TerminalModel
    @State private var picks: [Int: Set<String>] = [:]

    private var instant: Bool { questions.count == 1 && !questions[0].multi }
    private var ready: Bool { questions.indices.allSatisfy { !(picks[$0] ?? []).isEmpty } }
    /// Each question's picks, in the order it offers them.
    private var answers: [[String]] {
        questions.enumerated().map { at, question in
            question.options.map(\.label).filter { (picks[at] ?? []).contains($0) }
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ScrollView {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(Array(questions.enumerated()), id: \.offset) { at, question in
                        if questions.count > 1 {
                            if !question.header.isEmpty {
                                Text(question.header)
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(.secondary)
                            }
                            Text(filling: question.question, style: .subheadline)
                                .font(.subheadline.weight(.medium))
                        }
                        ForEach(question.options, id: \.label) { option in
                            optionRow(at: at, question: question, option: option)
                        }
                    }
                }
            }
            .frame(maxHeight: 380)
            .fixedSize(horizontal: false, vertical: true)
            if !instant, let lead = ask.choices.first(where: { $0.lead }) {
                Button {
                    model.chatAnswerQuestions(ask: ask.id, answers: answers)
                } label: {
                    Text(lead.label)
                        .font(.body.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .frame(height: 36)
                }
                .glassButton(prominent: true)
                .disabled(!ready)
                .padding(.top, 2)
            }
        }
    }

    private func optionRow(at: Int, question: ChatQuestion, option: ChatQuestionOption) -> some View {
        let picked = (picks[at] ?? []).contains(option.label)
        let shape = RoundedRectangle(cornerRadius: 14, style: .continuous)
        return Button {
            if instant {
                model.chatAnswerQuestions(ask: ask.id, answers: [[option.label]])
                return
            }
            var now = picks[at] ?? []
            if !question.multi {
                now = [option.label]
            } else if picked {
                now.remove(option.label)
            } else {
                now.insert(option.label)
            }
            picks[at] = now
        } label: {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(filling: option.label, style: .body)
                        .font(.body.weight(.semibold))
                    if !option.description.isEmpty {
                        Text(filling: option.description, style: .footnote)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                Spacer(minLength: 0)
                if picked {
                    Image(systemName: "checkmark")
                        .foregroundStyle(.tint)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(picked ? Color.accentColor.opacity(0.22) : Color.primary.opacity(0.07), in: shape)
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        // Answered only in the terminal: read here, not picked.
        .disabled(ask.choices.isEmpty)
    }
}
