import SwiftUI
import Combine

/// The app's preferences, one object for every screen: the Settings tab
/// edits them with no terminal open, and an open terminal follows them
/// as they change. The sections follow the approved prototype; the rows
/// marked "not read yet" are stored so the screen is whole, and the code
/// that honours them comes later.
final class AppSettings: ObservableObject {
    static let shared = AppSettings()

    // MARK: general

    /// A tag of Resources/strings.json, or "system" to follow the phone's.
    /// The views watch AppLanguage, so a change relabels them at once.
    @Published var language: String {
        didSet {
            defaults.set(language, forKey: "lang")
            AppLanguage.shared.tag = language
        }
    }

    // MARK: appearance

    /// A scheme name from schemes.json, or "desktop" to follow the host's.
    @Published var schemeName: String {
        didSet { defaults.set(schemeName, forKey: "scheme.name") }
    }
    /// The text size a connection starts at, in points.
    @Published var fontSize: Double {
        didSet { defaults.set(fontSize, forKey: "font.size") }
    }
    /// One of the bundled faces; a change reconnects to shape with it.
    @Published var fontFamily: String {
        didSet { defaults.set(fontFamily, forKey: "font.family") }
    }
    /// "off", "3", "45" or "7": a WCAG floor text is lifted to.
    @Published var contrast: String {
        didSet { defaults.set(contrast, forKey: "text.contrast") }
    }

    // MARK: terminal

    /// Smooth (by the pixel, with inertia) or stepped (whole rows).
    @Published var smoothScroll: Bool {
        didSet { defaults.set(smoothScroll, forKey: "scroll.smooth") }
    }
    /// A thin bar at the right while the scrollback moves.
    @Published var scrollbar: Bool {
        didSet { defaults.set(scrollbar, forKey: "scroll.bar") }
    }
    /// "auto" (the program's), "block", "bar" or "underline".
    @Published var cursorStyle: String {
        didSet { defaults.set(cursorStyle, forKey: "cursor.style") }
    }
    /// The core blinks the cursor, or holds it steady.
    @Published var cursorBlink: Bool {
        didSet { defaults.set(cursorBlink, forKey: "cursor.blink") }
    }
    /// A pane's bell buzzes the phone.
    @Published var bell: Bool {
        didSet { defaults.set(bell, forKey: "bell") }
    }
    /// "auto" or "live": the server's panes follow a divider drag as it
    /// goes; "release": once, when the finger lifts.
    @Published var resizeMode: String {
        didSet { defaults.set(resizeMode, forKey: "resize.mode") }
    }

    // MARK: interface

    /// The bars over split panes; off, the rows go to the terminal.
    @Published var paneBars: Bool {
        didSet { defaults.set(paneBars, forKey: "ui.panebars") }
    }
    @Published var windowTabWidth: Int {
        didSet { defaults.set(windowTabWidth, forKey: "ui.tab.width") }
    }
    @Published var paneTabWidth: Int {
        didSet { defaults.set(paneTabWidth, forKey: "ui.pane.tab.width") }
    }

    /// On a phone held upright, the terminal's sidebar covers the whole
    /// screen, coming in over it as the screen blurs away, and goes with
    /// a swipe to the left; off, it is the drawer the screen slides off.
    /// A wide screen keeps its column either way.
    @Published var sidebarCover: Bool {
        didSet { defaults.set(sidebarCover, forKey: "ui.sidebar.cover") }
    }

    /// A tap on an agent in the Agents list, or on a thread one runs in on
    /// Threads, opens its chat (Codex, Pi, OpenCode) rather than its
    /// terminal; off, its chat button still does.
    @Published var chatFirst: Bool {
        didSet {
            defaults.set(chatFirst, forKey: "chat.first")
            chatFirstAsked = true
        }
    }

    /// Whether such a tap opens the chat or the terminal was chosen:
    /// asked at the first tap on an agent with a chat (`ChatFirstAsk`), or
    /// set here. Whoever had set it before it was asked is not asked.
    @Published var chatFirstAsked: Bool {
        didSet { defaults.set(chatFirstAsked, forKey: "chat.first.asked") }
    }

    /// How large the chat's text is: "s", "m", "l" or "xl".
    @Published var chatText: String {
        didSet { defaults.set(chatText, forKey: "chat.text") }
    }

    /// How a reply shows while the agent writes it: "stream", growing as it
    /// is written, or "blocks", each part shown once written whole.
    @Published var chatReveal: String {
        didSet { defaults.set(chatReveal, forKey: "chat.reveal") }
    }

    /// How the sidebar shows the Spaces: "list", every Space a row that
    /// folds, or "menu", the Space on show with the others in its menu,
    /// as the desktop's sidebar has them. No longer offered: the lists show
    /// one Space at a time, its menu at their head (`SpaceList`).
    @Published var spaces: String {
        didSet { defaults.set(spaces, forKey: "ui.spaces") }
    }

    /// The host whose Space the lists show (Threads home, a terminal's
    /// sidebar), by its id: the one looked at last, kept from one launch to
    /// the next.
    @Published var spaceHost: String {
        didSet { defaults.set(spaceHost, forKey: "spaces.host") }
    }

    /// Threads home and the sidebar share "all" across host switches.
    /// A single Space is "", and "repos" applies on Threads home only.
    @Published var homeView: String {
        didSet { defaults.set(homeView, forKey: "home.view") }
    }

    /// Threads lists only the threads the Status panel has something in
    /// (the eye in its bar), kept from one launch to the next.
    @Published var agentsOnly: Bool {
        didSet { defaults.set(agentsOnly, forKey: "home.agents") }
    }

    /// Threads home lists the projects of every host by the git repository
    /// they are in, rather than host by host.
    @Published var byRepo: Bool {
        didSet { defaults.set(byRepo, forKey: "home.repos") }
    }

    /// A repository's group says the host its remote is on, not only the
    /// owner: `github.com/owner/repo`.
    @Published var repoHost: Bool {
        didSet { defaults.set(repoHost, forKey: "home.repos.host") }
    }

    /// The starry sky is felt as well as seen: at launch, and as a
    /// connection's sky rushes off (`SkyHaptics`).
    @Published var skyHaptics: Bool {
        didSet { defaults.set(skyHaptics, forKey: "sky.haptics") }
    }

    // MARK: keyboard

    /// A tap on a key taps back. The key bar and the key panel read it.
    @Published var hapticKeys: Bool {
        didSet { defaults.set(hapticKeys, forKey: "key.haptics") }
    }
    /// A hardware keyboard's left Option sends Alt (the right one types
    /// the layout's characters), as on the desktop; off, both type them.
    @Published var leftOptionAlt: Bool {
        didSet { defaults.set(leftOptionAlt, forKey: "key.leftoptionalt") }
    }
    /// The key panel opens with the software keyboard.
    @Published var autoKeyPanel: Bool {
        didSet { defaults.set(autoKeyPanel, forKey: "key.autopanel") }
    }
    /// How many rows of keys the bar has: 1, scrolling along, or 2, every
    /// key in sight.
    @Published var keyBarRows: Int {
        didSet { defaults.set(keyBarRows, forKey: "keybar.rows") }
    }
    /// The keys of the bar of one row and of the bar of two, as
    /// `KeyBarLayout.encode` writes them; empty for the keys it comes with.
    @Published var keyBarOne: String {
        didSet { defaults.set(keyBarOne, forKey: "keybar.one") }
    }
    @Published var keyBarTwo: String {
        didSet { defaults.set(keyBarTwo, forKey: "keybar.two") }
    }

    /// The bar's keys by row, for one row or two.
    func keyBar(two: Bool, columns: Int = 7) -> [[String]] {
        KeyBarLayout.decode(two ? keyBarTwo : keyBarOne, two: two, columns: columns)
    }

    /// Keep `rows` as the bar's keys for one row or two; nil, back to the
    /// keys it comes with.
    func setKeyBar(two: Bool, _ rows: [[String]]?) {
        let stored = rows.map(KeyBarLayout.encode) ?? ""
        if two { keyBarTwo = stored } else { keyBarOne = stored }
    }

    // MARK: gestures

    /// A pinch on the terminal steps the text size.
    @Published var pinchZoom: Bool {
        didSet { defaults.set(pinchZoom, forKey: "gesture.pinch") }
    }
    /// A two-finger swipe down puts the keyboard away.
    @Published var twoFingerHidesKeyboard: Bool {
        didSet { defaults.set(twoFingerHidesKeyboard, forKey: "gesture.twofinger") }
    }
    /// A long press starts the system's text selection.
    @Published var longPressSelects: Bool {
        didSet { defaults.set(longPressSelects, forKey: "gesture.longpress") }
    }

    // MARK: connection

    /// Redial when the connection drops; off, wait to be asked.
    @Published var autoReconnect: Bool {
        didSet { defaults.set(autoReconnect, forKey: "conn.autoreconnect") }
    }
    /// Seconds between ssh keep-alives, 0 for none; the next connection
    /// takes it.
    @Published var keepAliveSeconds: Int {
        didSet { defaults.set(keepAliveSeconds, forKey: "conn.keepalive") }
    }
    /// Hold the connection when the app goes to the background, for as
    /// long as iOS allows; off, drop it at once and redial on return.
    @Published var keepSessionInBackground: Bool {
        didSet { defaults.set(keepSessionInBackground, forKey: "conn.background") }
    }
    /// Move a connection to QUIC once signed in over SSH, where the host's
    /// ThinkTerm offers it; the next connection takes it. On unless turned
    /// off: only a change is stored, so a phone that turned it off keeps
    /// it off.
    @Published var quic: Bool {
        didSet { defaults.set(quic, forKey: "conn.quic") }
    }
    /// Move a host reached through the app's own tailnet to QUIC through
    /// it too, with `quic` on; the next connection takes it. Off unless
    /// turned on.
    @Published var quicTailnet: Bool {
        didSet { defaults.set(quicTailnet, forKey: "conn.quictailnet") }
    }
    /// A connected computer's menu offers its Server Status page.
    @Published var serverStatus: Bool {
        didSet { defaults.set(serverStatus, forKey: "monitor.enabled") }
    }
    /// Where a host's install of ThinkTerm from here downloads the release
    /// from: "auto", "direct" or a mirror's host, as the desktop's setting
    /// of the same name (`InstallCard`).
    @Published var downloadSource: String {
        didSet { defaults.set(downloadSource, forKey: "install.source") }
    }
    /// A host's update from here hands the running server's sessions to
    /// the new version rather than ask to stop it, as on the desktop.
    @Published var keepSessionsOnUpdate: Bool {
        didSet { defaults.set(keepSessionsOnUpdate, forKey: "install.keepsessions") }
    }

    // MARK: diagnostics

    /// The core's counters over the terminal.
    @Published var devMode: Bool {
        didSet { defaults.set(devMode, forKey: "dev.mode") }
    }

    /// The first run's pages were gone through (`Onboarding`).
    @Published var onboarded: Bool {
        didSet { defaults.set(onboarded, forKey: "onboarded") }
    }

    private let defaults = UserDefaults.standard

    private init() {
        let d = UserDefaults.standard
        language = d.string(forKey: "lang") ?? "system"
        schemeName = d.string(forKey: "scheme.name") ?? Schemes.followDesktop
        let size = d.double(forKey: "font.size")
        fontSize = size > 0 ? size : 11
        fontFamily = d.string(forKey: "font.family") ?? "JetBrains Mono"
        contrast = d.string(forKey: "text.contrast") ?? "off"
        smoothScroll = d.object(forKey: "scroll.smooth") as? Bool ?? true
        scrollbar = d.object(forKey: "scroll.bar") as? Bool ?? false
        cursorStyle = d.string(forKey: "cursor.style") ?? "block"
        cursorBlink = d.object(forKey: "cursor.blink") as? Bool ?? true
        bell = d.object(forKey: "bell") as? Bool ?? false
        resizeMode = d.string(forKey: "resize.mode") ?? "auto"
        paneBars = d.object(forKey: "ui.panebars") as? Bool ?? true
        windowTabWidth = d.object(forKey: "ui.tab.width") as? Int ?? 180
        paneTabWidth = d.object(forKey: "ui.pane.tab.width") as? Int ?? 180
        sidebarCover = d.object(forKey: "ui.sidebar.cover") as? Bool ?? true
        chatFirst = d.object(forKey: "chat.first") as? Bool ?? false
        chatFirstAsked = d.object(forKey: "chat.first.asked") as? Bool ?? (d.object(forKey: "chat.first") != nil)
        chatText = d.string(forKey: "chat.text") ?? "m"
        chatReveal = d.string(forKey: "chat.reveal") ?? "stream"
        spaces = d.string(forKey: "ui.spaces") ?? "list"
        spaceHost = d.string(forKey: "spaces.host") ?? ""
        homeView = d.string(forKey: "home.view") ?? ""
        agentsOnly = d.object(forKey: "home.agents") as? Bool ?? false
        byRepo = d.object(forKey: "home.repos") as? Bool ?? false
        repoHost = d.object(forKey: "home.repos.host") as? Bool ?? false
        skyHaptics = d.object(forKey: "sky.haptics") as? Bool ?? true
        hapticKeys = d.object(forKey: "key.haptics") as? Bool ?? true
        leftOptionAlt = d.object(forKey: "key.leftoptionalt") as? Bool ?? true
        autoKeyPanel = d.object(forKey: "key.autopanel") as? Bool ?? false
        keyBarRows = d.object(forKey: "keybar.rows") as? Int ?? 1
        keyBarOne = d.string(forKey: "keybar.one") ?? ""
        keyBarTwo = d.string(forKey: "keybar.two") ?? ""
        pinchZoom = d.object(forKey: "gesture.pinch") as? Bool ?? true
        twoFingerHidesKeyboard = d.object(forKey: "gesture.twofinger") as? Bool ?? true
        longPressSelects = d.object(forKey: "gesture.longpress") as? Bool ?? true
        autoReconnect = d.object(forKey: "conn.autoreconnect") as? Bool ?? true
        keepAliveSeconds = d.object(forKey: "conn.keepalive") as? Int ?? 30
        keepSessionInBackground = d.object(forKey: "conn.background") as? Bool ?? true
        quic = d.object(forKey: "conn.quic") as? Bool ?? true
        quicTailnet = d.object(forKey: "conn.quictailnet") as? Bool ?? false
        serverStatus = d.object(forKey: "monitor.enabled") as? Bool ?? true
        downloadSource = d.string(forKey: "install.source") ?? "auto"
        keepSessionsOnUpdate = d.object(forKey: "install.keepsessions") as? Bool ?? true
        devMode = d.object(forKey: "dev.mode") as? Bool ?? false
        onboarded = d.object(forKey: "onboarded") as? Bool ?? false
    }
}
