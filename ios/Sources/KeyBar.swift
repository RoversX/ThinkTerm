import PhotosUI
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// The keys a soft keyboard has not got, with sticky Ctrl and Alt, in
/// pieces of glass under the terminal whether the keyboard is up or not:
/// the keys, at their right end — fixed, never scrolling away — the
/// button that opens the extension panel underneath, and on its own the
/// keyboard's. The keys are the user's (Settings' key bar editor), in one
/// row that scrolls along or two that share the width. The panel is not
/// the soft keyboard's switch: it is the rest of the keys, the snippets,
/// what was sent, and the colours, as the prototype's `.keybar` +
/// `.kpanel`.
struct KeyBar: View {
    @ObservedObject var model: TerminalModel
    /// The terminal's keyboard is up.
    var keyboardUp = false
    var wide = false
    @Environment(\.terminalKeyColumns) private var columns
    @State private var editingKeys = false
    @State private var pickingPhotos = false
    @State private var pickingFiles = false
    @State private var photos: [PhotosPickerItem] = []
    @State private var tab: KeyPanelTab = KeyBar.debugTab
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var snippets = SnippetStore.shared
    /// The paste key says it in the app's language.
    @ObservedObject private var lang = AppLanguage.shared

    /// `--keypanel snippets` also picks the face it opens on (debug builds).
    private static var debugTab: KeyPanelTab {
        #if DEBUG
        let args = ProcessInfo.processInfo.arguments
        guard let i = args.firstIndex(of: "--keypanel"), i + 1 < args.count,
              let tab = KeyPanelTab(rawValue: args[i + 1]) else { return .keys }
        return tab
        #else
        return .keys
        #endif
    }

    var body: some View {
        let two = settings.keyBarRows == 2
        let keys = settings.keyBar(two: two, columns: columns ?? 7)
        VStack(spacing: 8) {
            KeyBarFrame(two: two) {
                KeyRows(rows: KeySlot.rows(keys, snippets: snippets.items), two: two, ink: model.ink) { cap, width in
                    Button { KeyCaps.send(cap, to: model) } label: {
                        BarKeyFace(cap: cap, width: width, ink: model.ink, held: isHeld(cap))
                    }
                    .buttonStyle(.plain)
                }
                if two && wide {
                    Button {
                        model.dismissKeyboard()
                        editingKeys = true
                    } label: {
                        Image(systemName: "square.and.pencil")
                            .frame(width: 38, height: KeyBar.twoRowsHeight)
                            .foregroundStyle(model.ink).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(tr("k.keybar"))
                }
                BarEnd(two: two) { size in
                    more(size)
                } paste: { size in
                    paste(size)
                }
            } side: { height in
                attach(height)
                keyboard(height)
            }
            if model.panelOpen {
                KeyPanel(model: model, tab: $tab)
            }
        }
        .background(model.background)
        .sheet(isPresented: $editingKeys) {
            NavigationStack {
                KeyBarEditor()
                    .environment(\.terminalBackground, model.background)
                    .toolbar {
                        ToolbarItem(placement: .confirmationAction) {
                            Button(tr("close")) { editingKeys = false }
                        }
                    }
            }
        }
        .onChange(of: keys, initial: true) { _, rows in
            if model.ctrlSticky && KeyBarLayout.find("ctrl", in: rows) == nil { model.ctrlSticky = false }
            if model.altSticky && KeyBarLayout.find("alt", in: rows) == nil { model.altSticky = false }
        }
        // As a browser would hand them over: a photo in a format anything
        // reads, not the camera's own.
        .photosPicker(
            isPresented: $pickingPhotos, selection: $photos, maxSelectionCount: 5,
            matching: .images, preferredItemEncoding: .compatible
        )
        .onChange(of: photos) { _, picked in
            guard !picked.isEmpty else { return }
            photos = []
            for item in picked { send(item) }
        }
        .fileImporter(isPresented: $pickingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            guard case .success(let urls) = result else { return }
            for url in urls {
                model.upload(copying: url)
            }
            KeyCaps.tap()
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { note in
            // The keyboard coming up takes the panel's place: the two
            // never stack. With a hardware keyboard there is none, or only
            // an iPad's strip of shortcuts, and the panel stays; a floating
            // keyboard leaves the bottom to it too.
            guard KeyboardCover.height(note, in: model.inputView?.window) > KeyboardCover.softKeyboard else { return }
            withAnimation(.easeOut(duration: 0.16)) { model.panelOpen = false }
        }
    }

    /// An arrow key, or Enter's, drawn as a symbol: beside the letters the
    /// font's arrows are small.
    static func arrowSymbol(_ label: String) -> String? {
        switch label {
        case "←": return "arrow.left"
        case "↑": return "arrow.up"
        case "↓": return "arrow.down"
        case "→": return "arrow.right"
        case "⏎": return "return"
        default: return nil
        }
    }

    // MARK: files for the host

    /// A photo, a file or the clipboard's picture, left on the host with
    /// its path put on the command line (`TerminalModel.upload`).
    private func attach(_ height: CGFloat) -> some View {
        Menu {
            Button { pickingPhotos = true } label: { Label(tr("attach.photo"), systemImage: "photo.on.rectangle") }
            Button { pickingFiles = true } label: { Label(tr("attach.file"), systemImage: "folder") }
            // Asked whether, not what: looking at it is the user's to allow.
            if UIPasteboard.general.hasImages {
                Button { pasteImage() } label: { Label(tr("attach.paste"), systemImage: "doc.on.clipboard") }
            }
        } label: {
            Image(systemName: "paperclip")
                .font(.system(size: 16, weight: .medium))
                .foregroundColor(model.ink)
                .frame(width: height, height: height)
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .glassCapsule()
        .accessibilityLabel(tr("attach"))
    }

    /// "Photo 2026-01-02 at 03.04.05.jpg", as the desktop names a pasted
    /// picture ("Pasted ... .png").
    static func stamped(_ word: String, _ ext: String) -> String {
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        format.dateFormat = "yyyy-MM-dd 'at' HH.mm.ss"
        return "\(word) \(format.string(from: Date())).\(ext)"
    }

    /// What a picture's bytes say it is; the picker's word for it is the
    /// format it was in before it was made one anything reads.
    static func pictureExtension(_ data: Data, else fallback: String) -> String {
        let head = [UInt8](data.prefix(12))
        if head.starts(with: [0xFF, 0xD8]) { return "jpg" }
        if head.starts(with: [0x89, 0x50, 0x4E, 0x47]) { return "png" }
        if head.starts(with: [0x47, 0x49, 0x46, 0x38]) { return "gif" }
        if head.count == 12, head[4...7].elementsEqual([0x66, 0x74, 0x79, 0x70]) { return "heic" }
        return fallback
    }

    /// Begun as it is chosen: its path goes into the pane focused now,
    /// however long the photo takes to load.
    private func send(_ item: PhotosPickerItem) {
        let begun = model.beginUpload()
        Task {
            guard let data = try? await item.loadTransferable(type: Data.self) else {
                await MainActor.run {
                    model.cancelUpload(begun)
                    model.note(tr("upload.unread", tr("attach.photo")))
                }
                return
            }
            let named = item.supportedContentTypes.first?.preferredFilenameExtension ?? "jpg"
            let name = Self.stamped("Photo", Self.pictureExtension(data, else: named))
            await MainActor.run { upload(name: name, data: data, begun: begun) }
        }
    }

    private func pasteImage() {
        guard let data = UIPasteboard.general.image?.pngData() else { return }
        upload(name: Self.stamped("Pasted", "png"), data: data)
    }

    private func upload(name: String, data: Data, begun: UInt64? = nil) {
        model.upload(name: name, data: data, begun: begun)
        KeyCaps.tap()
    }

    /// A piece's height: the keys' capsule and the buttons beside it.
    static let height: CGFloat = 46
    /// The bar of two rows: each row's height, the room above and below
    /// them, and the corners of its glass.
    static let rowHeight: CGFloat = 37
    static let rowsPadding: CGFloat = 4
    static let twoRowsHeight = rowHeight * 2 + rowsPadding * 2
    static let twoRowsCorner: CGFloat = 22
    /// The buttons at the keys' end: beside one row, and smaller beside
    /// two, where two of them stack with room between.
    static let endButton: CGFloat = 34
    static let endButtonTwo: CGFloat = 32
    /// The paperclip and the keyboard stacked beside two rows, each as
    /// wide as it is high: round, as beside one.
    static let sideGap: CGFloat = 8
    static let sideHeight = (twoRowsHeight - sideGap) / 2
    /// Once the row hits this minimum it scrolls horizontally.
    static let narrowestKey: CGFloat = 30
    /// The thin line between two keys of a shared row, with the room
    /// around it.
    static let lineWidth: CGFloat = 9

    /// A key's width in a row whose keys share it: the room the lines and
    /// the ends leave, split among the keys, including on a wide tablet.
    static func keyWidth(_ row: [KeySlot], in rowWidth: CGFloat) -> CGFloat {
        let lines = row.filter(\.isLine).count
        let keys = row.count - lines
        guard keys > 0 else { return narrowestKey }
        return max((rowWidth - 8 - lineWidth * CGFloat(lines)) / CGFloat(keys), narrowestKey)
    }

    /// The keyboard, up or away: on its own beside the keys.
    private func keyboard(_ height: CGFloat) -> some View {
        Button {
            if keyboardUp {
                model.dismissKeyboard()
            } else {
                withAnimation(.easeOut(duration: 0.16)) { model.panelOpen = false }
                model.focusKeyboard()
            }
            KeyCaps.tap()
        } label: {
            Image(systemName: keyboardUp ? "keyboard.chevron.compact.down" : "keyboard")
                .font(.system(size: 16, weight: .medium))
                .foregroundColor(model.ink)
                .frame(width: height, height: height)
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .glassCapsule()
        .accessibilityLabel(tr(keyboardUp ? "keyboard.hide" : "keyboard.show"))
    }

    /// A sticky modifier shows as pressed until the next key spends it.
    private func isHeld(_ cap: KeyCap) -> Bool {
        switch cap.action {
        case .sticky(.ctrl): return model.ctrlSticky
        case .sticky(.alt): return model.altSticky
        default: return false
        }
    }

    private func more(_ size: CGFloat) -> some View {
        Button {
            // Opening the panel puts the keyboard away: the panel is its
            // stand-in, not a shelf on top of it.
            withAnimation(.easeOut(duration: 0.16)) { model.panelOpen.toggle() }
            if model.panelOpen { model.dismissKeyboard() }
            KeyCaps.tap()
        } label: {
            MoreFace(open: model.panelOpen, ink: model.ink, size: size)
        }
        .buttonStyle(.plain)
    }

    /// Beside two rows, under the panel's button: the clipboard, sent as
    /// the paste key sends it.
    private func paste(_ size: CGFloat) -> some View {
        Button {
            KeyCaps.send(KeyCap(label: tr("paste"), action: .paste), to: model)
        } label: {
            PasteFace(ink: model.ink, size: size)
        }
        .buttonStyle(.plain)
    }
}

/// One place on the bar: a key, a thin line, or — in the editor, while a
/// key is carried — the room it would land in.
enum KeySlot: Identifiable {
    case key(id: String, cap: KeyCap)
    case line(id: String)
    /// `width` nil: a key's width, in a row whose keys share it.
    case gap(width: CGFloat?)

    var id: String {
        switch self {
        case .key(let id, _), .line(let id): return id
        case .gap: return "gap"
        }
    }

    var isLine: Bool {
        if case .line = self { return true }
        return false
    }

    /// The bar's rows as it draws them: what each id stands for, the ones
    /// that stand for nothing left out, and a key met a second time too. A
    /// line is known by its place among the lines.
    static func rows(_ rows: [[String]], snippets: [Snippet]) -> [[KeySlot]] {
        var lines = 0
        var seen = Set<String>()
        return rows.map { row in
            row.compactMap { id -> KeySlot? in
                if id == KeyBarLayout.line {
                    lines += 1
                    return .line(id: "line.\(lines - 1)")
                }
                guard seen.insert(id).inserted, let cap = KeyCaps.cap(id, snippets: snippets) else { return nil }
                return .key(id: id, cap: cap)
            }
        }
    }
}

/// The bar's pieces of glass: the keys with the panel's button at their
/// end, then the paperclip and the keyboard — beside the keys of one row,
/// stacked beside two.
struct KeyBarFrame<Keys: View, Side: View>: View {
    let two: Bool
    @ViewBuilder let keys: Keys
    @ViewBuilder let side: (CGFloat) -> Side

    var body: some View {
        HStack(spacing: 8) {
            HStack(spacing: 0) { keys }
                .frame(height: two ? KeyBar.twoRowsHeight : KeyBar.height)
                .clipShape(two ? AnyShape(RoundedRectangle(cornerRadius: KeyBar.twoRowsCorner, style: .continuous)) : AnyShape(Capsule()))
                .keyBarGlass(two: two)
            if two {
                VStack(spacing: KeyBar.sideGap) { side(KeyBar.sideHeight) }
            } else {
                side(KeyBar.height)
            }
        }
        .padding(.horizontal, 10)
    }
}

/// The bar's keys: one row that scrolls along, or two that share the
/// width, each key as wide as its row allows.
private struct KeyRows<Face: View>: View {
    let rows: [[KeySlot]]
    let two: Bool
    let ink: Color
    @ViewBuilder let face: (KeyCap, CGFloat?) -> Face

    var body: some View {
        if two {
            VStack(spacing: 0) {
                ForEach(0..<2, id: \.self) { r in
                    let row = r < rows.count ? rows[r] : []
                    GeometryReader { geo in
                        let width = KeyBar.keyWidth(row, in: geo.size.width)
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 0) {
                                ForEach(row) { slot in place(slot, width) }
                            }
                            .padding(.horizontal, 4)
                            .frame(height: KeyBar.rowHeight)
                        }
                        .fadesAtEnds()
                    }
                    .frame(height: KeyBar.rowHeight)
                }
            }
            .padding(.vertical, KeyBar.rowsPadding)
        } else {
            // Room between the keys: four show, the rest scroll, and the
            // bar fades where it does.
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    ForEach(rows.first ?? []) { slot in place(slot, nil) }
                }
                .padding(.horizontal, 8)
            }
            .fadesAtEnds()
        }
    }

    @ViewBuilder
    private func place(_ slot: KeySlot, _ width: CGFloat?) -> some View {
        switch slot {
        case .key(_, let cap): face(cap, width)
        case .line: BarLine(ink: ink, shared: width != nil)
        case .gap(let room): Color.clear.frame(width: room ?? width ?? KeyBar.narrowestKey)
        }
    }
}

/// One key of the bar: as wide as its word in a row that scrolls, or
/// `width` wide in a row whose keys share it, the word made smaller to
/// fit.
struct BarKeyFace: View {
    let cap: KeyCap
    let width: CGFloat?
    let ink: Color
    var held = false
    /// Picked in the editor: a ring round it.
    var ringed = false

    var body: some View {
        label
            .padding(.horizontal, width == nil ? 8 : 2)
            .frame(minWidth: width == nil ? 40 : 0, minHeight: 34)
            .frame(width: width.map { max(0, $0 - 2) })
            .background(held ? Color.accentColor : Color.clear, in: Capsule())
            .overlay {
                if ringed { Capsule().strokeBorder(Color.accentColor, lineWidth: 1.5) }
            }
            .contentShape(Capsule())
            .foregroundColor(held ? .white : ink)
            .padding(.horizontal, width == nil ? 0 : 1)
    }

    @ViewBuilder
    private var label: some View {
        if let arrow = KeyBar.arrowSymbol(cap.label) {
            Image(systemName: arrow)
                .font(.system(size: 15, weight: .medium))
                .accessibilityLabel(cap.label)
        } else if width != nil {
            Text(cap.label)
                .font(.system(size: 14, design: .monospaced))
                .lineLimit(1)
                .minimumScaleFactor(0.6)
        } else {
            Text(cap.label)
                .font(.system(size: 15, design: .monospaced))
                .lineLimit(1)
                // A snippet's words go on as far as a key may.
                .frame(maxWidth: 140)
        }
    }
}

/// The thin upright line between two groups of keys; in a row whose keys
/// share it, as wide as `KeyBar.lineWidth`.
struct BarLine: View {
    let ink: Color
    var shared = false

    var body: some View {
        Rectangle()
            .fill(ink.opacity(0.25))
            .frame(width: 1, height: 20)
            .padding(.horizontal, shared ? (KeyBar.lineWidth - 1) / 2 : 2)
    }
}

/// The button at the keys' end that opens the panel, as it shows.
struct MoreFace: View {
    let open: Bool
    let ink: Color
    var size = KeyBar.endButton

    var body: some View {
        Image(systemName: open ? "chevron.down" : "square.grid.2x2")
            .font(.system(size: 14, weight: .semibold))
            .frame(width: size, height: size)
            .background(open ? Color.accentColor : ink.opacity(0.12), in: Capsule())
            .contentShape(Capsule())
            .foregroundColor(open ? .white : ink)
    }
}

/// The paste button under the panel's beside two rows, as it shows: bare,
/// as a key is, for it is one, not a switch like the panel's button.
struct PasteFace: View {
    let ink: Color
    var size = KeyBar.endButtonTwo

    var body: some View {
        Image(systemName: "doc.on.clipboard")
            .font(.system(size: 15, weight: .medium))
            .frame(width: size, height: size)
            .contentShape(Capsule())
            .foregroundColor(ink)
            .accessibilityLabel(tr("paste"))
    }
}

/// The buttons at the keys' end: the panel's, and beside two rows the
/// paste button under it, each level with its row.
struct BarEnd<More: View, Paste: View>: View {
    let two: Bool
    @ViewBuilder let more: (CGFloat) -> More
    @ViewBuilder let paste: (CGFloat) -> Paste

    var body: some View {
        Group {
            if two {
                VStack(spacing: 0) {
                    more(KeyBar.endButtonTwo).frame(height: KeyBar.rowHeight)
                    paste(KeyBar.endButtonTwo).frame(height: KeyBar.rowHeight)
                }
            } else {
                more(KeyBar.endButton)
            }
        }
        // At the keys' end, a little in from it.
        .padding(.leading, 2)
        .padding(.trailing, 5)
    }
}

/// How much of a row's keys lies past each end of it.
private struct EdgeRoom: Equatable {
    var before: CGFloat = 0
    var after: CGFloat = 0
}

/// The keys fade out at an end of a row while more of them lie past it:
/// as strongly as there is left to scroll, up to the fade's width, so it
/// comes in with the scroll and is gone at the end.
private struct FadesAtEnds: ViewModifier {
    @State private var room = EdgeRoom()
    /// How far in from an end the keys fade while more lie past it.
    private static let fade: CGFloat = 28

    func body(content: Content) -> some View {
        content
            .onScrollGeometryChange(for: EdgeRoom.self) { g in
                EdgeRoom(
                    before: max(0, g.visibleRect.minX),
                    after: max(0, g.contentSize.width - g.visibleRect.maxX)
                )
            } action: { _, now in
                room = now
            }
            .mask { mask }
    }

    private var mask: some View {
        let before = min(1, room.before / Self.fade)
        let after = min(1, room.after / Self.fade)
        return HStack(spacing: 0) {
            LinearGradient(colors: [.black.opacity(1 - before), .black], startPoint: .leading, endPoint: .trailing)
                .frame(width: Self.fade)
            Color.black
            LinearGradient(colors: [.black, .black.opacity(1 - after)], startPoint: .leading, endPoint: .trailing)
                .frame(width: Self.fade)
        }
    }
}

extension View {
    /// A row of keys that scrolls, fading at an end while more lie past it.
    func fadesAtEnds() -> some View {
        modifier(FadesAtEnds())
    }

    /// The glass of the bar's keys: a capsule round one row, a rounded
    /// rectangle round two.
    @ViewBuilder
    fileprivate func keyBarGlass(two: Bool) -> some View {
        if !two {
            glassCapsule()
        } else if #available(iOS 26.0, *) {
            glassEffect(.regular, in: .rect(cornerRadius: KeyBar.twoRowsCorner))
        } else {
            background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: KeyBar.twoRowsCorner, style: .continuous))
        }
    }
}

/// How much of a window's bottom the keyboard of a keyboard notification
/// covers, in the window's points: 0 for none, for a floating keyboard (off
/// the bottom), or for a keyboard beside a window it does not reach (Split
/// View, Stage Manager). The frame comes in the screen's space, which a
/// window on an iPad need not fill.
enum KeyboardCover {
    /// Taller than this, it is the on-screen keyboard; lower, it is an
    /// iPad's strip of shortcuts over a hardware keyboard.
    static let softKeyboard: CGFloat = 120

    static func height(_ note: Notification, in window: UIWindow?) -> CGFloat {
        guard let window, let frame = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else { return 0 }
        return height(frame, in: window)
    }

    static func height(_ frame: CGRect, in window: UIWindow) -> CGFloat {
        guard let screen = window.windowScene?.screen, frame.height > 0 else { return 0 }
        let covered = window.convert(frame, from: screen.coordinateSpace).intersection(window.bounds)
        guard !covered.isNull, covered.height > 0, covered.maxY >= window.bounds.maxY - 1 else { return 0 }
        return covered.height
    }
}
