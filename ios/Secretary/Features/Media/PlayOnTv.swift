import Observation
import SwiftUI

/// What a press of the television button does (TC-C071). The button is always there in the Theater and in
/// the player, so the answer is never "nothing": with one screen awake a press starts the film there, with
/// several it opens the list, and when the house has no screen for films at all it opens the sheet that
/// says what a TV needs. One function rather than a line of a view, because the rule has to be one a test
/// can hold — a button cannot be hosted, or tapped, in this target.
enum TvPress: Equatable {
    case playOn(CastScreen)
    case openList
    case noTvScreen
    /// The house has not answered yet: the press reads it and then follows the rule, rather than answering
    /// "no TV" about a house nobody has asked (TC-C071 fix2).
    case wait
}

/// A film a screen has taken, for the small *On TV* mark on its card and on the hero.
struct CastOnScreen: Equatable, Sendable {
    let item: String
    let screen: String
    let at: Date
}

/// The screens of the house, read once and kept (web/src/api/screens.ts): every Theater card and every
/// viewer asks the same question, so the list is cached for the session, a read that could not be made
/// is remembered for a short window, and the callers waiting on one read share its answer.
@Observable
@MainActor
final class ScreensStore {
    private(set) var screens: [CastScreen] = []
    /// The film a screen last took, for the small *On TV* mark on its card and on the hero.
    private(set) var onTv: CastOnScreen?
    @ObservationIgnored private var cached: [CastScreen]?
    @ObservationIgnored private var inflight: Task<[CastScreen], Never>?
    /// When a read last could not be made, so another card mounting asks again.
    @ObservationIgnored private var failedAt: Date?
    @ObservationIgnored private let api: () -> ScreensAPI

    /// How long a read that could not be made is remembered, so a house with no screen does not carry a
    /// request that cannot succeed into every card. A refresh still re-reads: a TV that woke up is found.
    static let failureTTL: TimeInterval = 45

    /// How long the *On TV* mark stays when no answer follows it (TC-C071). Nonisolated: `showsOnTv` takes
    /// it as a default argument, and a default argument is read where the call is made, not on the main actor.
    nonisolated static let onTvTTL: TimeInterval = 600

    /// The film a press is out for, or nil: the store's own word for it, because the round button and a row
    /// of the same card's hold menu ask the same question of the same house (TC-C071 fix2). It is a property
    /// and not a button's `@State` so both routes show it and neither can slip a second request in.
    private(set) var pressing: String?

    /// The hourglass of the *On TV* mark, so it comes down when its time is up rather than at the next
    /// thing that redraws the page (TC-C071 fix2).
    @ObservationIgnored private var markTimer: Task<Void, Never>?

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

    /// Whether the house has been asked at all: a list that landed, or a read remembered as one that could
    /// not be made. While neither is true the list is empty because nobody knows, which is not an answer
    /// about the house (TC-C071 fix2).
    var houseRead: Bool { cached != nil || rememberingFailure }

    /// What a press does with an item of this kind, read from the house as the store has it. `known` is
    /// whether the house has answered at all: before it has, a press waits for that answer.
    func press(for kind: ScreenKind) -> TvPress {
        Self.pressRule(playable: playableScreens(for: kind), known: houseRead)
    }

    /// The rule itself, out of the state: a house that has not answered yet is not a house without a TV, so
    /// the press waits for the read. Then one screen awake starts the film, several open the list, and a
    /// house with a screen that is only asleep opens the same list because its name is what the owner needs
    /// to read. No screen for this kind at all is the sheet that says what a TV needs.
    static func pressRule(playable: [CastScreen], known: Bool = true) -> TvPress {
        guard known else { return .wait }
        let awake = playable.filter(\.online)
        if awake.count == 1 { return .playOn(awake[0]) }
        if !awake.isEmpty { return .openList }
        return playable.isEmpty ? .noTvScreen : .openList
    }

    /// What a screen answered to a press: it took the item, so the *On TV* mark goes up on it; any other
    /// answer is the next answer the mark waits for, and it comes down.
    func answered(_ result: CastResult, screen name: String, at: Date = Date(), ttl: TimeInterval = ScreensStore.onTvTTL) {
        switch result {
        case let .cast(_, item):
            let mark = CastOnScreen(item: item, screen: name, at: at)
            onTv = mark
            // The mark comes down by itself when the time is up. Nothing on the page ticks for it:
            // `onTvScreen` reads the clock when the view is built, so a cast that no further answer follows
            // would otherwise keep its mark for the rest of the session (TC-C071 fix2).
            markTimer?.cancel()
            markTimer = Task { [weak self] in
                try? await Task.sleep(nanoseconds: UInt64(max(ttl, 0) * 1_000_000_000))
                guard let self, !Task.isCancelled else { return }
                // Only this answer's mark: a newer one owns the corner now and carries its own hourglass.
                if self.onTv == mark { self.onTv = nil }
            }
        case .refused:
            markTimer?.cancel()
            markTimer = nil
            onTv = nil
        }
    }

    /// The screen this film plays on, while the mark shows for it.
    func onTvScreen(for item: String, now: Date = Date()) -> String? {
        Self.showsOnTv(onTv, for: item, now: now) ? onTv?.screen : nil
    }

    /// Whether the mark shows: the screen has this film, and the ten minutes are not up. The next answer
    /// of any button takes it down before that, whatever it says.
    static func showsOnTv(_ mark: CastOnScreen?, for item: String, now: Date, ttl: TimeInterval = ScreensStore.onTvTTL) -> Bool {
        guard let mark, mark.item == item else { return false }
        return now.timeIntervalSince(mark.at) < ttl
    }

    /// Asks one screen to take the item, and answers with the line the owner reads: the one press path of the
    /// Theater, so the round button and a row of the same card's hold menu are the same press with the same
    /// guard rather than two ways of POSTing (TC-C071 fix2). `nil` is "this film is already out there": the
    /// press of the same film that is still unanswered does nothing.
    func ask(_ req: CastRequest, on screen: CastScreen, onCast: ((CastState) -> Void)? = nil) async -> CastNotice? {
        guard PlayOnTvButton.canPress(screen: screen, busy: pressing == req.item, item: req) else { return nil }
        pressing = req.item
        let result = await play(on: screen, req)
        answered(result, screen: screen.name)
        if case let .cast(state, _) = result { onCast?(state) }
        if pressing == req.item { pressing = nil }
        return CastNotice(result, name: screen.name)
    }

    /// Asks one screen to take the item. `not_a_screen` says the list this button was built from is a lie, so
    /// it is dropped and read again — behind the answer, which the owner sees at once and not after a second
    /// request that could itself take fifteen seconds (screens.ts:262, where `listScreens(true)` is fired and
    /// not waited for). The row of a screen the owner uninstalled still goes away by itself.
    func play(on screen: CastScreen, _ req: CastRequest) async -> CastResult {
        let result = await api().play(id: screen.id, req)
        if case let .refused(failure, _) = result, failure == .notAScreen {
            cached = nil
            Task { [weak self] in await self?.load(refresh: true) }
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

/// The reading of the house's screens, done by the body of the screen that shows a "Play on TV" button and
/// never by the button (TC-C049). The button sits in a toolbar on one surface and at the end of a row on
/// another; a toolbar is hosted apart and is not reliably resident for `.task` and `.onChange`, and the
/// zero-size placeholder that would hang a read there costs a step of spacing wherever no button is shown.
/// So the screen that owns the button reads, and the button only renders. One modifier per screen over one
/// shared store, so the Theater's thirty cards are still a single request. The shape is `ServerLive`
/// (`Features/Server/ServerView.swift:91`), which keeps a screen fresh the same way.
struct ScreensReader: ViewModifier {
    @Environment(ScreensStore.self) private var store
    @Environment(\.scenePhase) private var scenePhase
    /// What this screen could cast, as it knows it: nil where there is nothing to send (the Drive, a chat file),
    /// and then nothing is asked at all.
    let item: () -> CastRequest?
    /// The answer line the surface keeps beside its button, so another item can clear it.
    var notice: Binding<CastNotice?>?

    func body(content: Content) -> some View {
        let asked = item()
        content
            // The screen mounts, so the read runs while nothing is shown yet; every screen asks once and the
            // store answers from one request.
            .task(id: asked?.item) {
                if store.mustRead(for: asked) { await store.load() }
            }
            // Coming back to the app reads the list again, so a TV that woke up or went away shows as it is
            // before the owner presses anything. One read serves every screen that asks.
            .onChange(of: scenePhase) { _, phase in
                if phase == .active, store.mustRead(for: asked, foreground: true) {
                    Task { await store.load(refresh: true) }
                }
            }
            // Another item is another question: its answer is not the last one's.
            .onChange(of: asked?.item) { _, _ in notice?.wrappedValue = nil }
    }
}

extension View {
    /// Reads the house's screens for as long as this screen has something to cast, and drops `clearing` — the
    /// line a screen answered with — when the item it would cast changes.
    func readsScreens(while item: @escaping () -> CastRequest?, clearing: Binding<CastNotice?>? = nil) -> some View {
        modifier(ScreensReader(item: item, notice: clearing))
    }
}

/// The "Play on TV" button (TC-C049). It lists the screens the gateway answers; one plays at once,
/// more give a picker; a screen that is off is said so and cannot be picked. The Theater and the player
/// ask for it always (TC-C071): with no screen in the house a press opens the sheet that says what a TV
/// needs, so the function is never missing. Where that is not asked for (the Gallery) a house with no
/// screen shows no button at all. The screen that owns the button reads the list (`ScreensReader`), so
/// the button renders and nothing else.
struct PlayOnTvButton: View {
    @Environment(ScreensStore.self) private var store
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
    /// The item's own name, so a list of screens says what is going before the owner chooses where
    /// (Films.tsx:104, Media.tsx:348 title their list the same way).
    var title: String?
    /// The words beside the picture, for a card or a page; a toolbar's row of icons carries only the picture.
    var showsTitle = false
    /// The Theater's cards and hero and the player keep this button whatever the house holds (TC-C071);
    /// the Gallery still shows nothing where nothing could play.
    var always = false
    /// What the button wears where it sits over a picture (TC-C071 fix2). The hero is the page's one control
    /// and wears the glass; a card's round button is one of sixty in a folder and wears the plain material,
    /// because one glass layer per card is sixty of them in one scroll. `flat` is the row's words beside a
    /// poster, or a toolbar's bare icon: no surface at all.
    enum TvSurface: Equatable {
        case flat, material, glass
    }

    var surface = TvSurface.flat

    @State private var busy = false
    /// The list of screens, when a press opens it by itself — a press made before the house had answered
    /// opens what the answer turned out to be (TC-C071 fix2).
    @State private var listOpen = false
    /// The sheet a press gives when the house has no screen for films.
    @State private var noTvSheet = false

    /// Renders only: where the house has no screen for this item and the surface still asks for the old
    /// rule, nothing is mounted, and the row or stack shows no gap and nothing to VoiceOver — no
    /// placeholder stands here for a list not read yet, because the list is read by the screen (above)
    /// and not by the button.
    @ViewBuilder var body: some View {
        if let asked = item(), always || store.shows(for: asked) {
            control(for: asked)
                .accessibilityIdentifier("playOnTv")
                .sheet(isPresented: $noTvSheet) { NoTvSheet() }
                // A press made before the house had answered: SwiftUI has no way to open a `Menu` by itself, so
                // the same rows come up as a dialog once the answer is a list (TC-C071 fix3).
                .confirmationDialog("Choose a screen", isPresented: $listOpen, titleVisibility: .visible) {
                    ForEach(store.playableScreens(for: asked.kind)) { screen in row(screen) }
                } message: {
                    if let title { Text(title) }
                }
        }
    }

    /// Which control a press is: `ScreensStore.press(for:)` answers, so the card, the hero and the player
    /// all do the same thing with the same house.
    @ViewBuilder private func control(for req: CastRequest) -> some View {
        switch store.press(for: req.kind) {
        case let .playOn(screen):
            styled(Button { press(screen) } label: { label })
                .disabled(busy)
        case .openList:
            styled(Menu {
                Section {
                    ForEach(store.playableScreens(for: req.kind)) { screen in row(screen) }
                } header: {
                    // The item first, then the question: the owner sees what is going before choosing where.
                    if let title { Text(title) }
                    Text("Choose a screen")
                }
            } label: {
                label
            })
            // An offline screen keeps its name in the list and cannot be picked (TC-C071): the list opens
            // with every screen off, because the name is what the owner needs to read.
            .disabled(busy)
        case .noTvScreen:
            styled(Button { noTvSheet = true } label: { label })
        case .wait:
            // The house has not answered yet: pressing reads it and then does what the rule says with the
            // answer, so *No TV is set up for films yet* is only ever said after an answer (TC-C071 fix2).
            styled(Button { askHouse(for: req) } label: { label })
                .disabled(busy)
        }
    }

    /// A press of a house nobody has asked: the button says it is busy, `load` waits for the one read every
    /// button shares, and the answer is what the rule runs on. A read that could not be made is remembered,
    /// so this returns at once and the sheet with *Check again* is what the owner gets — a house that cannot
    /// be reached is said as one, and it is said after the attempt rather than before it.
    private func askHouse(for req: CastRequest) {
        guard item() != nil, !busy else { return }
        busy = true
        notice = nil
        Task { @MainActor in
            await store.load()
            busy = false
            switch store.press(for: req.kind) {
            case let .playOn(screen): press(screen)
            case .openList: listOpen = true
            // The read is over either way — it landed, or it is remembered as one that could not be made —
            // so the sheet is what says the house has no TV here, and *Check again* asks it once more.
            case .noTvScreen, .wait: noTvSheet = true
            }
        }
    }

    /// How the control looks where it sits: its own glass over the hero's picture, the plain material on a
    /// card, the row's words beside a poster, or a bare icon in a toolbar.
    @ViewBuilder private func styled<V: View>(_ control: V) -> some View {
        switch surface {
        case .glass:
            control
                .buttonStyle(.plain)
                .foregroundStyle(.white)
                .theaterGlass(cornerRadius: LucinaTokens.Space.tap / 2)
        case .material:
            control
                .buttonStyle(.plain)
                .foregroundStyle(.white)
                .theaterMaterial(cornerRadius: LucinaTokens.Space.tap / 2)
        case .flat:
            if showsTitle {
                control
                    .buttonStyle(.plain)
                    .font(LucinaTokens.Fonts.footnote.weight(.medium))
                    .foregroundStyle(Theme.textSecondary)
            } else {
                control
            }
        }
    }

    /// Whether the button wears a surface at all: the pill of it is what this padding and this height make.
    private var overPicture: Bool { surface != .flat }

    @ViewBuilder private var face: some View {
        if showsTitle {
            // The words where they fit, the icon alone at the biggest text sizes.
            ViewThatFits(in: .horizontal) {
                Label("Play on TV", systemImage: "tv")
                Image(systemName: "tv").accessibilityLabel("Play on TV")
            }
            .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
            .padding(.horizontal, overPicture ? LucinaTokens.Space.md : 0)
            .frame(height: overPicture ? LucinaTokens.Space.tap : nil)
        } else {
            Image(systemName: "tv")
                .accessibilityLabel("Play on TV")
                .frame(width: overPicture ? LucinaTokens.Space.tap : nil,
                       height: overPicture ? LucinaTokens.Space.tap : nil)
        }
    }

    /// The face with the spinner over it while a press is out: the button says it is waiting for the house
    /// rather than looking idle, and it does not change size to say it (TC-C071 fix2).
    private var label: some View {
        face.overlay {
            if busy { ProgressView().controlSize(.small) }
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

    /// Whether a press of this button would be taken: a screen that is awake, no press of this button already
    /// out, and an item to send. It is a function rather than a line of a view because the rule has to be one
    /// a test can hold: a button cannot be hosted, or tapped, in this target.
    static func canPress(screen: CastScreen, busy: Bool, item: CastRequest?) -> Bool {
        !busy && screen.online && item != nil
    }

    /// A press. Everything it decides is decided and set *before* the task starts, so a second press in the
    /// same turn — a thumb that bounces twice on the row — finds `busy` already set and does nothing, as the
    /// web's `playOn` sets busy before its await (screens.ts:256). One press, one request.
    private func press(_ screen: CastScreen) {
        guard let asked = item(), Self.canPress(screen: screen, busy: busy, item: asked) else { return }
        // The minute is read here, at press time, never while the view is built.
        var req = asked
        if let ms = positionMs?() { req.positionMs = max(0, ms) }
        busy = true
        notice = nil
        Task { @MainActor in
            // The store's press, which is the press: the same guard a row of a card's hold menu passes
            // through, the line the screen answered with, and the mark the film carries afterwards.
            notice = await store.ask(req, on: screen, onCast: onCast)
            busy = false
        }
    }
}

/// The sheet a press of the television button gives when the house has no screen for films (TC-C071): the
/// words say what a TV needs and *Check again* reads the list anew. A wide web page shows the same as a
/// popover; on the phone it is a small sheet.
struct NoTvSheet: View {
    @Environment(ScreensStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    @State private var checking = false

    var body: some View {
        VStack(spacing: LucinaTokens.Space.md) {
            Image(systemName: "tv")
                .font(.system(size: 30, weight: .semibold))
                .foregroundStyle(Theme.textSecondary)
                .accessibilityHidden(true)
            Text("No TV is set up for films yet")
                .font(LucinaTokens.Fonts.headline)
                .foregroundStyle(Theme.text)
                .multilineTextAlignment(.center)
            Text("The TV needs the Vesta plugin with film playback.")
                .font(LucinaTokens.Fonts.footnote)
                .foregroundStyle(Theme.textSecondary)
                .multilineTextAlignment(.center)
            Button(action: check) {
                Group {
                    if checking { ProgressView().tint(Theme.onAccent) } else { Text("Check again") }
                }
                .font(LucinaTokens.Fonts.subheadline.weight(.semibold))
                .foregroundStyle(Theme.onAccent)
                .padding(.horizontal, LucinaTokens.Space.lg)
                .frame(height: LucinaTokens.Space.tap)
                .background(Theme.accentFill, in: Capsule())
            }
            .buttonStyle(.plain)
            .disabled(checking)
            .accessibilityIdentifier("checkScreensAgain")
        }
        .padding(.horizontal, LucinaTokens.Space.xl)
        .padding(.top, LucinaTokens.Space.xxl)
        .padding(.bottom, LucinaTokens.Space.xxxl)
        .frame(maxWidth: .infinity)
        .lucinaSheet()
        // The sheet belongs to the Theater, which is always dark; it is hosted in its own window, so the
        // page's own `.preferredColorScheme` does not reach it.
        .preferredColorScheme(.dark)
        .presentationDetents([.medium])
        .presentationDragIndicator(.visible)
        .accessibilityIdentifier("noTvSheet")
    }

    /// Reads the list again: a TV that has come up since the page was built answers, the sheet goes away,
    /// and the button is the ordinary one from here.
    private func check() {
        checking = true
        Task { @MainActor in
            let found = await store.load(refresh: true)
            checking = false
            if found.contains(where: { $0.plays.contains(.video) }) { dismiss() }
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
