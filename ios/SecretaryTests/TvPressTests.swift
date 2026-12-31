import XCTest
@testable import Secretary

/// What a press of the television button does, and the *On TV* mark a screen's answer leaves behind
/// (TC-C071). The button is always there in the Theater and in the player, so the rule has to say more
/// than "no screens, no button": one screen online starts the film, several open the list, every screen
/// asleep opens the same list because its name is what the owner reads, and no screen at all opens the
/// sheet that says what a TV needs. `ScreensStore.pressRule(playable:)` is that rule as one function,
/// because a button cannot be hosted, or tapped, in this target.
@MainActor
final class TvPressTests: XCTestCase {
    override func setUp() {
        StubURLProtocol.requests = []
        StubURLProtocol.handler = nil
        StubURLProtocol.resetGates()
    }

    private func screen(_ id: String, _ name: String, online: Bool, plays: [ScreenKind] = [.video]) -> CastScreen {
        CastScreen(id: id, name: name, icon: "tv", plays: plays, online: online)
    }

    private func makeStore(_ reply: @escaping (URLRequest) -> StubURLProtocol.Reply) -> ScreensStore {
        StubURLProtocol.handler = reply
        return ScreensStore(api: { ScreensAPI(client: StubURLProtocol.makeClient()) })
    }

    private static let listing = """
    {"ok":true,"screens":[
      {"id":"tv-stue","name":"Stue","icon":"tv","plays":["video","photo"],"online":true},
      {"id":"tv-sov","name":"Sovn","plays":["video"],"online":false},
      {"id":"tv-ny","icon":"speaker","plays":["photo"],"online":true}]}
    """

    /// A house with nothing for films in it: one awake speaker that only shows photos.
    private static let photoListing = """
    {"ok":true,"screens":[
      {"id":"p","name":"Picture","icon":"speaker","plays":["photo"],"online":true}]}
    """

    // MARK: The rule

    func testOneScreenOnlineStartsTheFilmThere() {
        let stue = screen("tv-stue", "Stue", online: true)
        XCTAssertEqual(ScreensStore.pressRule(playable: [stue]), .playOn(stue))
        // A screen that is only asleep does not make it a list: the awake one is the answer, and the
        // asleep one keeps its name in the list for when a press does open it.
        let sov = screen("tv-sov", "Sovn", online: false)
        XCTAssertEqual(ScreensStore.pressRule(playable: [stue, sov]), .playOn(stue))
    }

    func testSeveralScreensOnlineOpenTheList() {
        let stue = screen("tv-stue", "Stue", online: true)
        let sofa = screen("tv-sofa", "Sofa", online: true)
        XCTAssertEqual(ScreensStore.pressRule(playable: [stue, sofa, screen("tv-sov", "Sovn", online: false)]), .openList)
    }

    func testEveryScreenAsleepStillOpensTheList() {
        let sov = screen("tv-sov", "Sovn", online: false)
        let kontor = screen("tv-kontor", "Kontor", online: false)
        XCTAssertEqual(ScreensStore.pressRule(playable: [sov, kontor]), .openList,
                       "the list shows them by name, and the rows cannot be picked")
        XCTAssertEqual(ScreensStore.pressRule(playable: [sov]), .openList, "one screen that is off is not one to play on")
    }

    func testNoScreenForFilmsIsTheSheetAndNotSilence() {
        XCTAssertEqual(ScreensStore.pressRule(playable: []), .noTvScreen,
                       "with no screen the button is still there and says what a TV needs")
    }

    func testAHouseNobodyHasAskedIsNotAHouseWithoutATV() {
        let stue = screen("tv-stue", "Stue", online: true)
        // The list is empty until it has been read, and an empty list that was never asked about is not the
        // answer "no TV": the press waits for that read and then follows the rule.
        XCTAssertEqual(ScreensStore.pressRule(playable: [], known: false), .wait)
        XCTAssertEqual(ScreensStore.pressRule(playable: [stue], known: false), .wait)
        XCTAssertEqual(ScreensStore.pressRule(playable: [], known: true), .noTvScreen, "the same house after an answer")
        XCTAssertEqual(ScreensStore.pressRule(playable: [stue], known: true), .playOn(stue))
    }

    func testTheHouseIsUnknownUntilTheStoreHasReadIt() async {
        let store = makeStore { _ in .init(body: Self.listing) }
        XCTAssertEqual(store.press(for: .video), .wait, "nothing has been read, so nothing is said about the house")
        _ = await store.load()
        XCTAssertEqual(store.press(for: .video), .playOn(store.screens[0]), "and the answer is the ordinary rule")
    }

    func testTheHouseOfTheListingPlaysOnTheOneAwakeFilmScreen() async {
        // The house every cast test uses: Stue awake for films, Sovn asleep for films, a photo speaker.
        let store = makeStore { _ in .init(body: Self.listing) }
        _ = await store.load()
        XCTAssertEqual(store.playableScreens(for: .video).map(\.id), ["tv-stue", "tv-sov"])
        XCTAssertEqual(store.press(for: .video), .playOn(store.screens[0]))
        // Two awake photo screens, so a photo opens the list.
        XCTAssertEqual(store.press(for: .photo), .openList)

        // And a house whose screens play something else has no screen for films: the sheet. This is asked of
        // the store, because the store is what filters the house by kind — `pressRule` is given the screens
        // that filter has already made and never reads `plays` itself.
        let photoOnly = makeStore { _ in .init(body: Self.photoListing) }
        _ = await photoOnly.load()
        XCTAssertTrue(photoOnly.playableScreens(for: .video).isEmpty, "the speaker is not a screen for films")
        XCTAssertEqual(photoOnly.press(for: .video), .noTvScreen)
    }

    // MARK: The On TV mark

    func testTheMarkGoesUpWhenAScreenTakesTheFilmAndComesDownOnTheNextAnswer() async throws {
        let store = makeStore { request in
            request.httpMethod == "POST" ? .init(body: #"{"ok":true,"state":"playing","item":"f-1"}"#) : .init(body: Self.listing)
        }
        _ = await store.load()
        let stue = try XCTUnwrap(store.screens.first { $0.id == "tv-stue" })
        XCTAssertNil(store.onTvScreen(for: "f-1"), "nothing has been asked of a screen yet")

        let took = await store.play(on: stue, CastRequest(kind: .video, item: "f-1", scope: .films))
        XCTAssertEqual(took, .cast(state: .playing, item: "f-1"))
        let pressed = Date(timeIntervalSince1970: 1_800_000_000)
        store.answered(took, screen: stue.name, at: pressed)

        XCTAssertEqual(store.onTvScreen(for: "f-1", now: pressed.addingTimeInterval(30)), "Stue")
        XCTAssertNil(store.onTvScreen(for: "f-2", now: pressed.addingTimeInterval(30)), "another film shows no mark")
        // The next answer is the next answer, whatever it says: the mark comes down with it.
        StubURLProtocol.handler = { _ in .init(status: 409, body: #"{"ok":false,"error":"busy"}"#) }
        let refused = await store.play(on: stue, CastRequest(kind: .video, item: "f-2", scope: .films))
        store.answered(refused, screen: stue.name, at: pressed.addingTimeInterval(60))
        XCTAssertNil(store.onTvScreen(for: "f-1", now: pressed.addingTimeInterval(90)))
        XCTAssertNil(store.onTvScreen(for: "f-2", now: pressed.addingTimeInterval(90)), "a refusal never put one up")
    }

    func testTheMarkLastsTenMinutesAndNoLonger() {
        let at = Date(timeIntervalSince1970: 1_800_000_000)
        let mark = CastOnScreen(item: "f-1", screen: "Stue", at: at)
        XCTAssertTrue(ScreensStore.showsOnTv(mark, for: "f-1", now: at))
        XCTAssertTrue(ScreensStore.showsOnTv(mark, for: "f-1", now: at.addingTimeInterval(599)))
        XCTAssertFalse(ScreensStore.showsOnTv(mark, for: "f-1", now: at.addingTimeInterval(601)))
        XCTAssertFalse(ScreensStore.showsOnTv(mark, for: "f-2", now: at), "the mark is the film's, not the house's")
        XCTAssertFalse(ScreensStore.showsOnTv(nil, for: "f-1", now: at))
    }

    func testTheMarkComesDownByItselfWhenItsTimeIsUp() async throws {
        // The clock rule needs a redraw to be a rule; this is the part that runs without one (fix2).
        let store = makeStore { _ in .init(body: "{}") }
        let at = Date(timeIntervalSince1970: 1_800_000_000)
        store.answered(.cast(state: .playing, item: "f-1"), screen: "Stue", at: at, ttl: 0.05)
        XCTAssertEqual(store.onTvScreen(for: "f-1", now: at), "Stue", "the screen took it, so the mark is up")
        try await Task.sleep(nanoseconds: 150_000_000)
        XCTAssertNil(store.onTvScreen(for: "f-1", now: at), "and it came down with nothing redrawing the page")
    }

    func testANewerMarkIsNotTakenDownByTheOlderOnesHourglass() async throws {
        let store = makeStore { _ in .init(body: "{}") }
        let at = Date(timeIntervalSince1970: 1_800_000_000)
        store.answered(.cast(state: .playing, item: "f-1"), screen: "Stue", at: at, ttl: 0.05)
        store.answered(.cast(state: .playing, item: "f-2"), screen: "Stue", at: at, ttl: 600)
        try await Task.sleep(nanoseconds: 150_000_000)
        XCTAssertNil(store.onTvScreen(for: "f-1", now: at), "the first film's mark is the one that was timed")
        XCTAssertEqual(store.onTvScreen(for: "f-2", now: at), "Stue", "the film answering now owns the corner")
    }

    // MARK: The one press path

    func testTheStoreIsAskedForAFilmOnceWhileAPressIsOut() async throws {
        // The round button and a row of the same card's hold menu both go through this one press, so the
        // guard is the store's word for the film and not one view's state (TC-C071 fix2): two routes, one
        // request. The answer is held under a gate so the press is demonstrably still in the air.
        let store = makeStore { request in
            request.httpMethod == "POST"
                ? .init(body: #"{"ok":true,"state":"playing","item":"f-1"}"#, hold: "cast")
                : .init(body: Self.listing)
        }
        let screens = await store.load()
        let stue = try XCTUnwrap(screens.first { $0.id == "tv-stue" })
        let first = CastRequest(kind: .video, item: "f-1", scope: .films)
        let out = Task { @MainActor in await store.ask(first, on: stue) }
        for _ in 0..<500 where store.pressing == nil { try? await Task.sleep(nanoseconds: 2_000_000) }
        XCTAssertEqual(store.pressing, "f-1", "the film is the store's while the screen thinks about it")

        let twice = await store.ask(first, on: stue)
        XCTAssertNil(twice, "the second route finds the press out and asks nothing")
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/screens/tv-stue/play", method: "POST").count, 1)

        // Another film is not held up by this press: the guard is the film's, as the mark is. Asked in a task
        // of its own because its answer waits under the same gate.
        let other = CastRequest(kind: .video, item: "f-2", scope: .films)
        let next = Task { @MainActor in await store.ask(other, on: stue) }
        let play = "/v1/screens/tv-stue/play"
        for _ in 0..<500 where StubURLProtocol.requests(toPath: play, method: "POST").count < 2 {
            try? await Task.sleep(nanoseconds: 2_000_000)
        }
        XCTAssertEqual(StubURLProtocol.requests(toPath: play, method: "POST").count, 2, "a second film is asked all the same")

        StubURLProtocol.releaseGate("cast")
        _ = await out
        _ = await next
        XCTAssertNil(store.pressing, "and the word is given back when the answers land")
    }
}
