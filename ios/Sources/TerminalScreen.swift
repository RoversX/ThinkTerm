import QuartzCore
import SwiftUI

/// One host: its terminal, the tab strip, the bars over the panes, the
/// key bar, and the sidebar and menus as sheets.
struct TerminalScreen: View {
    /// The host's session, from `Sessions`: the screen shows it and
    /// gives it back on the way out, connection and all.
    @ObservedObject var model: TerminalModel
    @ObservedObject private var settings = AppSettings.shared
    @ObservedObject private var lang = AppLanguage.shared
    @EnvironmentObject private var sessions: Sessions
    @Environment(\.scenePhase) private var phase
    @Environment(\.dismiss) private var dismiss
    @Environment(\.threadsPath) private var threadsPath
    @Environment(\.openHosts) private var openHosts
    @Environment(\.displayScale) private var displayScale
    @Environment(\.colorScheme) private var scheme
    private var showsDiagnostics: Bool {
        phase == .active && model.chatWith == nil && (settings.devMode || showLog)
    }
    /// The sidebar is out on a narrow screen: the drawer, or the sidebar
    /// over the screen (`covers`).
    @State private var showTree = false
    /// The screen is wide enough to keep the sidebar beside the terminal,
    /// and whether it is kept there.
    @State private var wide = false
    @State private var roomForBoth = false
    @AppStorage("sidebar.pinned") private var sidebarPinned = true
    @AppStorage("sidebar.agents.pinned") private var agentsPinned = false
    @AppStorage("sidebar.width") private var sidebarWidth = 280
    @AppStorage("sidebar.agents.width") private var agentsWidth = 300
    @State private var showLog = false
    /// Going back to Threads with a chat over the terminal: the chat
    /// closes once the screen is gone (kept a while by the core, it comes
    /// back at once when opened again).
    @State private var leavingToThreads = false
    /// The connection page's sky (`skyFollows`): when it came up, and when
    /// it rushes off, in seconds after that.
    @State private var skyStart: Date?
    @State private var skyRushAt: TimeInterval?
    @State private var showSettings = false
    /// The hosts' page over a terminal on a stack of its own (the automated
    /// flows'); on Threads' it is pushed there by value (`openHostsPage`).
    @State private var showHosts = false
    @State private var opened = false
    /// A computer's Server Status, from the sidebar's row: a page pushed
    /// over the terminal.
    @State private var serverStatus: ServerStatusRoute?
    @State private var menu: MenuSheet?
    @State private var editingHost: Host?
    /// The software keyboard is up for the terminal: the key bar shows
    /// with it.
    @State private var keyboardUp = false
    @State private var keyColumns = 7
    /// The drawer's rows are made while it is open and while it slides
    /// shut, not while it lies hidden under the screen.
    @State private var drawerShown = false
    /// How far a swipe from the left edge has pulled the screen off the
    /// drawer, as the Claude app's does; it springs back if let go short.
    @GestureState(resetTransaction: Transaction(animation: TerminalScreen.slide))
    private var drawerPull: CGFloat = 0
    @State private var chatPull: CGFloat = 0
    @State private var edgeDrag = EdgeDrag()
    @State private var coverMotion = CoverMotion()
    @Environment(\.accessibilityReduceMotion) private var still
    /// Less transparency asked for: the sidebar over the screen is solid,
    /// not frosted.
    @Environment(\.accessibilityReduceTransparency) private var solid
    /// Where the system puts a bar along the top (`barRoom`): on an
    /// unfolded Duo, below the rounded corners, not at the screen's top.
    @State private var topRoom = EdgeInsets()
    /// A name the sidebar asked for (`SidebarView.editing`), kept here so
    /// the question stands wherever the sidebar is.
    @State private var renaming: (kind: String, id: String)?
    @State private var renameText = ""
    /// The overview (`OverviewScreen`): the terminal shrinks into its
    /// thread's card and the cards fade in around it, as the desktop's Live
    /// Overview zooms out; a card tapped grows back into the terminal.
    /// `overviewOpen` while it is the screen's, `overviewVisible` while its
    /// cards are up (a close included).
    @State private var overviewOpen = false
    @State private var overviewVisible = false
    @State private var cardsAlpha: Double = 0
    /// The split of the tab on show is up as a map (`PaneMap`).
    @State private var showPanes = false
    /// A column beside the terminal when wide, a pull from its edge otherwise.
    /// With its files on show either stays as the screen turns, what is open
    /// or on its way with it: `turned`, a column that did, not put there to
    /// be there every time.
    @State private var rightDrawer = false
    @State private var turned = false
    private var showRight: Bool {
        get { wide ? agentsPinned || turned : rightDrawer }
        nonmutating set {
            if wide { (agentsPinned, turned) = (newValue, false) } else { rightDrawer = newValue }
        }
    }
    @State private var rightMotion = CoverMotion()
    /// The motion of a column, which rests: with none for it, turning the
    /// screen would make all that is in the panel anew.
    private static let atRest: CoverMotion = {
        let motion = CoverMotion()
        motion.reset(open: true, chat: false)
        return motion
    }()
    /// Where the live card's picture is while the terminal is on its way
    /// into it; every card's is in `moves`.
    @State private var landingThumb: CGRect?
    @State private var terminalFrame: CGRect = .zero
    /// The terminal's top and bottom on the screen: the bar's buttons are
    /// above it and the keys below it scroll sideways, so a swipe from the
    /// edge there is theirs.
    @State private var terminalSpan: ClosedRange<CGFloat> = 0...CGFloat.infinity
    /// The terminal is hidden while a picture of it flies in its place.
    @State private var terminalAlpha: Double = 1
    @State private var flight = Flight()
    /// The thread the terminal went into the card of, and whether the
    /// card's picture shows in its place.
    @State private var liveThread: String?
    @State private var liveShown = false
    @State private var moves = OverviewMoves()
    /// This page, among the ones made over the same model: the one going
    /// leaves the screen only while it is the one on show
    /// (`TerminalModel.enterScreen`).
    @State private var page = UUID()
    /// Whether tabs lie past the start of the strip and past its end.
    @State private var stripEnds = StripEnds()
    /// Another host's terminal in this one's place, from the sidebar: a
    /// thread or a Space of that host picked there; for a Space, it comes
    /// with its sidebar out.
    var onHost: ((UUID, Bool) -> Void)?

    /// `panelOut`: the screen comes with its sidebar out, as the sidebar
    /// brought it here from another host's (a Space of this one picked).
    init(model: TerminalModel, panelOut: Bool = false, onHost: ((UUID, Bool) -> Void)? = nil) {
        _model = ObservedObject(wrappedValue: model)
        self.onHost = onHost
        _showTree = State(initialValue: panelOut)
        _drawerShown = State(initialValue: panelOut)
    }

    /// On a phone held upright the sidebar covers the whole screen, which
    /// blurs away under it -- by the button or a swipe from the left edge
    /// -- and a swipe to the left takes it back (`covers`); set so, it is a
    /// drawer instead, which the screen slides off, rounding its corner,
    /// and a tap on what shows of the screen comes back. On a wide screen
    /// (an iPad, an unfolded Duo, landscape) it stays at the left at full
    /// height, and the bar runs over the terminal only, as on the desktop.
    var body: some View {
        GeometryReader { geo in
            // Decided in the pass that lays it out, so the terminal is sized
            // once; the state follows a pass later, for the buttons.
            let wide = geo.size.width >= Self.wideWidth
            let both = geo.size.width >= CGFloat(sidebarWidth + 1 + agentsWidth) + Self.minimumTerminalWidth
            let stays = wide == self.wide ? turned : model.files.shown
            let rightColumn = wide && (agentsPinned || stays)
            let leftColumn = wide && sidebarPinned && (!rightColumn || both)
            // Constrain the displayed widths, keeping the user's sizes for a wider window.
            let available = geo.size.width - Self.minimumTerminalWidth - (leftColumn ? 1 : 0)
            let leftWidth = leftColumn ? min(CGFloat(sidebarWidth), available - (rightColumn ? 240 : 0)) : 0
            let agentsSize = rightColumn ? min(CGFloat(agentsWidth), available - leftWidth) : 0
            let drawerOpen = showTree && !wide
            let drawerWidth = min(Self.columnWidth + 40, geo.size.width * 0.84)
            let cover = !wide && covers
            let fromChat = model.chatWith != nil
            let motion = cover ? coverMotion : nil
            let coverVisible = cover && (drawerOpen || coverMotion.phase != .closed)
            let pull = fromChat ? chatPull : drawerPull
            let pulling = cover ? coverVisible : pull > 0
            let pulled = !cover && (drawerOpen || pull > 0)
            let rightVisible = rightColumn || (!wide && (rightDrawer || stays || rightMotion.phase != .closed))
            let rightWidth: CGFloat? = wide ? agentsSize
                : UIDevice.current.userInterfaceIdiom == .pad ? min(Self.rightColumnWidth, drawerWidth) : nil
            let rightEdge = geo.frame(in: .global).maxX
            let frost = rightVisible && rightWidth == nil ? rightMotion : motion
            let slid: CGFloat = cover ? 0 : (drawerOpen ? drawerWidth : min(pull, drawerWidth))
            let shows = drawerOpen && !cover
            ZStack(alignment: .topLeading) {
                if !wide && !cover {
                    // The drawer lies under the screen, which slides off it.
                    sidebar(live: pulled || drawerShown, locateSelection: drawerOpen)
                        .frame(width: drawerWidth)
                        .opacity(pulled ? 1 : 0)
                        .allowsHitTesting(drawerOpen)
                        .accessibilityHidden(!drawerOpen)
                }
                HStack(spacing: 0) {
                    if leftColumn {
                        sidebar(live: true, locateSelection: model.chatWith != nil).frame(width: leftWidth)
                        Rectangle().fill(Color.primary.opacity(0.08)).frame(width: 1).ignoresSafeArea()
                    }
                    TerminalPage { screen }
                        .environment(\.terminalKeyColumns, wide ? keyColumns : 7)
                        .environment(\.statusAnimationsVisible, !fromChat)
                        .accessibilityHidden(fromChat)
                        .allowsHitTesting(!fromChat)
                        // The whole screen's height, the status bar's band
                        // and the home indicator's included: clipped to its
                        // own frame, the card stopped short of both and the
                        // drawer's ground showed above and below it.
                        .mask {
                            RoundedRectangle(cornerRadius: pulled ? 28 : 0, style: .continuous)
                                .ignoresSafeArea()
                        }
                        .overlay {
                            if shows {
                                // What shows of the screen takes it back.
                                // Fainter on a light page, where the dark
                                // one's shade reads as a grey veil.
                                RoundedRectangle(cornerRadius: 28, style: .continuous)
                                    .fill(Color.black.opacity(scheme == .dark ? 0.35 : 0.08))
                                    .ignoresSafeArea()
                                    .onTapGesture { showTree = false }
                            }
                        }
                        .shadow(
                            color: .black.opacity(pulled ? (scheme == .dark ? 0.55 : 0.14) : 0),
                            radius: scheme == .dark ? 20 : 12
                        )
                }
                .padding(.trailing, agentsSize)
                .offset(x: slid)
                // Under the sidebar that covers it: blurred and dimmed as it
                // comes, frosted through it once it is there. Under a chat,
                // which hides it, it is left be: one blur, not two.
                .modifier(CoverOut(motion: fromChat ? nil : frost, ground: screenGround, seeThrough: !solid, dark: scheme == .dark))
                .accessibilityHidden((cover && drawerOpen) || (!wide && showRight))
                if model.chatWith != nil {
                    // The chat with an agent, over its pane's terminal: the
                    // thread's view as the terminal is. Its sidebar comes out
                    // from under it as from under the terminal, the chat
                    // sliding off it with the screen; a column stays beside
                    // it. Its own state for each chat: a notice count, a
                    // draft.
                    ChatPage(model: model, feed: model.chatFeed, onSidebar: { toggleSidebar() },
                             onAgents: wide ? toggleRight : nil, agentsOpen: rightColumn,
                             fullScreenSidebar: cover, fullScreenRight: rightWidth == nil, onSwipeIn: pullFromChat)
                        .id(model.chatWith?.pane)
                        .mask {
                            RoundedRectangle(cornerRadius: pulled ? 28 : 0, style: .continuous)
                                .ignoresSafeArea()
                        }
                        .overlay {
                            if shows {
                                // What shows of it takes it back, as of the screen.
                                RoundedRectangle(cornerRadius: 28, style: .continuous)
                                    .fill(Color.black.opacity(scheme == .dark ? 0.35 : 0.08))
                                    .ignoresSafeArea()
                                    .onTapGesture { showTree = false }
                            }
                        }
                        .padding(.leading, leftColumn ? leftWidth + 1 : 0)
                        .padding(.trailing, agentsSize)
                        .offset(x: slid)
                        .modifier(CoverOut(motion: frost, ground: .chromeBackdrop, seeThrough: !solid, dark: scheme == .dark))
                        .accessibilityHidden((cover && drawerOpen) || (!wide && showRight))
                        // Opened or closed from the sidebar over it, under
                        // it: there, nothing would see it slide.
                        .transition(rightVisible || (cover && (drawerShown || coverVisible)) ? .identity : .move(edge: .trailing))
                        .zIndex(10)
                }
                if cover {
                    // While settling, keep the touch surface over the chat.
                    // A new pan can take over, but taps cannot reach either page.
                    ZStack {
                        Color.clear
                        sidebar(live: coverVisible || drawerShown, locateSelection: drawerOpen, cover: true)
                            .environment(\.coverMotion, coverMotion)
                            .allowsHitTesting(coverMotion.phase == .open && drawerOpen)
                    }
                    .contentShape(Rectangle())
                    .allowsHitTesting(coverVisible)
                    .accessibilityHidden(!drawerOpen)
                    .accessibilityAction(.escape) { showTree = false }
                    .zIndex(20)
                }
                if rightVisible {
                    ZStack(alignment: .trailing) {
                        if !wide {
                            RightPanelShade(motion: rightMotion, dim: rightWidth != nil) { showRight = false }
                        }
                        RightPanel(model: model, onHost: switchHost, fullScreen: rightWidth == nil, docked: wide, selection: .init(model)) {
                            showRight = false
                        }
                            .environment(\.coverMotion, wide ? Self.atRest : rightMotion)
                            .frame(width: rightWidth)
                            .allowsHitTesting(showRight && (wide || rightMotion.phase == .open))
                    }
                    .frame(maxWidth: .infinity, alignment: .trailing)
                    .accessibilityHidden(!showRight)
                    .accessibilityAction(.escape) { showRight = false }
                    .transition(wide ? .offset(x: agentsSize) : .identity)
                    .zIndex(21)
                }
                if leftColumn {
                    ColumnGrip(width: leftWidth, limit: available - agentsSize, trailing: false, saved: $sidebarWidth)
                        .position(x: leftWidth, y: geo.size.height / 2).zIndex(22)
                }
                if rightColumn {
                    ColumnGrip(width: agentsSize, limit: available - leftWidth, trailing: true, saved: $agentsWidth)
                        .position(x: geo.size.width - agentsSize, y: geo.size.height / 2).zIndex(22)
                }
            }
            .gesture(CoverPan(motion: motion, acceptsEdge: { point in
                !fromChat && !rightVisible && point.x < Self.edgeWidth
                    && terminalSpan.contains(point.y) && model.inputView?.holdsSelection != true
            }, finish: finishCover))
            .gesture(CoverPan(motion: wide ? nil : rightMotion, fromRight: true, acceptsEdge: { point in
                !pulling && pullsRight(point, right: rightEdge)
            }, finish: finishRight))
            .animation(coverVisible || rightVisible ? nil : Self.slide, value: model.chatWith)
            .simultaneousGesture(
                // A swipe right from the left edge opens the drawer, the
                // screen following the finger; one from further in is the
                // terminal's (a selection, a scroll).
                DragGesture(minimumDistance: 10, coordinateSpace: .global)
                    .updating($drawerPull) { drag, pull, transaction in
                        // Back once it is none: brought back past where it began.
                        let next = pullsDrawer(drag) ? max(0, drag.translation.width) : 0
                        if next == 0 && pull > 0 {
                            transaction.animation = Self.slide
                        }
                        pull = next
                    }
                    .onEnded { drag in
                        // Far enough, or flung far enough, and not flung back.
                        let far = (drag.translation.width > drawerWidth / 3 || drag.predictedEndTranslation.width > drawerWidth / 2)
                            && drag.velocity.width > -200
                        if far && pullsDrawer(drag) { showSidebar() }
                        edgeDrag.start = nil
                    },
                including: cover || wide || drawerOpen || rightVisible || model.chatWith != nil ? .subviews : .all
            )
            .simultaneousGesture(
                DragGesture(minimumDistance: 24, coordinateSpace: .global).onEnded { drag in
                    // A swipe back toward the side it came from, not a
                    // scroll of the list that drifts. One across the drawer
                    // is its list's, which goes to another Space with it.
                    let move = drag.translation
                    guard abs(move.width) > abs(move.height) else { return }
                    if wide {
                        // Commit a column change once, without resizing the
                        // terminal on every frame of the swipe.
                        if showRight && drag.startLocation.x > rightEdge - agentsSize + 14 && move.width > 60 {
                            showRight = false
                        } else if !showRight && move.width < -60 && pullsRight(drag.startLocation, right: rightEdge) {
                            openRight()
                        }
                        return
                    }
                    if drawerOpen && !cover && move.width < -60 && drag.startLocation.x > drawerWidth { showTree = false }
                },
                including: (wide && (!fromChat || showRight)) || (drawerOpen && !cover) ? .all : .subviews
            )
            .animation(cover ? nil : Self.slide, value: showTree)
            .animation(Self.slide, value: sidebarPinned)
            .animation(wide ? Self.slide : nil, value: showRight)
            .onChange(of: model.chatWith?.pane) { _, _ in
                chatPull = 0
                if coverMotion.phase == .dragging { coverMotion.settle(open: drawerOpen) }
                if !wide && rightVisible {
                    showRight = false
                    rightMotion.settle(open: false)
                }
            }
            .onChange(of: geo.size.width, initial: true) { _, width in
                coverMotion.width = max(1, width)
                rightMotion.width = max(1, rightWidth ?? width)
            }
            .onChange(of: both, initial: true) { _, fits in roomForBoth = fits }
            .onChange(of: cover) { _, enabled in
                coverMotion.reset(open: enabled && drawerOpen, chat: fromChat)
            }
            .onChange(of: phase) { _, phase in
                if phase == .background {
                    coverMotion.reset(open: cover && drawerOpen, chat: fromChat)
                    rightMotion.reset(open: !wide && showRight, chat: fromChat && rightWidth == nil)
                }
            }
            .onChange(of: drawerOpen) { _, open in
                if cover { coverMotion.settle(open: open, chat: fromChat) }
            }
            // Keep the rows through a cancelled pull. A new gesture
            // cancels cleanup before it can remove the list mid-swipe.
            .onChange(of: drawerOpen || pulling, initial: true) { _, visible in
                if visible { drawerShown = true }
            }
            .task(id: drawerShown && !drawerOpen && !pulling) {
                guard drawerShown && !drawerOpen && !pulling else { return }
                try? await Task.sleep(for: .seconds(Self.coverSettles))
                if !Task.isCancelled { drawerShown = false }
            }
            .onAppear {
                self.wide = wide
                // Wide, the sidebar is a column: the drawer has no place.
                if wide { showTree = false }
                model.edgePullsDrawer = !wide && !showTree
                // No room for a split's panes side by side: one at a time.
                model.setOnePane(!wide)
                coverMotion.reset(open: cover && drawerOpen, chat: fromChat)
                rightMotion.reset(open: !wide && showRight, chat: fromChat && rightWidth == nil)
                model.holdUnderCover((cover && drawerOpen) || (!wide && showRight))
            }
            .onChange(of: wide) { _, wide in
                self.wide = wide
                (turned, rightDrawer) = (wide && model.files.shown, !wide && model.files.shown)
                chatPull = 0
                rightMotion.reset(open: !wide && showRight, chat: fromChat && rightWidth == nil)
                if showRight && !wide { dropKeyboard() }
                if wide { showTree = false }
                model.edgePullsDrawer = !wide && !showTree
                model.setOnePane(!wide)
            }
            .onChange(of: (cover && coverMotion.phase == .open) || (!wide && rightMotion.phase == .open)) { _, settled in
                model.holdUnderCover(settled)
            }
            .onChange(of: drawerOpen || (!wide && showRight)) { _, open in
                model.setSidebarOpen(open)
            }
            .onChange(of: showRight) { _, open in
                if !wide { rightMotion.settle(open: open, chat: fromChat && rightWidth == nil) }
            }
        }
        // Only a sliding drawer exposes the sidebar's ground beside the page.
        .background((drawerOpen && !covers ? Color.chromeBackdrop : screenGround).ignoresSafeArea())
        // An automatic scheme changes with Control Center, even before
        // the scene becomes active again. The overview is always dark.
        .preferredColorScheme(cardsAlpha > 0 ? .dark : model.appearanceOverride)
        .onChange(of: scheme) { _, _ in model.appearanceMayHaveChanged() }
        .onChange(of: terminalCovered) { _, covers in model.coverTerminal(covers) }
        .onChange(of: drawerOpen) { _, open in
            model.edgePullsDrawer = !wide && !open
            if !open {
                // The only field it can leave focused is its search.
                UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
            }
        }
        .toolbar(.hidden, for: .navigationBar)
        .toolbar(.hidden, for: .tabBar)
        .navigationDestination(isPresented: $showHosts) {
            HostsView(onDeleted: { id in
                guard id == model.host?.id else { return }
                // The session under Hosts has been shut down. Remove its
                // route too, even if the host's editor was pushed over it.
                showHosts = false
                threadsPath?.wrappedValue = NavigationPath()
            })
        }
        // A computer's Server Status, from the sidebar: the whole window's,
        // an iPad's too, with the way back to the terminal.
        .navigationDestination(item: $serverStatus) { route in
            if let session = sessions.existing(route.id) {
                ServerStatusPage(feed: session.serverMonitor, model: session, hostName: route.name)
            }
        }
        .performancePage(performancePageShown)
    }

    /// Wide enough for the sidebar to stay beside the terminal.
    private static let wideWidth: CGFloat = 700
    /// How near an edge a swipe must start to open its sidebar.
    static let edgeWidth: CGFloat = 24
    /// The screen sliding off the drawer and back, and the column coming
    /// and going.
    private static let slide = Animation.spring(response: 0.34, dampingFraction: 0.88)
    private static let coverSettles: TimeInterval = 0.6
    private static let columnWidth: CGFloat = 280
    private static let rightColumnWidth: CGFloat = 300
    /// Leave at least a phone's width for the terminal between two columns.
    private static let minimumTerminalWidth: CGFloat = 360
    private static let barHeight: CGFloat = 54
    /// How far in from an end of the tab strip its tabs fade.
    private static let stripFade: CGFloat = 28
    private var performancePageShown: PerformancePage {
        if drawerOpen { return .sidebar }
        if showRight && !wide { return .rightPanel }
        if model.chatWith != nil { return .chat }
        if overviewOpen { return .overview }
        if showPanes { return .paneMap }
        if connectionCovers { return .connection }
        if model.panelOpen { return .keyboardPanel }
        return .terminal
    }

    private var drawerOpen: Bool { showTree && !wide }
    private var screenGround: Color { cardsAlpha > 0 ? OverviewScreen.backdrop : model.background }

    /// A narrow screen's sidebar covers it rather than lying under it as
    /// a drawer: on a phone, as set (`AppSettings.sidebarCover`). An iPad's
    /// narrow window keeps the drawer.
    private var covers: Bool {
        settings.sidebarCover && UIDevice.current.userInterfaceIdiom == .phone
    }

    /// A drag that pulls the drawer out: from the screen's left edge and
    /// sideways, over the terminal (the bar's buttons are above it, the
    /// keys under it scroll sideways), and not a selection's handle being
    /// moved. Decided as it sets off and kept, so a thumb's arc turning up
    /// or down on the way does not let go of the screen.
    private func pullsDrawer(_ drag: DragGesture.Value) -> Bool {
        if edgeDrag.start != drag.startLocation {
            let move = drag.translation
            edgeDrag.start = drag.startLocation
            edgeDrag.pulls = drag.startLocation.x < Self.edgeWidth && move.width > abs(move.height)
                && terminalSpan.contains(drag.startLocation.y) && model.inputView?.holdsSelection != true
                && model.chatWith == nil
        }
        return edgeDrag.pulls
    }

    private func pullFromChat(_ side: HorizontalEdge, _ swipe: ChatSidebarSwipe) {
        if side == .trailing {
            guard canOpenRight, !showRight else { return }
            switch swipe {
            case .moved(let distance):
                if !wide { rightMotion.drag(distance, chat: UIDevice.current.userInterfaceIdiom == .phone) }
            case .ended(let open, let velocity):
                if wide {
                    if open { openRight() }
                } else {
                    finishRight(open, velocity)
                }
            }
            return
        }
        guard wide || (!showRight && rightMotion.phase == .closed) else { return }
        switch swipe {
        case .moved(let distance):
            guard !wide && !drawerOpen else { return }
            if covers {
                coverMotion.drag(distance, chat: true)
            } else {
                chatPull = distance
            }
        case .ended(let open, let velocity):
            if covers && !wide {
                finishCover(open, velocity)
            } else {
                withAnimation(Self.slide) {
                    if open { showSidebar() }
                    chatPull = 0
                }
            }
        }
    }

    private func finishCover(_ open: Bool, _ velocity: CGFloat) {
        coverMotion.settle(open: open, chat: model.chatWith != nil, velocity: velocity)
        if open {
            if !drawerOpen { showSidebar() }
        } else {
            showTree = false
        }
    }

    /// The sidebar, opened (a drawer) or brought back (a column).
    private func showSidebar() {
        moves.waiting = false
        if wide {
            if !roomForBoth { showRight = false }
            sidebarPinned = true
        } else {
            dropKeyboard()
            showTree = true
        }
    }

    /// A drawer covers the terminal and takes its keyboard down; a column
    /// leaves both be.
    private func toggleSidebar() {
        moves.waiting = false
        if wide && showRight && !roomForBoth {
            showRight = false
            sidebarPinned = true
        } else if wide {
            sidebarPinned.toggle()
        } else {
            dropKeyboard()
            showTree.toggle()
        }
    }

    private var canOpenRight: Bool {
        !drawerOpen && chatPull == 0 && coverMotion.phase == .closed && (model.chatWith != nil || !overviewOpen)
    }

    /// The right edge of the terminal lies inside the safe area in landscape.
    private func pullsRight(_ point: CGPoint, right: CGFloat) -> Bool {
        model.chatWith == nil && canOpenRight && point.x > right - Self.edgeWidth && terminalSpan.contains(point.y)
            && model.inputView?.holdsSelection != true
    }

    private func finishRight(_ open: Bool, _ velocity: CGFloat) {
        let show = open && canOpenRight
        rightMotion.settle(open: show, chat: model.chatWith != nil && UIDevice.current.userInterfaceIdiom == .phone,
                           velocity: velocity)
        if show {
            if !showRight { openRight() }
        } else {
            showRight = false
        }
    }

    private func openRight() {
        guard canOpenRight else { return }
        moves.waiting = false
        if !wide { dropKeyboard() }
        showRight = true
    }

    private func toggleRight() {
        if showRight { showRight = false } else { openRight() }
    }

    /// Whoever has the keyboard gives it up: the terminal, or a chat's
    /// composer or the find bar, which the terminal's own
    /// (`dismissKeyboard`) would leave up.
    private func dropKeyboard() {
        UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
    }

    /// Back to the hosts, an overview waiting to open left shut: the
    /// screen is gone only once it has slid away.
    private func leave() {
        moves.waiting = false
        leavingToThreads = model.chatWith != nil
        dismiss()
    }

    private func threadName(_ id: String) -> String {
        for space in model.tree?.spaces ?? [] {
            for project in space.projects {
                if let thread = project.threads.first(where: { $0.id == id }) { return thread.name }
            }
        }
        return ""
    }

    /// The hosts' page, from the sidebar over the screen: pushed by value
    /// onto Threads' stack, as a host picked on it is. Pushed by a flag here,
    /// under the values the page's rows push, it had SwiftUI take a pick two
    /// pages in at once.
    private func openHostsPage() {
        if let openHosts { openHosts(model.host?.id) } else { showHosts = true }
    }

    /// Either panel can replace this host's screen. End its chat on
    /// departure, leaving the connection and the destination's chat alone.
    private var switchHost: ((UUID, Bool) -> Void)? {
        guard let onHost else { return nil }
        return { id, keepPanel in
            leavingToThreads = model.chatWith != nil
            onHost(id, keepPanel)
        }
    }

    private func sidebar(live: Bool, locateSelection: Bool, cover: Bool = false) -> some View {
        SidebarPanel(
            model: model,
            done: { if !wide { showTree = false } },
            onEditHost: { showTree = false; editingHost = model.host },
            onSettings: { showSettings = true },
            onHosts: cover ? { openHostsPage() } : nil,
            // Under no chat: the overview is the terminal's.
            onOverview: {
                model.closeChat()
                openOverview()
            },
            onServerStatus: { id, name in
                dropKeyboard()
                serverStatus = ServerStatusRoute(id: id, name: name)
            },
            onLeave: { leave() },
            onHost: switchHost,
            overviewOn: overviewOpen,
            drawerOpen: locateSelection,
            live: live,
            cover: cover
        )
        .environment(\.statusAnimationsVisible, live)
    }

    /// The terminal's page: the bar, then the strip, the terminal, the
    /// status line and the keys. Every piece of chrome takes the
    /// terminal's own background.
    private var screen: some View {
        VStack(spacing: 0) {
            // While a chat is on top only its toolbar should be reachable.
            if model.chatWith == nil {
                topBar
            } else {
                Color.clear.frame(height: Self.barHeight + max(0, topRoom.top))
            }
            content
        }
        .barRoom(.top, height: Self.barHeight, $topRoom)
        .background(screenGround.ignoresSafeArea())
        .ignoresSafeArea(.container, edges: .bottom)
        // Another keyboard (the sidebar's search, a name being asked for)
        // is not the terminal's: it does not resize it.
        .ignoresSafeArea(keyboardUp ? [] : .keyboard, edges: .bottom)
        .overlay { connectionPage }
        // Over the whole page, the bars at its foot included.
        .overlay {
            if showPanes {
                PaneMap(model: model) { showPanes = false }
            }
        }
        .animation(.easeOut(duration: 0.18), value: showPanes)
    }

    /// The connection page, over the whole screen, the bars included: the
    /// star sky, and on it how the connection is going (`ConnectionCard`).
    private var connectionPage: some View {
        ZStack {
            // The night the connection page sits on, from the moment it
            // covers the terminal; it streaks past as the pane comes up.
            if let start = skyStart {
                StarSky(start: start, rushAt: skyRushAt, travel: Travel())
                    .ignoresSafeArea()
                    // What it covers takes no touches, as under the launch's
                    // sky; as it rushes off, the pane already does.
                    .contentShape(Rectangle())
                    .onTapGesture {}
                    .allowsHitTesting(skyRushAt == nil)
                    .transition(.opacity)
            }
            if connectionCovers, model.install == nil, ConnectionPhase(status: model.connection) == nil {
                // Asked not to redial: the card offers it instead.
                ConnectionCard(phase: .disconnected, hostName: hostName, endpoint: endpoint, canEdit: model.host != nil) { action in
                    switch action {
                    case .back: leave()
                    default: model.connect()
                    }
                }
            }
            if connectionCovers, let install = model.install {
                // ThinkTerm put on the host from here, in the card's place.
                InstallCard(model: model, install: install, hostName: hostName, endpoint: endpoint)
                    .transition(.opacity)
            } else if connectionCovers, let phase = ConnectionPhase(status: model.connection) {
                ConnectionCard(phase: phase, hostName: hostName, endpoint: endpoint, canEdit: model.host != nil) { action in
                    switch action {
                    case .retry: model.connect()
                    case .install: model.installStart(update: false)
                    case .update: model.installStart(update: true)
                    case .forgetKeyAndRetry:
                        if case .failed(let reason) = phase {
                            model.forgetKeyAndRetry(reason: reason, sessions: sessions)
                        } else {
                            if let host = model.host {
                                model.store?.forgetHostKey(for: host.id)
                                model.host?.knownHost = nil
                            }
                            model.connect()
                        }
                    case .edit: editingHost = model.host
                    case .back: leave()
                    }
                }
                .transition(.opacity)
            }
        }
        .animation(.easeOut(duration: 0.25), value: connectionCovers)
        .onAppear { if connectionCovers { skyStart = Date() } }
        .onChange(of: connectionCovers) { _, covers in skyFollows(covers) }
    }

    /// The sidebar, back to the hosts, and the strip in the rest of the
    /// bar; the round buttons in the system's glass.
    private var topBar: some View {
        HStack(spacing: 8) {
            Button { toggleSidebar() } label: { barIcon("sidebar.left") }
                .buttonStyle(.plain)
                .glassCircle()
                .accessibilityLabel(tr("sidebar"))
            if overviewOpen {
                // The overview's own bar: its name, and the way back.
                Text(tr("overview"))
                    .font(.headline)
                    .foregroundColor(.white)
                    .lineLimit(1)
                    .padding(.leading, 4)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Button { closeOverview() } label: { barIcon("xmark") }
                    .buttonStyle(.plain)
                    .glassCircle()
                    .accessibilityLabel(tr("done"))
            } else {
                tabStrip.frame(maxWidth: .infinity, alignment: .leading)
                if wide {
                    // A zoomed pane no longer has a pane bar of its own.
                    if let panes = model.panes, panes.zoomed != nil || (panes.panes.count > 1 && model.navs.count < 2) {
                        Button { model.chromeClick("zoom", pane: panes.zoomed) } label: {
                            barIcon(panes.zoomed == nil ? "arrow.up.left.and.arrow.down.right" : "arrow.down.right.and.arrow.up.left")
                        }
                        .buttonStyle(.plain)
                        .glassCircle()
                        .accessibilityLabel(tr("zoom"))
                        .accessibilityAddTraits(panes.zoomed != nil ? .isSelected : [])
                    }
                    splitButton
                }
                Button(action: toggleRight) { barIcon("sidebar.right") }
                    .buttonStyle(.plain)
                    .glassCircle()
                    .accessibilityLabel(tr("panel.right"))
            }
        }
        // The screen's left side is the sidebar's while it stays there.
        .padding(.leading, max(10, wide && sidebarPinned ? 0 : topRoom.leading))
        .padding(.trailing, max(10, topRoom.trailing))
        .frame(height: Self.barHeight)
        .padding(.top, max(0, topRoom.top))
        .contentShape(Rectangle())
        // Pinching the bar zooms out to the overview.
        .gesture(MagnifyGesture().onEnded { value in
            if value.magnification < 0.8 { openOverview() }
        })
        // The text follows the system's size, as far as the bar holds it.
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
    }

    private func barIcon(_ name: String) -> some View {
        Image(systemName: name)
            .font(.body.weight(.semibold))
            .foregroundColor(cardsAlpha > 0 ? .white : model.ink)
            .frame(width: 42, height: 42)
            .contentShape(Circle())
    }

    private var content: some View {
        ZStack(alignment: .topLeading) {
            if overviewVisible {
                OverviewScreen(
                    model: model, stage: terminalFrame.size, liveThread: liveThread, liveShown: liveShown,
                    inSight: cardsInSight,
                    onThumb: { noteThumb($0, $1) }, onPick: { pick($0) }, onClose: { closeOverview() }
                )
                .opacity(cardsAlpha)
                .allowsHitTesting(overviewOpen)
            }
            // Above the cards, so the terminal shows on its way into its
            // card; untouchable meanwhile, so the cards get the taps.
            VStack(spacing: 0) {
                terminal
                    .opacity(terminalAlpha)
                    // Files on their way float over the terminal's foot:
                    // in the layout they would resize it as they come
                    // and go.
                    .overlay(alignment: .bottom) {
                        UploadStrip(model: model).padding(.bottom, 8)
                    }
                    // The search bar too, over the terminal's foot: the
                    // keyboard comes up under it.
                    .overlay(alignment: .bottom) {
                        if model.finding {
                            FindBar(model: model)
                                .padding(.horizontal, 12)
                                .padding(.bottom, 10)
                        }
                    }
                    // The connection's word floats over the terminal's top
                    // for the same reason.
                    .overlay(alignment: .top) {
                        statusCapsule
                            .padding(.top, 8)
                            .padding(.horizontal, 16)
                            .opacity(overviewOpen ? 0 : 1)
                    }
                    .onGeometryChange(for: CGRect.self) { $0.frame(in: .named("screen")) } action: { terminalFrame = $0 }
                    .onGeometryChange(for: ClosedRange<CGFloat>.self) { geo in
                        let frame = geo.frame(in: .global)
                        return frame.minY...max(frame.minY, frame.maxY)
                    } action: { terminalSpan = $0 }
                    .zIndex(2)
                // Under the terminal whether the keyboard is up or
                // not, so the terminal is sized once as it comes and
                // goes: the tab's panes, then the keys. With the
                // keyboard down they sit on the home indicator's
                // inset; with it up, on the keyboard.
                VStack(spacing: 8) {
                    // A wide screen shows the split's panes side by
                    // side, each stack in its bar: the switcher only
                    // where no bars are drawn (turned off, or one frame
                    // alone, perhaps with panes stacked in it).
                    if !wide || !(settings.paneBars && model.navs.count > 1) {
                        PaneSwitcher(model: model) { showPanes = true }
                    }
                    KeyBar(model: model, keyboardUp: keyboardUp, wide: wide)
                        .onGeometryChange(for: Int.self) { KeyBarLayout.columns(for: $0.size.width) } action: { keyColumns = $0 }
                }
                .padding(.top, 6)
                .padding(.bottom, keyboardUp ? 6 : max(Self.bottomInset, 8))
                // Out of sight while the connection page or the overview
                // covers the terminal, but still in the layout: the
                // terminal keeps its size, and the pane is not resized
                // twice a dial, or a look at the overview.
                .opacity(overviewOpen || connectionCovers ? 0 : (connectionHeld ? 0.4 : 1))
                .accessibilityHidden(overviewOpen)
                .allowsHitTesting(!connectionCovers && !connectionHeld)
                .animation(.easeOut(duration: 0.2), value: connectionCovers)
                .animation(.easeOut(duration: 0.2), value: connectionHeld)
            }
            .animation(.easeOut(duration: 0.2), value: keyboardUp)
            .animation(.easeOut(duration: 0.2), value: model.panelOpen)
            .animation(.easeOut(duration: 0.2), value: model.uploads.map(\.id))
            .zIndex(1)
            .allowsHitTesting(!overviewVisible)
            // A picture of the terminal on its way into a card or out of one.
            Flyway(flight: flight)
                .allowsHitTesting(false)
                .zIndex(3)
        }
        .coordinateSpace(name: "screen")
        .background(cardsAlpha > 0 ? OverviewScreen.backdrop : model.background)
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { note in
            // The sidebar's search has a keyboard too, and no key bar. A
            // floating keyboard (an iPad's) leaves the bottom as it was.
            keyboardUp = KeyboardCover.height(note, in: model.inputView?.window) > 0
                && model.inputView?.isFirstResponder == true
            // The terminal's back before the overview it was put away for.
            if keyboardUp { moves.waiting = false }
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in
            keyboardUp = false
        }
        .onChange(of: landingThumb) { _, thumb in
            // The cards are laid out (or the card moved, scrolled into
            // sight), even after the picture got where they were thought to
            // be: it goes on to the card, and the cards come out from under
            // the cover.
            guard let thumb, overviewOpen, !liveShown, !moves.closing else { return }
            flyIn(to: thumb)
            flight.fadeCover(to: 0, duration: 0.3)
        }
        .onChange(of: livePicture) { _, _ in fadeIntoCard() }
        .onChange(of: model.threadShows) { _, show in follow(show.thread) }
        .onChange(of: model.chatWith) { _, chat in
            // The terminal under a chat is its agent's.
            if let chat { follow(chat.thread) }
        }
        .onChange(of: currentThreadId) { _, now in
            if moves.picked != nil {
                // The picked thread is the terminal's now; its first frame
                // follows.
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { revealPicked(force: false) }
            } else if overviewOpen, liveShown, !moves.closing {
                // The thread on show ended, or another Space came on show:
                // the overview stays up, and this is the terminal's card.
                liveThread = now
            }
        }
        .sheet(item: $model.pendingHostKey) { challenge in
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    Text(tr(challenge.jump ? "hostkey.approve.jumptitle" : "hostkey.approve.title")).font(.headline)
                    if challenge.jump {
                        Text(tr("hostkey.approve.jumpwho", challenge.jumpName))
                    }
                    // Verbatim: an interpolated number is localised, "2,299".
                    Text(verbatim: "\(challenge.hostname):\(challenge.port)")
                    if !challenge.shownAt.isEmpty {
                        // Shown by another of the host's addresses: one the
                        // person should know is this host before taking it.
                        Label(tr("hostkey.approve.shownat", challenge.shownAt), systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.orange)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Text(challenge.fingerprint).font(.system(.body, design: .monospaced))
                        .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                    Text(tr("hostkey.approve.body"))
                    HStack {
                        Button(tr("cancel"), role: .cancel) { model.disconnect() }
                        Spacer()
                        Button(tr("hostkey.approve.accept")) { model.approveHostKey(challenge) }
                    }
                }.padding(24)
            }.performancePage(.hostApproval).presentationDetents([.medium, .large])
        }
        .sheet(isPresented: $showSettings) {
            NavigationStack {
                SettingsView(showLog: $showLog)
                    .toolbar {
                        ToolbarItem(placement: .confirmationAction) { Button(tr("done")) { showSettings = false } }
                    }
            }
            .environment(\.terminalBackground, model.background)
            // A presented sheet can keep the appearance it opened with
            // even after the terminal underneath changes.
            .preferredColorScheme(model.appearanceOverride)
        }
        .task(id: showsDiagnostics) {
            guard showsDiagnostics else { return }
            while !Task.isCancelled {
                let stats = model.core.stats()
                if stats != model.diagnostics.stats { model.diagnostics.stats = stats }
                try? await Task.sleep(for: .milliseconds(500))
            }
        }
        .onChange(of: model.sidebar?.editing) { _, editing in
            // A new project has no id yet: the same field, asking for the
            // name of what is about to exist.
            guard let editing, editing.kind != "none" else { return }
            if renaming == nil {
                // A rename starts from the current name, selected.
                renameText = editing.name ?? ""
                renaming = (editing.kind, editing.id ?? "")
            }
        }
        .onChange(of: model.agentShows) { _, _ in
            // A banner's agent shown: whatever covers the terminal goes --
            // the sidebars and the map, as a tap on one of their rows puts
            // them away, the sheets over it, and the overview.
            showTree = false
            if !wide { showRight = false }
            showPanes = false
            showSettings = false
            showHosts = false
            serverStatus = nil
            menu = nil
            editingHost = nil
            if overviewOpen { closeOverview() }
        }
        .onChange(of: model.nameAsks) { _, _ in
            // "+" asks at once, even while the core still asks from before.
            renameText = ""
            renaming = ("new-project", "")
        }
        .onChange(of: model.sidebar?.new_project_error) { _, error in
            // A folder the core refused: asked again, with why.
            if error != nil, model.sidebar?.editing.kind == "new-project", renaming == nil {
                renaming = ("new-project", "")
            }
        }
        .alert(
            renaming?.kind == "new-project" ? tr("project.new") : tr("rename"),
            isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })
        ) {
            // A new project is a folder on the host, ~/dir or /dir.
            TextField(renaming?.kind == "new-project" ? "~/" : tr("f.name"), text: $renameText)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            Button(tr("save")) {
                model.sideKey("Enter", value: renameText)
                renaming = nil
            }
            Button(tr("cancel"), role: .cancel) {
                model.sideKey("Escape", value: "")
                renaming = nil
            }
        } message: {
            if renaming?.kind == "new-project", let error = model.sidebar?.new_project_error {
                Text(error)
            }
        }
        .selectsOnEditing(renaming == nil || renaming?.kind == "new-project" ? nil : renameText)
        .confirmationDialog(
            tr("thread.delete.title", threadName(model.confirming?.split(separator: ":").dropFirst().first.map(String.init) ?? "")),
            isPresented: Binding(get: { model.confirming != nil }, set: { if !$0 { model.confirming = nil } }),
            titleVisibility: .visible
        ) {
            // Deleting ends every program in the thread: it is asked first.
            Button(tr("delete"), role: .destructive) {
                if let action = model.confirming { model.menuAction(action) }
                model.confirming = nil
            }
            Button(tr("cancel"), role: .cancel) { model.confirming = nil }
        } message: {
            Text(tr("thread.delete.body"))
        }
        .sheet(item: $menu) { sheet in
            MenuList(model: model, sheet: sheet) { menu = nil }
                .performancePage(.menu)
                .presentationDetents([.medium, .large])
        }
        .sheet(item: $editingHost) { host in
            HostEditView(host: host) { edited, secret, passphrase in
                if !secret.isEmpty { Keychain.save(secret, account: edited.id.uuidString) }
                if let passphrase { Keychain.save(passphrase, account: edited.id.uuidString + ".passphrase") }
                let before = model.store?.hosts.first { $0.id == edited.id }
                model.store?.upsert(edited)
                // As stored: a new address drops the old pin.
                let saved = model.store?.hosts.first { $0.id == edited.id } ?? edited
                let credentialsChanged = !secret.isEmpty || passphrase != nil
                model.applyHostEdit(saved, credentialsChanged: credentialsChanged, connectOnSave: true)
                if let store = model.store {
                    sessions.jumpHostKept(before: before, saved: saved, credentialsChanged: credentialsChanged, store: store)
                }
            }
        }
        .onAppear {
            moves.onScreen = true
            model.setSidebarOpen(drawerOpen || (!wide && showRight))
            model.coverTerminal(terminalCovered)
            model.enterScreen(page)
            // The lists show this host's Space from now on.
            let shown = (model.host?.id ?? Sessions.probeId).uuidString
            if settings.spaceHost != shown { settings.spaceHost = shown }
            // Opening a terminal asks to dial, including a lost session
            // with auto-reconnect off. Returning from Hosts may follow
            // an explicit disconnect there.
            if !opened {
                opened = true
                if !TerminalModel.automated, !model.isConnected || (model.reconnecting && !model.autoReconnect) {
                    model.connect()
                }
            }
            #if DEBUG
            let args = ProcessInfo.processInfo.arguments
            // When a flag fires: the seconds after it, if given.
            func when(_ flag: String, _ otherwise: Double) -> Double? {
                guard let at = args.firstIndex(of: flag) else { return nil }
                return at + 1 < args.count ? Double(args[at + 1]) ?? otherwise : otherwise
            }
            // On time: the system lets a long wait run late by up to a
            // tenth of it, which would run two flags a moment apart as one.
            // Not once the screen is gone.
            func after(_ seconds: Double, _ work: @escaping () -> Void) {
                let timer = DispatchSource.makeTimerSource(queue: .main)
                timer.schedule(deadline: .now() + seconds, leeway: .milliseconds(1))
                timer.setEventHandler {
                    if moves.onScreen { work() }
                    timer.cancel()
                }
                timer.resume()
            }
            // Screenshots of the sheets, which no script can tap open.
            if let t = when("--open-tree", 14) { after(t) { showSidebar() } }
            if let t = when("--open-overview", 14) { after(t) { openOverview() } }
            if let t = when("--open-panes", 14) { after(t) { showPanes = true } }
            if let t = when("--open-right", 14) { after(t) { openRight() } }
            // The overview's ways back: a running thread's card by its
            // place among them, or the close button.
            if let at = args.firstIndex(of: "--overview-pick"), at + 1 < args.count, let n = Int(args[at + 1]) {
                after(17) {
                    let running = (model.threads?.threads ?? []).filter(\.live)
                    if running.indices.contains(n) { pick(running[n]) }
                }
            }
            if let t = when("--overview-close", 17) { after(t) { closeOverview() } }
            #endif
        }
        .onDisappear {
            // The picture goes, the connection stays (see Sessions), and an
            // overview left open, or on its way, lets its screens go.
            moves.onScreen = false
            chatPull = 0
            coverMotion.reset(open: false, chat: false)
            rightMotion.reset(open: false, chat: false)
            overviewClosed()
            model.holdUnderCover(false)
            // Nothing when another page of this terminal is on show
            // already, come before this one went.
            model.leaveScreen(page)
            // A chat opened on Threads ends with the screen it was over --
            // only when going back there: a picture opened full screen
            // from the chat takes the screen out of sight too.
            if leavingToThreads {
                leavingToThreads = false
                model.closeChat()
            }
        }
    }

    // MARK: the bar under the terminal

    /// Where the host is dialled, as the connection page names it under
    /// the host: the user, the address, and the port when it is not 22.
    private var endpoint: String {
        guard let host = model.host, !host.hostname.isEmpty else { return "" }
        let user = host.user.isEmpty ? "" : host.user + "@"
        let port = host.port == 22 ? "" : ":\(host.port)"
        return user + host.hostname + port
    }

    /// The sky under the connection page: up as the page comes, and, when
    /// the page goes because the pane is there, rushed off to show it, as
    /// the app comes out from behind the launch's. Otherwise it fades.
    private func skyFollows(_ covers: Bool) {
        if covers {
            skyRushAt = nil
            skyStart = Date()
            // Nothing typed reaches the terminal under the page, and the
            // keyboard would cover the page's buttons.
            model.dismissKeyboard()
            return
        }
        guard let start = skyStart, skyRushAt == nil else { return }
        guard model.connection.hasPrefix("pane ") else {
            withAnimation(.easeOut(duration: 0.25)) { skyStart = nil }
            return
        }
        let at = Date().timeIntervalSince(start)
        skyRushAt = at
        SkyHaptics.connected(shownFor: at)
        DispatchQueue.main.asyncAfter(deadline: .now() + LaunchSky.afterRush) {
            // Unless another page has come up meanwhile, with its own sky.
            guard skyStart == start, skyRushAt == at else { return }
            skyStart = nil
            skyRushAt = nil
        }
    }

    /// The connection page covers the terminal (`ConnectionCard`): the
    /// keys under it have nothing to type into.
    private var connectionCovers: Bool {
        // The overview's cards are what the screen shows then: the page
        // waits until it closes, as the card it replaced did.
        if model.pausedForBackground || overviewOpen { return false }
        if let phase = ConnectionPhase(status: model.connection) {
            return !model.cardHeld || phase.isFailure
        }
        return model.reconnecting && !model.autoReconnect
    }

    /// Something lies over the terminal: nothing typed reaches it then, a
    /// hardware keyboard's keys no more than the screen's.
    private var terminalCovered: Bool {
        overviewVisible || connectionCovers || drawerOpen || (!wide && showRight)
    }

    /// The first moments of a dial back from the background (`cardHeld`):
    /// the last frame shows, dimmed, and neither it nor the keys under it
    /// take a touch, the connection not being live yet.
    private var connectionHeld: Bool {
        model.cardHeld && (ConnectionPhase(status: model.connection).map { !$0.isFailure } ?? false)
    }

    private var hostName: String {
        model.host?.display ?? tr("thismac")
    }

    var statusColor: Color {
        SessionState(model, autoReconnect: model.autoReconnect).dot ?? .red
    }

    /// The current thread's tabs, as the desktop's bar has them; the
    /// threads are the sidebar's.
    private var tabStrip: some View {
        let current = model.tabs?.tabs.first(where: { $0.current })?.tab
        return ScrollViewReader { reader in
            ScrollView(.horizontal, showsIndicators: false) {
                // As tall as the round buttons beside them, in their glass.
                HStack(spacing: 8) {
                    tabPills(height: 42)
                    newTabButton
                }
                // A scroll comes to rest with a whole pill at the start.
                .scrollTargetLayout()
                .glassGroup(spacing: 8)
            }
            .scrollTargetBehavior(.viewAligned)
            // The glass swells as it is pressed, above and below the strip;
            // at its ends the tabs scrolled off it are cut, not drawn over
            // the buttons before it, and fade out on their way there.
            .scrollClipDisabled()
            .clipShape(SideClip())
            .onScrollGeometryChange(for: StripEnds.self) { geo in
                StripEnds(before: geo.visibleRect.minX > 1, after: geo.visibleRect.maxX < geo.contentSize.width - 1)
            } action: { _, ends in
                stripEnds = ends
            }
            .overlay { stripFades }
            .onAppear {
                // First shown, or back from the overview: the current tab
                // at the start, once the strip is laid out.
                DispatchQueue.main.async {
                    if let current { reader.scrollTo("tab:\(current)", anchor: .leading) }
                }
            }
            .onChange(of: current) { _, tab in
                // A new tab's pill is laid out in this same pass: at the
                // start once it is.
                DispatchQueue.main.async {
                    if let tab { reader.scrollTo("tab:\(tab)", anchor: .leading) }
                }
            }
        }
        .foregroundColor(model.ink)
    }

    /// The bar's ground over the strip's ends where tabs lie past them, so
    /// they fade out there rather than end in a cut; an end with nothing
    /// past it stays sharp.
    private var stripFades: some View {
        let ground = cardsAlpha > 0 ? OverviewScreen.backdrop : model.background
        return HStack(spacing: 0) {
            LinearGradient(colors: [ground, ground.opacity(0)], startPoint: .leading, endPoint: .trailing)
                .frame(width: Self.stripFade)
                .opacity(stripEnds.before ? 1 : 0)
            Spacer(minLength: 0)
            LinearGradient(colors: [ground.opacity(0), ground], startPoint: .leading, endPoint: .trailing)
                .frame(width: Self.stripFade)
                .opacity(stripEnds.after ? 1 : 0)
        }
        .animation(.easeOut(duration: 0.15), value: stripEnds)
        .allowsHitTesting(false)
    }

    /// Like the desktop, use the whole slot and fade only titles that overflow.
    private func tabTitle(_ title: String) -> some View {
        let text = Text(title).lineLimit(1).fixedSize(horizontal: true, vertical: false)
        return ViewThatFits(in: .horizontal) {
            text
            text.frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
                .mask {
                    HStack(spacing: 0) {
                        Color.black
                        LinearGradient(colors: [.black, .clear], startPoint: .leading, endPoint: .trailing)
                            .frame(width: 14)
                    }
                }
        }
        .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
    }

    /// The tabs as the desktop's capsules: the card of what each runs at
    /// the left, round within the capsule's round end, then its name.
    private func tabPills(height: CGFloat) -> some View {
        ForEach(model.tabs?.tabs ?? []) { tab in
            Button {
                model.chromeClick("pane", pane: tab.target)
            } label: {
                // A window tab wears the terminal's card, as on the
                // desktop; what each pane runs is on its capsule.
                let compact = settings.windowTabWidth <= 120
                HStack(spacing: 0) {
                    TabIconCard(core: model.core, id: model.tabs?.icon, size: height - 12, revision: model.iconsRevision)
                    tabTitle(tab.label.isEmpty ? tr("tab.num", tab.tab) : tab.label)
                        .font(.subheadline.weight(tab.current ? .semibold : .regular))
                        .padding(.leading, compact ? 2 : 8)
                    if tab.current {
                        closeX { model.chromeClick("close-tab", tab: tab.tab) }
                    }
                }
                .padding(.leading, 6)
                .padding(.trailing, tab.current ? (compact ? 2 : 6) : 14)
                .frame(width: CGFloat(settings.windowTabWidth), height: height)
                .foregroundColor(tab.current ? model.ink : model.ink.opacity(0.62))
                .contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .glassPill(lit: tab.current, ink: model.ink)
            .contextMenu {
                AppMenuItems(model: model, kind: "tab", id: String(tab.tab))
            }
            .id("tab:\(tab.tab)")
        }
    }

    /// The × at the end of the current pill: what the desktop's tabs carry.
    private func closeX(_ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: "xmark")
                .font(.system(size: 11, weight: .bold))
                .foregroundColor(model.ink.opacity(0.7))
                .frame(width: 30, height: 30)
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
    }

    /// "+" opens a tab; held, it offers the splits too. A menu with a
    /// primary action rather than a context menu: the button's own long
    /// press, which the interactive glass round it does not take.
    private var newTabButton: some View {
        Menu {
            Button(tr("newtab")) { model.chromeClick("new-tab") }
            splitItems
        } label: {
            barIcon("plus")
        } primaryAction: {
            model.chromeClick("new-tab")
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .glassCircle()
        .accessibilityLabel(tr("newtab"))
    }

    /// The splits in a button of their own, on a screen wide enough to
    /// show a split's panes side by side; a tap opens them.
    private var splitButton: some View {
        Menu {
            splitItems
        } label: {
            barIcon("rectangle.split.2x1")
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .glassCircle()
        .accessibilityLabel(tr("split"))
    }

    @ViewBuilder
    private var splitItems: some View {
        Button { model.chromeClick("split-right") } label: {
            Label(tr("split.right"), systemImage: "rectangle.righthalf.inset.filled")
        }
        Button { model.chromeClick("split-below") } label: {
            Label(tr("split.below"), systemImage: "rectangle.bottomhalf.inset.filled")
        }
    }

    // MARK: the overview

    /// Nothing lies over the overview's cards: on a phone, the sidebar over
    /// the whole screen, or a sheet.
    private var cardsInSight: Bool {
        wide || (!showSettings && editingHost == nil && !(covers && coverMotion.phase == .open))
    }

    private var currentThreadId: String? { model.threads?.threads.first(where: { $0.current })?.id }

    /// Where the live card's picture is, its pane, and whether its
    /// picture is drawn.
    private var liveThumb: CGRect? { liveThread.flatMap { moves.thumbs[$0] } }
    private var livePane: Int? {
        liveThread.flatMap { id in model.threads?.threads.first(where: { $0.id == id }) }.flatMap(OverviewScreen.pane(of:))
    }
    private var livePicture: Bool { livePane.flatMap { model.pictures[$0] } != nil }

    /// A card's picture moved (laid out, scrolled): kept for the flights,
    /// and the live one's followed while the terminal is on its way in.
    private func noteThumb(_ id: String, _ rect: CGRect) {
        moves.thumbs[id] = rect
        if id == liveThread, overviewOpen, !liveShown, !moves.closing { landingThumb = rect }
    }

    /// The home indicator's inset, for a bar that sits at the bottom
    /// while the keyboard is down.
    static var bottomInset: CGFloat {
        UIApplication.shared.connectedScenes
            .compactMap { ($0 as? UIWindowScene)?.keyWindow }
            .first?.safeAreaInsets.bottom ?? 0
    }

    /// Into the overview. The terminal as it is flies off at once, for
    /// where its card is bound to be, over a cover under which the cards
    /// are made; Core Animation keeps it going while they are, and the
    /// cards come out from under the cover once they are laid out.
    private func openOverview() {
        guard !overviewVisible, !flight.flying, !moves.waiting else {
            // Asked again from the drawer, or while it slides away: only
            // the drawer goes.
            if drawerOpen { showTree = false }
            return
        }
        guard drawerOpen || keyboardUp || model.panelOpen else { return zoomOut() }
        // The terminal back in its place, uncovered and at its full height,
        // first: the cards have its shape, and it flies from where it shows.
        model.dismissKeyboard()
        model.panelOpen = false
        moves.waiting = true
        let turn = moves.turn
        // Once; not if the drawer, the keyboard or the keys came back
        // meanwhile, or the screen went.
        let go = {
            guard turn == moves.turn, moves.waiting else { return }
            moves.waiting = false
            guard moves.onScreen, !drawerOpen, drawerPull == 0, coverMotion.phase == .closed,
                  model.inputView?.isFirstResponder != true, !model.panelOpen else { return }
            zoomOut()
        }
        if drawerOpen && covers {
            // The cover has its own clock. Wait for its final frame.
            coverMotion.onClosed = go
            showTree = false
        } else if drawerOpen {
            // Once the screen has slid back over the drawer, not while it
            // shows short of where it is laid out (a busy main thread
            // starts the slide late); a slide that never says it is done
            // waits no longer than a second.
            var back = Transaction(animation: Self.slide)
            back.addAnimationCompletion(criteria: .logicallyComplete, go)
            withTransaction(back) { showTree = false }
            DispatchQueue.main.asyncAfter(deadline: .now() + 1, execute: go)
        } else {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.4, execute: go)
        }
    }

    /// The terminal, where it shows uncovered, off into its card.
    private func zoomOut() {
        let running = (model.threads?.threads ?? []).filter(\.live)
        let live = running.first(where: \.current)
        moves.turn += 1
        moves.landed = false
        let turn = moves.turn
        if let live, let index = running.firstIndex(of: live), terminalFrame.height > 0,
           let shot = flight.snapshot(terminalFrame) {
            flight.cover(UIColor(OverviewScreen.backdrop), alpha: 1)
            flight.begin(with: shot, frame: terminalFrame, at: terminalFrame, radius: 0)
            flyIn(to: OverviewScreen.estimatedThumb(
                index: index, count: running.count, width: terminalFrame.width, aspect: terminalFrame.width / terminalFrame.height
            ))
            CATransaction.flush()
        }
        // The cards, after the flight is under way.
        DispatchQueue.main.async {
            guard turn == moves.turn else { return }
            model.refreshViews()
            model.keepScreens()
            liveThread = live?.id
            if let pane = live.flatMap(OverviewScreen.pane(of:)) { model.requestScreen(pane: pane) }
            moves.thumbs = [:]
            landingThumb = nil
            liveShown = false
            overviewOpen = true
            overviewVisible = true
            if flight.flying {
                // Under the cover already: gone at once, so the cover
                // fading off the cards shows no trace of it.
                terminalAlpha = 0
                withAnimation(.easeOut(duration: 0.3)) { cardsAlpha = 1 }
            } else {
                // Nothing flies over the live card: its picture shows.
                withAnimation(.easeOut(duration: 0.3)) {
                    terminalAlpha = 0
                    cardsAlpha = 1
                }
                moves.landed = true
                liveShown = true
            }
        }
        // Cards that never say where they are show all the same.
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) {
            guard turn == moves.turn, overviewOpen, !liveShown, landingThumb == nil else { return }
            moves.landed = true
            liveShown = true
            flight.fadeOut(duration: 0.2) {}
        }
    }

    private func flyIn(to thumb: CGRect) {
        let turn = moves.turn
        flight.move(to: thumb, radius: OverviewScreen.thumbRadius, duration: 0.45) {
            guard turn == moves.turn else { return }
            moves.landed = true
            fadeIntoCard()
            // A picture that never comes (the server could not say) leaves
            // the card's own background there.
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
                if turn == moves.turn { fadeIntoCard(force: true) }
            }
        }
    }

    /// The card's picture under the terminal's, which fades off it.
    private func fadeIntoCard(force: Bool = false) {
        guard overviewOpen, moves.landed, !moves.closing, !liveShown, livePicture || force else { return }
        liveShown = true
        let turn = moves.turn
        DispatchQueue.main.async {
            if turn == moves.turn { flight.fadeOut(duration: 0.2) {} }
        }
    }

    /// A card's picture as a view to fly out of it, at once; drawn again
    /// at the terminal's size off the main thread and put in when it is,
    /// on the way.
    private func flyingPicture(of pane: Int, from thumb: CGRect) -> UIView? {
        guard let card = model.pictures[pane], terminalFrame.width > 0 else { return nil }
        let scale = displayScale
        let view = UIImageView(image: UIImage(cgImage: card, scale: scale, orientation: .up))
        view.contentMode = .scaleToFill
        view.backgroundColor = UIColor(model.screens[pane].flatMap { Color(hex: $0.background) } ?? model.background)
        model.paint(pane: pane, shape: model.screenShape(thumb: thumb.size, stage: terminalFrame.size, scale: scale, grown: true)) {
            [weak view] full in view?.image = UIImage(cgImage: full, scale: scale, orientation: .up)
        }
        return view
    }

    /// Back into the thread on show: its picture lifts off its card and
    /// grows to the screen as the cards go under the cover, and the
    /// terminal takes over (`flyBack`).
    private func closeOverview() {
        guard overviewOpen, !moves.closing else { return }
        moves.turn += 1
        moves.closing = true
        let turn = moves.turn
        let backdrop = UIColor(OverviewScreen.backdrop)
        if !moves.landed && flight.flying {
            // Still on its way in: it turns back.
            flight.fadeCover(to: 1, duration: 0.2)
            flight.move(to: terminalFrame, radius: 0, duration: 0.35) { flyBack(turn) }
        } else if let thumb = liveThumb, let pane = livePane, let picture = flyingPicture(of: pane, from: thumb) {
            flight.cover(backdrop, alpha: 0)
            flight.begin(with: picture, frame: terminalFrame, at: thumb, radius: OverviewScreen.thumbRadius)
            flight.fadeCover(to: 1, duration: 0.3)
            flight.move(to: terminalFrame, radius: 0, duration: 0.4) { flyBack(turn) }
        } else {
            fadeBack(turn)
            return
        }
        CATransaction.flush()
    }

    /// Nothing to fly: the terminal fades back over the cards, its bar
    /// back at once.
    private func fadeBack(_ turn: Int) {
        flight.end()
        overviewOpen = false
        withAnimation(.easeOut(duration: 0.25)) {
            terminalAlpha = 1
            cardsAlpha = 0
        } completion: {
            if turn == moves.turn { overviewClosed() }
        }
    }

    /// A card tapped. The thread on show comes back as `closeOverview`
    /// has it; another's picture leaves its card and grows to the screen,
    /// and the terminal takes over from it once it shows that thread
    /// (`revealPicked`).
    private func pick(_ thread: ThreadView) {
        guard overviewOpen, !moves.closing else { return }
        if thread.id == liveThread {
            closeOverview()
            return
        }
        if currentThreadId != thread.id { model.sideClick("thread", id: thread.id) }
        enter(thread) { $0 == thread.id }
    }

    /// The sidebar was asked for a thread, `id`, for a new one, or for the
    /// chat of one: it is the one the overview closes into. The thread on
    /// show merely ending, it stays up.
    private func follow(_ id: String?) {
        guard overviewOpen, !moves.closing else { return }
        let was = currentThreadId
        if let id, id == was { return closeOverview() }
        enter(id.flatMap { id in model.threads?.threads.first(where: { $0.id == id }) }) { now in
            if let id { return now == id }
            return now != was
        }
    }

    /// Into `thread`, or into one with no card here; the terminal has come
    /// to it when it shows one that is `there`.
    private func enter(_ thread: ThreadView?, there: @escaping (String?) -> Bool) {
        moves.turn += 1
        moves.closing = true
        moves.grown = false
        moves.picked = there
        let turn = moves.turn
        guard let thread, let thumb = moves.thumbs[thread.id], let pane = OverviewScreen.pane(of: thread),
              let picture = flyingPicture(of: pane, from: thumb) else {
            // Its picture not drawn yet: none flies, not even the thread
            // on show's, and the terminal fades back once it shows this one.
            flight.end()
            moves.grown = true
            if there(currentThreadId) {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { revealPicked(force: false) }
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
                if turn == moves.turn { revealPicked(force: true) }
            }
            return
        }
        flight.cover(UIColor(OverviewScreen.backdrop), alpha: 0)
        flight.begin(with: picture, frame: terminalFrame, at: thumb, radius: OverviewScreen.thumbRadius)
        flight.fadeCover(to: 1, duration: 0.3)
        flight.move(to: terminalFrame, radius: 0, duration: 0.42) {
            guard turn == moves.turn else { return }
            moves.grown = true
            revealPicked(force: false)
        }
        CATransaction.flush()
        // A switch that never shows ends the wait all the same.
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
            if turn == moves.turn { revealPicked(force: true) }
        }
    }

    private func revealPicked(force: Bool) {
        guard let there = moves.picked else { return }
        guard force || (moves.grown && there(currentThreadId)) else { return }
        moves.picked = nil
        flyBack(moves.turn)
    }

    /// The picture fills the screen: the terminal and its bar come back
    /// under it, the picture fades off it, and the cards are taken down
    /// after, out of sight under the terminal.
    private func flyBack(_ turn: Int) {
        guard turn == moves.turn else { return }
        guard flight.flying else { return fadeBack(turn) }
        terminalAlpha = 1
        cardsAlpha = 0
        overviewOpen = false
        DispatchQueue.main.async {
            guard turn == moves.turn else { return }
            flight.fadeOut(duration: 0.15) {
                if turn == moves.turn { overviewClosed() }
            }
        }
    }

    /// The cards are gone: the overview lets go of what it held, and what
    /// was set to run on its way in or out finds itself overtaken.
    private func overviewClosed() {
        moves.turn += 1
        moves.waiting = false
        flight.end()
        overviewOpen = false
        overviewVisible = false
        liveThread = nil
        liveShown = false
        moves.thumbs = [:]
        landingThumb = nil
        terminalAlpha = 1
        cardsAlpha = 0
        moves.landed = false
        moves.closing = false
        moves.grown = false
        moves.picked = nil
        model.releaseScreens()
    }

    // MARK: the terminal with its overlays

    private var terminal: some View {
        ZStack(alignment: .topLeading) {
            MetalView()
            TerminalInput()
            if wide {
                paneChrome
            }
            if settings.scrollbar {
                TerminalScrollbar(overlay: model.inputOverlay)
            }
            if settings.devMode {
                TerminalDiagnosticsText(diagnostics: model.diagnostics, includeLog: false)
                    .font(.system(size: 8, design: .monospaced))
                    .foregroundColor(.white.opacity(0.7))
                    .padding(4)
                    .background(Color.black.opacity(0.5))
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomLeading)
                    .allowsHitTesting(false)
            }
            TerminalComposition(overlay: model.inputOverlay)
            if !connectionHeld, !connectionCovers, let card = model.status?.card {
                takeOverCard(card)
            }
            if showLog {
                logView
            }
            // Back from the background, the first moments of the dial back
            // show the last frame and a line over it (`statusCapsule`). It
            // is not live yet, so it is dimmed, and a tap on it goes nowhere,
            // as the card would have it.
            if connectionHeld {
                Color.black.opacity(0.3)
                    .contentShape(Rectangle())
                    .onTapGesture {}
                    .transition(.opacity)
            }
        }
        .environmentObject(model)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .padding(model.inset)
        .background(model.background)
    }

    /// All coordinates are relative to the Metal surface. The server can
    /// still be describing a larger grid while a resize is on its way.
    private var paneChrome: some View {
        GeometryReader { geo in
            if settings.paneBars && model.navs.count > 1 {
                ForEach(model.navs) { nav in
                    let r = nav.rect
                    let width = min(r.width, max(geo.size.width - r.left, 0))
                    if r.height > 0 && width > 0 {
                        navBar(nav, width: width)
                            .frame(width: width, height: r.height, alignment: .leading)
                            .dynamicTypeSize(...DynamicTypeSize.large)
                            .background(model.background)
                            .overlay(alignment: .bottom) {
                                Rectangle().fill(model.ink.opacity(0.14)).frame(height: 1)
                            }
                            .clipped()
                            .contentShape(Rectangle())
                            .contextMenu { paneMenu(r.pane, width: width) }
                            .offset(x: r.left, y: r.top)
                    }
                }
            }
            if model.panes?.zoomed == nil && !model.reconnecting {
                ForEach(model.dividers) { gap in
                    PaneSplitHandle(model: model, gap: gap)
                        .position(gap.center)
                }
            }
        }
        .clipped()
    }

    private static let minimumWidthForPaneAdd: CGFloat = 176

    @ViewBuilder
    private func paneMenu(_ pane: Int, width: CGFloat) -> some View {
        if width < Self.minimumWidthForPaneAdd {
            Button(tr("pane.new.tab"), systemImage: "plus") { model.chromeClick("new-pane", pane: pane) }
            Divider()
        }
        AppMenuItems(model: model, kind: "pane", id: String(pane))
    }

    private struct PaneTabTarget: Equatable {
        let pane: Int?
        let room: CGFloat
        let tabWidth: Int
    }

    private func paneTabs(_ nav: NavView, height: CGFloat) -> some View {
        let current = nav.members.first(where: { $0.current })?.pane
        return GeometryReader { geo in
            let target = PaneTabTarget(pane: current, room: geo.size.width, tabWidth: settings.paneTabWidth)
            ScrollViewReader { reader in
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 4) {
                        ForEach(nav.members) { member in
                            paneTab(member, focused: nav.focused, height: height)
                                .id(member.pane)
                        }
                    }
                }
                .onChange(of: target, initial: true) { previous, next in
                    guard let pane = next.pane, next.room > 0 else { return }
                    // When a tab is wider than the strip, show its close button.
                    let anchor: UnitPoint? = next.room < CGFloat(next.tabWidth) ? .trailing
                        : (previous.pane == pane ? nil : .leading)
                    reader.scrollTo(pane, anchor: anchor)
                }
            }
        }
        .frame(height: height)
    }

    /// The controls stay reachable even when the stack has many tabs.
    private func navBar(_ nav: NavView, width: CGFloat) -> some View {
        let buttons = model.ink.opacity(nav.focused ? 0.85 : 0.6)
        let size = min(34, max(1, nav.rect.height - 2))
        let pane = nav.rect.pane
        return HStack(spacing: 4) {
            paneTabs(nav, height: size)
            if width >= Self.minimumWidthForPaneAdd {
                barButton("plus", size: size, tint: buttons) { model.chromeClick("new-pane", pane: pane) }
                    .accessibilityLabel(tr("pane.new.tab"))
            }
            barButton("arrow.up.left.and.arrow.down.right", size: size, tint: buttons) {
                model.chromeClick("zoom", pane: pane)
            }
            .accessibilityLabel(tr("zoom"))
            Menu {
                paneMenu(pane, width: width)
            } label: {
                barButtonLabel("ellipsis", size: size, tint: buttons)
            }
            .menuStyle(.button)
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 4)
        .glassGroup(spacing: 4)
    }

    private func paneTab(_ member: CapsuleView, focused: Bool, height: CGFloat) -> some View {
        let lit = member.current
        let tint = lit && focused ? model.ink : model.ink.opacity(0.65)
        return HStack(spacing: 0) {
            Button {
                model.chromeClick("pane", pane: member.pane)
            } label: {
                HStack(spacing: 6) {
                    TabIconCard(core: model.core, id: member.icon ?? model.tabs?.icon, size: 22,
                                busy: member.busy, revision: model.iconsRevision)
                    tabTitle(member.title.isEmpty ? "shell" : member.title)
                        .font(.system(size: 14, weight: lit ? .semibold : .regular))
                }
                .padding(.leading, 5)
                .padding(.trailing, lit ? 2 : 12)
                .frame(height: height)
                .contentShape(Rectangle())
            }
            if lit {
                closeX { model.chromeClick("close-pane", pane: member.pane) }
            }
        }
        .buttonStyle(.plain)
        .foregroundStyle(tint)
        .frame(width: CGFloat(settings.paneTabWidth), height: height)
        .glassPill(lit: lit && focused, ink: model.ink)
    }

    private func barButton(_ symbol: String, size: CGFloat, tint: Color, action: @escaping () -> Void) -> some View {
        Button(action: action) { barButtonLabel(symbol, size: size, tint: tint) }
            .buttonStyle(.plain)
    }

    private func barButtonLabel(_ symbol: String, size: CGFloat, tint: Color) -> some View {
        Image(systemName: symbol)
            .font(.system(size: 14, weight: .semibold))
            .foregroundStyle(tint)
            .frame(width: size, height: size)
            .contentShape(Circle())
            .glassCircle()
    }

    /// Another device holds the terminal, or none does: a card of glass at
    /// the terminal's foot, out of the way of what it shows -- what holds
    /// it and what a tap does, then the button that takes it, the card's
    /// width. While the server is asked the button waits; refused, the card
    /// says so and offers to try again. The Android app draws the same.
    private func takeOverCard(_ card: Card) -> some View {
        let taking = card.state == "taking"
        return VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 12) {
                ZStack {
                    Circle().fill(model.ink.opacity(0.1))
                    switch card.state {
                    case "taking": Spinner(color: .accentColor).frame(width: 18, height: 18)
                    case "refused": DesktopIcon(name: "triangle-alert").foregroundColor(.orange)
                    case "free": DesktopIcon(name: "hand")
                    default: DesktopIcon(name: "monitor-smartphone")
                    }
                }
                .frame(width: 40, height: 40)
                VStack(alignment: .leading, spacing: 2) {
                    Text(card.title)
                        .font(.subheadline.weight(.semibold))
                        .lineLimit(2)
                    Text(card.hint)
                        .font(.footnote)
                        .foregroundColor(model.ink.opacity(0.62))
                        .lineLimit(2)
                }
                Spacer(minLength: 0)
            }
            Button { model.takeOver() } label: {
                Text(card.action)
                    .font(.body.weight(.semibold))
                    .foregroundColor(.white)
                    .frame(maxWidth: .infinity)
                    .frame(height: 44)
                    .background(Color.accentColor.opacity(taking ? 0.45 : 1), in: Capsule())
                    .contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .disabled(taking)
        }
        .foregroundColor(model.ink)
        .padding(14)
        .frame(maxWidth: 520)
        .glassPanel(radius: 26)
        .padding(.horizontal, 12)
        .padding(.bottom, 12)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
    }

    private var logView: some View {
        ScrollView {
            TerminalDiagnosticsText(diagnostics: model.diagnostics, includeLog: true)
                .font(.system(size: 9, design: .monospaced))
                .foregroundColor(.white)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(6)
        }
        .frame(maxHeight: 220)
        .background(Color.black.opacity(0.8))
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomLeading)
    }

    // MARK: the status line

    /// The App's remark, "copied", or the first moments of a dial back from
    /// the background: a capsule of glass over the terminal's top, so the
    /// terminal keeps its size as it comes and goes. It turns while the
    /// connection is on its way back. Where the connection card is up, the
    /// card says how the connection is going: the App's sticky word on it
    /// is left to the card, and only passing remarks show here.
    private var statusCapsule: some View {
        let phase = ConnectionPhase(status: model.connection)
        let held = model.cardHeld && phase.map { !$0.isFailure } ?? false
        let carded = !held && (phase != nil || (model.reconnecting && !model.autoReconnect))
        let text = model.copied ? tr("copied")
            : held ? tr("card.reconnecting", hostName)
            : carded && model.toastSticky ? "" : (model.toastText ?? "")
        // A redial back within a moment says nothing (`redialQuiet`).
        let showing = !text.isEmpty && (model.copied || held || !model.redialQuiet)
        // It turns while the connection is on its way back by itself; over
        // a card, what it says is a remark, not the connection.
        let redialing = model.reconnecting && model.autoReconnect && !carded
        let turning = !model.copied && (held || redialing)
        return ZStack {
            if showing {
                HStack(spacing: 8) {
                    if model.copied {
                        Image(systemName: "checkmark").font(.footnote.weight(.semibold))
                    } else if turning {
                        Spinner(color: model.ink).frame(width: 14, height: 14)
                    }
                    Text(text)
                        .font(.footnote)
                        .lineLimit(2)
                        .multilineTextAlignment(.leading)
                }
                .foregroundColor(model.ink)
                .padding(.horizontal, 14)
                .padding(.vertical, 9)
                .glassCapsule()
                .transition(.move(edge: .top).combined(with: .opacity))
            }
        }
        .animation(.easeOut(duration: 0.2), value: showing)
        .allowsHitTesting(false)
    }
}

/// Evaluate the terminal after the column layout has returned. Building
/// both view trees on the same stack can exhaust the iPhone main thread
/// stack in a debug build.
private struct TerminalPage<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View { content() }
}

/// Keep the initial gap fixed while the layout moves under the finger.
/// The core accepts a divider press at the centre of its gap cell.
private struct PaneSplitHandle: View {
    let model: TerminalModel
    let gap: PaneDivider
    @GestureState private var tracking = false
    @State private var origin: CGPoint?
    @State private var point = CGPoint.zero

    var body: some View {
        let vertical = gap.id.vertical
        let length = max(1, gap.length - 4)
        let grip = min(length, 38)
        ZStack {
            Rectangle().fill(model.ink.opacity(0.24))
                .frame(width: vertical ? 1 : length, height: vertical ? length : 1)
            Capsule().fill(tracking ? Color.accentColor : model.ink.opacity(0.64))
                .frame(width: vertical ? 4 : grip, height: vertical ? grip : 4)
        }
        .frame(width: vertical ? 18 : length, height: vertical ? length : 18)
        .contentShape(Rectangle())
        .gesture(DragGesture(minimumDistance: 3, coordinateSpace: .global)
            .updating($tracking) { _, state, _ in state = true }
            .onChanged { drag in move(drag.translation) }
            .onEnded { drag in
                move(drag.translation)
                release()
            })
        .onChange(of: tracking) { _, held in if !held { release() } }
        .onDisappear { release() }
    }

    private func move(_ translation: CGSize) {
        let start = origin ?? gap.center
        if origin == nil {
            origin = start
            model.pointer("down", at: start)
        }
        point = gap.id.vertical ? CGPoint(x: start.x + translation.width, y: start.y)
                                : CGPoint(x: start.x, y: start.y + translation.height)
        model.pointer("move", at: point)
    }

    private func release() {
        guard origin != nil else { return }
        origin = nil
        model.pointer("up", at: point)
    }
}

/// Move only the guide during a drag. Resize the remote terminal once on release.
private struct ColumnGrip: View {
    let width: CGFloat
    let limit: CGFloat
    let trailing: Bool
    @Binding var saved: Int
    @GestureState private var drag: CGFloat?

    private func bounded(_ value: CGFloat) -> CGFloat {
        min(limit, 480, max(trailing ? 240 : 220, value))
    }

    var body: some View {
        let sign: CGFloat = trailing ? -1 : 1
        let offset = (bounded(width + sign * (drag ?? 0)) - width) * sign
        Capsule()
            .fill(drag == nil ? Color.secondary.opacity(0.52) : Color.accentColor)
            .frame(width: 4, height: drag == nil ? 36 : 88)
            .offset(x: offset)
            .frame(width: 26, height: 96)
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 3, coordinateSpace: .global)
                .updating($drag) { value, state, _ in state = value.translation.width }
                .onEnded { value in saved = Int(bounded(width + sign * value.translation.width).rounded(.down)) })
            .accessibilityLabel(tr(trailing ? "panel.agents" : "sidebar"))
            .accessibilityValue(String(Int(width)))
            .accessibilityAdjustableAction { direction in
                saved = Int(bounded(width + (direction == .increment ? 20 : -20)))
            }
    }
}

/// What a menu is about, for the sheet.
struct MenuSheet: Identifiable {
    var kind: String
    var id: String
    var title: String
    var key: String { kind + ":" + id }
}

private struct TerminalDiagnosticsText: View {
    let diagnostics: TerminalDiagnostics
    let includeLog: Bool

    var body: some View {
        Text(verbatim: includeLog ? diagnostics.lines.joined(separator: "\n") + "\n" + diagnostics.stats : diagnostics.stats)
    }
}

private struct TerminalComposition: View {
    let overlay: TerminalInputOverlay

    var body: some View {
        if let text = overlay.composing {
            Text(text)
                .font(.system(size: 14, design: .monospaced))
                .padding(4)
                .background(Color.yellow.opacity(0.9))
                .foregroundColor(.black)
                .padding(8)
        }
    }
}

private struct TerminalScrollbar: View {
    let overlay: TerminalInputOverlay

    var body: some View {
        if overlay.scrollShown, overlay.scroll.1 > 0 {
            GeometryReader { geo in
                let (above, maximum) = overlay.scroll
                let visible = geo.size.height / max(overlay.cellHeight, 1)
                let total = CGFloat(maximum) + visible
                let thumb = max(geo.size.height * visible / max(total, 1), 24)
                let y = (geo.size.height - thumb) * (1 - CGFloat(above) / CGFloat(max(maximum, 1)))
                RoundedRectangle(cornerRadius: 2)
                    .fill(Color.white.opacity(0.35))
                    .frame(width: 3, height: thumb)
                    .offset(x: geo.size.width - 6, y: y)
            }
            .allowsHitTesting(false)
            .transition(.opacity)
        }
    }
}

/// A thread's mark as the desktop's sidebar draws it: the core's picture
/// (`threadMark`, from the look every client shares), and for a mark that
/// moves the picture of the step the wall clock is at, so every mark on
/// every screen steps together. Every state takes the same square, `size`
/// × 2, so a row keeps its width as the status changes; the tick of a
/// finished thread is the larger and reaches past it, as on the desktop.
struct ThreadMark: View {
    var status: String
    var dot: String
    /// Whether the thread has terminals (`ThreadRow.live`).
    var live = true
    var size: CGFloat
    @Environment(\.displayScale) private var scale
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let side = size * 2
        let mark = ThreadMarkImages.shared.mark(
            status: status, dot: dot, live: live, points: side, scale: scale, dark: scheme == .dark
        )
        Color.clear
            .frame(width: side, height: side)
            .overlay {
                if let mark {
                    if mark.frames.count > 1 && mark.step > 0 {
                        StatusAnimation(picture: .frames(mark))
                            .frame(width: mark.frames[0].size.width, height: mark.frames[0].size.height)
                    } else {
                        Image(uiImage: mark.frames[0]).fixedSize()
                    }
                }
            }
    }
}

/// The desktop's and the page's busy mark: an open ring turning once in
/// 0.96 s, drawn to the size it is given.
struct Spinner: View {
    var color: Color

    var body: some View {
        StatusAnimation(picture: .ring(color))
    }
}

private extension EnvironmentValues {
    @Entry var statusAnimationsVisible = true
}

/// Keep the repeating work off the main thread. The terminal stays mounted
/// under chat, and a closed drawer can still have a window.
private struct StatusAnimation: UIViewRepresentable {
    enum Picture {
        case ring(Color)
        case frames(ThreadMarkImages.Mark)
    }

    let picture: Picture

    func makeUIView(context: Context) -> Icon { Icon() }

    func updateUIView(_ view: Icon, context: Context) {
        let env = context.environment
        view.update(picture, environment: env)
    }

    final class Icon: UIView {
        private let drawing = CAShapeLayer()
        private var frames: ThreadMarkImages.Mark?
        private var active = false

        override init(frame: CGRect) {
            super.init(frame: frame)
            isUserInteractionEnabled = false
            drawing.fillColor = nil
            drawing.lineWidth = 1.6
            drawing.lineCap = .round
            layer.addSublayer(drawing)
        }

        required init?(coder: NSCoder) { nil }

        func update(_ picture: Picture, environment: EnvironmentValues) {
            active = environment.statusAnimationsVisible && environment.scenePhase == .active
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            drawing.contentsScale = environment.displayScale
            switch picture {
            case .ring(let color):
                drawing.strokeColor = color.resolve(in: environment).cgColor
            case .frames(let mark):
                if frames?.frames.first !== mark.frames[0] {
                    drawing.removeAnimation(forKey: "motion")
                    frames = mark
                    drawing.contents = mark.frames[0].cgImage
                }
            }
            CATransaction.commit()
            animate()
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            drawing.frame = bounds
            if frames == nil {
                drawing.path = UIBezierPath(
                    arcCenter: CGPoint(x: bounds.midX, y: bounds.midY),
                    radius: min(bounds.width, bounds.height) / 2,
                    startAngle: 0, endAngle: .pi * 1.5, clockwise: true
                ).cgPath
            }
            CATransaction.commit()
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            animate()
        }

        private func animate() {
            guard active, window != nil else {
                drawing.removeAnimation(forKey: "motion")
                return
            }
            guard drawing.animation(forKey: "motion") == nil else { return }
            let motion: CAAnimation
            if let frames {
                let steps = CAKeyframeAnimation(keyPath: "contents")
                steps.values = frames.frames.compactMap(\.cgImage)
                steps.calculationMode = .discrete
                steps.duration = frames.step * Double(frames.frames.count)
                // Rows appearing at different times share the same step.
                steps.beginTime = drawing.convertTime(CACurrentMediaTime(), from: nil)
                steps.timeOffset = Date().timeIntervalSince1970.truncatingRemainder(dividingBy: steps.duration)
                motion = steps
            } else {
                let spin = CABasicAnimation(keyPath: "transform.rotation.z")
                spin.fromValue = 0
                spin.toValue = Double.pi * 2
                spin.duration = 0.96
                motion = spin
            }
            motion.timingFunction = CAMediaTimingFunction(name: .linear)
            motion.repeatCount = .infinity
            drawing.add(motion, forKey: "motion")
        }
    }
}

/// The App's context menu for something, as the system menu that a long
/// press opens: its items, checks, separators and submenus, built when
/// the menu shows.
struct AppMenuItems: View {
    @ObservedObject var model: TerminalModel
    var kind: String
    var id: String

    var body: some View {
        let items = model.contextMenu(kind, id: id)
        ForEach(items, id: \.rowId) { item in
            Self.row(item, model: model)
        }
    }

    static func row(_ item: MenuItem, model: TerminalModel) -> AnyView {
        switch item.kind {
        case "separator":
            return AnyView(Divider())
        case "header":
            return AnyView(Text(item.label))
        default:
            if !item.submenu.isEmpty {
                let subs = item.submenu
                return AnyView(Menu(item.label) {
                    ForEach(subs, id: \.rowId) { sub in row(sub, model: model) }
                })
            }
            // Deleting a thread ends its programs. It is asked first while
            // one of them is at work (`asks`); with only shells at their
            // prompts it goes at once.
            let deletes = item.id.hasPrefix("delete-thread:")
            return AnyView(
                Button(role: deletes ? .destructive : nil) {
                    if item.asks != nil { model.confirming = item.id } else { model.menuAction(item.id) }
                } label: {
                    if item.checked {
                        Label(item.label, systemImage: "checkmark")
                    } else {
                        Text(item.label)
                    }
                }
                .disabled(!item.enabled)
            )
        }
    }
}

struct MenuList: View {
    @ObservedObject var model: TerminalModel
    @ObservedObject private var lang = AppLanguage.shared
    var sheet: MenuSheet
    var dismiss: () -> Void
    @State private var items: [MenuItem] = []

    var body: some View {
        NavigationStack {
            List {
                ForEach(items, id: \.rowId) { item in
                    row(item)
                }
            }
            .navigationTitle(sheet.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(tr("done"), action: dismiss) }
            }
        }
        .onAppear { items = model.contextMenu(sheet.kind, id: sheet.id) }
    }

    /// Rows nest (a submenu is a row that pushes more rows), so the view
    /// is erased rather than recursively opaque.
    private func row(_ item: MenuItem) -> AnyView {
        switch item.kind {
        case "separator":
            return AnyView(Divider())
        case "header":
            return AnyView(Text(item.label).font(.caption).foregroundColor(.secondary))
        default:
            if !item.submenu.isEmpty {
                let subs = item.submenu
                return AnyView(
                    NavigationLink(item.label) {
                        List {
                            ForEach(subs, id: \.rowId) { sub in row(sub) }
                        }
                        .navigationTitle(item.label)
                    }
                )
            }
            return AnyView(
                Button {
                    // A row that `asks` is asked about by the screen's
                    // dialog, once this sheet is out of its way.
                    if item.asks != nil { model.confirming = item.id } else { model.menuAction(item.id) }
                    dismiss()
                } label: {
                    HStack {
                        Text(item.label)
                        Spacer()
                        if item.checked { Image(systemName: "checkmark") }
                    }
                }
                .disabled(!item.enabled)
            )
        }
    }
}


/// Where a connection is, read off the core's status line.
enum ConnectionPhase: Equatable {
    case connecting(String)
    case attaching
    case reconnecting
    case failed(String)
    case disconnected

    init?(status: String) {
        if status.hasPrefix("pane ") { return nil }
        if status.hasPrefix("connecting") {
            self = .connecting(String(status.dropFirst("connecting to ".count)))
        } else if status.hasPrefix("connected") {
            self = .attaching
        } else if status.contains("reconnect") {
            self = .reconnecting
        } else if status.hasPrefix("failed: ") {
            self = .failed(String(status.dropFirst("failed: ".count)))
        } else if status.hasPrefix("attach failed: ") {
            self = .failed(String(status.dropFirst("attach failed: ".count)))
        } else if status.hasPrefix("disconnected: ") {
            self = .failed(String(status.dropFirst("disconnected: ".count)))
        } else if status.hasPrefix("disconnected") {
            self = .disconnected
        } else {
            // "idle", or nothing yet: the connection is about to start.
            self = .connecting("")
        }
    }

    /// Stopped, with a reason to show: the card says so at once.
    var isFailure: Bool {
        if case .failed = self { return true }
        return false
    }
}

/// What a connection on its way says over the star sky (`StarSky`, under
/// it in `TerminalScreen`): the host, how far the connection has got, or
/// what stopped it and what to do about it, with the buttons at the foot
/// where a thumb is. The sky is night whatever the terminal's colours, so
/// the words are white.
struct ConnectionCard: View {
    enum Action { case retry, forgetKeyAndRetry, edit, back, install, update }

    @ObservedObject private var lang = AppLanguage.shared

    var phase: ConnectionPhase
    var hostName: String
    /// Where it is dialled: `user@host`, and the port when it is not 22.
    var endpoint: String
    var canEdit: Bool
    var act: (Action) -> Void

    var body: some View {
        // Upright there is room to spare and the page spreads out; on its
        // side a phone has not the height for all of it, and the page
        // scrolls rather than push its buttons off the screen.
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

    /// The words a little above the middle and the buttons at the foot
    /// (`spread`), or one after the other.
    private func page(spread: Bool) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            if spread { Spacer(minLength: 24) }
            words
            if spread {
                Spacer(minLength: 24)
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

    private var words: some View {
        VStack(alignment: .leading, spacing: 22) {
            mark
            VStack(alignment: .leading, spacing: 6) {
                Text(label)
                    .font(.system(size: 17, weight: .semibold))
                    .foregroundColor(phase.isFailure ? .orange : .white.opacity(0.7))
                // One line, a long name made smaller rather than broken at
                // a hyphen.
                Text(hostName)
                    .font(.system(size: 34, weight: .bold))
                    .lineLimit(1)
                    .minimumScaleFactor(0.5)
                if !shownEndpoint.isEmpty {
                    Text(shownEndpoint)
                        .font(.system(size: 15, design: .monospaced))
                        .foregroundColor(.white.opacity(0.55))
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            details
        }
        // Stars pass behind the words: a soft shadow keeps them clear.
        .shadow(color: .black.opacity(0.6), radius: 8)
    }

    /// Where the connection is, over the host's name: the words of the
    /// card's sentence without the name (`conn.connecting`, "Connecting
    /// to"), so the name can stand large under them.
    private var label: String {
        switch phase {
        case .connecting: return tr("conn.connecting")
        case .attaching: return tr("conn.attaching")
        case .reconnecting: return tr("conn.reconnecting")
        case .failed: return tr("conn.failed")
        case .disconnected: return tr("conn.disconnected")
        }
    }

    /// The host's own address, or, for a dial with no saved host behind
    /// it, the one the status names.
    private var shownEndpoint: String {
        if endpoint.isEmpty, case .connecting(let target) = phase { return target }
        return endpoint
    }

    /// On the way the sky is the picture; stopped, a mark says why.
    @ViewBuilder private var mark: some View {
        switch phase {
        case .failed:
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 34, weight: .semibold))
                .foregroundColor(.orange)
        case .disconnected:
            Image(systemName: "bolt.slash.fill")
                .font(.system(size: 32, weight: .semibold))
                .foregroundColor(.white.opacity(0.75))
        default:
            EmptyView()
        }
    }

    @ViewBuilder private var details: some View {
        switch phase {
        case .connecting, .reconnecting:
            steps(at: 0)
        case .attaching:
            steps(at: 1)
        case .failed(let reason):
            VStack(alignment: .leading, spacing: 14) {
                if let hint = Self.hint(for: reason) {
                    Text(hint)
                        .font(.system(size: 17))
                        .foregroundColor(.white.opacity(0.85))
                        .fixedSize(horizontal: false, vertical: true)
                }
                Text(reason)
                    .font(.system(size: 13, design: .monospaced))
                    .foregroundColor(.white.opacity(0.6))
                    .lineLimit(4)
                    .textSelection(.enabled)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 11)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
        case .disconnected:
            EmptyView()
        }
    }

    /// The two steps of a connection, one under the other: done, on its
    /// way (turning), or still to come.
    private func steps(at current: Int) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            step(tr("conn.step1"), state: current > 0 ? 2 : 1)
            step(tr("conn.step2"), state: current > 1 ? 2 : (current == 1 ? 1 : 0))
        }
        .padding(.top, 4)
    }

    /// `state`: 0 still to come, 1 on its way, 2 done.
    private func step(_ label: String, state: Int) -> some View {
        HStack(spacing: 12) {
            ZStack {
                switch state {
                case 2:
                    Image(systemName: "checkmark.circle.fill")
                        .font(.system(size: 20))
                        .foregroundColor(.green)
                case 1:
                    Spinner(color: .white).frame(width: 18, height: 18)
                default:
                    Circle().strokeBorder(.white.opacity(0.35), lineWidth: 1.5).frame(width: 18, height: 18)
                }
            }
            .frame(width: 22, height: 22)
            Text(label)
                .font(.system(size: 17))
                .foregroundColor(.white.opacity(state == 0 ? 0.4 : (state == 1 ? 1 : 0.7)))
                .lineLimit(1)
        }
    }

    @ViewBuilder private var buttons: some View {
        switch phase {
        case .failed(let reason):
            VStack(spacing: 10) {
                // A host with no ThinkTerm, or an older one: put this app's
                // release there, as the desktop offers to.
                let offer = HostInstall.offer(for: reason)
                if let offer {
                    lead(tr(offer == .update ? "install.offer.update" : "install.offer")) {
                        act(offer == .update ? .update : .install)
                    }
                }
                if reason.contains("key changed") && canEdit {
                    lead(tr("forgetretry")) { act(.forgetKeyAndRetry) }
                } else if offer != nil {
                    plain(tr("retry")) { act(.retry) }
                } else {
                    lead(tr("retry")) { act(.retry) }
                }
                HStack(spacing: 10) {
                    if canEdit { plain(tr("edithost")) { act(.edit) } }
                    plain(tr("back")) { act(.back) }
                }
            }
        case .disconnected:
            VStack(spacing: 10) {
                lead(tr("reconnect")) { act(.retry) }
                plain(tr("back")) { act(.back) }
            }
        default:
            plain(tr("back")) { act(.back) }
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

    /// What the reason usually means, in plain words.
    static func hint(for reason: String) -> String? {
        let r = reason.lowercased()
        // A machine of the tailnet's, sent by the phone's own network for
        // the Tailscale app to carry, that did not answer there.
        if r.contains("through the tailscale app") {
            return tr("hint.tailscaleapp")
        }
        if r.contains("refused the login") || r.contains("auth") {
            return tr("hint.auth")
        }
        if r.contains("key changed") {
            return tr("hint.keychanged")
        }
        if r.contains("timed out") || r.contains("connection refused") || r.contains("unreachable") || r.contains("no route") {
            return tr("hint.unreachable")
        }
        // A host nothing can be installed on from here, as a Windows
        // computer: what to do there is said, before the lines for one with
        // no ThinkTerm and with another version.
        if r.contains("no thinkterm answers") {
            return tr("hint.noanswer")
        }
        if r.contains("no session server is running") {
            return tr("hint.noserver")
        }
        if r.contains("is an older version") {
            return tr("hint.updatethere")
        }
        if r.contains("not found") || r.contains("exit 127") || r.contains("no such file") || r.contains("no thinkterm") {
            return tr("hint.notfound")
        }
        if r.contains("older thinkterm") || r.contains("newer thinkterm") || r.contains("codec") || r.contains("version") {
            return tr("hint.version")
        }
        return nil
    }
}

/// The tab strip's clip: its own width, with room above and below for the
/// glass to swell into as it is pressed.
private struct SideClip: Shape {
    func path(in rect: CGRect) -> Path { Path(rect.insetBy(dx: 0, dy: -16)) }
}

/// What the overview's moves keep to themselves, out of SwiftUI's state so
/// that keeping it redraws nothing: which move is the latest (a late end
/// belongs to an older one), whether the terminal's picture is in its
/// card, and the thread a tapped card is bringing back.
final class OverviewMoves {
    var turn = 0
    /// Each card's picture, by thread, in the screen's space: read as a
    /// flight sets off, not drawn from.
    var thumbs: [String: CGRect] = [:]
    var landed = false
    /// On the way back (`closeOverview`, `pick`): taps wait.
    var closing = false
    var grown = false
    /// Another thread is to be the terminal's (`enter`): whether this is it.
    var picked: ((String?) -> Bool)?
    /// An open waits for the drawer or the keyboard to go first.
    var waiting = false
    /// The screen is up: what was set to run on it runs only then.
    var onScreen = false
}

/// Whether tabs are scrolled off the strip's start, and lie past its end.
private struct StripEnds: Equatable {
    var before = false
    var after = false
}

/// One presentation position for the list, bars and frost. The destination
/// can change mid-flight. Only the effects observe the individual frames.
@MainActor @Observable final class CoverMotion: NSObject {
    enum Phase { case closed, dragging, settling, open }
    private(set) var phase: Phase = .closed
    private(set) var shown: CGFloat = 0
    var width: CGFloat = 1
    private var fromChat = false
    var chatTravel: CGFloat? { fromChat ? width / 2 : nil }
    private var length: CGFloat { chatTravel ?? width }

    @ObservationIgnored private var origin: CGFloat = 0
    @ObservationIgnored private var target: CGFloat = 0
    @ObservationIgnored private var velocity: CGFloat = 0
    @ObservationIgnored private var link: CADisplayLink?
    @ObservationIgnored private var lastFrame: CFTimeInterval = 0
    @ObservationIgnored var onClosed: (() -> Void)?

    nonisolated static func commits(_ distance: CGFloat, velocity: CGFloat) -> Bool {
        distance + min(60, max(-80, velocity * 0.1)) >= 80
    }

    // Catch a settling cover at touch-down. The system may need several
    // frames to decide whether this touch is a horizontal drag or a tap.
    func catchSlide() -> Bool {
        if phase == .settling { link?.isPaused = true }
        return target == 1
    }

    func resumeSlide() {
        guard let link, link.isPaused else { return }
        let now = CACurrentMediaTime()
        velocity *= max(0, 1 - CGFloat(now - lastFrame) / 0.1)
        lastFrame = now
        link.isPaused = false
    }

    func drag(_ translation: CGFloat, chat: Bool) {
        if phase != .dragging {
            if phase == .closed { fromChat = chat }
            // Re-grab the last displayed frame, never the old destination.
            origin = shown
            phase = .dragging
        }
        let distance = max(0, origin * length + translation)
        if fromChat && distance > length {
            let extra = distance - length
            target = 1 + (24 * extra / (24 + extra)) / length
        } else {
            target = min(distance / length, 1)
        }
        start()
    }

    func shouldOpen(_ translation: CGFloat, velocity: CGFloat) -> Bool {
        if origin <= 0 { return Self.commits(translation, velocity: velocity) }
        if origin >= 1 { return !Self.commits(-translation, velocity: -velocity) }
        let projected = translation + min(80, max(-80, velocity * 0.1))
        return origin + projected / length >= 0.5
    }

    func settle(open: Bool, chat: Bool = false, velocity points: CGFloat? = nil) {
        let end: CGFloat = open ? 1 : 0
        if phase != .dragging && target == end { return }
        if phase == .closed { fromChat = chat }
        if let points {
            // Limit a flick's carry, especially over the last few points.
            let speed = min(8, max(-8, points / length))
            velocity = open ? max(0, speed) : min(0, speed)
        }
        target = end
        phase = .settling
        start()
    }

    func reset(open: Bool, chat: Bool) {
        stop()
        onClosed = nil
        fromChat = chat
        target = open ? 1 : 0
        shown = target
        phase = open ? .open : .closed
    }

    private func start() {
        guard link == nil else { return resumeSlide() }
        let display = CADisplayLink(target: self, selector: #selector(step(_:)))
        lastFrame = CACurrentMediaTime()
        link = display
        display.add(to: .main, forMode: .common)
    }

    private func stop() {
        link?.invalidate()
        link = nil
        velocity = 0
    }

    @objc private func step(_ display: CADisplayLink) {
        guard display === link else { return }
        let dt = min(1.0 / 30, display.targetTimestamp - lastFrame)
        guard dt > 0 else { return }
        lastFrame = display.targetTimestamp
        let tracking = phase == .dragging
        let bounce = !tracking && target == 1 && fromChat && !UIAccessibility.isReduceMotionEnabled
        let spring = Spring(response: tracking ? 0.10 : 0.27, dampingRatio: bounce ? 0.82 : 1)
        var next = shown
        spring.update(value: &next, velocity: &velocity, target: target, deltaTime: dt)
        let done = (abs(next - target) < 0.002 && abs(velocity) < 0.05) || (target == 0 && next <= 0)
        shown = done ? target : max(0, next)
        guard done else { return }
        // A stationary finger needs no frame callbacks. Its next move
        // starts them again without losing the drag origin.
        stop()
        guard !tracking else { return }
        phase = target == 1 ? .open : .closed
        let completion = onClosed
        onClosed = nil
        if phase == .closed { completion?() }
    }
}

/// The terminal opens a sidebar from its edge. Once the cover is visible it
/// owns horizontal pans in either direction until it has fully closed.
private struct CoverPan: UIGestureRecognizerRepresentable {
    let motion: CoverMotion?
    var fromRight = false
    private var direction: CGFloat { fromRight ? -1 : 1 }
    let acceptsEdge: (CGPoint) -> Bool
    let finish: (Bool, CGFloat) -> Void

    func makeCoordinator(converter: CoordinateSpaceConverter) -> Coordinator {
        Coordinator(self)
    }

    // A tap or vertical swipe can fail before an action reaches SwiftUI.
    // In that case the interrupted slide must still finish.
    final class Pan: UIPanGestureRecognizer {
        weak var caught: CoverMotion?

        override func reset() {
            super.reset()
            caught?.resumeSlide()
            caught = nil
        }
    }

    func makeUIGestureRecognizer(context: Context) -> Pan {
        let pan = Pan()
        pan.maximumNumberOfTouches = 1
        pan.delegate = context.coordinator
        return pan
    }

    func updateUIGestureRecognizer(_ pan: Pan, context: Context) {
        context.coordinator.owner = self
    }

    func handleUIGestureRecognizerAction(_ pan: Pan, context: Context) {
        guard let motion else { return }
        let distance = direction * pan.translation(in: nil).x
        switch pan.state {
        case .began, .changed:
            motion.drag(distance, chat: false)
        case .ended:
            let speed = direction * pan.velocity(in: nil).x
            finish(motion.shouldOpen(distance, velocity: speed), speed)
        case .cancelled:
            finish(context.coordinator.wasOpen, 0)
        default: break
        }
    }

    @MainActor final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var owner: CoverPan
        var wasOpen = false
        init(_ owner: CoverPan) { self.owner = owner }

        func gestureRecognizer(_ recognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
            guard let pan = recognizer as? Pan, let motion = owner.motion, motion.phase != .dragging else { return false }
            if motion.phase == .closed && !owner.acceptsEdge(touch.location(in: nil)) { return false }
            wasOpen = motion.catchSlide()
            pan.caught = motion
            return true
        }

        func gestureRecognizer(_ recognizer: UIGestureRecognizer,
                               shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
            guard let scroll = other.view as? UIScrollView else { return false }
            return other === scroll.panGestureRecognizer
        }

        func gestureRecognizerShouldBegin(_ recognizer: UIGestureRecognizer) -> Bool {
            guard let pan = recognizer as? UIPanGestureRecognizer, let motion = owner.motion else { return false }
            let delta = pan.translation(in: nil)
            guard abs(delta.x) > 1.5 * abs(delta.y) else { return false }
            switch motion.phase {
            case .closed:
                // Asked again of where the finger came down: a long press
                // there may have selected since, and the drag on from it is
                // the selection's (the terminal's press goes along with any
                // gesture).
                let at = pan.location(in: nil)
                return owner.direction * delta.x > 0 && owner.acceptsEdge(CGPoint(x: at.x - delta.x, y: at.y - delta.y))
            case .open: return owner.direction * delta.x < 0
            case .settling: return true
            case .dragging: return false
            }
        }
    }
}

extension EnvironmentValues {
    @Entry var coverMotion: CoverMotion? = nil
}

private struct CoverOut: ViewModifier {
    let motion: CoverMotion?
    let ground: Color
    let seeThrough: Bool
    let dark: Bool

    func body(content: Content) -> some View {
        content.modifier(CoverFrost(shown: motion?.shown ?? 0, ground: ground, seeThrough: seeThrough, dark: dark))
    }
}

/// The page stays at its original size and position. Back the blur
/// with this page's own colour right through the safe areas.
private struct CoverFrost: ViewModifier {
    let shown: CGFloat
    let ground: Color
    let seeThrough: Bool
    let dark: Bool

    func body(content: Content) -> some View {
        let p = min(max(shown, 0), 1)
        content
            .blur(radius: 16 * p * (2 - p))
            .background { ground.ignoresSafeArea().opacity(p) }
            .overlay {
                Color.black.opacity(p * (dark ? 0.15 : 0.05))
                    .ignoresSafeArea()
                    .allowsHitTesting(false)
            }
            .opacity(!seeThrough && p >= 1 ? 0 : 1)
    }
}

/// Where the drag from the left edge under way set off, and whether it
/// pulls the drawer: decided once, as it sets off.
final class EdgeDrag {
    var start: CGPoint?
    var pulls = false
}

/// The search bar: what to look for in the scrollback of the pane in
/// front, how many matches there are and which is in hand, and the way to
/// the one above it and the one below, as the desktop's bar has them. The
/// keyboard's Search goes up, as the desktop's Enter does.
struct FindBar: View {
    @ObservedObject var model: TerminalModel
    @FocusState private var focused: Bool

    var body: some View {
        HStack(spacing: 2) {
            Image(systemName: "magnifyingglass")
                .foregroundStyle(.secondary)
                .padding(.trailing, 6)
            TextField(tr("term.find"), text: Binding(
                get: { model.findText },
                set: { model.find($0.replacingOccurrences(of: "\n", with: " ")) }
            ))
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .submitLabel(.search)
            .focused($focused)
            .onSubmit {
                model.findSubmit()
                focused = true
            }
            Text(said)
                .font(.footnote.monospacedDigit())
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .padding(.horizontal, 6)
            button("chevron.up", tr("term.find.older"), enabled: model.findStatus.count > 0) { model.findStep(older: true) }
            button("chevron.down", tr("term.find.newer"), enabled: model.findStatus.count > 0) { model.findStep(older: false) }
            button("xmark", tr("close")) { model.endFind() }
        }
        .padding(.leading, 14)
        .padding(.trailing, 4)
        .frame(height: 44)
        .frame(maxWidth: 520)
        .glassPanel(radius: 22)
        .onAppear { focused = true }
    }

    /// "3/17", "…" while the first answer is on its way, a "+" while more
    /// are looked for.
    private var said: String {
        let status = model.findStatus
        if model.findText.isEmpty { return "" }
        if status.count == 0 { return status.searching ? "…" : tr("term.find.none") }
        return "\(status.current)/\(status.count)" + (status.searching ? "+" : "")
    }

    private func button(_ symbol: String, _ label: String, enabled: Bool = true, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 15, weight: .semibold))
                .frame(width: 36, height: 36)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(enabled ? .primary : .tertiary)
        .disabled(!enabled)
        .accessibilityLabel(label)
    }
}
