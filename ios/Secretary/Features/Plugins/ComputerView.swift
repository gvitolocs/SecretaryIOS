import SwiftUI

// Lucina's computer and her phone (the plugin cards of the same names): her Linux desktop on nezopt and her
// Android phone on tetris, live, from /v1/computer/* (secretary-server → Lucina → the Cua spaces).
//
// No web view is involved. `RcdpSession` mints the capability view (`POST /v1/computer/view`), reads its ticket
// out of the URL's fragment, opens the view's gRPC-web media session and the `rcdp.v2` socket behind it;
// `H264RemoteView` decodes her H.264 on the phone's video engine and turns every tap, drag, scroll and pinch
// back into an input event. Taking over stops Lucina's running task and refuses her and the agents' next steps;
// it is a 45 s lease this screen renews every 15 s and gives back when it closes. Lucina logs every takeover and
// input batch. The web plugin (/computer) keeps the screenshot mode and the old viewer page.
//
// Views live in Lucina's memory: when she restarts (a deploy) or the phone was in the background, the view is
// gone, and the socket with it. The session owns that whole ladder now — backoff 1, 2, 4, 8, 16 s, five tries,
// then "Her screen didn't load." with Try again — and so does coming back to the foreground, which iOS really
// does break. While it is not live, our overlay covers the picture: one message, in the app's language.
//
// Full screen: the app's own bar is the only chrome (`hidesViewerToolbar`). Which way the screen turns depends on
// the computer: her desktop is 1280x800 and asks for landscape, her phone is a portrait Waydroid screen
// (540x1200) and stays portrait. The stream is not reopened when full screen starts or ends.

struct ComputerControl: Decodable, Equatable, Sendable {
    struct Owner: Decodable, Equatable, Sendable { let device: String }
    struct Work: Decodable, Equatable, Sendable { let who: String; let what: String }
    struct Agent: Decodable, Equatable, Sendable { let who: String }
    let driver: String
    let owner: Owner?
    let task: Work?
    let lastAgent: Agent?
}

struct ComputerControlReply: Decodable, Sendable {
    let state: ComputerControl
    let stoppedTask: String?
}

struct ComputerViewTicket: Decodable, Equatable, Sendable {
    let viewId: String
    /// `/v1/computer/view/<id>/viewer/#ticket=…`: a secret; never logged.
    let viewUrl: String
    let mode: String
    let ttlSecs: Int
}

extension SecretaryAPI {
    func computerControl(_ sandbox: String) async throws -> ComputerControlReply {
        try await client.get("/v1/computer/control", query: [URLQueryItem(name: "sandbox", value: sandbox)])
    }

    /// `take`, `heartbeat` or `release`.
    func computerControl(_ sandbox: String, action: String) async throws -> ComputerControlReply {
        struct Body: Encodable { let sandbox: String; let action: String }
        return try await client.send("POST", "/v1/computer/control", body: Body(sandbox: sandbox, action: action))
    }

    /// One capability view of this sandbox, `watch` or `control`. Its `viewUrl` carries the ticket the socket
    /// and the gRPC-web calls of the view are authorized with.
    func computerView(_ sandbox: String, mode: String) async throws -> ComputerViewTicket {
        struct Body: Encodable { let sandbox: String; let mode: String }
        return try await client.send("POST", "/v1/computer/view", body: Body(sandbox: sandbox, mode: mode))
    }
}

struct LucinaComputerView: View {
    @Environment(AppModel.self) private var app
    @State private var sandbox: String
    @State private var state: ComputerControl?
    @State private var mine = false
    @State private var error: String?
    @State private var notice: String?
    @State private var busy = false
    @State private var confirmTake = false
    /// The stream is not our business beyond this screen: the session is the one that connects, retries and
    /// decodes, and this is the only owner it has.
    @State private var session = RcdpSession()
    /// The software keyboard is up (asked for, never by a tap on the screen).
    @State private var keyboardOpen = false
    /// What the viewer is zoomed to, so the Fit chip can appear and disappear with it.
    @State private var zoom: CGFloat = 1
    /// Bumped to fit the picture again (the chip), which the viewer does on the next update.
    @State private var zoomReset = 0
    /// The stream fills the screen (no bars): landscape for the desktop, portrait for her phone.
    @State private var fullScreen = false
    @Environment(\.scenePhase) private var scenePhase

    /// The full-screen control bar's height: the stream fills exactly what is left of the safe area.
    static let fullScreenBarHeight: CGFloat = 52

    /// One screen for both of her computers: the card says which one it opens on.
    init(initialSandbox: String = "workspace") {
        _sandbox = State(initialValue: initialSandbox)
        // Screenshot builds only (any non-empty `-SecretaryComputerFullScreen`, e.g. `page-twice`): the screen opens
        // as if the button was hit.
        _fullScreen = State(initialValue: !(PluginScreenshotHooks.computerFullScreen ?? "").isEmpty)
    }

    var body: some View {
        // One layout for both modes (only modifiers and the hidden rows change), so the viewer and its decoder
        // stay the same when full screen starts or ends: the bar sits above the very same ScrollView, which
        // holds the very same H264RemoteView.
        GeometryReader { geo in
            VStack(spacing: 0) {
                if fullScreen {
                    fullScreenBar
                }
                ScrollView {
                    VStack(alignment: .leading, spacing: LucinaTokens.Space.md) {
                        if !fullScreen {
                            Picker("Which computer", selection: $sandbox) {
                                Text("Desktop").tag("workspace")
                                Text("Phone").tag("android")
                            }
                            .pickerStyle(.segmented)
                        }

                        if !Self.hidesViewerToolbar(fullScreen: fullScreen) {
                            statusCard
                        }

                        ZStack {
                            Color.black
                            H264RemoteView(session: session, phone: sandbox == "android", keyboardOpen: keyboardOpen,
                                           zoomReset: zoomReset,
                                           onZoom: { zoom = $0 },
                                           onKeyboardChanged: { keyboardOpen = $0 })
                                .accessibilityLabel(Text("Lucina's screen"))
                            if zoom > 1.05 {
                                VStack {
                                    HStack {
                                        Spacer(minLength: 0)
                                        Button("Fit") { zoomReset += 1 }
                                            .buttonStyle(.bordered)
                                            .tint(.white)
                                    }
                                    Spacer(minLength: 0)
                                }
                                .padding(LucinaTokens.Space.xs)
                            }
                            streamOverlay
                        }
                        .aspectRatio(Self.aspectRatio(for: sandbox), contentMode: .fit)
                        .clipShape(RoundedRectangle(cornerRadius: fullScreen ? 0 : 10, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                .stroke(fullScreen ? .clear : Theme.separator, lineWidth: 1)
                        )
                        // Full screen takes every pixel left below the bar (all of it inside the safe area, so
                        // nothing sits under the notch or the Dynamic Island); inline her phone is a portrait
                        // screen, so it gets a height cap (ScrollView proposes no height at all, and an uncapped
                        // portrait box would run past the screen). The desktop keeps the wide ratio and no cap.
                        .frame(maxWidth: .infinity,
                               minHeight: fullScreen ? max(geo.size.height - Self.fullScreenBarHeight, 0) : nil,
                               maxHeight: fullScreen ? max(geo.size.height - Self.fullScreenBarHeight, 0) : Self.inlineMaxHeight(for: sandbox, containerHeight: geo.size.height))

                        if mine, sandbox == "android" {
                            androidNavStrip
                        }

                        if mine, !fullScreen {
                            viewControls
                        }
                    }
                    .padding(.horizontal, fullScreen ? 0 : LucinaTokens.Space.gutter)
                    .padding(.top, fullScreen ? 0 : LucinaTokens.Space.sm)
                    .padding(.bottom, fullScreen ? 0 : LucinaTokens.Space.xxl)
                }
                .scrollDisabled(fullScreen)
            }
        }
        // Only the area around the notch and the home indicator goes black: the layout, the viewer and every
        // control stay inside the safe area, so nothing is ever hidden under the notch.
        .background { if fullScreen { Color.black.ignoresSafeArea() } }
        .lucinaScreen(sandbox == "android" ? "Lucina's phone" : "Lucina's computer")
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button { setFullScreen(true) } label: {
                    Label("Full screen", systemImage: "arrow.up.left.and.arrow.down.right")
                }
                .disabled(session.phase == .idle)
                .accessibilityIdentifier("computer-fullscreen")
            }
        }
        .toolbar(fullScreen ? .hidden : .automatic, for: .navigationBar)
        .toolbar(fullScreen ? .hidden : .automatic, for: .tabBar)
        .statusBarHidden(Self.hidesStatusBarInFullScreen(for: sandbox, fullScreen: fullScreen))
        .persistentSystemOverlays(fullScreen ? .hidden : .automatic)
        .confirmationDialog(sandbox == "android" ? "Take over Lucina's phone?" : "Take over Lucina's computer?",
                            isPresented: $confirmTake, titleVisibility: .visible) {
            Button("Take over", role: .destructive) { Task { await takeOver() } }
        } message: {
            if let task = state?.task {
                Text("Lucina is working on “\(task.what)”. Taking over stops her task.")
            } else {
                Text("An agent is using this computer. Taking over refuses its next steps.")
            }
        }
        // While visible: who drives every 3 s, and the lease every 15 s while it is ours. The stream, its
        // ticket and its renewals are the session's own work.
        .task(id: sandbox) {
            if mine { await release(other: true) }
            state = nil
            error = nil
            keyboardOpen = false
            zoom = 1
            session.stop()
            session.start(api: app.api, sandbox: sandbox, mode: "watch")
            var tick = 0
            while !Task.isCancelled {
                await refresh()
                if mine, tick % 5 == 4 { await heartbeat() }
                tick += 1
                try? await Task.sleep(for: .seconds(3))
            }
        }
        // Switching computers while full screen: the lock follows the new one (landscape for the desktop,
        // portrait for her phone).
        .onChange(of: sandbox) { _, newSandbox in
            if fullScreen { applyOrientation(fullScreen: true, sandbox: newSandbox) }
        }
        // Back from the background: iOS suspended the socket mid-stream, so the session starts over now rather
        // than waiting out its ladder.
        .onChange(of: scenePhase) { old, phase in
            guard phase == .active, old == .background else { return }
            session.restart()
        }
        .onAppear {
            if fullScreen { applyOrientation(fullScreen: true, sandbox: sandbox) }
        }
        .onDisappear {
            if fullScreen { setFullScreen(false) }
            keyboardOpen = false
            session.stop()
            if mine {
                let api = app.api, sb = sandbox
                Task { _ = try? await api.computerControl(sb, action: "release") }
            }
        }
    }

    /// Who drives, what the picture is doing, and the one button that changes it.
    @ViewBuilder private var statusCard: some View {
        Card(spacing: LucinaTokens.Space.sm) {
            HStack(spacing: LucinaTokens.Space.sm) {
                Circle()
                    .fill(dotColor)
                    .frame(width: 10, height: 10)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: driverLabel)
                        .font(LucinaTokens.Fonts.headline)
                    Text(verbatim: streamLabel)
                        .font(LucinaTokens.Fonts.footnote)
                        .foregroundStyle(Theme.textSecondary)
                    if let task = state?.task {
                        Text("Working on: \(task.what)")
                            .font(LucinaTokens.Fonts.footnote)
                            .foregroundStyle(Theme.textSecondary)
                            .lineLimit(2)
                    } else if !mine {
                        Text("You are watching. Take over to use touch and the keyboard.")
                            .font(LucinaTokens.Fonts.footnote)
                            .foregroundStyle(Theme.textSecondary)
                    }
                }
                Spacer(minLength: 0)
            }
            if mine {
                HStack(spacing: LucinaTokens.Space.sm) {
                    Button {
                        Task { await giveBack() }
                    } label: {
                        Label("Give back", systemImage: "hand.raised.slash").frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                    .disabled(busy)
                    Button {
                        keyboardOpen.toggle()
                    } label: {
                        Image(systemName: keyboardOpen ? "keyboard.chevron.compact.down" : "keyboard")
                    }
                    .buttonStyle(.bordered)
                    .tint(keyboardOpen ? Theme.accent : nil)
                    .accessibilityLabel(Text(keyboardOpen ? "Hide keyboard" : "Show keyboard"))
                    .accessibilityIdentifier("computer-keyboard")
                }
            } else {
                Button {
                    if state?.driver == "lucina" || state?.driver == "agent" { confirmTake = true } else { Task { await takeOver() } }
                } label: {
                    Label("Take over", systemImage: "hand.point.up.left").frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .tint(Theme.accent)
                .disabled(busy || state == nil)
            }
            if let notice {
                Text(verbatim: notice).font(LucinaTokens.Fonts.footnote).foregroundStyle(Theme.textSecondary)
            }
            if let note = session.note {
                HStack(spacing: LucinaTokens.Space.xs) {
                    Text(verbatim: note)
                        .font(LucinaTokens.Fonts.footnote)
                        .foregroundStyle(Theme.textSecondary)
                    Button {
                        session.clearNote()
                    } label: {
                        Image(systemName: "xmark.circle.fill").font(.footnote)
                    }
                    .buttonStyle(.borderless)
                    .foregroundStyle(Theme.textTertiary)
                    .accessibilityLabel(Text("Dismiss"))
                }
            }
            if let error {
                Text(verbatim: error).font(LucinaTokens.Fonts.footnote).foregroundStyle(Theme.negative)
            }
        }
        .overlay(
            RoundedRectangle(cornerRadius: LucinaTokens.Radius.card, style: .continuous)
                .stroke(mine ? Theme.warning : .clear, lineWidth: 2)
        )
    }

    /// Her phone has no keyboard and no mouse buttons: Back, Home and Recents next to the picture, so a
    /// Waydroid screen can always be gotten out of.
    @ViewBuilder private var androidNavStrip: some View {
        HStack(spacing: LucinaTokens.Space.md) {
            ForEach(RcdpAndroidNav.allCases) { nav in
                Button {
                    session.nav(nav)
                } label: {
                    Image(systemName: nav.symbol)
                        .font(.body.weight(.semibold))
                        .frame(maxWidth: .infinity, minHeight: 36)
                }
                .buttonStyle(.bordered)
                .accessibilityLabel(Text(verbatim: Self.navLabel(nav)))
            }
        }
    }

    /// The stream's own switches: sound, her clipboard, the keyboard.
    @ViewBuilder private var viewControls: some View {
        HStack(spacing: LucinaTokens.Space.sm) {
            Button {
                session.muted.toggle()
            } label: {
                Image(systemName: session.muted ? "speaker.slash.fill" : "speaker.wave.2.fill")
            }
            .buttonStyle(.bordered)
            .accessibilityLabel(Text(session.muted ? "Unmute her screen" : "Mute her screen"))
            .accessibilityIdentifier("computer-mute")

            if mine {
                Menu {
                    Button("Copy from her screen") { Task { await session.pullClipboard() } }
                    Button("Paste to her screen") { Task { await session.pushClipboard() } }
                } label: {
                    Label("Clipboard", systemImage: "doc.on.doc")
                }
                .buttonStyle(.bordered)
                .accessibilityIdentifier("computer-clipboard")

                Button {
                    keyboardOpen.toggle()
                } label: {
                    Image(systemName: keyboardOpen ? "keyboard.chevron.compact.down" : "keyboard")
                }
                .buttonStyle(.bordered)
                .tint(keyboardOpen ? Theme.accent : nil)
                .accessibilityLabel(Text(keyboardOpen ? "Hide keyboard" : "Show keyboard"))
            }

            Spacer(minLength: 0)
        }
    }

    @ViewBuilder private var streamOverlay: some View {
        switch session.phase {
        case .live:
            // The picture is up: nothing sits over it.
            EmptyView()
        case .connecting where session.switching:
            // Taking over keeps the picture: only a small sign that the touch is on its way.
            ProgressView()
                .tint(.white)
                .padding(LucinaTokens.Space.sm)
                .background(.black.opacity(0.5), in: Circle())
                .allowsHitTesting(false)
                .accessibilityLabel(Text("Connecting to her screen…"))
        case let .failed(reason):
            VStack(spacing: LucinaTokens.Space.sm) {
                Text(verbatim: reason)
                    .font(LucinaTokens.Fonts.footnote)
                    .foregroundStyle(.white.opacity(0.8))
                    .multilineTextAlignment(.center)
                Button("Try again") { session.restart() }
                    .buttonStyle(.bordered)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color.black)
            .accessibilityElement(children: .combine)
        default:
            // The last PNG (her phone asleep, a screenshot taken for this view) stays faintly visible behind
            // the one message; a black box would say less than a stale picture does.
            VStack(spacing: LucinaTokens.Space.sm) {
                ProgressView().tint(.white)
                Text(verbatim: waitingLabel)
                    .font(LucinaTokens.Fonts.footnote)
                    .foregroundStyle(.white.opacity(0.8))
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(session.still == nil && !session.hasPicture ? Color.black : Color.black.opacity(0.45))
            .allowsHitTesting(false)
            .accessibilityElement(children: .combine)
        }
    }

    private var waitingLabel: String {
        session.phase == .reconnecting ? String(localized: "Reconnecting…") : String(localized: "Connecting to her screen…")
    }

    /// One line under who drives: what the decoder is actually doing, in the few words that matter.
    private var streamLabel: String {
        switch session.phase {
        case .live:
            let codec = session.codecLabel.isEmpty ? "h264" : session.codecLabel
            let width = Int(session.contentSize.width)
            let height = Int(session.contentSize.height)
            return "\(codec) · \(width)×\(height) · \(session.fps) fps"
        case .connecting: return String(localized: "Connecting to her screen…")
        case .reconnecting: return String(localized: "Reconnecting…")
        case let .failed(reason): return reason
        case .idle: return String(localized: "Connecting…")
        }
    }

    /// Full screen turns landscape on for the desktop only; her phone and the inline view stay portrait.
    private func setFullScreen(_ on: Bool) {
        guard on != fullScreen else { return }
        withAnimation(.easeInOut(duration: 0.2)) { fullScreen = on }
        if !on { keyboardOpen = false }
        applyOrientation(fullScreen: on, sandbox: sandbox)
    }

    /// The way out and the keyboard, inside the safe area and above the stream (never under the notch,
    /// never over the top of her phone's screen).
    @ViewBuilder private var fullScreenBar: some View {
        HStack(spacing: LucinaTokens.Space.sm) {
            Button { setFullScreen(false) } label: {
                Label("Done", systemImage: "arrow.down.right.and.arrow.up.left")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, LucinaTokens.Space.md)
                    .frame(minHeight: 36)
                    .background(.white.opacity(0.16), in: Capsule())
            }
            .accessibilityLabel(Text("Exit full screen"))
            .accessibilityIdentifier("computer-exit-fullscreen")

            Text(verbatim: streamLabel)
                .font(LucinaTokens.Fonts.caption2.monospacedDigit())
                .foregroundStyle(.white.opacity(0.75))
                .lineLimit(1)

            Spacer(minLength: 0)

            Button {
                session.muted.toggle()
            } label: {
                Image(systemName: session.muted ? "speaker.slash.fill" : "speaker.wave.2.fill")
                    .font(.body.weight(.semibold))
                    .foregroundStyle(.white)
                    .frame(width: 44, height: 36)
                    .background(.white.opacity(0.16), in: Capsule())
            }
            .accessibilityLabel(Text(session.muted ? "Unmute her screen" : "Mute her screen"))
            .accessibilityIdentifier("computer-mute")

            if mine {
                Button { keyboardOpen.toggle() } label: {
                    Image(systemName: keyboardOpen ? "keyboard.chevron.compact.down" : "keyboard")
                        .font(.body.weight(.semibold))
                        .foregroundStyle(keyboardOpen ? Theme.accent : .white)
                        .frame(width: 44, height: 36)
                        .background(.white.opacity(0.16), in: Capsule())
                }
                .accessibilityLabel(Text(keyboardOpen ? "Hide keyboard" : "Show keyboard"))
                .accessibilityIdentifier("computer-keyboard")
            }

            Button {
                if mine {
                    Task { await giveBack() }
                } else if state?.driver == "lucina" || state?.driver == "agent" {
                    confirmTake = true
                } else {
                    Task { await takeOver() }
                }
            } label: {
                Label(mine ? "Give back" : "Take over", systemImage: mine ? "hand.raised.slash" : "hand.point.up.left")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, LucinaTokens.Space.md)
                    .frame(minHeight: 36)
                    .background(.white.opacity(0.16), in: Capsule())
            }
            .disabled(busy || (!mine && state == nil))
            .accessibilityIdentifier("computer-takeover")
        }
        .padding(.horizontal, LucinaTokens.Space.md)
        .frame(height: Self.fullScreenBarHeight)
    }

    /// Releases the portrait lock and asks the window for landscape (iPhone only) when the desktop goes full
    /// screen. Her phone is a portrait screen: full screen for it means bigger, not sideways.
    private func applyOrientation(fullScreen: Bool, sandbox: String) {
        OrientationLock.set(Self.fullScreenOrientationMask(for: sandbox, fullScreen: fullScreen))
        guard fullScreen, Self.requestsLandscapeOnFullScreen(for: sandbox),
              UIDevice.current.userInterfaceIdiom == .phone else { return }
        for scene in UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene }) {
            scene.requestGeometryUpdate(.iOS(interfaceOrientations: .landscapeRight)) { _ in }
        }
    }

    /// Waydroid runs her phone at 540x1200, Cua's desktop view at 1280x800.
    static func aspectRatio(for sandbox: String) -> CGFloat {
        sandbox == "android" ? 540.0 / 1200.0 : 1280.0 / 800.0
    }

    static func requestsLandscapeOnFullScreen(for sandbox: String) -> Bool {
        sandbox != "android"
    }

    static func fullScreenOrientationMask(for sandbox: String, fullScreen: Bool) -> UIInterfaceOrientationMask {
        fullScreen && requestsLandscapeOnFullScreen(for: sandbox) ? .allButUpsideDown : .portrait
    }

    /// Inline, the portrait phone is capped so it reads as a phone and not a tall column; the desktop is left free.
    static func inlineMaxHeight(for sandbox: String, containerHeight: CGFloat) -> CGFloat? {
        sandbox == "android" ? min(containerHeight * 0.68, 560) : nil
    }

    /// Her phone's full screen is a portrait layout that keeps its own top bar, so the iPhone's status bar
    /// stays (and with it a rock-solid safe area on every iOS version). Only the landscape desktop hides it.
    static func hidesStatusBarInFullScreen(for sandbox: String, fullScreen: Bool) -> Bool {
        fullScreen && requestsLandscapeOnFullScreen(for: sandbox)
    }

    /// Full screen: the app's own bar is the only chrome, so the card with who drives and what the stream does
    /// steps aside (its one line moves into the bar).
    static func hidesViewerToolbar(fullScreen: Bool) -> Bool {
        fullScreen
    }

    /// "back" → "Back": the strip's buttons say what they do.
    static func navLabel(_ nav: RcdpAndroidNav) -> String {
        switch nav {
        case .back: return String(localized: "Back")
        case .home: return String(localized: "Home")
        case .recents: return String(localized: "Recents")
        }
    }

    private var driverLabel: String {
        guard let state else { return String(localized: "Connecting…") }
        switch state.driver {
        case "owner":
            return mine ? String(localized: "You are driving") : String(localized: "Driving from \(state.owner?.device ?? "?")")
        case "lucina":
            if let who = state.task?.who, who != "lucina" { return String(localized: "\(Self.callerName(who)) is driving") }
            return String(localized: "Lucina is driving")
        case "agent":
            return String(localized: "\(Self.callerName(state.lastAgent?.who ?? "agent")) is driving")
        default:
            return String(localized: "Idle")
        }
    }

    private var dotColor: Color {
        switch state?.driver {
        case "owner": return Theme.warning
        case "lucina", "agent": return Theme.accent
        case "none": return Theme.positive
        default: return Theme.textTertiary
        }
    }

    /// `mcp:claude` → "Claude".
    static func callerName(_ who: String) -> String {
        let name = who.replacingOccurrences(of: "mcp:", with: "").replacingOccurrences(of: "-", with: " ")
        return name.prefix(1).uppercased() + name.dropFirst()
    }

    private func refresh() async {
        do {
            let reply = try await app.api.computerControl(sandbox)
            state = reply.state
            error = nil
            if mine, reply.state.driver != "owner" { lost() }
        } catch {
            self.error = String(localized: "Lucina's computer is not reachable right now.")
        }
    }

    private func takeOver() async {
        busy = true
        defer { busy = false }
        do {
            let reply = try await app.api.computerControl(sandbox, action: "take")
            state = reply.state
            mine = true
            notice = reply.stoppedTask.map { String(localized: "Stopped: \($0)") }
            session.setMode("control")
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func giveBack() async {
        busy = true
        defer { busy = false }
        await release(other: false)
        session.setMode("watch")
        await refresh()
    }

    private func release(other: Bool) async {
        _ = try? await app.api.computerControl(sandbox, action: "release")
        mine = false
        notice = nil
        keyboardOpen = false
    }

    private func heartbeat() async {
        do {
            _ = try await app.api.computerControl(sandbox, action: "heartbeat")
        } catch let e as APIError where e.code == "not_driving" {
            lost()
        } catch {}
    }

    /// The lease ended elsewhere (expired, or given back from another device).
    private func lost() {
        mine = false
        keyboardOpen = false
        notice = String(localized: "Your takeover ended. Lucina can use her computer again.")
        session.setMode("watch")
    }
}
