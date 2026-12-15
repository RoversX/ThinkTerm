import SwiftUI
import UIKit

/// What the core tells of an agent that finished or waits on the person
/// (`Notify.onPublished`'s "agent_finished" and "agent_waiting"), and of a
/// program's notification ("program_notice": its title as the name, what
/// it said as the detail).
struct AgentTold: Decodable {
    let pane: Int
    let agent: String
    let name: String
    let place: String
    let thread: String?
    let detail: String
    let chat: Bool
    /// The card its tab shows, as the Agents panel's row draws it.
    let card: String?
    /// The person is looking at it already: its pane in front, or its chat.
    let seen: Bool?
    /// A finished one's state: "idle", "done" or "error".
    let state: String?
    /// A waiting one told before the connection was let go: no news.
    let again: Bool?
}

/// A word in the app that an agent finished, failed or waits on the
/// person, or that a program asked for a notification: a banner over
/// whatever is on show, while the app is in front. A tap goes to the agent
/// as a tap on its row in the Agents panel does, or to the program's pane,
/// on whichever host it is.
struct AgentNotice: Identifiable, Equatable {
    enum Kind { case finished, failed, waiting, notice }

    let id = UUID()
    let kind: Kind
    let told: AgentTold
    /// The host's name, said when its terminal is not the one on show.
    let hostName: String?

    static func == (a: AgentNotice, b: AgentNotice) -> Bool { a.id == b.id }

    var title: String {
        switch kind {
        case .finished: tr("agent.banner.finished", told.name)
        case .failed: tr("agent.banner.failed", told.name)
        case .waiting: tr("chat.notify.title", told.name)
        // The program's title, or its pane's when it gave none.
        case .notice: told.name.isEmpty ? tr("notice.title") : told.name
        }
    }

    /// What it said of itself (OSC 7501: what it waits for, why it
    /// stopped), or its pane's title when it said nothing.
    var detail: String? {
        told.detail.isEmpty ? nil : told.detail
    }

    /// Where it is: the host, when not the one on show, and its place.
    var place: String {
        [hostName, told.place.isEmpty ? nil : told.place]
            .compactMap { $0 }
            .joined(separator: " · ")
    }
}

/// The banner on show, one at a time: the newest takes the place of one
/// still up. Main thread only.
final class AgentBanners {
    static let shared = AgentBanners()

    /// Goes to a host's terminal from wherever the app is (Threads' way
    /// there, `ThreadsHome`), by the host's id.
    var openTerminal: ((UUID) -> Void)?

    private var notice: AgentNotice?
    private weak var model: TerminalModel?
    private var window: UIWindow?
    private var hosting: UIHostingController<AgentBannerView>?
    private var hideTimer: Timer?

    /// How long a banner stays when nobody touches it.
    private static let shownFor: TimeInterval = 5

    func post(_ told: AgentTold, kind: AgentNotice.Kind, from model: TerminalModel) {
        guard told.seen != true, told.again != true, !TerminalModel.automated,
              UIApplication.shared.applicationState == .active else { return }
        let notice = AgentNotice(
            kind: kind,
            told: told,
            hostName: model.isOnScreen ? nil : model.host.map { $0.name.isEmpty ? $0.hostname : $0.name }
        )
        // The one on show only once it shows: one that cannot leaves the
        // banner up as it was, and a tap on it goes where it says.
        guard present(notice, model: model) else { return }
        self.notice = notice
        self.model = model
    }

    /// The agent in `pane` of `model`'s host no longer waits: a banner
    /// saying it does goes.
    func resumed(pane: Int, from model: TerminalModel) {
        guard let notice, notice.kind == .waiting, notice.told.pane == pane, self.model === model else { return }
        dismiss()
    }

    /// The banner `id` tapped (not one come in its place meanwhile): its
    /// agent, as the Agents panel shows one -- its chat when chats come
    /// first and it has one, else its pane -- on its host's terminal,
    /// brought on show when another is. As a tap on that row does, one
    /// whose agent has a chat asks first whether chats come first, until
    /// that was asked.
    func open(_ id: UUID) {
        guard let notice, notice.id == id, let model else { return }
        dismiss()
        if notice.told.chat && !AppSettings.shared.chatFirstAsked {
            askChatFirst { [weak self] in self?.go(to: notice, in: model) }
        } else {
            go(to: notice, in: model)
        }
    }

    private func go(to notice: AgentNotice, in model: TerminalModel) {
        let told = notice.told
        if told.chat && AppSettings.shared.chatFirst {
            model.openChat(pane: told.pane, agent: told.agent, place: told.place.isEmpty ? told.name : told.place, thread: told.thread)
        } else {
            model.closeChat()
            model.chromeClick("pane", pane: told.pane)
        }
        model.agentShown()
        if !model.isOnScreen { openTerminal?(model.host?.id ?? Sessions.probeId) }
    }

    /// Whether chats come first, asked as the lists ask it
    /// (`ChatFirstAsk`), over whatever is on show; then `then`.
    private func askChatFirst(then: @escaping () -> Void) {
        let scene = UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .first { $0.activationState == .foregroundActive }
        var top = scene?.windows.first { $0.windowLevel == .normal && !$0.isHidden }?.rootViewController
        while let presented = top?.presentedViewController { top = presented }
        guard let top else { return then() }
        let answer = { (chat: Bool) in
            AppSettings.shared.chatFirst = chat
            AppSettings.shared.chatFirstAsked = true
            then()
        }
        let alert = UIAlertController(title: tr("chat.ask.title"), message: tr("chat.ask.body"), preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: tr("chat.ask.chat"), style: .default) { _ in answer(true) })
        alert.addAction(UIAlertAction(title: tr("chat.ask.terminal"), style: .default) { _ in answer(false) })
        top.present(alert, animated: true)
    }

    func dismiss() {
        hideTimer?.invalidate()
        hideTimer = nil
        notice = nil
        guard let window else { return }
        self.window = nil
        hosting = nil
        UIView.animate(withDuration: 0.2, animations: {
            window.alpha = 0
            window.transform = CGAffineTransform(translationX: 0, y: -12)
        }, completion: { _ in window.isHidden = true })
    }

    /// Whether it shows.
    private func present(_ notice: AgentNotice, model: TerminalModel) -> Bool {
        guard let scene = UIApplication.shared.connectedScenes
            .compactMap({ $0 as? UIWindowScene })
            .first(where: { $0.activationState == .foregroundActive }),
            let main = scene.windows.first(where: { $0.windowLevel == .normal && !$0.isHidden }) else { return false }
        let id = notice.id
        let view = AgentBannerView(notice: notice, core: model.core, iconsRevision: model.iconsRevision,
                                   onOpen: { [weak self] in self?.open(id) },
                                   onDismiss: { [weak self] in self?.dismiss() })
        // Sized to the banner alone, so every touch beside it reaches the
        // app under it.
        let bounds = main.bounds
        let width = min(bounds.width - 24, 460)
        let fresh = window == nil || window?.windowScene !== scene
        if fresh {
            window?.isHidden = true
            let made = BannerWindow(windowScene: scene)
            // Over the app's sheets and covers; under the app lock's window
            // (`.alert + 1`), which nothing may show over.
            made.windowLevel = UIWindow.Level(rawValue: UIWindow.Level.normal.rawValue + 1)
            let hosting = UIHostingController(rootView: view)
            hosting.view.backgroundColor = .clear
            made.rootViewController = hosting
            window = made
            self.hosting = hosting
        } else {
            hosting?.rootView = view
        }
        guard let window, let hosting else { return false }
        // Light or dark as the app on show is (the terminal sets its own),
        // not as the phone is.
        window.overrideUserInterfaceStyle = main.traitCollection.userInterfaceStyle
        let height = hosting.sizeThatFits(in: CGSize(width: width, height: .greatestFiniteMagnitude)).height
        window.transform = .identity
        window.frame = CGRect(x: (bounds.width - width) / 2, y: main.safeAreaInsets.top + 4, width: width, height: height)
        if fresh || window.isHidden {
            window.alpha = 0
            window.transform = CGAffineTransform(translationX: 0, y: -12)
            window.isHidden = false
            UIView.animate(withDuration: 0.32, delay: 0, usingSpringWithDamping: 0.82, initialSpringVelocity: 0) {
                window.alpha = 1
                window.transform = .identity
            }
        }
        hideTimer?.invalidate()
        // In the common modes: it goes while a list is scrolled too.
        let timer = Timer(timeInterval: Self.shownFor, repeats: false) { [weak self] _ in
            self?.dismiss()
        }
        RunLoop.main.add(timer, forMode: .common)
        hideTimer = timer
        return true
    }
}

/// The banner's own window, which never takes the keys: the terminal's
/// keyboard stays with it, a tap on the banner included.
private final class BannerWindow: UIWindow {
    override var canBecomeKey: Bool { false }
}

/// The banner itself: what happened, to which agent and where; a tap goes
/// there, a flick up puts it away.
struct AgentBannerView: View {
    let notice: AgentNotice
    /// Its host's core, which draws the agent's card.
    let core: Core
    let iconsRevision: UInt64
    let onOpen: () -> Void
    let onDismiss: () -> Void
    @GestureState private var lift: CGFloat = 0

    var body: some View {
        HStack(spacing: 12) {
            lead
            VStack(alignment: .leading, spacing: 2) {
                Text(notice.title)
                    .font(.subheadline.weight(.semibold))
                    .lineLimit(1)
                if let detail = notice.detail {
                    Text(detail)
                        .font(.subheadline)
                        .lineLimit(3)
                }
                if !notice.place.isEmpty {
                    Text(notice.place)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
            Spacer(minLength: 0)
            Image(systemName: "chevron.right")
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(.tertiary)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .glassPanel(radius: 22)
        .contentShape(RoundedRectangle(cornerRadius: 22, style: .continuous))
        .offset(y: min(lift, 0))
        .onTapGesture(perform: onOpen)
        .gesture(
            DragGesture(minimumDistance: 8)
                .updating($lift) { drag, lift, _ in lift = drag.translation.height }
                .onEnded { drag in if drag.translation.height < -16 { onDismiss() } }
        )
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isButton)
        .accessibilityAction(named: Text(tr("close"))) { onDismiss() }
    }

    /// The agent's card, as its Agents row has it, what happened marked at
    /// its corner; the mark alone for an agent with no card.
    @ViewBuilder
    private var lead: some View {
        if let card = notice.told.card {
            // The card's own square, not the room a row keeps beside it for
            // a second card: the mark sits on the card's rim.
            ThreadCards(core: core, icons: [card], revision: iconsRevision, size: 40)
                .frame(width: 40, height: 40, alignment: .topLeading)
                .overlay(alignment: .bottomTrailing) {
                    Image(systemName: symbol)
                        .font(.system(size: 17, weight: .bold))
                        .symbolRenderingMode(.palette)
                        .foregroundStyle(.white, tint)
                        .background(Circle().fill(.black.opacity(0.35)).padding(-1))
                        .offset(x: 3, y: 3)
                }
        } else {
            Image(systemName: symbol)
                .font(.system(size: 30, weight: .semibold))
                .symbolRenderingMode(.palette)
                .foregroundStyle(.white, tint)
                .frame(width: 40)
        }
    }

    private var symbol: String {
        switch notice.kind {
        case .finished: "checkmark.circle.fill"
        case .failed: "exclamationmark.circle.fill"
        case .waiting: "bell.circle.fill"
        case .notice: "info.circle.fill"
        }
    }

    private var tint: Color {
        switch notice.kind {
        case .finished: .green
        case .failed: .orange
        case .waiting, .notice: .accentColor
        }
    }
}
