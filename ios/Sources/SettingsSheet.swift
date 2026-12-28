import AppLockKit
import SwiftUI

/// The app's preferences, as iOS's own Settings lays them out: a list of
/// what there is to set, each with its symbol, and a page for each. The
/// Settings tab and a terminal's menu show the same; from a terminal it
/// also offers the log. Every open terminal follows a change at once.
struct SettingsView: View {
    @ObservedObject var settings = AppSettings.shared
    @ObservedObject private var lang = AppLanguage.shared
    @Environment(\.dismiss) private var dismiss
    var showLog: Binding<Bool>?

    var body: some View {
        List {
            Section {
                row(.general)
                row(.security) { LockState() }
                row(.appearance)
                row(.terminal)
                row(.interface)
                row(.agents)
            }
            Section {
                row(.keyboard)
                row(.gestures)
                row(.connection)
                NavigationLink {
                    TailnetSettingsView()
                } label: {
                    SettingsRowLabel(symbol: TailnetSettingsView.symbol, tint: GlassTile.blue, title: "Tailscale") {
                        TailnetState()
                    }
                }
            }
            Section {
                row(.diagnostics)
                row(.about)
            }
        }
        .onPageBackdrop()
        .performancePage(.settings)
        .navigationTitle(tr("settings"))
    }

    private func row(_ page: SettingsPage) -> some View {
        row(page) { EmptyView() }
    }

    private func row<Value: View>(_ page: SettingsPage, @ViewBuilder value: () -> Value) -> some View {
        NavigationLink {
            // Show Welcome leaves Settings altogether, whichever way it came.
            SettingsPageView(page: page, showLog: showLog) { dismiss() }
        } label: {
            SettingsRowLabel(symbol: page.symbol, tint: page.tint, title: page.title, value: value)
        }
    }
}

/// The app lock on Settings' list: on or off.
private struct LockState: View {
    @ObservedObject private var lock = AppLock.shared
    @ObservedObject private var lang = AppLanguage.shared

    var body: some View {
        Text(tr(lock.enabled ? "status.on" : "status.off"))
    }
}

/// The tailnet on Settings' list: where it stands, with a dot of its
/// colour while it is on.
private struct TailnetState: View {
    @ObservedObject private var tailnet = TailnetStore.shared
    @ObservedObject private var lang = AppLanguage.shared

    var body: some View {
        let state = tailnet.enabled ? tailnet.status.state : "off"
        HStack(spacing: 6) {
            if state != "off" {
                Circle().fill(tailnet.color).frame(width: 8, height: 8)
            }
            Text(state == "off" ? tr("tn.off") : state == "connected" ? tr("tn.connected.short") : tailnet.summary)
        }
    }
}

/// What Settings has a page for.
enum SettingsPage {
    case general, security, appearance, terminal, interface, agents, keyboard, gestures, connection, diagnostics, about

    var title: String {
        switch self {
        case .general: return tr("sec.general")
        case .security: return tr("sec.security")
        case .appearance: return tr("sec.appearance")
        case .terminal: return tr("sec.terminal")
        case .interface: return tr("sec.interface")
        case .agents: return tr("sec.agents")
        case .keyboard: return tr("sec.keyboard")
        case .gestures: return tr("sec.gestures")
        case .connection: return tr("sec.connection")
        case .diagnostics: return tr("diagnostics")
        case .about: return tr("sec.about")
        }
    }

    /// The system's symbol for it, as iOS's Settings has one per row: the
    /// same picture as the Android app's.
    var symbol: String {
        switch self {
        case .general: return "gearshape.fill"
        case .security: return "lock.fill"
        case .appearance: return "paintpalette.fill"
        case .terminal: return "apple.terminal.fill"
        case .interface: return "rectangle.split.2x1.fill"
        case .agents: return "sparkles"
        case .keyboard: return "keyboard.fill"
        case .gestures: return "hand.tap.fill"
        case .connection: return "wifi"
        case .diagnostics: return "chart.bar.fill"
        case .about: return "info.circle.fill"
        }
    }

    /// The colour of its tile, as iOS's Settings colours its rows.
    var tint: GlassTile.Tint {
        switch self {
        case .general, .keyboard, .about: return GlassTile.gray
        case .appearance: return GlassTile.blue
        case .terminal: return GlassTile.indigo
        case .interface: return GlassTile.teal
        case .agents: return GlassTile.purple
        case .gestures: return GlassTile.orange
        case .connection, .security: return GlassTile.green
        case .diagnostics: return GlassTile.red
        }
    }
}

/// A row of Settings' list: its symbol on a glass tile of its colour, as
/// iOS's Settings has them, its name, and where it is worth a glance, what
/// it is set to.
struct SettingsRowLabel<Value: View>: View {
    let symbol: String
    let tint: GlassTile.Tint
    let title: String
    @ViewBuilder var value: Value

    var body: some View {
        HStack(spacing: 14) {
            GlassTile(symbol: symbol, tint: tint)
            Text(title).layoutPriority(1)
            Spacer(minLength: 8)
            value
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
    }
}

extension SettingsRowLabel where Value == EmptyView {
    init(symbol: String, tint: GlassTile.Tint, title: String) {
        self.init(symbol: symbol, tint: tint, title: title) { EmptyView() }
    }
}

/// A symbol on a tile, lit as the system's Liquid Glass icons are: in the
/// light, white on the colour, the colour a touch lighter at the top and
/// deeper at the foot; in the dark, the colour on a black tile, as the
/// system's dark icons have it. Both with a faint sheen over the upper
/// half, and a light rim along the top that fades round the sides.
struct GlassTile: View {
    let symbol: String
    let tint: Tint
    var size: CGFloat = 30
    @Environment(\.colorScheme) private var colorScheme

    /// One of the system's colours: the light appearance's for a tile, the
    /// dark's for a symbol on black.
    struct Tint {
        let light: Color
        let dark: Color

        init(_ light: UInt32, _ dark: UInt32) {
            self.light = Self.color(light)
            self.dark = Self.color(dark)
        }

        private static func color(_ rgb: UInt32) -> Color {
            Color(.sRGB, red: Double((rgb >> 16) & 0xff) / 255, green: Double((rgb >> 8) & 0xff) / 255, blue: Double(rgb & 0xff) / 255)
        }
    }

    static let gray = Tint(0x8E8E93, 0x8E8E93)
    static let blue = Tint(0x007AFF, 0x0A84FF)
    static let indigo = Tint(0x5856D6, 0x5E5CE6)
    static let teal = Tint(0x30B0C7, 0x40C8E0)
    static let orange = Tint(0xFF9500, 0xFF9F0A)
    static let green = Tint(0x34C759, 0x30D158)
    static let red = Tint(0xFF3B30, 0xFF453A)
    static let purple = Tint(0xAF52DE, 0xBF5AF2)

    /// The dark tile: black, a shade lifted at the top.
    private static let black = LinearGradient(
        colors: [Color(.sRGB, red: 0x16 / 255, green: 0x16 / 255, blue: 0x18 / 255), .black],
        startPoint: .top, endPoint: .bottom
    )

    var body: some View {
        let dark = colorScheme == .dark
        let shape = RoundedRectangle(cornerRadius: size * 0.27, style: .continuous)
        Image(systemName: symbol)
            .font(.system(size: size * 0.56, weight: .semibold))
            .foregroundStyle(dark ? tint.dark : .white)
            .frame(width: size, height: size)
            .background {
                ZStack {
                    if dark {
                        shape.fill(Self.black)
                    } else {
                        shape.fill(LinearGradient(
                            colors: [tint.light.mix(with: .white, by: 0.1), tint.light, tint.light.mix(with: .black, by: 0.08)],
                            startPoint: .top, endPoint: .bottom
                        ))
                    }
                    // Quieter on black, where the symbol carries the colour.
                    shape.fill(LinearGradient(
                        colors: [.white.opacity(dark ? 0.08 : 0.12), .white.opacity(0)],
                        startPoint: .top, endPoint: .center
                    ))
                }
            }
            .overlay {
                shape.strokeBorder(
                    LinearGradient(
                        colors: dark
                            ? [.white.opacity(0.3), .white.opacity(0.04), .white.opacity(0.1)]
                            : [.white.opacity(0.45), .white.opacity(0.05), .white.opacity(0.15)],
                        startPoint: .top, endPoint: .bottom
                    ),
                    lineWidth: max(0.6, size / 48)
                )
            }
    }
}

/// One of Settings' pages: its preferences, in titled sections.
struct SettingsPageView: View {
    let page: SettingsPage
    var showLog: Binding<Bool>?
    /// Leaves Settings, for a choice that takes the app elsewhere.
    var close: () -> Void
    @ObservedObject var settings = AppSettings.shared
    @ObservedObject private var lang = AppLanguage.shared
    @ObservedObject private var lock = AppLock.shared

    var body: some View {
        List { content }
            .onPageBackdrop()
            .performancePage(page == .diagnostics ? .diagnostics : .settings)
            .navigationTitle(page.title)
            .navigationBarTitleDisplayMode(.inline)
    }

    @ViewBuilder
    private var content: some View {
        switch page {
        case .general:
            Section {
                push(tr("language"), selection: $settings.language, options: Self.languages)
            }
        case .security:
            // The app lock (ios/AppLockKit): turned on only once the
            // phone's check passes, so it can always be lifted.
            Section {
                // Either way only once the check passes: off too, or
                // whoever holds the open app could take it off.
                Toggle(tr("lock.app"), isOn: Binding(
                    get: { lock.enabled },
                    set: { on in
                        if on {
                            Task { await lock.turnOn(reason: tr("lock.reason.on")) }
                        } else {
                            Task { await lock.turnOff(reason: tr("lock.reason.off")) }
                        }
                    }
                ))
                if lock.enabled {
                    push(tr("lock.after"), selection: Binding(
                        get: { String(lock.lockAfter) },
                        set: { lock.setLockAfter(Int($0) ?? AppLock.defaultAfter) }
                    ), options: AppLock.choices.map { PickerOption(String($0), tr("lock.after.\($0)")) })
                }
            } footer: {
                // On with no passcode left (turned off since), the app is
                // not held shut: the footer says what puts it back.
                Text(tr(lock.available ? "lock.note.ios" : "lock.nopasscode.ios"))
            }
        case .appearance:
            // A live look at the choices below.
            Section {
                TerminalPreview()
                    .listRowInsets(EdgeInsets())
                    .listRowBackground(Color.clear)
            }
            Section(tr("sec.colors")) {
                NavigationLink {
                    ThemePicker()
                } label: {
                    HStack {
                        Text(tr("theme"))
                        Spacer()
                        swatch(settings.schemeName)
                        Text(settings.schemeName == Schemes.followDesktop ? tr("followhost") : settings.schemeName)
                            .foregroundColor(.secondary)
                            .lineLimit(1)
                    }
                }
                segmentRow(tr("contrast"), Self.contrasts, selection: $settings.contrast)
            }
            Section(tr("sec.text")) {
                // The same here and in a terminal's settings: every open
                // terminal takes the size live, and a new connection starts at it.
                Stepper(value: $settings.fontSize, in: 6...40, step: 1) {
                    HStack {
                        Text(tr("textsize"))
                        Spacer()
                        Text(String(format: "%.0f pt", settings.fontSize))
                            .foregroundColor(.secondary)
                            .monospacedDigit()
                    }
                }
                // Each face's name in that face.
                segmentRow(
                    tr("font.family"),
                    Self.fonts.map { Segments.word($0.label, family: $0.value) },
                    selected: Self.fonts.firstIndex { $0.value == settings.fontFamily } ?? 0
                ) { settings.fontFamily = Self.fonts[$0].value }
            }
        case .terminal:
            Section(tr("sec.scroll")) {
                segmentRow(tr("scroll.style"), isOn: $settings.smoothScroll, off: tr("scroll.stepped"), on: tr("scroll.smooth"))
                Toggle(tr("scrollbar"), isOn: $settings.scrollbar)
            }
            Section(tr("cursor")) {
                // The shapes drawn; the program's own choice in a word.
                segmentRow(
                    tr("cursor.style"),
                    Self.cursors.map { option in
                        option.value == "auto" ? .text(tr("cursor.auto.short")) : Segments.cursor(option.value, label: option.label)
                    },
                    selected: Self.cursors.firstIndex { $0.value == settings.cursorStyle } ?? 0
                ) { settings.cursorStyle = Self.cursors[$0].value }
                Toggle(tr("cursor.blink"), isOn: $settings.cursorBlink)
            }
            Section(tr("sec.other")) {
                Toggle(tr("bell"), isOn: $settings.bell)
                segmentRow(tr("resize.mode"), Self.resizes, selection: $settings.resizeMode)
            }
        case .interface:
            // A phone's sidebar over the terminal: over the whole screen,
            // or a drawer the screen slides off. An iPad keeps the drawer.
            if UIDevice.current.userInterfaceIdiom == .phone {
                Section {
                    segmentRow(tr("i.sidebar.style"), isOn: $settings.sidebarCover, off: tr("i.sidebar.drawer"), on: tr("i.sidebar.cover"))
                } header: {
                    Text(tr("i.sidebar"))
                } footer: {
                    Text(tr("i.sidebar.note"))
                }
            }
            // The Threads home's projects by repository, every host's
            // together, or host by host.
            Section {
                Toggle(tr("i.byrepo"), isOn: $settings.byRepo)
                if settings.byRepo {
                    Toggle(tr("i.repohost"), isOn: $settings.repoHost)
                }
            } header: {
                Text(tr("threads"))
            } footer: {
                Text(tr("i.byrepo.note"))
            }
            Section(tr("tabs")) {
                tabWidthRow(tr("i.tab.width"), $settings.windowTabWidth)
                Toggle(tr("i.panebars"), isOn: $settings.paneBars)
                tabWidthRow(tr("i.pane.tab.width"), $settings.paneTabWidth)
                    .disabled(!settings.paneBars)
            }
            Section(tr("sec.other")) {
                Toggle(tr("sky.haptics"), isOn: $settings.skyHaptics)
            }
        case .agents:
            Section {
                Toggle(tr("chat.first"), isOn: $settings.chatFirst)
                segmentRow(tr("chat.text"), [
                    PickerOption("s", tr("chat.text.s")),
                    PickerOption("m", tr("chat.text.m")),
                    PickerOption("l", tr("chat.text.l")),
                    PickerOption("xl", tr("chat.text.xl")),
                ], selection: $settings.chatText)
                segmentRow(tr("chat.reveal"), [
                    PickerOption("stream", tr("chat.reveal.stream")),
                    PickerOption("blocks", tr("chat.reveal.blocks")),
                ], selection: $settings.chatReveal)
            } footer: {
                Text(tr("chat.first.note"))
            }
        case .keyboard:
            Section {
                NavigationLink {
                    KeyBarEditor()
                } label: {
                    HStack {
                        Text(tr("k.keybar"))
                        Spacer()
                        Text(tr(settings.keyBarRows == 2 ? "k.rows.two" : "k.rows.one")).foregroundColor(.secondary)
                    }
                }
                Toggle(tr("k.haptics"), isOn: $settings.hapticKeys)
            }
            Section {
                Toggle(tr("k.optionalt"), isOn: $settings.leftOptionAlt)
            } footer: {
                Text(tr("k.optionalt.note"))
            }
        case .gestures:
            Section {
                Toggle(tr("g.pinch"), isOn: $settings.pinchZoom)
                Toggle(tr("g.twofinger"), isOn: $settings.twoFingerHidesKeyboard)
                Toggle(tr("g.longpress"), isOn: $settings.longPressSelects)
            }
        case .connection:
            Section {
                Toggle(tr("c.autoreconnect"), isOn: $settings.autoReconnect)
                Stepper(value: $settings.keepAliveSeconds, in: 0...300, step: 15) {
                    HStack {
                        Text(tr("c.keepalive"))
                        Spacer()
                        Text(settings.keepAliveSeconds == 0 ? tr("off") : "\(settings.keepAliveSeconds) s")
                            .foregroundColor(.secondary)
                            .monospacedDigit()
                    }
                }
                Toggle(tr("c.background"), isOn: $settings.keepSessionInBackground)
            }
            Section {
                Toggle(tr("c.quic"), isOn: $settings.quic)
            } footer: {
                Text(tr("c.quic.foot"))
            }
            // Hosts through the app's own tailnet node: a switch of their
            // own, that goes only with QUIC's.
            if TailnetStore.shared.supported {
                Section {
                    Toggle(tr("c.quic.tailnet"), isOn: $settings.quicTailnet)
                        .disabled(!settings.quic)
                } footer: {
                    Text(tr("c.quic.tailnet.foot"))
                }
            }
            Section {
                Toggle(tr("monitor.setting"), isOn: $settings.serverStatus)
            } footer: {
                Text(tr("monitor.setting.foot"))
            }
        case .diagnostics:
            PerformanceSection(history: .shared)
            if let showLog {
                Section {
                    Toggle(tr("showlog"), isOn: showLog)
                    Toggle(tr("devmode"), isOn: $settings.devMode)
                } footer: {
                    Text(tr("showlog.foot"))
                }
            }
        case .about:
            // As the desktop's About page has it: the app and its version,
            // what it is built as and under, where it comes from, and who
            // makes it.
            Section {
                AboutHero()
                    .listRowBackground(Color.clear)
                    .listRowSeparator(.hidden)
            }
            Section {
                aboutRow("shippingbox.fill", GlassTile.blue, tr("version"), About.version)
                // A line of its own only when it says something the version
                // does not.
                if About.build != About.version {
                    aboutRow("arrow.triangle.branch", GlassTile.indigo, tr("about.build"), About.build)
                }
                aboutRow("cpu", GlassTile.teal, tr("about.platform"), About.platform)
                aboutRow("doc.text.fill", GlassTile.orange, tr("about.license"), About.license)
            }
            Section {
                aboutLink(tr("about.source"), About.repo)
                aboutLink(tr("about.releasenotes"), About.repo + "/releases")
                NavigationLink(tr("licenses")) { LicensesView() }
                aboutLink(tr("about.privacy"), About.repo + "/blob/main/PRIVACY.md")
            }
            Section {
                // The first run's sky and pages again, over the app.
                Button(tr("ob.show")) {
                    close()
                    WelcomeAgain.shared.show()
                }
            } footer: {
                // Who makes it, at the foot.
                HStack(alignment: .lastTextBaseline, spacing: 10) {
                    // In the text's own colour, as the desktop draws it; the
                    // year a step quieter.
                    Image("closex-logo")
                        .renderingMode(.template)
                        .resizable()
                        .scaledToFit()
                        .frame(height: 30)
                        .foregroundStyle(Color.primary)
                        .accessibilityLabel("CloseX")
                    Text(verbatim: "© 2026").font(.caption).foregroundStyle(Color.secondary)
                }
                .frame(maxWidth: .infinity)
                .padding(.top, 36)
            }
        }
    }

    // MARK: rows

    /// One of About's facts: its tile, its name, and what it is.
    private func aboutRow(_ symbol: String, _ tint: GlassTile.Tint, _ title: String, _ value: String) -> some View {
        HStack(spacing: 14) {
            GlassTile(symbol: symbol, tint: tint)
            Text(title)
            Spacer()
            Text(value)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .textSelection(.enabled)
        }
    }

    /// A page of the project's, opened in the browser.
    @ViewBuilder
    private func aboutLink(_ title: String, _ address: String) -> some View {
        if let url = URL(string: address) {
            Link(destination: url) {
                HStack {
                    // The text's own colour: a link is a row here, as the
                    // licences' is, not a word in a sentence.
                    Text(title).foregroundStyle(Color.primary)
                    Spacer()
                    Image(systemName: "arrow.up.right")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(Color(.tertiaryLabel))
                }
            }
        }
    }

    /// A row that pushes a one-of-these screen and shows the choice.
    private func push(_ title: String, selection: Binding<String>, options: [PickerOption]) -> some View {
        NavigationLink {
            OptionPicker(title: title, options: options, selection: selection)
        } label: {
            HStack {
                Text(title)
                Spacer()
                Text(options.first { $0.value == selection.wrappedValue }?.label ?? selection.wrappedValue)
                    .foregroundColor(.secondary)
                    .lineLimit(1)
            }
        }
    }

    private func tabWidthRow(_ title: String, _ width: Binding<Int>) -> some View {
        Stepper(value: width, in: 100...600, step: 20) {
            HStack {
                Text(title)
                Spacer()
                Text("\(width.wrappedValue) pt").foregroundStyle(.secondary).monospacedDigit()
            }
        }
    }

    /// A choice among a few, all in sight: its name, the segments under it.
    private func segmentRow(_ title: String, _ faces: [Segments.Face], selected: Int, onSelect: @escaping (Int) -> Void) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title)
            Segments(faces, selected: selected, onSelect: onSelect)
        }
        .padding(.vertical, 4)
    }

    /// The same for a setting kept as one of `options`' values.
    private func segmentRow(_ title: String, _ options: [PickerOption], selection: Binding<String>) -> some View {
        segmentRow(
            title,
            options.map { .text($0.label) },
            selected: options.firstIndex { $0.value == selection.wrappedValue } ?? 0
        ) { selection.wrappedValue = options[$0].value }
    }

    /// The same for a setting that is on or off: `off` first.
    private func segmentRow(_ title: String, isOn: Binding<Bool>, off: String, on: String) -> some View {
        segmentRow(title, [.text(off), .text(on)], selected: isOn.wrappedValue ? 1 : 0) { isOn.wrappedValue = $0 == 1 }
    }

    @ViewBuilder
    private func swatch(_ name: String) -> some View {
        if let color = Schemes.background(of: name) {
            Circle().fill(color).overlay(Circle().stroke(Color.white.opacity(0.3), lineWidth: 1)).frame(width: 16, height: 16)
        }
    }

    // MARK: the choices behind the push and segment rows

    private static var languages: [PickerOption] { [
        PickerOption("system", tr("system")),
        PickerOption("en-US", "English"),
        PickerOption("zh-CN", "简体中文"),
        PickerOption("ja-JP", "日本語"),
        PickerOption("fr-FR", "Français"),
        PickerOption("de-DE", "Deutsch"),
    ] }
    // The faces in the bundle; the core shapes from font files, not the
    // system's fonts. Changing one reconnects, since the glyph atlas is
    // built for a face at connect time.
    private static let fonts = ["JetBrains Mono", "Fira Code"].map { PickerOption($0, $0) }
    private static var contrasts: [PickerOption] { [
        PickerOption("off", tr("contrast.off")),
        PickerOption("3", tr("contrast.3")),
        PickerOption("45", tr("contrast.45")),
        PickerOption("7", tr("contrast.7")),
    ] }
    private static var cursors: [PickerOption] { [
        PickerOption("auto", tr("cursor.auto")),
        PickerOption("block", tr("cursor.block")),
        PickerOption("bar", tr("cursor.bar")),
        PickerOption("underline", tr("cursor.underline")),
    ] }
    private static var resizes: [PickerOption] { [
        PickerOption("auto", tr("resize.auto")),
        PickerOption("live", tr("resize.live")),
        PickerOption("release", tr("resize.release")),
    ] }
}

/// What About tells of the app, as the desktop's About page does.
enum About {
    /// The project's home, as the desktop's About links it.
    static let repo = "https://github.com/RoversX/thinkterm"
    /// As the packages declare it, the desktop's About says the same.
    static let license = "GPL-3.0-only"

    static var version: String {
        Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0"
    }

    static var build: String {
        Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "0"
    }

    /// The system and its version, and the kind of device.
    static var platform: String {
        "\(UIDevice.current.systemName) \(UIDevice.current.systemVersion) · \(UIDevice.current.model)"
    }

    /// The device's own model name ("iPhone17,1"), for a bug report.
    private static var machine: String {
        var info = utsname()
        uname(&info)
        return withUnsafeBytes(of: &info.machine) { raw in
            String(decoding: raw.prefix { $0 != 0 }, as: UTF8.self)
        }
    }

    /// What Copy Info puts on the clipboard: what a bug report needs on its
    /// first lines so nobody has to ask.
    static var info: String {
        [
            "ThinkTerm \(version)",
            "Build: \(build)",
            "OS: \(UIDevice.current.systemName) \(UIDevice.current.systemVersion)",
            "Device: \(machine)",
        ].joined(separator: "\n")
    }
}

/// The head of About: the app's icon, its name, its version, and the way
/// to copy what a bug report needs.
private struct AboutHero: View {
    @ObservedObject private var lang = AppLanguage.shared
    @State private var copied = false

    var body: some View {
        VStack(spacing: 0) {
            Image("app-icon")
                .resizable()
                .scaledToFit()
                .frame(width: 92, height: 92)
                .accessibilityHidden(true)
            Text(verbatim: "ThinkTerm")
                .font(.title.weight(.bold))
                .foregroundStyle(Color.primary)
                .padding(.top, 10)
            Text(tr("about.versionline", About.version))
                .font(.subheadline)
                .foregroundStyle(Color.secondary)
                .padding(.top, 3)
            Button {
                UIPasteboard.general.string = About.info
                copied = true
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.4) { copied = false }
            } label: {
                Label(tr(copied ? "copied" : "about.copy"), systemImage: copied ? "checkmark" : "doc.on.doc")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Color.primary)
                    .padding(.horizontal, 18)
                    .frame(height: 38)
                    .contentShape(Capsule())
                    .glassCapsule()
            }
            .buttonStyle(.borderless)
            .padding(.top, 14)
        }
        .frame(maxWidth: .infinity)
        .padding(.bottom, 4)
    }
}

/// One choice on a pushed picker screen.
struct PickerOption: Identifiable {
    let value: String
    let label: String
    var id: String { value }

    init(_ value: String, _ label: String) {
        self.value = value
        self.label = label
    }
}

/// The screen a push row opens: the choices, the current one ticked.
struct OptionPicker: View {
    let title: String
    @ObservedObject private var lang = AppLanguage.shared
    let options: [PickerOption]
    @Binding var selection: String

    var body: some View {
        List {
            ForEach(options) { option in
                Button {
                    selection = option.value
                } label: {
                    HStack {
                        Text(option.label).foregroundColor(.primary)
                        Spacer()
                        if selection == option.value {
                            Image(systemName: "checkmark").foregroundColor(.accentColor)
                        }
                    }
                }
            }
        }
        .onPageBackdrop()
        .navigationTitle(title)
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// The colour schemes: a live look at the one in use over them, search, a
/// filter by dark and light ground, and each scheme's own colours; the
/// host's own first. Opens at the one in use; a new search or filter
/// starts at the top.
struct ThemePicker: View {
    @ObservedObject var settings = AppSettings.shared
    @ObservedObject private var lang = AppLanguage.shared
    @State private var query = ""
    /// 0 all, 1 dark, 2 light.
    @State private var kind = 0

    private var names: [String] {
        let text = query.trimmingCharacters(in: .whitespaces)
        return Schemes.names.filter { name in
            (text.isEmpty || name.localizedCaseInsensitiveContains(text)) && (kind == 0 || Schemes.isDark(name) == (kind == 1))
        }
    }

    /// The host's own heads the whole list only.
    private var hostFirst: Bool {
        query.trimmingCharacters(in: .whitespaces).isEmpty && kind == 0
    }

    var body: some View {
        let shown = names
        let type = TerminalType(family: settings.fontFamily, size: SchemeChip.size)
        ScrollViewReader { proxy in
            List {
                if hostFirst {
                    followRow
                }
                ForEach(shown, id: \.self) { name in
                    row(name, type: type)
                }
            }
            .onPageBackdrop()
            .glassBar(edge: .top, fading: Color.pageBackdrop) { head }
            .onAppear {
                // Once the list has its rows.
                DispatchQueue.main.async { proxy.scrollTo(settings.schemeName, anchor: .center) }
            }
            .onChange(of: query) { toTop(proxy) }
            .onChange(of: kind) { toTop(proxy) }
        }
        .searchable(text: $query, prompt: tr("theme.search"))
        .navigationTitle(tr("theme"))
        .navigationBarTitleDisplayMode(.inline)
    }

    /// The preview, kept in sight while the list scrolls under it, and the
    /// filter.
    private var head: some View {
        VStack(spacing: 10) {
            TerminalPreview(largest: 12)
            Segments(titles: [tr("theme.all"), tr("theme.dark"), tr("theme.light")], selected: kind) { kind = $0 }
        }
        .padding(.horizontal, 16)
        .padding(.top, 8)
        .padding(.bottom, 10)
    }

    private func toTop(_ proxy: ScrollViewProxy) {
        guard let first = hostFirst ? Schemes.followDesktop : names.first else { return }
        DispatchQueue.main.async { proxy.scrollTo(first, anchor: .top) }
    }

    /// A scheme: "Aa" in its colours and the terminal's face, its name, and
    /// its six colours under the name.
    private func row(_ name: String, type: TerminalType) -> some View {
        let palette = Schemes.palette(of: name)
        let chosen = settings.schemeName == name
        return Button {
            settings.schemeName = name
        } label: {
            HStack(spacing: 14) {
                if let palette {
                    SchemeChip(palette: palette, type: type)
                } else {
                    Color.clear.frame(width: SchemeChip.width, height: 28)
                }
                VStack(alignment: .leading, spacing: 5) {
                    Text(name).foregroundStyle(Color.primary).lineLimit(1)
                    if let palette {
                        SchemeDots(palette: palette)
                    }
                }
                Spacer(minLength: 8)
                if chosen {
                    tick
                }
            }
        }
        .accessibilityAddTraits(chosen ? .isSelected : [])
    }

    /// The host's own scheme: a computer where a scheme's chip would be.
    private var followRow: some View {
        let chosen = settings.schemeName == Schemes.followDesktop
        return Button {
            settings.schemeName = Schemes.followDesktop
        } label: {
            HStack(spacing: 14) {
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(.secondary)
                    .frame(width: SchemeChip.width, height: 28)
                    .background(Color(.tertiarySystemFill), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .accessibilityHidden(true)
                Text(tr("followhost")).foregroundStyle(Color.primary)
                Spacer(minLength: 8)
                if chosen {
                    tick
                }
            }
        }
        .id(Schemes.followDesktop)
        .accessibilityAddTraits(chosen ? .isSelected : [])
    }

    /// The one in use, as a ticked row; VoiceOver says it is selected.
    private var tick: some View {
        Image(systemName: "checkmark")
            .foregroundStyle(Color.accentColor)
            .accessibilityHidden(true)
    }
}

private struct PerformanceSection: View {
    @ObservedObject var history: PerformanceHistory
    @State private var copied = false
    @State private var copyTask: Task<Void, Never>?
    @State private var confirmingClear = false
    @State private var clearFailed = false

    var body: some View {
        Section {
            Toggle(tr("perf.record"), isOn: Binding(get: { history.enabled }, set: history.setEnabled))
            if let peak = history.samples.map(\.cpu).max() {
                LabeledContent(tr("perf.mean"), value: String(format: "%.1f%%", history.averageCPU))
                LabeledContent(tr("perf.peak"), value: String(format: "%.1f%%", peak))
                if let memory = history.samples.compactMap(\.footprintMiB).max() {
                    LabeledContent(tr("perf.memory"), value: "\(memory) MiB")
                }
                NavigationLink(tr("perf.timeline")) { PerformanceTimeline(history: history) }
                Button {
                    copyTask = Task { @MainActor in
                        let text = await history.report()
                        guard !Task.isCancelled else { return }
                        copyTask = nil
                        UIPasteboard.general.string = text
                        copied = true
                    }
                } label: {
                    HStack {
                        Label(tr(copied ? "copied" : "perf.copy"), systemImage: copied ? "checkmark" : "doc.on.doc")
                        if copyTask != nil { ProgressView() }
                    }
                }
                .disabled(copyTask != nil)
                .task(id: copied) {
                    if copied {
                        try? await Task.sleep(for: .seconds(2))
                        copied = false
                    }
                }
            } else if history.enabled {
                Text(tr("perf.wait")).foregroundStyle(.secondary)
            }
            Button(tr("perf.clear"), role: .destructive) { confirmingClear = true }
                .confirmationDialog(tr("perf.clear.confirm"), isPresented: $confirmingClear, titleVisibility: .visible) {
                    Button(tr("delete"), role: .destructive) {
                        do {
                            copyTask?.cancel()
                            copyTask = nil
                            try history.clearHistory()
                            copied = false
                        } catch {
                            clearFailed = true
                        }
                    }
                    Button(tr("cancel"), role: .cancel) {}
                }
        } header: {
            Text(tr("perf.title"))
        } footer: {
            Text(tr("perf.foot"))
        }
        .onAppear { history.loadHistory() }
        .onDisappear {
            copyTask?.cancel()
            copyTask = nil
        }
        .alert(tr("perf.clear.failed"), isPresented: $clearFailed) {
            Button(tr("ok"), role: .cancel) {}
        }
    }
}

private struct PerformanceTimeline: View {
    @ObservedObject var history: PerformanceHistory

    var body: some View {
        List {
            ForEach(history.samples.reversed(), id: \.time) { row in
                VStack(alignment: .leading, spacing: 4) {
                    Text(row.time.formatted(date: .abbreviated, time: .standard))
                        .font(.headline)
                    if row.intervalLabel == "mixed" { Text(tr("perf.mixed")) }
                    Text(verbatim: String(format: "%.1f%% CPU · %.1f s", row.cpu, row.seconds)
                        + (row.footprintMiB.map { " · \($0) MiB" } ?? ""))
                    if let main = row.mainCPUSeconds {
                        Text(tr("perf.main", String(format: "%.1f", 100 * main / row.seconds)))
                    }
                    if let timeline = row.timeline {
                        ForEach(Array(timeline.enumerated()), id: \.offset) { index, event in
                            let previous = index == 0 ? nil : timeline[index - 1].context
                            Text(verbatim: String(format: "+%.1f s", event.offset) + "  " + label(event.context, after: previous))
                        }
                        if let n = row.omittedChanges, n > 0 { Text(tr("perf.omitted", String(n))) }
                        if let replies = row.replyUpdates, let snapshots = row.snapshots {
                            Text(tr("perf.updates", String(snapshots), String(replies)))
                        }
                        if let ms = row.chatScrollMS, let reads = row.viewRefreshes {
                            Text(tr("perf.activity", String(format: "%.1f", Double(ms) / 1000), String(reads)))
                        }
                    } else {
                        Text(verbatim: row.scene)
                    }
                    if let hosts = row.hosts, !hosts.isEmpty {
                        Divider().padding(.vertical, 3)
                        Text(tr("perf.net.summary", String(row.readySessions ?? 0), String(row.connectedSessions ?? 0)))
                            .fontWeight(.medium)
                        ForEach(hosts, id: \.number) { host in
                            PerformanceHostRow(host: host)
                        }
                    }
                    if let omitted = row.hostsOmitted, omitted > 0 {
                        Text(tr("perf.net.omitted", String(omitted)))
                    }
                }
                .font(.caption.monospacedDigit())
            }
        }
        .navigationTitle(tr("perf.timeline"))
        .performancePage(.timeline)
    }

    private func label(_ context: PerformanceHistory.Context, after previous: PerformanceHistory.Context?) -> String {
        var parts = [PerformancePage(rawValue: context.page)?.title ?? tr("perf.unknown")]
        switch context.agent {
        case "none": break
        case "connecting": parts.append(tr("connecting"))
        case "working": parts.append(tr("st.running"))
        case "streaming": parts.append(tr("perf.streaming"))
        case "idle": parts.append(tr("st.idle"))
        case "blocked": parts.append(tr("perf.blocked"))
        case "problem": parts.append(tr("perf.problem"))
        default: parts.append(tr("perf.unknown"))
        }
        switch context.network {
        case "wifi": parts.append("Wi-Fi")
        case "cellular": parts.append(tr("perf.cellular"))
        case "wired": parts.append(tr("perf.wired"))
        case "other": parts.append(tr("perf.othernet"))
        case "offline": parts.append(tr("offline"))
        default: parts.append(tr("perf.unknown"))
        }
        if previous?.reconnecting != context.reconnecting && (context.reconnecting || previous != nil) {
            parts.append(tr("reconnect") + " " + tr(context.reconnecting ? "perf.on" : "off"))
        }
        if previous?.tailnetState != context.tailnetState || previous?.tailnetEnabled != context.tailnetEnabled {
            parts.append("Tailscale " + (context.tailnetEnabled ? context.tailnetState : tr("off")))
        }
        if previous?.thermal != context.thermal {
            parts.append(tr("perf.thermal") + " " + PerformanceHistory.thermalName(context.thermal))
        }
        if previous?.lowPower != context.lowPower && (context.lowPower || previous != nil) {
            parts.append(tr("perf.lowpower") + " " + tr(context.lowPower ? "perf.on" : "off"))
        }
        if previous?.charging != context.charging {
            parts.append(tr("perf.charge") + " " + context.charging)
        }
        if let visible = context.keyboardVisible, visible != previous?.keyboardVisible {
            parts.append(tr(visible ? "keyboard.show" : "keyboard.hide"))
        }
        return parts.joined(separator: " · ")
    }
}

private struct PerformanceHostRow: View {
    let host: PerformanceHistory.HostSample
    private var data: PerformanceHistory.NetworkReading { host.network }

    private func term(_ value: String) -> String {
        switch value {
        case "": return tr("perf.unknown")
        case "ssh", "quic", "dns": return value.uppercased()
        case "jump": return tr("f.jump")
        case "offline": return tr("offline")
        case "disconnect": return tr("conn.disconnected")
        case "other": return tr("perf.unknown")
        default: return tr("perf.net." + value)
        }
    }

    private func eventLabel(_ event: PerformanceHistory.NetworkEvent) -> String {
        var text = String(format: "+%.3f s  ", host.offset(event))
        if event.kind == "readiness" || event.kind == "visible" {
            text += term(event.detail)
        } else {
            text += term(event.kind)
            if !event.detail.isEmpty { text += " · " + term(event.detail) }
        }
        if let ms = event.duration_ms { text += " · \(ms) ms" }
        return text
    }

    private var title: String {
        var parts = [tr("perf.net.host", host.label)]
        if host.visible { parts.append(tr("perf.net.yes")) }
        if let transport = data.transport { parts.append(term(transport)) }
        if let route = data.route { parts.append(term(route)) }
        return parts.joined(separator: " · ")
    }

    private func bytes(_ value: UInt64) -> String {
        ByteCountFormatter.string(fromByteCount: Int64(clamping: value), countStyle: .binary)
    }

    var body: some View {
        DisclosureGroup {
            VStack(alignment: .leading, spacing: 5) {
                if data.transport == "quic" {
                    Text(verbatim: term("ssh_path") + " · " + term(data.ssh_route ?? ""))
                }
                if let wait = data.waiting_ms { Text(tr("perf.net.wait", String(wait))) }
                if let opening = data.opening_ms {
                    Text(tr("perf.net.opening", String(opening)))
                } else if !data.chat.isEmpty {
                    Text(verbatim: tr("chat.open") + " · " + term(data.chat == "opening" ? "dial" : data.chat))
                }
                Text(tr("perf.net.counts", String(data.reconnects), String(data.timeouts)))
                if let layouts = data.hidden_layout_requests, let sessions = data.hidden_session_requests,
                   !host.visible || layouts > 0 || sessions > 0 {
                    Text(tr("perf.net.hidden", String(layouts), String(sessions)))
                }
                if let age = data.last_reply_ms { Text(tr("perf.net.lastReply", String(age))) }
                if let avg = data.meanMS, let max = data.maxMS {
                    Text(tr("perf.net.latency", String(format: "%.1f", avg), String(format: "%.1f", max)))
                }
                if let rtt = data.rttMS {
                    Text(verbatim: String(format: "RTT %.1f ms", rtt)
                        + (data.loss.map { " · " + tr("perf.net.loss", String(format: "%.2f", $0)) } ?? ""))
                }
                Text(verbatim: "Mux ↓ \(bytes(data.mux_rx)) ↑ \(bytes(data.mux_tx))")
                Text(verbatim: tr("chat.open") + " ↓ \(bytes(data.chat_rx)) ↑ \(bytes(data.chat_tx))")
                if data.upload_tx > 0 { Text(tr("perf.net.upload", bytes(data.upload_tx))) }
                ForEach(Array(data.events.enumerated()), id: \.offset) { _, event in
                    Text(verbatim: eventLabel(event)).foregroundStyle(.secondary)
                }
                if data.omitted > 0 { Text(tr("perf.omitted", String(data.omitted))) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.vertical, 5)
        } label: {
            HStack(spacing: 7) {
                Circle().fill(HostDot(rawValue: host.dot)?.color ?? .secondary)
                    .frame(width: 8, height: 8)
                    .accessibilityLabel(term(host.dot))
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: title).fontWeight(.medium)
                    Text(verbatim: term(data.readiness)).foregroundStyle(.secondary)
                }
            }
        }
    }
}
