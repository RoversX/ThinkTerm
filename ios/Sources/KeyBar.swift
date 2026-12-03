import PhotosUI
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// The keys a soft keyboard has not got, with sticky Ctrl and Alt, in
/// pieces of glass under the terminal whether the keyboard is up or not:
/// the keys, at their right end — fixed, never scrolling away — the
/// button that opens the extension panel underneath, and on its own the
/// keyboard's. The panel is not the soft keyboard's switch: it is the
/// rest of the keys, the snippets, what was sent, and the colours, as the
/// prototype's `.keybar` + `.kpanel`.
struct KeyBar: View {
    @ObservedObject var model: TerminalModel
    /// The terminal's keyboard is up.
    var keyboardUp = false
    @State private var pickingPhotos = false
    @State private var pickingFiles = false
    @State private var photos: [PhotosPickerItem] = []
    @State private var tab: KeyPanelTab = KeyBar.debugTab
    @State private var edgeRoom = EdgeRoom()
    @ObservedObject private var settings = AppSettings.shared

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
        VStack(spacing: 8) {
            HStack(spacing: 8) {
                HStack(spacing: 0) {
                    // Room between the keys: four show, the rest scroll,
                    // and the bar fades where it does.
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 6) {
                            ForEach(Array(KeyCaps.bar.enumerated()), id: \.offset) { i, cap in
                                if i == KeyCaps.barLineBefore { line }
                                key(cap)
                            }
                        }
                        .padding(.horizontal, 8)
                    }
                    .onScrollGeometryChange(for: EdgeRoom.self) { g in
                        EdgeRoom(
                            before: max(0, g.visibleRect.minX),
                            after: max(0, g.contentSize.width - g.visibleRect.maxX)
                        )
                    } action: { _, room in
                        edgeRoom = room
                    }
                    .mask { fadeMask }
                    more
                }
                .frame(height: Self.height)
                .clipShape(Capsule())
                .glassCapsule()
                attach
                keyboard
            }
            .padding(.horizontal, 10)
            if model.panelOpen {
                KeyPanel(model: model, tab: $tab)
            }
        }
        .background(model.background)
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

    /// How much of the keys lies past each end of the bar.
    private struct EdgeRoom: Equatable {
        var before: CGFloat = 0
        var after: CGFloat = 0
    }

    /// How far in from an end the keys fade while more lie past it.
    private static let fade: CGFloat = 28

    /// The keys fade out at an end of the bar while more of them lie past
    /// it: as strongly as there is left to scroll, up to the fade's width,
    /// so it comes in with the scroll and is gone at the end.
    private var fadeMask: some View {
        let before = min(1, edgeRoom.before / Self.fade)
        let after = min(1, edgeRoom.after / Self.fade)
        return HStack(spacing: 0) {
            LinearGradient(colors: [.black.opacity(1 - before), .black], startPoint: .leading, endPoint: .trailing)
                .frame(width: Self.fade)
            Color.black
            LinearGradient(colors: [.black, .black.opacity(1 - after)], startPoint: .leading, endPoint: .trailing)
                .frame(width: Self.fade)
        }
    }

    /// The thin upright line between two groups of keys.
    private var line: some View {
        Rectangle()
            .fill(model.ink.opacity(0.25))
            .frame(width: 1, height: 20)
            .padding(.horizontal, 2)
    }

    /// An arrow key drawn as a symbol: beside the letters the font's
    /// arrows are small.
    private static func arrowSymbol(_ label: String) -> String? {
        switch label {
        case "←": return "arrow.left"
        case "↑": return "arrow.up"
        case "↓": return "arrow.down"
        case "→": return "arrow.right"
        default: return nil
        }
    }

    private func key(_ cap: KeyCap) -> some View {
        Button { KeyCaps.send(cap, to: model) } label: {
            Group {
                if let arrow = Self.arrowSymbol(cap.label) {
                    Image(systemName: arrow)
                        .font(.system(size: 15, weight: .medium))
                        .accessibilityLabel(cap.label)
                } else {
                    Text(cap.label)
                        .font(.system(size: 15, design: .monospaced))
                        .lineLimit(1)
                        .fixedSize()
                }
            }
            .padding(.horizontal, 8)
            .frame(minWidth: 40, minHeight: 34)
            .background(isHeld(cap) ? Color.accentColor : Color.clear, in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .foregroundColor(isHeld(cap) ? .white : model.ink)
    }

    // MARK: files for the host

    /// A photo, a file or the clipboard's picture, left on the host with
    /// its path put on the command line (`TerminalModel.upload`).
    private var attach: some View {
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
                .frame(width: Self.button, height: Self.height)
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
    /// A button's width: as wide as it is high.
    static let button: CGFloat = 46

    /// The keyboard, up or away: on its own beside the keys.
    private var keyboard: some View {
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
                .frame(width: Self.button, height: Self.height)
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

    private var more: some View {
        Button {
            // Opening the panel puts the keyboard away: the panel is its
            // stand-in, not a shelf on top of it.
            withAnimation(.easeOut(duration: 0.16)) { model.panelOpen.toggle() }
            if model.panelOpen { model.dismissKeyboard() }
            KeyCaps.tap()
        } label: {
            Image(systemName: model.panelOpen ? "chevron.down" : "square.grid.2x2")
                .font(.system(size: 14, weight: .semibold))
                .frame(width: 34, height: 34)
                .background(model.panelOpen ? Color.accentColor : model.ink.opacity(0.12), in: Capsule())
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .foregroundColor(model.panelOpen ? .white : model.ink)
        .padding(.leading, 2)
        .padding(.trailing, 5)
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
