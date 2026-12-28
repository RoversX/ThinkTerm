import ImageIO
import Photos
import PhotosUI
import SwiftUI
import UIKit

// The files face of the right side panel: what is in a host's folders, a
// file opened from one, its copy for this device, and files left in the
// folder on show. The page only looks: a file goes to the host as every
// upload does. Android's is Files.kt.

// MARK: what the core says of them

/// A place on the host: what it is called, its path, and the folders it is
/// in, the nearest first.
struct HostPlace {
    let name: String
    let path: String
    let parents: [HostParent]

    /// One of the folders it is in.
    func parent(_ at: Int = 0) -> HostPlace {
        HostPlace(name: parents[at].name, path: parents[at].path, parents: Array(parents.dropFirst(at + 1)))
    }
}

struct HostParent: Decodable {
    let name: String
    let path: String
}

/// `kind`: "folder", "file", "picture", "link" (to what is not known) or
/// "other": nothing to open.
struct HostEntry: Decodable {
    let name: String
    let kind: String
    let size: String?
}

/// Captured together before the system picker opens.
struct UploadFolder: Equatable {
    let path: String
    let connection: String
}

/// A folder of the host's, and what is in it.
struct HostFolder: Decodable {
    let name: String
    let path: String
    let connection: String
    let parents: [HostParent]
    /// Its path as a person at the host writes it.
    let written: String
    /// What the name of something in it is put after, for that one's path.
    let within: String
    fileprivate(set) var entries: [HostEntry]
    /// There is more in it than is listed.
    let cut: Bool
    /// Whether a file can be left in it.
    let upload: Bool

    var destination: UploadFolder { UploadFolder(path: path, connection: connection) }

    var place: HostPlace { HostPlace(name: name, path: path, parents: parents) }

    func place(of entry: HostEntry) -> HostPlace {
        HostPlace(name: entry.name, path: within + entry.name, parents: [HostParent(name: name, path: path)] + parents)
    }
}

/// What came of something the page asked ("files"), under the number it was
/// asked with.
struct FilesSaid: Decodable {
    let request: UInt32
    let list: HostFolder?
    let file: ChatShownFile?
    /// Where the file's own copy is on this device.
    let saved: String?
    /// How much of the file is here, of how much (0: the host does not say).
    let here: UInt64?
    let size: UInt64?
    /// Why there is no answer, in a word (`whyNot`).
    let error: String?

    /// Read off the main thread. One that cannot be read goes without a word
    /// in the log: it tells what is on the host.
    static func read(_ json: String) -> FilesSaid? {
        try? JSONDecoder().decode(FilesSaid.self, from: Data(json.utf8))
    }
}

/// The word for why a folder or a file could not be had, or a picture not
/// kept, as a sentence; `otherwise` where it has none of its own.
private func whyNot(_ word: String, _ otherwise: String) -> String {
    tr(["missing", "denied", "off", "full", "no_photos", "no_terminal"].contains(word) ? "files." + word : otherwise)
}

/// `name` to look at, without what is in it unseen: a mark that turns the
/// writing round lets a program pass for a picture.
func legible(_ name: String) -> String {
    let unseen = "[\\p{Cc}\\u061C\\u200E\\u200F\\u202A-\\u202E\\u2066-\\u2069]"
    return name.replacingOccurrences(of: unseen, with: "", options: .regularExpression)
}

/// Why an upload into a folder did not go: the folder's fault said so, the
/// rest as the host put it.
func whyNotThere(_ error: String) -> String {
    switch error {
    case "missing": return tr("files.no_folder")
    case "denied": return tr("files.read_only")
    case "connection_changed": return tr("files.reselect")
    default: return error
    }
}

// MARK: the page's own

/// What the files face shows of one host. It asks the core for one folder at
/// a time, and for the file whose page is open, each ask under a number: an
/// answer under any other is of one given up since, and left alone. Main
/// thread only.
@Observable final class HostFiles {
    /// The folder on show: the last that came.
    private(set) var folder: HostFolder?

    /// What stands in its place: somewhere that could not be opened (none
    /// where even that is not known), and why, in the core's word.
    private(set) var refused: (place: HostPlace?, why: String)?

    /// A folder is on its way.
    private(set) var waiting = false

    /// The folder on show could not be read again, the connection being gone.
    private(set) var stale = false

    /// The file whose page is open.
    private(set) var open: OpenFile?

    /// The face is on show; and it was as the panel was put away, which then
    /// opens at it again.
    private(set) var shown = false
    @ObservationIgnored var kept = false

    /// What in the folder on show one came up from, to find it by.
    @ObservationIgnored private(set) var from: String?

    /// Where one is.
    var here: HostPlace? { refused?.place ?? folder?.place }

    /// A folder to ask for: `path` as the core has it, none for the one it
    /// opens at; and where that is, if that is known before the answer.
    private struct Want {
        var path: String?
        var place: HostPlace?
        var link = false
    }

    private let core: Core
    /// Whether a file of this phone's is on its way into the folder at a path.
    private let goingUp: (String) -> Bool
    @ObservationIgnored private var count: UInt32 = 0
    @ObservationIgnored private var number: UInt32 = 0
    @ObservationIgnored private var want = Want()
    // For Home and the terminal's folder the path is known only on reply.
    @ObservationIgnored private var landedWhileListing = Set<String>()
    /// What was wanted last went with the connection.
    @ObservationIgnored private var lost = false
    /// Where a link's picture goes, should it lead to one.
    @ObservationIgnored private var into: URL?
    // A picker can outlive the connection that supplied its destination.
    @ObservationIgnored var uploadFolder: UploadFolder?
    /// The list was pulled for the folder on its way: its spinner waits.
    @ObservationIgnored private var pull: CheckedContinuation<Void, Never>?
    var pulled: Bool { pull != nil }

    init(core: Core, goingUp: @escaping (String) -> Bool) {
        self.core = core
        self.goingUp = goingUp
    }

    /// The face came on show: the folder it was in, or the terminal's where
    /// that has changed since.
    func appear() {
        shown = true
        kept = true
        ask(Want())
    }

    func leave() {
        shown = false
        giveUp()
        close()
    }

    func hostChanged() {
        giveUp()
        close()
        uploadFolder = nil
        folder = nil
        from = nil
        stale = false
        want = Want()
        lost = shown
        refused = shown ? (nil, "lost") : nil
    }

    func show(_ place: HostPlace) { ask(Want(path: place.path, place: place)) }

    /// The folder the terminal is in; the login's home.
    func terminals() { ask(Want(path: "")) }
    func home() { ask(Want(path: "~")) }

    /// The folder one is in, out of it.
    func up() {
        guard let here, !here.parents.isEmpty else { return }
        let to = here.parent()
        if refused != nil && to.path == folder?.path {
            // Out of one that would not open: back in the one it is in, as
            // that is by now.
            from = here.name
            refused = nil
            refresh()
        } else {
            show(to)
        }
    }

    /// The same folder again; what could not be opened is tried again.
    func refresh() {
        if refused == nil, let folder { show(folder.place) } else { ask(want) }
    }

    /// The same, for the list having been pulled: until the answer is here.
    @MainActor func pulledDown() async {
        refresh()
        await withCheckedContinuation { pull = $0 }
    }

    /// Refresh the destination for future picks. An open picker keeps its original connection.
    func reconnected() {
        if !waiting && (lost || (refused == nil && folder?.upload == true)) { refresh() }
    }

    /// A file was left in `path`: it shows, if that folder does or is to.
    func landed(_ path: String) {
        guard shown else { return }
        if waiting {
            if want.place == nil { landedWhileListing.insert(path) }
            else if want.place?.path == path { ask(want) }
        } else if refused == nil, folder?.path == path {
            refresh()
        }
    }

    func tap(_ entry: HostEntry) {
        guard let place = folder?.place(of: entry) else { return }
        switch entry.kind {
        case "folder": show(place)
        // To a folder or a file: the answer tells.
        case "link": ask(Want(path: place.path, place: place, link: true))
        case "file", "picture":
            close()
            let file = OpenFile(place: place, into: Self.newFolder())
            file.reading = next()
            open = file
            core.filesRead(request: file.reading, path: place.path, into: file.into.path)
            // Not to a link any more, but to the folder as it is by now.
            if waiting && want.link { refresh() }
        default: return
        }
    }

    private func next() -> UInt32 {
        count += 1
        return count
    }

    private func ask(_ want: Want) {
        giveUp()
        self.want = want
        lost = false
        number = next()
        waiting = true
        guard let path = want.path else { return core.filesOpen(request: number) }
        guard want.link else { return core.filesList(request: number, path: path) }
        let into = Self.newFolder()
        self.into = into
        core.filesRead(request: number, path: path, into: into.path)
    }

    /// The folder asked for last is not wanted any more.
    private func giveUp() {
        if waiting { core.filesCancel(request: number) }
        settled()
    }

    private func settled() {
        landedWhileListing.removeAll()
        number = 0
        waiting = false
        pull?.resume()
        pull = nil
        if let into { Self.remove(into) }
        into = nil
    }

    func take(_ said: FilesSaid) {
        if said.request == number {
            if said.here == nil { takeFolder(said) }
        } else if let file = open, said.request == file.reading {
            takeFile(file, said)
        } else if let file = open, said.request == file.copying {
            takeCopy(file, said)
        }
    }

    private func takeFolder(_ said: FilesSaid) {
        if let came = said.list, landedWhileListing.contains(came.path) {
            settled()
            return show(came.place)
        }
        let here = want.place ?? folder?.place
        if said.file != nil, let here {
            // The link led to a file: its page, over the folder it is in.
            let file = OpenFile(place: here, into: into ?? Self.newFolder())
            into = nil
            settled()
            close()
            open = file
            takeFile(file, said)
            // That folder may have changed since the link was asked for.
            refused = nil
            return refresh()
        }
        settled()
        if var came = said.list {
            let up = folder?.parents.firstIndex { $0.path == came.path }
            from = up.flatMap { $0 == 0 ? folder?.name : folder?.parents[$0 - 1].name }
            // Until it is whole, one on its way there goes by another name.
            if goingUp(came.path) { came.entries.removeAll { $0.name.hasPrefix(".thinkterm-upload.") } }
            folder = came
            refused = nil
            stale = false
            return
        }
        let why = said.error ?? "failed"
        lost = why == "lost"
        if lost, refused == nil, let folder, here?.path == folder.path {
            stale = true
        } else {
            refused = (here, why)
        }
    }

    // MARK: a file

    private func takeFile(_ file: OpenFile, _ said: FilesSaid) {
        if let here = said.here {
            file.progress = (here, said.size ?? 0)
            return
        }
        file.reading = 0
        file.progress = nil
        file.copy = said.saved.map { URL(fileURLWithPath: $0) }
        guard var shown = said.file else {
            file.refused = said.error ?? "failed"
            return
        }
        guard let copy = file.copy else {
            file.shown = shown
            return
        }
        // Any size it may be, up to what the core reads: made small off this
        // thread.
        DispatchQueue.global(qos: .userInitiated).async {
            let picture = pictureAt(copy)
            DispatchQueue.main.async {
                shown.image = picture
                if picture == nil { (shown.kind, shown.note) = ("none", tr("chat.file.failed")) }
                file.shown = shown
            }
        }
    }

    /// The file itself is wanted, to share or to save it: `due` once it is
    /// here, for the page to go on with.
    func fetch(_ due: OpenFile.Due) {
        guard let file = open else { return }
        cancelFetch()
        file.why = nil
        file.due = due
        if let copy = file.copy, FileManager.default.fileExists(atPath: copy.path) { return }
        file.copy = nil
        file.copying = next()
        file.progress = (0, 0)
        // Each in a folder of its own: one given up just now may still be on
        // its way out.
        core.filesDownload(request: file.copying, path: file.place.path, into: Self.newFolder(in: file.into).path)
    }

    func cancelFetch() {
        guard let file = open else { return }
        if file.copying != 0 { core.filesCancel(request: file.copying) }
        file.copying = 0
        file.progress = nil
        file.due = nil
    }

    private func takeCopy(_ file: OpenFile, _ said: FilesSaid) {
        if let here = said.here {
            file.progress = (here, said.size ?? 0)
            return
        }
        file.copying = 0
        file.progress = nil
        file.copy = said.saved.map { URL(fileURLWithPath: $0) }
        guard file.copy == nil else { return }
        file.due = nil
        file.why = said.error == "lost" ? tr("perf.net.link_down") : whyNot(said.error ?? "", "chat.file.failed")
    }

    /// The file's page is put away, and its copy with it; one that another
    /// app was given may still be read there, for an hour.
    func close() {
        guard let file = open else { return }
        cancelFetch()
        if file.reading != 0 { core.filesCancel(request: file.reading) }
        open = nil
        Self.remove(file.into, after: file.given ? 60 * 60 : 0)
    }

    /// A folder of the app's own for a file's copy. What a run of the app
    /// before this one left of them goes, once.
    static func newFolder(in parent: URL? = nil) -> URL {
        _ = cleared
        let folder = (parent ?? copies).appendingPathComponent(UUID().uuidString, isDirectory: true)
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        return folder
    }

    private static func remove(_ folder: URL, after seconds: Double = 0) {
        DispatchQueue.global(qos: .utility).asyncAfter(wallDeadline: .now() + seconds) {
            try? FileManager.default.removeItem(at: folder)
        }
    }

    private static let copies = FileManager.default.temporaryDirectory.appendingPathComponent("host-files", isDirectory: true)
    private static let cleared: Void = {
        let old = try? FileManager.default.contentsOfDirectory(at: copies, includingPropertiesForKeys: nil)
        old?.forEach { remove($0) }
    }()
}

/// A file of the host's whose page is open. `into` holds its copies.
@Observable final class OpenFile: Identifiable {
    let place: HostPlace
    let into: URL

    /// What is in it, once that is here; or why not, in the core's word.
    var shown: ChatShownFile?
    var refused: String?

    /// The file itself, on this device, once there is one; and whether
    /// another app may have been given it, to read when it likes.
    var copy: URL?
    @ObservationIgnored var given = false

    /// How much of it is here, of how much (0: nobody knows).
    var progress: (here: UInt64, size: UInt64)?

    enum Due { case share, photos, files }

    /// What its copy is wanted for; and why it did not come to that.
    var due: Due?
    var why: String?

    /// The numbers of the asks under way, 0 for none.
    @ObservationIgnored var reading: UInt32 = 0
    @ObservationIgnored var copying: UInt32 = 0

    var fraction: Double? {
        guard let progress, progress.size > 0 else { return nil }
        return min(Double(progress.here) / Double(progress.size), 1)
    }

    init(place: HostPlace, into: URL) {
        self.place = place
        self.into = into
    }
}

/// The picture in `file`, the right way up, its longest side at most what a
/// screen has use for.
private func pictureAt(_ file: URL) -> UIImage? {
    let small: [CFString: Any] = [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceShouldCacheImmediately: true,
        kCGImageSourceThumbnailMaxPixelSize: 2048,
    ]
    guard let source = CGImageSourceCreateWithURL(file as CFURL, nil),
          let picture = CGImageSourceCreateThumbnailAtIndex(source, 0, small as CFDictionary) else { return nil }
    return UIImage(cgImage: picture)
}

/// The picture in `file` into the photo library: the person at the phone is
/// asked first, and the app can add to it but not see what is in it. Why it
/// is not there, in a word (`whyNot`), or nil.
private func addToPhotos(_ file: URL) async -> String? {
    guard await PHPhotoLibrary.requestAuthorization(for: .addOnly) == .authorized else { return "no_photos" }
    do {
        try await PHPhotoLibrary.shared().performChanges {
            PHAssetCreationRequest.forAsset().addResource(with: .photo, fileURL: file, options: nil)
        }
        return nil
    } catch {
        return (error as? PHPhotosError)?.code == .notEnoughSpace ? "full" : "failed"
    }
}

// MARK: the face

/// Under the panel's faces, in line with the rows: the way out of the folder
/// on show, its name with the other places to go, and what can be left in it.
struct FilesBar: View {
    let model: TerminalModel
    let files: HostFiles
    let compact: Bool
    let connected: Bool
    @ObservedObject private var lang = AppLanguage.shared
    /// The folder on its way is said to be only when it takes a while.
    @State private var slow = false
    @State private var pickingPhotos = false
    @State private var pickingFiles = false
    @State private var photos: [PhotosPickerItem] = []

    var body: some View {
        HStack(spacing: 0) {
            if let here = files.here {
                Button { files.up() } label: {
                    DesktopIcon(name: "chevron-left", size: 18)
                        .frame(width: 40, height: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(here.parents.isEmpty)
                .accessibilityLabel(tr("files.up"))
                places(here)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            if let folder = files.folder, folder.upload, files.refused == nil {
                leaveHere(folder.destination)
            }
        }
        .frame(height: 44)
        .padding(.leading, compact ? 6 : 16)
        .padding(.trailing, compact ? 10 : 14)
        .frame(maxWidth: ThreadsHome.readableWidth)
        .frame(maxWidth: .infinity)
        // A tap beside its buttons is not one on the row that is under it,
        // out of sight.
        .contentShape(Rectangle())
        .onTapGesture {}
        .task(id: files.waiting) {
            slow = false
            guard files.waiting, !files.pulled else { return }
            try? await Task.sleep(for: .milliseconds(300))
            slow = !Task.isCancelled
        }
        .photosPicker(
            isPresented: $pickingPhotos, selection: $photos, maxSelectionCount: 5,
            matching: .images, preferredItemEncoding: .compatible
        )
        .onChange(of: photos) { _, picked in
            guard !picked.isEmpty else { return }
            photos = []
            guard let chosen = files.uploadFolder else { return }
            files.uploadFolder = nil
            for item in picked { KeyBar.send(item, to: model, into: chosen) }
        }
        .fileImporter(isPresented: $pickingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            defer { files.uploadFolder = nil }
            guard let chosen = files.uploadFolder, case .success(let urls) = result else { return }
            for url in urls { model.upload(copying: url, into: chosen) }
            KeyCaps.tap()
        }
    }

    /// Where else to go: the terminal's folder, the home, those the one on
    /// show is in; and its path, to take along.
    private func places(_ here: HostPlace) -> some View {
        Menu {
            Button { files.terminals() } label: { Label(tr("files.terminal"), systemImage: "terminal") }
            Button { files.home() } label: { Label(tr("files.home"), systemImage: "house") }
            Section {
                ForEach(here.parents.indices, id: \.self) { at in
                    Button { files.show(here.parent(at)) } label: { Label(legible(here.parents[at].name), systemImage: "folder") }
                }
            }
            Section {
                Button {
                    UIPasteboard.general.string = files.refused == nil ? files.folder?.written ?? here.path : here.path
                    KeyCaps.tap()
                } label: { Label(tr("chat.file.copy_path"), systemImage: "doc.on.doc") }
            }
        } label: {
            HStack(spacing: 6) {
                Text(legible(here.name))
                    .font((compact ? Font.subheadline : .body).weight(.semibold))
                    .lineLimit(1)
                    .truncationMode(.middle)
                ZStack {
                    if slow {
                        ProgressView().controlSize(.mini)
                    } else {
                        Image(systemName: "chevron.down")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(.secondary)
                    }
                }
                .frame(width: 14, height: 14)
            }
            // Its words over the rows'.
            .padding(.leading, compact ? 0 : 4)
            .padding(.trailing, 10)
            .frame(height: 44)
            .contentShape(Rectangle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
    }

    /// The +: a photo, a file or the clipboard's picture, left in `folder` of
    /// the host's, as the paperclip leaves one for the command line.
    private func leaveHere(_ folder: UploadFolder) -> some View {
        Menu {
            Section(tr("files.upload")) {
                Button {
                    guard files.folder?.destination == folder else { return }
                    files.uploadFolder = folder
                    pickingPhotos = true
                } label: { Label(tr("attach.photo"), systemImage: "photo.on.rectangle") }
                Button {
                    guard files.folder?.destination == folder else { return }
                    files.uploadFolder = folder
                    pickingFiles = true
                } label: { Label(tr("attach.file"), systemImage: "folder") }
                // Asked whether, not what: looking at it is the user's to allow.
                if UIPasteboard.general.hasImages {
                    Button {
                        guard files.folder?.destination == folder, let image = UIPasteboard.general.image else { return }
                        let (name, begun) = (KeyBar.stamped("Pasted", "png"), model.beginUpload())
                        KeyCaps.tap()
                        // A large one takes a while to make a file of.
                        DispatchQueue.global(qos: .userInitiated).async {
                            let data = image.pngData()
                            DispatchQueue.main.async {
                                guard let data else { return model.uploadUnread(begun, name: name, into: folder) }
                                model.upload(name: name, data: data, begun: begun, into: folder)
                            }
                        }
                    } label: { Label(tr("attach.paste"), systemImage: "doc.on.clipboard") }
                }
            }
        } label: {
            Image(systemName: "plus")
                .font(.system(size: 17, weight: .medium))
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .disabled(!connected || files.waiting)
        .accessibilityLabel(tr("files.upload"))
    }
}

/// What is in the folder on show, a row each, under `FilesBar`; or why there
/// is none.
struct FilesFace: View {
    let model: TerminalModel
    let files: HostFiles
    let compact: Bool
    let connected: Bool
    @ObservedObject private var lang = AppLanguage.shared

    var body: some View {
        let open = files.open
        ScrollViewReader { reader in
            ScrollView {
                rows
                    .padding(.horizontal, compact ? 6 : 12)
                    .padding(.bottom, 24)
                    .frame(maxWidth: ThreadsHome.readableWidth)
                    .frame(maxWidth: .infinity)
            }
            .refreshable { await files.pulledDown() }
            // Out of a folder, the one come from is in sight.
            .onAppear {
                guard let at = files.folder?.entries.firstIndex(where: { $0.name == files.from }) else { return }
                reader.scrollTo(at, anchor: .center)
            }
        }
        // Each folder a list of its own, from its top.
        .id(files.here?.path)
        .mask { fade }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            UploadStrip(model: model, onFiles: true).padding(.bottom, 10)
        }
        .onAppear { files.appear() }
        .onDisappear { files.leave() }
        .onChange(of: connected) { _, now in if now { files.reconnected() } }
        .sheet(item: Binding(get: { open }, set: { if $0 == nil { files.close() } })) { file in
            FilePage(file: file, files: files).performancePage(.files)
        }
    }

    /// Gone by the words of `FilesBar`: it has no ground of its own to hide
    /// what passes under it. Past the list's other sides, as it runs to the
    /// edges of the screen.
    private var fade: some View {
        VStack(spacing: 0) {
            LinearGradient(colors: [.clear, .black], startPoint: .top, endPoint: .bottom).frame(height: 14)
            Color.black
        }
        .padding(.top, -10)
        .padding([.horizontal, .bottom], -200)
    }

    @ViewBuilder
    private var rows: some View {
        if let refused = files.refused {
            ContentUnavailableView {
                Label(refused.why == "lost" ? tr("monitor.disconnected") : whyNot(refused.why, "files.failed"), systemImage: "folder")
            } actions: {
                Button(tr("retry")) { files.refresh() }.glassButton()
            }
            .padding(.top, 40)
        } else if let folder = files.folder {
            LazyVStack(alignment: .leading, spacing: 0) {
                if files.stale { remark(tr("monitor.disconnected")) }
                // Before them all: one looked for may be of the rest.
                if folder.cut { remark(tr("files.cut", folder.entries.count)) }
                if folder.entries.isEmpty {
                    ContentUnavailableView(tr("files.empty"), systemImage: "folder").padding(.top, 40)
                }
                ForEach(folder.entries.indices, id: \.self) { at in
                    EntryRow(entry: folder.entries[at], compact: compact) { files.tap(folder.entries[at]) }
                }
            }
        } else {
            ProgressView().padding(.top, 72)
        }
    }

    /// A line over the rows, about them.
    private func remark(_ text: String) -> some View {
        Text(text)
            .font(.footnote)
            .foregroundStyle(.secondary)
            .padding(.horizontal, compact ? 8 : 12)
            .padding(.vertical, 8)
    }
}

private struct EntryRow: View {
    let entry: HostEntry
    let compact: Bool
    let action: () -> Void

    private var symbol: String {
        switch entry.kind {
        case "folder": return "folder"
        case "picture": return "photo"
        case "link": return "link"
        default: return "doc.text"
        }
    }

    var body: some View {
        let folder = entry.kind == "folder"
        Button(action: action) {
            HStack(spacing: compact ? 8 : 12) {
                Image(systemName: symbol)
                    .foregroundStyle(folder ? .primary : .secondary)
                    .frame(width: 24)
                Text(legible(entry.name))
                    .font(compact ? .subheadline : .body)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if let size = entry.size {
                    Text(size).font(.footnote.monospacedDigit()).foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, compact ? 8 : 12)
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(entry.kind == "other")
        .accessibilityValue(folder ? tr("files.folder") : "")
    }
}

// MARK: a file's page

/// A file of the host's, as a chat shows one (`FileSheet`), with the file
/// itself to share or to save.
private struct FilePage: View {
    let file: OpenFile
    let files: HostFiles

    var body: some View {
        FileSheet(
            path: file.shown?.path ?? file.place.path,
            file: file.shown,
            refused: file.refused.map { $0 == "lost" ? tr("perf.net.link_down") : whyNot($0, "chat.file.failed") },
            // Read only while it is looked at: a copy on its way draws the
            // foot again, not all that is in the file.
            progress: file.shown == nil ? file.fraction : nil,
            original: file.copy,
            // It can be shared from there.
            onBig: { file.given = true },
            foot: file.shown == nil ? nil : AnyView(FileFoot(file: file, files: files))
        )
    }
}

/// Under the file: share it, or save it to this device; how much of it is
/// here, while it comes for that; and why it did not.
private struct FileFoot: View {
    let file: OpenFile
    let files: HostFiles
    @ObservedObject private var lang = AppLanguage.shared
    @Environment(\.scenePhase) private var phase
    /// A picture is on its way into the photo library.
    @State private var adding = false
    @State private var saved = false
    /// The copy the system's page puts where it is told.
    @State private var moving: URL?
    /// Where the share sheet comes up from, on an iPad.
    @State private var spot = UIView()

    /// Another app's page comes up only over this one in front, not over
    /// whatever is by the time a long copy is here.
    private var due: OpenFile.Due? { file.copy != nil && phase == .active ? file.due : nil }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let why = file.why { Text(why).font(.footnote).foregroundStyle(.red) }
            if let progress = file.progress, file.due != nil {
                HStack(spacing: 12) {
                    if let fraction = file.fraction {
                        ProgressView(value: fraction)
                        // As wide from the first to the last, for the bar to
                        // stay as long.
                        Text(verbatim: "\(Int(fraction * 100))%")
                            .font(.footnote.monospacedDigit())
                            .foregroundStyle(.secondary)
                            .frame(minWidth: 38, alignment: .trailing)
                    } else {
                        ProgressView()
                        Text(Int64(clamping: progress.here), format: .byteCount(style: .file))
                            .font(.footnote.monospacedDigit())
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    Button { files.cancelFetch() } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 14, weight: .semibold))
                            .frame(width: 44, height: 44)
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(tr("cancel"))
                }
                .frame(height: 48)
            } else {
                HStack(spacing: 12) {
                    Button { files.fetch(.share) } label: { face(tr("chat.share"), "square.and.arrow.up") }
                    if file.shown?.image != nil {
                        Menu {
                            Button { files.fetch(.photos) } label: { Label(tr("files.save_photos"), systemImage: "photo") }
                            Button { files.fetch(.files) } label: { Label(tr("files.save_files"), systemImage: "folder") }
                        } label: { save }
                            .menuStyle(.button)
                    } else {
                        Button { files.fetch(.files) } label: { save }
                    }
                }
                .buttonStyle(.plain)
                .disabled(adding)
            }
        }
        .padding(.horizontal, 20)
        .padding(.top, 10)
        .padding(.bottom, 8)
        .background(Spot(view: spot))
        .onChange(of: due, initial: true) { _, due in
            guard let due, let copy = file.copy else { return }
            file.due = nil
            go(due, copy)
        }
        .fileMover(isPresented: Binding(get: { moving != nil }, set: { if !$0 { moving = nil } }), file: moving) { result in
            if case .success = result { saved = true }
            if case .failure(let error) = result, (error as? CocoaError)?.code != .userCancelled { file.why = tr("key.export.unwritten") }
        }
        .sensoryFeedback(.success, trigger: saved) { _, now in now }
        .task(id: saved) {
            guard saved else { return }
            try? await Task.sleep(for: .seconds(2.4))
            saved = false
        }
    }

    private var save: some View {
        face(tr(saved ? "files.saved" : "save"), saved ? "checkmark" : "square.and.arrow.down")
    }

    private func face(_ label: String, _ symbol: String) -> some View {
        Label(label, systemImage: symbol)
            .font(.subheadline.weight(.semibold))
            .lineLimit(1)
            .frame(maxWidth: .infinity)
            .frame(height: 48)
            .contentShape(Capsule())
            .glassBackground(in: .capsule, interactive: true, lifted: true)
    }

    private func go(_ due: OpenFile.Due, _ copy: URL) {
        if due != .files { file.given = true }
        switch due {
        case .share:
            let page = UIActivityViewController(activityItems: [copy], applicationActivities: nil)
            page.popoverPresentationController?.sourceView = spot
            // The first of the two buttons.
            page.popoverPresentationController?.sourceRect = CGRect(x: 0, y: 0, width: spot.bounds.width / 2, height: spot.bounds.height)
            var top = spot.window?.rootViewController
            while let over = top?.presentedViewController { top = over }
            top?.present(page, animated: true)
        case .photos:
            adding = true
            Task {
                let why = await addToPhotos(copy)
                adding = false
                saved = why == nil
                file.why = why.map { whyNot($0, "key.export.unwritten") }
            }
        case .files:
            // The system moves what it is given: one more copy, which on the
            // same disk takes no room, so that this one stays.
            let out = HostFiles.newFolder(in: file.into).appendingPathComponent(copy.lastPathComponent)
            if (try? FileManager.default.copyItem(at: copy, to: out)) != nil {
                moving = out
            } else {
                file.why = tr("key.export.unwritten")
            }
        }
    }
}

/// A spot on the page, for one of the system's own to come up from.
private struct Spot: UIViewRepresentable {
    let view: UIView

    func makeUIView(context: Context) -> UIView {
        view.isUserInteractionEnabled = false
        return view
    }

    func updateUIView(_ view: UIView, context: Context) {}
}
