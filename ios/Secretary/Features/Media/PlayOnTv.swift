import Observation
import SwiftUI

/// The screens of the house, read once and kept (web/src/api/screens.ts): every Theater card and every
/// viewer asks the same question, so the list is cached for the session, a read that could not be made
/// is remembered for a short window, and the callers waiting on one read share its answer.
@Observable
@MainActor
final class ScreensStore {
    private(set) var screens: [CastScreen] = []
    @ObservationIgnored private var cached: [CastScreen]?
    @ObservationIgnored private var inflight: Task<[CastScreen], Never>?
    /// When a read last could not be made, so another card mounting asks again.
    @ObservationIgnored private var failedAt: Date?
    @ObservationIgnored private let api: () -> ScreensAPI

    /// How long a read that could not be made is remembered, so a house with no screen does not carry a
    /// request that cannot succeed into every card. A refresh still re-reads: a TV that woke up is found.
    static let failureTTL: TimeInterval = 45

    init(api: @escaping () -> ScreensAPI) {
        self.api = api
    }

    /// The screens, from the cache when it has one; `refresh` asks the server again.
    @discardableResult
    func load(refresh: Bool = false) async -> [CastScreen] {
        if !refresh, let cached {
            screens = cached
            return cached
        }
        if !refresh, rememberingFailure { return screens }
        if let inflight { return await inflight.value }
        let read = Task { [weak self] () -> [CastScreen] in
            guard let self else { return [] }
            do {
                let list = try await self.api().screens()
                self.cached = list
                self.failedAt = nil
                self.screens = list
                return list
            } catch is CancellationError {
                return self.screens
            } catch {
                // No route yet, or no way to it: keep what we knew and remember that we could not read.
                self.failedAt = Date()
                return self.screens
            }
        }
        inflight = read
        let list = await read.value
        inflight = nil
        return list
    }

    /// Whether the last read is still being remembered as one that could not be made.
    private var rememberingFailure: Bool {
        guard let failedAt else { return false }
        return Date().timeIntervalSince(failedAt) < Self.failureTTL
    }

    /// Whether a button mounting with `item` has to read the list now. The two questions a mount asks — read,
    /// and show — are answered from the item and the state and never from the visible button: the list is
    /// empty until it has been read, so a read hanging on the button could never happen and no button would
    /// ever appear. Nothing to cast (the Drive, a chat file) asks nothing; `foreground` is the app coming
    /// back to the front, which reads again so a TV that woke up shows as it is.
    func mustRead(for item: CastRequest?, foreground: Bool = false) -> Bool {
        guard item != nil else { return false }
        if foreground { return true }
        return cached == nil && inflight == nil && !rememberingFailure
    }

    /// Whether the button is in the tree: an item to cast, and a screen that could play its kind.
    func shows(for item: CastRequest?) -> Bool { available(for: item?.kind) }

    /// The screens that play `kind`: the awake ones first, an offline one still where its name can be read.
    func playableScreens(for kind: ScreenKind) -> [CastScreen] {
        let matching = screens.filter { $0.plays.contains(kind) }
        return matching.filter(\.online) + matching.filter { !$0.online }
    }

    /// Whether the house has a screen that could play this kind.
    func available(for kind: ScreenKind?) -> Bool {
        guard let kind else { return false }
        return !playableScreens(for: kind).isEmpty
    }

    /// Nothing to press: no screen of this kind is awake.
    func awake(for kind: ScreenKind) -> Bool {
        playableScreens(for: kind).contains { $0.online }
    }

    /// The one screen for this kind, when the house has exactly one: a press starts it at once instead
    /// of opening a list of one.
    func onlyScreen(for kind: ScreenKind) -> CastScreen? {
        let mine = playableScreens(for: kind)
        return mine.count == 1 ? mine[0] : nil
    }

    /// Asks one screen to take the item. `not_a_screen` says the list this button was built from is a
    /// lie, so it is dropped and read again: the row of a screen the owner uninstalled goes away by
    /// itself instead of waiting for the app to come back to the front.
    func play(on screen: CastScreen, _ req: CastRequest) async -> CastResult {
        let result = await api().play(id: screen.id, req)
        if case let .refused(failure, _) = result, failure == .notAScreen {
            cached = nil
            await load(refresh: true)
        }
        return result
    }
}

@MainActor
extension GalleryStore {
    /// The library this store shows, for a screen: the Gallery's photos can be cast, the Drive's files
    /// cannot, so a Drive browser and a Drive folder have no button.
    var castScope: PlayScope? { PlayScope(rawValue: scope ?? "") }
    /// The album being browsed, so next and previous on the screen stay inside it.
    var castAlbum: String? { filter.album }
}

/// The "Play on TV" button (TC-C049). It lists the screens the gateway answers; one plays at once,
/// more give a picker; a screen that is off is said so and cannot be picked. No screens: not shown.
/// The mount reads the list — never the button, which the unread list hides — and the list is shared, so
/// the Theater's thirty cards are one request.
struct PlayOnTvButton: View {
    @Environment(ScreensStore.self) private var store
    @Environment(\.scenePhase) private var scenePhase
    /// What a press would send, as the surface knows it: nil while there is nothing to cast. Reads
    /// stable state only, so a list the owner has open is not torn down on every tick of a player.
    let item: () -> CastRequest?
    /// The line after a press, kept by the surface that shows it: it belongs beside the button, and out
    /// of its guard, because a `not_a_screen` press hides the button and the answer must outlive it.
    @Binding var notice: CastNotice?
    /// Where to start a video, read at press time only (the player's own minute never reaches the list).
    var positionMs: (() -> Int?)?
    /// Runs once a screen has taken the item: the player goes quiet, the owner watches it there now.
    var onCast: ((CastState) -> Void)?
    /// The words beside the picture, for a card or a page; a toolbar's row of icons carries only the picture.
    var showsTitle = false

    @State private var busy = false

    @ViewBuilder var body: some View {
        let asked = item()
        mounted(for: asked)
            // The reading hangs on the mount, never on the visible button: the list is empty until it has
            // been read, so a `.task` inside the button's guard would never run and no button would show.
            // Every mount asks once; the list is cached, so thirty cards is one request.
            .task(id: asked?.item) {
                if store.mustRead(for: asked) { await store.load() }
            }
            // Coming back to the app reads the list again, so a TV that woke up or went away shows as it
            // is before the owner presses anything. Every open button asks; one read serves them all.
            .onChange(of: scenePhase) { _, phase in
                if phase == .active, store.mustRead(for: asked, foreground: true) {
                    Task { await store.load(refresh: true) }
                }
            }
            // Another item is another question: its answer is not the last one's.
            .onChange(of: asked?.item) { _, _ in notice = nil }
    }

    /// The button where the house has a screen for this item. Where it has none yet — the list not read, or
    /// no screen of the kind — an anchor of no size and no words, so the read above has something to hang on
    /// and the row or stack shows no gap and nothing to VoiceOver. Where there is nothing to cast at all:
    /// nothing mounted, and no request made.
    @ViewBuilder private func mounted(for asked: CastRequest?) -> some View {
        if let asked, store.shows(for: asked) {
            control(for: asked)
                .accessibilityIdentifier("playOnTv")
        } else if asked != nil {
            Color.clear
                .frame(width: 0, height: 0)
                .accessibilityHidden(true)
        }
    }

    @ViewBuilder private func control(for req: CastRequest) -> some View {
        if showsTitle {
            titled(button(for: req))
        } else {
            button(for: req)
        }
    }

    /// One screen plays at once; more give a picker. An offline screen stays in the list where its name
    /// can be read, and cannot be picked.
    @ViewBuilder private func button(for req: CastRequest) -> some View {
        if let only = store.onlyScreen(for: req.kind) {
            Button { press(only) } label: { label }
                .disabled(!only.online || busy)
        } else {
            Menu {
                Section {
                    ForEach(store.playableScreens(for: req.kind)) { screen in row(screen) }
                } header: {
                    Text("Choose a screen")
                }
            } label: {
                label
            }
            .disabled(!store.awake(for: req.kind) || busy)
        }
    }

    private func titled<V: View>(_ control: V) -> some View {
        control
            .buttonStyle(.plain)
            .font(LucinaTokens.Fonts.footnote.weight(.medium))
            .foregroundStyle(Theme.textSecondary)
    }

    @ViewBuilder private var label: some View {
        if showsTitle {
            Label("Play on TV", systemImage: "tv")
        } else {
            Image(systemName: "tv")
                .accessibilityLabel("Play on TV")
        }
    }

    private func row(_ screen: CastScreen) -> some View {
        Button { press(screen) } label: {
            Label {
                if screen.online {
                    Text(screen.name)
                } else {
                    // An offline screen keeps its name with the word for it, and cannot be picked.
                    Text(screen.name) + Text(verbatim: " · ") + Text("Offline")
                }
            } icon: {
                Image(systemName: "tv")
            }
        }
        .disabled(!screen.online || busy)
        .accessibilityIdentifier("playOnTv-\(screen.id)")
    }

    private func press(_ screen: CastScreen) {
        guard !busy, screen.online, let asked = item() else { return }
        // The minute is read here, at press time, never while the view is built.
        var req = asked
        if let ms = positionMs?() { req.positionMs = max(0, ms) }
        Task { @MainActor in
            busy = true
            notice = nil
            let result = await store.play(on: screen, req)
            notice = CastNotice(result, name: screen.name)
            if case let .cast(state, _) = result { onCast?(state) }
            busy = false
        }
    }
}

extension CastNotice {
    /// The owner's line after a press: the web app's words (web/src/i18n/dict/screens.ts), so one cast
    /// reads the same on the phone as on the laptop.
    @MainActor var line: Text {
        switch self {
        case let .playing(name): return Text("Playing on \(name).")
        case let .opening(name): return Text("Opening on \(name).")
        case .unreachable: return Text("The screen did not answer.")
        case .unsupported: return Text("It can't play this.")
        case .busy: return Text("The screen is busy.")
        case .notFound: return Text("The screen can't find it.")
        case .badRequest: return Text("The screen did not take that.")
        }
    }
}
