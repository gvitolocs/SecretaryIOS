import SwiftUI
import WebKit
import os

// Lucina's computer and her phone (the plugin cards of the same names): her Linux desktop on nezopt and
// her Android phone on tetris, live, from /v1/computer/* (secretary-server → Lucina → the Cua spaces).
//
// The picture is Cua's own web viewer (H.264 over a WebSocket) in a WKWebView, at a capability URL that
// POST /v1/computer/view mints for this device: watch-only until the owner takes over, then a control
// view with touch, keyboard and text clipboard. Taking over stops Lucina's running task and refuses her
// and the agents' next steps; it is a 45 s lease this screen renews every 15 s and gives back when it
// closes. Lucina logs every takeover and input batch. The web plugin (/computer) has the same controls
// plus a screenshot mode. The screen shows "Connecting to her screen…" until Cua's status dot says
// `streaming` (read by a user script in an isolated content world).
//
// Views live in Lucina's memory: when she restarts (a deploy) or the phone was in the background, the view
// is gone and Cua's viewer can only report that it "could not be re-attached". So a dropped, closed or
// stalled stream opens a fresh view by itself, with backoff (1, 2, 4, 8, 16 s), and so does coming back
// to the foreground. While it does, our overlay covers Cua's page completely: one message, in the app's
// language. "Her screen didn't load" + Try again appears only after the fifth failed try.
//
// Full screen: Cua's toolbar button asks the page (`lucina:fullscreen`, crates/lucina-server/viewer/lucina-shim.js),
// and on the iPhone the viewer IS the page, with no element Fullscreen API in WebKit, so nothing happened. The app now
// catches that click (and has its own button): the same web view fills the screen without the status, navigation and
// tab bars, with an exit button in the corner. The stream is not reopened. Which way the screen turns depends on the
// computer: her desktop is 1280x800 and asks for landscape, her phone is a portrait Waydroid screen (540x1200) and
// stays portrait.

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

    func computerView(_ sandbox: String, mode: String) async throws -> ComputerViewTicket {
        struct Body: Encodable { let sandbox: String; let mode: String }
        return try await client.send("POST", "/v1/computer/view", body: Body(sandbox: sandbox, mode: mode))
    }

    /// The absolute viewer URL on the current server.
    func computerViewURL(_ ticket: ComputerViewTicket) -> URL? {
        let base = client.baseURL.absoluteString.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        return URL(string: base + ticket.viewUrl)
    }
}

struct LucinaComputerView: View {
    @Environment(AppModel.self) private var app
    @State private var sandbox: String
    @State private var state: ComputerControl?
    @State private var mine = false
    @State private var viewURL: URL?
    @State private var stream = ""
    @State private var viewExpires = Date.distantPast
    @State private var error: String?
    @State private var notice: String?
    @State private var busy = false
    @State private var confirmTake = false
    /// Fresh views opened in a row without reaching `streaming`.
    @State private var failures = 0
    /// After `maxRetries` failures: show the error and Try again.
    @State private var gaveUp = false
    @State private var reconnect: Task<Void, Never>?
    /// When the current view was opened (a stream still not live 20 s later is treated as dropped).
    @State private var openedAt = Date.distantPast
    /// The stream fills the screen (no bars): landscape for the desktop, portrait for her phone.
    @State private var fullScreen = false
    /// The software keyboard is up (asked for, never by a tap on the screen).
    @State private var keyboardOpen = false
    @Environment(\.scenePhase) private var scenePhase

    static let maxRetries = 5
    static let connectTimeout: TimeInterval = 20
    /// The full-screen control bar's height: the stream fills exactly what is left of the safe area.
    static let fullScreenBarHeight: CGFloat = 52

    /// One screen for both of her computers: the card says which one it opens on.
    init(initialSandbox: String = "workspace") {
        _sandbox = State(initialValue: initialSandbox)
    }

    var body: some View {
        // One layout for both modes (only modifiers and the hidden rows change), so the web view and its stream
        // stay the same when full screen starts or ends: the bar sits above the very same ScrollView, which
        // holds the very same ComputerWebView.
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

                        if !fullScreen {
                            Card(spacing: LucinaTokens.Space.sm) {
                                HStack(spacing: LucinaTokens.Space.sm) {
                                    Circle()
                                        .fill(dotColor)
                                        .frame(width: 10, height: 10)
                                        .accessibilityHidden(true)
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(verbatim: driverLabel)
                                            .font(LucinaTokens.Fonts.headline)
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
                                if let error {
                                    Text(verbatim: error).font(LucinaTokens.Fonts.footnote).foregroundStyle(Theme.negative)
                                }
                            }
                            .overlay(
                                RoundedRectangle(cornerRadius: LucinaTokens.Radius.card, style: .continuous)
                                    .stroke(mine ? Theme.warning : .clear, lineWidth: 2)
                            )
                        }

                        ZStack {
                            Color.black
                            if let viewURL {
                                ComputerWebView(url: viewURL, onState: { streamChanged($0) },
                                                onFullScreen: { setFullScreen(!fullScreen) },
                                                keyboardOpen: keyboardOpen,
                                                hideToolbar: Self.hidesViewerToolbar(fullScreen: fullScreen),
                                                onKeyboardChanged: { keyboardOpen = $0 })
                                    .accessibilityLabel(Text("Lucina's screen"))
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
                    }
                    .padding(.horizontal, fullScreen ? 0 : LucinaTokens.Space.gutter)
                    .padding(.top, fullScreen ? 0 : LucinaTokens.Space.sm)
                    .padding(.bottom, fullScreen ? 0 : LucinaTokens.Space.xxl)
                }
                .scrollDisabled(fullScreen)
            }
        }
        // Only the area around the notch and the home indicator goes black: the layout, the web view and
        // every control stay inside the safe area, so nothing is ever hidden under the notch.
        .background { if fullScreen { Color.black.ignoresSafeArea() } }
        .lucinaScreen(sandbox == "android" ? "Lucina's phone" : "Lucina's computer")
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button { setFullScreen(true) } label: {
                    Label("Full screen", systemImage: "arrow.up.left.and.arrow.down.right")
                }
                .disabled(viewURL == nil)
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
        // While visible: who drives every 3 s, the lease every 15 s, a fresh view before it expires.
        .task(id: sandbox) {
            if mine { await release(other: true) }
            state = nil
            viewURL = nil
            stream = ""
            keyboardOpen = false
            await openView(mode: "watch")
            var tick = 0
            while !Task.isCancelled {
                await refresh()
                if mine, tick % 5 == 4 { await heartbeat() }
                if Date() > viewExpires { await openView(mode: mine ? "control" : "watch") }
                // Connected but never streaming (the socket hangs): count it as a drop.
                if viewURL != nil, stream != "streaming", reconnect == nil, !gaveUp,
                   Date().timeIntervalSince(openedAt) > Self.connectTimeout {
                    scheduleReconnect()
                }
                tick += 1
                try? await Task.sleep(for: .seconds(3))
            }
        }
        // Switching computers while full screen: the lock follows the new one (landscape for the desktop,
        // portrait for her phone).
        .onChange(of: sandbox) { _, newSandbox in
            if fullScreen { applyOrientation(fullScreen: true, sandbox: newSandbox) }
        }
        // Back from the background: the socket is gone (iOS suspends it), so open a fresh view at once.
        .onChange(of: scenePhase) { old, phase in
            guard phase == .active, old == .background, viewURL != nil else { return }
            restartReconnecting()
        }
        .onDisappear {
            if fullScreen { setFullScreen(false) }
            keyboardOpen = false
            reconnect?.cancel()
            reconnect = nil
            if mine {
                let api = app.api, sb = sandbox
                Task { _ = try? await api.computerControl(sb, action: "release") }
            }
        }
    }

    @ViewBuilder private var streamOverlay: some View {
        Group {
            if viewURL == nil {
                if error == nil { ProgressView().tint(.white) }
            } else if stream != "streaming" {
                // Opaque: Cua's own connecting and error screens never show through (one message, the app's language).
                ZStack {
                    Color.black
                    if gaveUp {
                        VStack(spacing: LucinaTokens.Space.sm) {
                            Text("Her screen didn't load.")
                                .font(LucinaTokens.Fonts.footnote)
                                .foregroundStyle(.white.opacity(0.8))
                            Button("Try again") { restartReconnecting() }
                                .buttonStyle(.bordered)
                        }
                    } else {
                        VStack(spacing: LucinaTokens.Space.sm) {
                            ProgressView().tint(.white)
                            Group {
                                if failures > 0 || stream == "reconnecting" {
                                    Text("Reconnecting…")
                                } else {
                                    Text("Connecting to her screen…")
                                }
                            }
                            .font(LucinaTokens.Fonts.footnote)
                            .foregroundStyle(.white.opacity(0.8))
                        }
                        .allowsHitTesting(false)
                    }
                }
            }
        }
        .accessibilityElement(children: .combine)
    }

    /// Full screen turns landscape on for the desktop only; her phone and the inline view stay portrait.
    private func setFullScreen(_ on: Bool) {
        guard on != fullScreen else { return }
        ComputerWebView.log.notice("ComputerFullScreen \(on ? "on" : "off", privacy: .public)")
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

            Spacer(minLength: 0)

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

    /// Full screen: Cua's toolbar is hidden and the app's own bar is the only chrome.
    static func hidesViewerToolbar(fullScreen: Bool) -> Bool {
        fullScreen
    }

    /// Cua's status dot changed.
    private func streamChanged(_ state: String) {
        stream = state
        switch state {
        case "streaming":
            failures = 0
            gaveUp = false
            reconnect?.cancel()
            reconnect = nil
        case "failed", "closed":
            scheduleReconnect()
        default:
            break
        }
    }

    /// A fresh view after a short wait; the wait doubles with each failure in a row, and the fifth gives up.
    private func scheduleReconnect() {
        guard reconnect == nil, !gaveUp else { return }
        failures += 1
        guard failures <= Self.maxRetries else {
            gaveUp = true
            return
        }
        let delay = Double(1 << (failures - 1))
        reconnect = Task {
            try? await Task.sleep(for: .seconds(delay))
            guard !Task.isCancelled else { return }
            await openView(mode: mine ? "control" : "watch")
            reconnect = nil
        }
    }

    /// Try again, or back from the background: start over with a fresh view now.
    private func restartReconnecting() {
        reconnect?.cancel()
        reconnect = nil
        failures = 0
        gaveUp = false
        Task { await openView(mode: mine ? "control" : "watch") }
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

    private func openView(mode: String) async {
        do {
            let ticket = try await app.api.computerView(sandbox, mode: mode)
            stream = ""
            openedAt = Date()
            viewURL = app.api.computerViewURL(ticket)
            viewExpires = Date().addingTimeInterval(TimeInterval(max(ticket.ttlSecs - 60, 30)))
        } catch {
            viewURL = nil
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
            await openView(mode: "control")
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func giveBack() async {
        busy = true
        defer { busy = false }
        await release(other: false)
        await openView(mode: "watch")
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
        Task { await openView(mode: "watch") }
    }
}

/// Cua's viewer: a non-persistent WKWebView (no cookies or storage shared with anything else).
struct ComputerWebView: UIViewRepresentable {
    static let dataStore = WKWebsiteDataStore.nonPersistent()
    static let log = Logger(subsystem: "tech.getsecretary.app", category: "Computer")
    let url: URL
    let onState: @MainActor (String) -> Void
    /// Cua's toolbar full-screen button was tapped.
    var onFullScreen: @MainActor () -> Void = {}
    /// The owner asked for the software keyboard (the page's textarea stays locked until then).
    var keyboardOpen: Bool = false
    /// Cua's toolbar is hidden (full screen): the app's own bar is the only chrome.
    var hideToolbar: Bool = false
    /// The page's keyboard state changed (dismissed with Done or a swipe, or its own button).
    var onKeyboardChanged: @MainActor (Bool) -> Void = { _ in }

    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = Self.dataStore
        configuration.userContentController.add(WeakMessageHandler(context.coordinator), contentWorld: .defaultClient, name: "lucinaView")
        // Before anything of Cua's runs: touching her screen must never raise the keyboard, even while
        // lucina-shim.js is still loading (or on an older deploy that has no shim at all). When the shim
        // is live (`data-lucina-shim="1"`) it owns the textarea and this guard steps aside.
        configuration.userContentController.addUserScript(WKUserScript(source: """
        (function () {
          if (window.top !== window) return;
          var realFocus = HTMLTextAreaElement.prototype.focus;
          var open = false;
          function shimActive() {
            return document.documentElement.dataset.lucinaShim === "1";
          }
          function isKeys(el) {
            return !!(el && el.classList && el.classList.contains("cua-keys"));
          }
          function lock(el) {
            el.readOnly = true;
            el.setAttribute("inputmode", "none");
          }
          // The app reads the keyboard state off the DOM: `CustomEvent.detail` does not cross content worlds.
          function publish() {
            document.documentElement.dataset.lucinaKeyboard = open ? "1" : "0";
            document.dispatchEvent(new Event("lucina:keyboard-state"));
          }
          HTMLTextAreaElement.prototype.focus = function (options) {
            if (shimActive()) return realFocus.call(this, options);
            if (isKeys(this)) {
              lock(this);
              if (!open) return;
            }
            return realFocus.call(this, options);
          };
          document.addEventListener("lucina:host-cmd", function (event) {
            if (shimActive()) return;
            var data = event && event.detail;
            if (!data) return;
            if (data.type === "lucina:chrome") {
              document.documentElement.classList.toggle("lucina-no-toolbar", data.toolbar === false);
              return;
            }
            if (data.type !== "lucina:keyboard") return;
            open = !!data.open;
            publish();
            var all = document.querySelectorAll(".cua-keys");
            var el = all.length ? all[all.length - 1] : null;
            if (!el) return;
            if (open) {
              el.readOnly = false;
              el.setAttribute("inputmode", "text");
              try { realFocus.call(el, { preventScroll: true }); } catch (e) {}
            } else {
              lock(el);
              try { el.blur(); } catch (e) {}
            }
          });
          // Dismissed with Done or a swipe: locked again, so the very next tap cannot pop it back up.
          document.addEventListener("focusout", function (event) {
            if (shimActive() || !open || !isKeys(event.target)) return;
            open = false;
            lock(event.target);
            publish();
          }, true);
          // Full screen hides Cua's toolbar on every server version, with or without the shim.
          if (!shimActive()) {
            var style = document.createElement("style");
            style.textContent = "html.lucina-no-toolbar .cua-toolbar{display:none!important}";
            (document.head || document.documentElement).appendChild(style);
          }
        })();
        """, injectionTime: .atDocumentStart, forMainFrameOnly: true, in: .page))
        configuration.userContentController.addUserScript(WKUserScript(source: """
        (function () {
          if (window.top !== window) return;
          var last = "";
          function report(s) {
            if (!s || s === last) return;
            last = s;
            try { window.webkit.messageHandlers.lucinaView.postMessage(s); } catch (e) {}
          }
          var timer = setInterval(function () {
            var dot = document.querySelector(".cua-dot");
            if (!dot) return;
            clearInterval(timer);
            report(dot.getAttribute("data-state") || "connecting");
            new MutationObserver(function () { report(dot.getAttribute("data-state") || ""); })
              .observe(dot, { attributes: true, attributeFilter: ["data-state"] });
          }, 250);
          // Cua's full-screen button: lucina-shim.js stops the click and asks the parent window, which on the
          // iPhone is this page itself. The DOM is shared across worlds, so a capture listener on the window
          // (it runs before the shim's on the document) tells the app.
          window.addEventListener("click", function (event) {
            var target = event.target;
            if (target && target.closest && target.closest('[data-id="fullscreen"]')) {
              try { window.webkit.messageHandlers.lucinaView.postMessage("fullscreen"); } catch (e) {}
            }
          }, true);
          // The shim's keyboard state, read off the DOM: `CustomEvent.detail` is stripped between content
          // worlds, so the payload never arrives here.
          document.addEventListener("lucina:keyboard-state", function () {
            var open = document.documentElement.dataset.lucinaKeyboard === "1";
            try { window.webkit.messageHandlers.lucinaView.postMessage(open ? "keyboard:on" : "keyboard:off"); } catch (e) {}
          });
        })();
        """, injectionTime: .atDocumentEnd, forMainFrameOnly: true, in: .defaultClient))
        configuration.allowsInlineMediaPlayback = true
        configuration.mediaTypesRequiringUserActionForPlayback = []
        let view = WKWebView(frame: .zero, configuration: configuration)
        context.coordinator.webView = view
        view.isOpaque = false
        view.backgroundColor = .black
        view.scrollView.isScrollEnabled = false
        view.scrollView.contentInsetAdjustmentBehavior = .never
        view.load(URLRequest(url: url))
        context.coordinator.loaded = url
        return view
    }

    func updateUIView(_ view: WKWebView, context: Context) {
        context.coordinator.onState = onState
        context.coordinator.onFullScreen = onFullScreen
        context.coordinator.onKeyboardChanged = onKeyboardChanged
        // Toolbar and keyboard are pushed into the page, never by reloading it (that would drop the stream).
        context.coordinator.applyChrome(view, hideToolbar: hideToolbar)
        context.coordinator.applyKeyboard(view, open: keyboardOpen)
        guard context.coordinator.loaded != url else { return }
        context.coordinator.loaded = url
        // A new document starts with neither applied: both are pushed again once it streams.
        context.coordinator.resetAppliedState()
        Task { @MainActor in onState("") }
        view.load(URLRequest(url: url))
    }

    static func dismantleUIView(_ view: WKWebView, coordinator: Coordinator) {
        view.configuration.userContentController.removeScriptMessageHandler(forName: "lucinaView", contentWorld: .defaultClient)
    }

    func makeCoordinator() -> Coordinator { Coordinator(onState: onState, onFullScreen: onFullScreen) }

    @MainActor final class Coordinator {
        var loaded: URL?
        weak var webView: WKWebView?
        private var clickedFullScreen = false
        private var appliedHideToolbar: Bool?
        private var appliedKeyboardOpen: Bool?
        /// The last toolbar setting asked for, so a reconnect can re-apply it.
        private var hideToolbar = false
        var onState: @MainActor (String) -> Void
        var onFullScreen: @MainActor () -> Void
        var onKeyboardChanged: @MainActor (Bool) -> Void = { _ in }

        init(onState: @escaping @MainActor (String) -> Void, onFullScreen: @escaping @MainActor () -> Void) {
            self.onState = onState
            self.onFullScreen = onFullScreen
        }

        /// A message from the page script: `fullscreen`, the keyboard's state, or the status dot's state.
        func received(_ message: String) {
            switch message {
            case "fullscreen": onFullScreen()
            case "keyboard:on":
                // The page already knows: do not echo the command back into it.
                appliedKeyboardOpen = true
                onKeyboardChanged(true)
            case "keyboard:off":
                appliedKeyboardOpen = false
                onKeyboardChanged(false)
            default: onState(message)
            }
            if message == "streaming" {
                // A reconnect rebuilds the page: Cua's toolbar has to stay hidden in full screen.
                applyChromeToCurrent()
            }
            if message == "streaming", !clickedFullScreen, let hook = PluginScreenshotHooks.computerFullScreen, hook.hasPrefix("page") {
                clickedFullScreen = true
                Task { @MainActor [weak self] in
                    try? await Task.sleep(for: .seconds(3))
                    self?.clickCuaFullScreen()
                    guard hook == "page-twice" else { return }
                    try? await Task.sleep(for: .seconds(20))
                    self?.clickCuaFullScreen()
                }
            }
        }

        func applyChrome(_ view: WKWebView, hideToolbar: Bool) {
            self.hideToolbar = hideToolbar
            guard appliedHideToolbar != hideToolbar else { return }
            appliedHideToolbar = hideToolbar
            hostCmd(view, "lucina:chrome", "toolbar: \(hideToolbar ? "false" : "true")")
        }

        func applyKeyboard(_ view: WKWebView, open: Bool) {
            guard appliedKeyboardOpen != open else { return }
            appliedKeyboardOpen = open
            hostCmd(view, "lucina:keyboard", "open: \(open)")
        }

        /// A fresh document has had neither command yet.
        func resetAppliedState() {
            appliedHideToolbar = nil
            appliedKeyboardOpen = nil
        }

        private func applyChromeToCurrent() {
            guard let webView else { return }
            hostCmd(webView, "lucina:chrome", "toolbar: \(hideToolbar ? "false" : "true")")
        }

        /// One command for `lucina-shim.js`, which lives in the page's own content world (as does the
        /// fallback guard above): `CustomEvent.detail` never reaches a script in another world.
        private func hostCmd(_ view: WKWebView, _ type: String, _ fields: String) {
            let script = "document.dispatchEvent(new CustomEvent(\"lucina:host-cmd\", { detail: { type: \"\(type)\"\(fields.isEmpty ? "" : ", " + fields) } }));"
            view.evaluateJavaScript(script, in: nil, in: .page) { _ in }
        }

        /// Screenshot builds only (the hook is nil otherwise): the button in Cua's toolbar, clicked as a tap would.
        private func clickCuaFullScreen() {
            let script = "var b = document.querySelector('[data-id=fullscreen]'); if (b) b.click(); "
                + "Array.from(document.querySelectorAll('[data-id]')).map(function (e) { return e.getAttribute('data-id'); }).join(',') + ' clicked=' + !!b"
            webView?.evaluateJavaScript(script, in: nil, in: .defaultClient) { result in
                ComputerWebView.log.notice("ComputerFullScreen hook: \(String(describing: result), privacy: .public)")
            }
        }
    }

    final class WeakMessageHandler: NSObject, WKScriptMessageHandler {
        weak var coordinator: Coordinator?

        init(_ coordinator: Coordinator) { self.coordinator = coordinator }

        func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
            guard let state = message.body as? String else { return }
            Task { @MainActor [weak coordinator] in coordinator?.received(state) }
        }
    }
}
