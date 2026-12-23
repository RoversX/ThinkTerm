import SwiftUI
import UIKit

/// ThinkTerm's install on a host from here, or its update to this app's
/// release, as the core tells it ("host_install", `install::Sheet`): where
/// it is, what it asks, what the host printed, how it ended. The Android
/// app reads the same (HostInstall.kt).
struct HostInstall: Decodable, Equatable {
    let id: UInt64
    /// The host had an older ThinkTerm; else it had none.
    let update: Bool
    /// The release the host is brought to: this app's.
    let version: String
    /// "connecting", "probing", "asking", "looking_up", "installing",
    /// "handing_over", "asking_restart", "stopping" or "done".
    let phase: String
    /// Leaving now stops it: not once the host is being changed.
    let mayStop: Bool
    /// What an update does about a desktop app the installer did not put
    /// there: "absent", "updated" (it comes along) or "left_behind"
    /// (`packageReason` says why it cannot).
    let package: String
    let packageReason: String
    /// "installed", "handed_over", "restarted", "left_running",
    /// "declined", "unavailable" or "failed"; nil while it runs.
    let done: String?
    /// Why it was unavailable or failed: "dev", "remote_command",
    /// "refused", "lookup", "installer" or "error".
    let why: String?
    let lines: [String]
    /// The download sources, in the order offered, and the command that
    /// installs from each by hand.
    let sources: [String]
    let commands: [String: String]
    let stopHint: String

    enum CodingKeys: String, CodingKey {
        case id, update, version, phase, package, done, why, lines, sources, commands
        case mayStop = "may_stop"
        case packageReason = "package_reason"
        case stopHint = "stop_hint"
    }

    /// The host answers with this release now: the next connection is
    /// made at once.
    var reconnects: Bool { ["installed", "handed_over", "restarted"].contains(done ?? "") }

    /// What the sheet says it is doing, while it does.
    var working: String? {
        switch phase {
        case "connecting": return tr("install.connecting")
        case "probing": return tr("install.probing")
        case "looking_up": return tr("install.lookingup")
        case "installing": return tr("install.installing")
        case "handing_over": return tr("install.handingover")
        case "stopping": return tr("install.stopping")
        default: return nil
        }
    }

    /// How it ended, in a sentence; nil while it runs.
    var outcome: String? {
        switch done {
        case nil: return nil
        case "installed": return tr("install.done.installed")
        case "handed_over": return tr("install.done.handedover")
        case "restarted": return tr("install.done.restarted")
        case "left_running": return tr("install.done.left", stopHint)
        case "declined": return tr("install.declined")
        default:
            switch why {
            case "dev": return tr("install.why.dev")
            case "remote_command": return tr("install.why.remote")
            case "refused": return tr("install.why.refused")
            case "windows": return tr("install.why.windows")
            case "lookup": return tr("install.why.lookup")
            case "installer": return tr("install.why.installer")
            default: return tr("install.why.error")
            }
        }
    }

    /// Whether it ended without the host being brought to this release.
    var stopped: Bool { done == "unavailable" || done == "failed" }

    /// Worth trying again: a step that may go another way next time.
    var retries: Bool { stopped && ["lookup", "installer", "error"].contains(why ?? "") }

    /// A download source as Settings names it: the desktop's words.
    static func sourceLabel(_ source: String) -> String {
        switch source {
        case "auto": return tr("install.source.auto")
        case "direct": return tr("install.source.direct")
        default: return source
        }
    }

    /// A mirror's host, not Auto or GitHub direct.
    static func isMirror(_ source: String) -> Bool {
        source != "auto" && source != "direct"
    }

    /// What `source` does, in plain words: as install.sh and the release
    /// lookup go about it.
    static func sourceNote(_ source: String) -> String {
        switch source {
        case "auto": return tr("install.source.auto.note")
        case "direct": return tr("install.source.direct.note")
        default: return tr("install.source.mirror.note", source)
        }
    }

    /// The download source the person keeps (`AppSettings.downloadSource`)
    /// when this sheet offers it, else Auto: the one shown, asked for and
    /// copied, as the Android app picks it.
    func chosenSource(_ kept: String) -> String {
        sources.contains(kept) ? kept : "auto"
    }

    /// What a connection's failure offers to do on the host: install where
    /// it has no ThinkTerm, update where it has an older one (the core's
    /// words, `find_cli` and `mismatch_text`); nil else.
    enum Offer { case install, update }

    static func offer(for reason: String) -> Offer? {
        let r = reason.lowercased()
        if r.contains("no thinkterm on the host") { return .install }
        if r.contains("runs an older thinkterm") { return .update }
        return nil
    }
}

/// ThinkTerm's install on the host, or its update to this app's release,
/// over the star sky in the connection card's place: the desktop's
/// question first -- what goes where, from which download source, the
/// sessions kept -- then what the host prints as it goes, and how it
/// ended. The Android app draws the same (TerminalScreen.kt).
struct InstallCard: View {
    @ObservedObject var model: TerminalModel
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var lang = AppLanguage.shared

    var install: HostInstall
    var hostName: String
    var endpoint: String

    var body: some View {
        // As the connection card: spread out where there is room, a page
        // that scrolls where there is not.
        ViewThatFits(in: .vertical) {
            page(spread: true)
            ScrollView(.vertical, showsIndicators: false) {
                page(spread: false).padding(.top, 16)
            }
            .scrollBounceBehavior(.basedOnSize)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        // Every touch is the page's: none reaches the terminal under it.
        .contentShape(Rectangle())
    }

    private func page(spread: Bool) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            if spread { Spacer(minLength: 24) }
            words
            if spread {
                Spacer(minLength: 28)
                Spacer(minLength: 0)
            } else {
                Color.clear.frame(height: 28)
            }
            buttons
                .padding(.bottom, 20)
        }
        .multilineTextAlignment(.leading)
        .foregroundColor(.white)
        .frame(maxWidth: 520, alignment: .leading)
        .padding(.horizontal, 28)
        .frame(maxWidth: .infinity)
    }

    private var said: Color { .white.opacity(0.85) }

    private var words: some View {
        VStack(alignment: .leading, spacing: 18) {
            if install.stopped {
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(.system(size: 34, weight: .semibold))
                    .foregroundColor(.orange)
            } else if install.reconnects {
                Image(systemName: "checkmark.circle.fill")
                    .font(.system(size: 34, weight: .semibold))
                    .foregroundColor(.green)
            }
            VStack(alignment: .leading, spacing: 6) {
                Text(tr(install.update ? "install.title.update" : "install.title", install.version))
                    .font(.system(size: 17, weight: .semibold))
                    .foregroundColor(install.stopped ? .orange : .white.opacity(0.7))
                Text(hostName)
                    .font(.system(size: 34, weight: .bold))
                    .lineLimit(1)
                    .minimumScaleFactor(0.5)
                if !endpoint.isEmpty {
                    Text(endpoint)
                        .font(.system(size: 15, design: .monospaced))
                        .foregroundColor(.white.opacity(0.55))
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            state
            if !install.lines.isEmpty { log }
        }
        // Stars pass behind the words: a soft shadow keeps them clear.
        .shadow(color: .black.opacity(0.6), radius: 8)
    }

    @ViewBuilder private var state: some View {
        if install.phase == "asking" {
            Text(tr(install.update ? "install.body.update" : "install.body"))
                .font(.system(size: 16))
                .foregroundColor(said)
                .fixedSize(horizontal: false, vertical: true)
            switch install.package {
            case "updated":
                Text(tr("install.package.updated"))
                    .font(.system(size: 15))
                    .foregroundColor(said)
                    .fixedSize(horizontal: false, vertical: true)
            case "left_behind":
                Text(tr("install.package.left", install.packageReason))
                    .font(.system(size: 15))
                    .foregroundColor(.orange)
                    .fixedSize(horizontal: false, vertical: true)
            default:
                EmptyView()
            }
            sources
            if install.update {
                Toggle(isOn: $settings.keepSessionsOnUpdate) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(tr("install.keep"))
                            .font(.system(size: 16, weight: .medium))
                            .foregroundColor(.white)
                        Text(tr("install.keep.note"))
                            .font(.system(size: 13))
                            .foregroundColor(.white.opacity(0.6))
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .tint(.accentColor)
            }
            if let command = install.commands[chosenSource] {
                InstallCommand(command: command)
            }
        } else if install.phase == "asking_restart" {
            Text(tr("install.restart.title"))
                .font(.system(size: 19, weight: .semibold))
                .foregroundColor(.white)
            Text(tr("install.restart.body"))
                .font(.system(size: 16))
                .foregroundColor(said)
                .fixedSize(horizontal: false, vertical: true)
        } else if let outcome = install.outcome {
            Text(outcome)
                .font(.system(size: 17))
                .foregroundColor(said)
                .fixedSize(horizontal: false, vertical: true)
        } else if let working = install.working {
            HStack(spacing: 12) {
                Spinner(color: .white).frame(width: 18, height: 18)
                Text(working)
                    .font(.system(size: 17))
                    .foregroundColor(said)
            }
        }
    }

    /// The download source chosen in Settings, or Auto when that one is
    /// not offered.
    private var chosenSource: String {
        install.chosenSource(settings.downloadSource)
    }

    /// Where the host downloads the release from, as the desktop's
    /// Settings has it: one row with the choice, a menu of the others (the
    /// chosen one kept for next time), and what the choice does in plain
    /// words.
    private var sources: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 12) {
                Text(tr("install.source"))
                    .font(.system(size: 16, weight: .medium))
                    .foregroundColor(.white)
                Spacer(minLength: 0)
                Menu {
                    ForEach(install.sources.filter { !HostInstall.isMirror($0) }, id: \.self) { sourceChoice($0) }
                    Section(tr("install.source.mirrors")) {
                        ForEach(install.sources.filter(HostInstall.isMirror), id: \.self) { sourceChoice($0) }
                    }
                } label: {
                    HStack(spacing: 5) {
                        Text(HostInstall.sourceLabel(chosenSource))
                            .font(.system(size: 15, weight: .medium))
                            .lineLimit(1)
                        Image(systemName: "chevron.up.chevron.down")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundColor(.white.opacity(0.7))
                    }
                    .foregroundColor(.white)
                    .padding(.leading, 14)
                    .padding(.trailing, 12)
                    .padding(.vertical, 8)
                    .contentShape(Capsule())
                }
                .menuStyle(.button)
                .buttonStyle(.plain)
                // Glass, as the card's buttons are.
                .glassCapsule()
            }
            Text(HostInstall.sourceNote(chosenSource) + "\n" + tr("install.source.check"))
                .font(.system(size: 13))
                .foregroundColor(.white.opacity(0.6))
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    /// One download source in the menu, the chosen one checked.
    private func sourceChoice(_ source: String) -> some View {
        Button {
            settings.downloadSource = source
        } label: {
            if source == chosenSource {
                Label(HostInstall.sourceLabel(source), systemImage: "checkmark")
            } else {
                Text(HostInstall.sourceLabel(source))
            }
        }
    }

    /// What the install has said, and the host's output, the newest in
    /// view.
    private var log: some View {
        ScrollViewReader { reader in
            ScrollView(.vertical) {
                Text(install.lines.joined(separator: "\n"))
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundColor(.white.opacity(0.7))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                Color.clear.frame(height: 1).id("end")
            }
            .frame(maxHeight: 240)
            .background(.black.opacity(0.35), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .onAppear { reader.scrollTo("end", anchor: .bottom) }
            .onChange(of: install.lines) { _, _ in
                withAnimation(.easeOut(duration: 0.2)) { reader.scrollTo("end", anchor: .bottom) }
            }
        }
    }

    @ViewBuilder private var buttons: some View {
        VStack(spacing: 10) {
            if install.phase == "asking" {
                lead(tr(install.update ? "install.go.update" : "install.go")) { model.installAnswer(go: true) }
                plain(tr("cancel")) { model.installClose() }
            } else if install.phase == "asking_restart" {
                lead(tr("install.leave")) { model.installRestart(false) }
                plain(tr("install.restart")) { model.installRestart(true) }
            } else if install.done != nil, !install.reconnects {
                if install.retries {
                    lead(tr("retry")) { model.installStart(update: install.update) }
                    plain(tr("close")) { model.installClose() }
                } else {
                    lead(tr("close")) { model.installClose() }
                }
            } else if install.done == nil, install.mayStop {
                plain(tr("cancel")) { model.installClose() }
            }
        }
    }

    /// The one that leads: glass in the desktop's blue.
    private func lead(_ label: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(label)
                .font(.system(size: 17, weight: .semibold))
                .foregroundColor(.white)
                .frame(maxWidth: .infinity)
                .frame(height: 54)
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .glassCapsule(tint: .accentColor)
    }

    private func plain(_ label: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(label)
                .font(.system(size: 17, weight: .medium))
                .foregroundColor(.white)
                .frame(maxWidth: .infinity)
                .frame(height: 50)
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .glassCapsule()
    }
}

/// The command that does the same by hand, on the host; a tap copies it.
private struct InstallCommand: View {
    var command: String
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(tr("install.manual"))
                    .font(.system(size: 13))
                    .foregroundColor(.white.opacity(0.7))
                Spacer()
                Text(tr(copied ? "copied" : "copy"))
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundColor(.white)
            }
            Button {
                UIPasteboard.general.string = command
                copied = true
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { copied = false }
            } label: {
                Text(command)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundColor(.white.opacity(0.75))
                    .lineLimit(3)
                    .truncationMode(.tail)
                    .multilineTextAlignment(.leading)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                    .background(.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
            .buttonStyle(.plain)
        }
    }
}
