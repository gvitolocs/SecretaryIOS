import XCTest
@testable import Secretary

/// "Play on TV" (TC-C049): the request the app makes, every answer and refusal of the contract, and the
/// rule that says whether the button is shown at all. The behaviour and the words are the web app's
/// (web/src/api/screens.ts, web/src/i18n/dict/screens.ts), and so are the answers tested here.
@MainActor
final class PlayOnTvTests: XCTestCase {
    override func setUp() {
        StubURLProtocol.requests = []
        StubURLProtocol.handler = nil
        StubURLProtocol.resetGates()
    }

    /// A house: the living room awake and playing both kinds, the bedroom asleep and video-only, one
    /// record with no id (not a screen) and one whose kinds are half unknown.
    private static let listing = """
    {"ok":true,"screens":[
      {"id":"tv-stue","name":"Stue","icon":"tv","plays":["video","photo"],"online":true},
      {"id":"tv-sov","name":"Sovn","plays":["video"],"online":false},
      {"id":"","plays":["video"]},
      {"id":"tv-ny","icon":"speaker","plays":["music","photo",3],"online":true}]}
    """

    /// The same house after the owner uninstalled the living room's screen: the read that a `not_a_screen`
    /// answer starts gives this, and so shows that a row really did drop out.
    private static let listingWithoutStue = """
    {"ok":true,"screens":[{"id":"tv-sov","name":"Sovn","plays":["video"],"online":false}]}
    """

    /// Waits for something the store started on its own, the way `InstagramTests` does.
    private func waitUntil(timeout: TimeInterval = 5, _ condition: @MainActor () -> Bool) async {
        let stop = Date().addingTimeInterval(timeout)
        while !condition(), Date() < stop { try? await Task.sleep(nanoseconds: 10_000_000) }
    }

    private func makeStore(_ reply: @escaping (URLRequest) -> StubURLProtocol.Reply = { _ in .init(body: PlayOnTvTests.listing) }) -> ScreensStore {
        StubURLProtocol.handler = reply
        return ScreensStore(api: { ScreensAPI(client: StubURLProtocol.makeClient()) })
    }

    private func body(of request: URLRequest) -> [String: Any] {
        (try? JSONSerialization.jsonObject(with: request.httpBody ?? Data())) as? [String: Any] ?? [:]
    }

    /// The fields of the last play request that went out, so a test can say which ones were left out.
    private func sentFields() -> [String: Any] {
        guard let request = StubURLProtocol.requests.last(where: { $0.httpMethod == "POST" }) else {
            XCTFail("no play request went out")
            return [:]
        }
        return body(of: request)
    }

    // MARK: The list

    func testTheScreenListIsReadAndNormalised() async {
        let store = makeStore()
        let screens = await store.load()
        // The record without an id is not a screen, and the list is kept in the order the gateway gave it;
        // the awake-first order is the picker's, made where the picker reads the list.
        XCTAssertEqual(screens.map(\.id), ["tv-stue", "tv-sov", "tv-ny"])
        XCTAssertEqual(screens[0], CastScreen(id: "tv-stue", name: "Stue", icon: "tv", plays: [.video, .photo], online: true))
        // A name it does not have is its id, and a kind the contract does not know is not a kind.
        XCTAssertEqual(screens[1], CastScreen(id: "tv-sov", name: "Sovn", icon: nil, plays: [.video], online: false))
        XCTAssertEqual(screens[2], CastScreen(id: "tv-ny", name: "tv-ny", icon: "speaker", plays: [.photo], online: true))
        // Only `online: true` is awake: a word that is missing, quoted or false is all asleep.
        XCTAssertFalse(screens[1].online)
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/screens").map(\.httpMethod), ["GET"])
    }

    func testAListWithNothingAwakeIsStillAList() async {
        let store = makeStore { _ in .init(body: #"{"screens":[{"id":"a","plays":["video"]}]}"#) }
        let screens = await store.load()
        XCTAssertEqual(screens.count, 1)
        XCTAssertFalse(store.awake(for: .video))
        // The button is shown, because there is a screen, and there is nothing to press.
        XCTAssertTrue(store.available(for: .video))
    }

    func testAListingThatIsNotAListingIsNoScreens() async {
        // A body the contract does not speak is no screens, and a read that could not be made keeps what
        // the app knew.
        let store = makeStore { _ in .init(body: #"{"screens":"later"}"#) }
        let empty = await store.load()
        XCTAssertTrue(empty.isEmpty)
        StubURLProtocol.handler = { _ in .init(status: 500, body: "<html>gateway</html>") }
        let stillEmpty = await store.load(refresh: true)
        XCTAssertTrue(stillEmpty.isEmpty)
        StubURLProtocol.handler = { _ in .init(body: Self.listing) }
        let read = await store.load(refresh: true)
        XCTAssertEqual(read.count, 3)
        StubURLProtocol.handler = { _ in .init(status: 503, body: "{}") }
        let kept = await store.load(refresh: true)
        XCTAssertEqual(kept.count, 3, "a read that fails keeps the screens it knew")
    }

    func testTheListIsReadOnceAndAFailedReadIsRemembered() async {
        let store = makeStore { _ in .init(status: 404, body: #"{"error":"no_route"}"#) }
        let empty = await store.load()
        XCTAssertTrue(empty.isEmpty)
        _ = await store.load()
        XCTAssertEqual(StubURLProtocol.requests.count, 1, "a house with no route is not asked on every card")
        // A refresh (the app coming back to the front) still re-reads, so a TV that woke up is found.
        StubURLProtocol.handler = { _ in .init(body: Self.listing) }
        let refreshed = await store.load(refresh: true)
        XCTAssertEqual(refreshed.count, 3)
        // And that answer is kept for the next card, until something asks to read again.
        let kept = await store.load()
        XCTAssertEqual(kept.count, 3)
        XCTAssertEqual(StubURLProtocol.requests.count, 2)
    }

    func testButtonsMountingTogetherAskOnce() async {
        // The Theater's thirty cards mount together and the answer is withheld: one request serves them.
        let store = makeStore { request in
            request.url?.path == "/v1/screens" ? .init(body: Self.listing, hold: "listing") : .init()
        }
        async let first = store.load()
        async let second = store.load()
        StubURLProtocol.releaseGate("listing")
        let (a, b) = await (first, second)
        XCTAssertEqual(a.map(\.id), b.map(\.id))
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/screens").count, 1)
    }

    // MARK: The request

    func testThePlayRequestNamesTheItemAndNothingElse() async throws {
        let store = makeStore { request in
            request.httpMethod == "POST" ? .init(body: #"{"ok":true,"state":"playing","item":"f-1"}"#) : .init(body: Self.listing)
        }
        let screens = await store.load()
        let result = await store.play(on: screens[0], CastRequest(kind: .video, item: "f-1", scope: .films))
        XCTAssertEqual(result, .cast(state: .playing, item: "f-1"))

        let sent = try XCTUnwrap(StubURLProtocol.requests.last(where: { $0.httpMethod == "POST" }))
        // An id is a path segment and nothing else: a slash or a space cannot walk out of it.
        XCTAssertEqual(sent.url?.absoluteString, "https://example.test/v1/screens/tv-stue/play")
        XCTAssertEqual(Set(body(of: sent).keys), ["kind", "item", "scope"])
        XCTAssertEqual(body(of: sent)["item"] as? String, "f-1")
        XCTAssertEqual(sent.value(forHTTPHeaderField: "Content-Type"), "application/json")
        XCTAssertNotNil(sent.value(forHTTPHeaderField: "Authorization"), "the app's own auth, as every other call")
    }

    func testTheOptionalFieldsComeOnlyWhenTheOwnerGaveThem() async {
        // The gateway refuses a body with a field it does not know, and an empty album is no album.
        let api = ScreensAPI(client: StubURLProtocol.makeClient())
        StubURLProtocol.handler = { _ in .init(body: #"{"ok":true}"#) }
        await api.play(id: "tv", CastRequest(kind: .photo, item: "p-9", scope: .gallery))
        XCTAssertEqual(Set(sentFields().keys), ["kind", "item", "scope"])
        XCTAssertEqual(sentFields()["kind"] as? String, "photo")
        XCTAssertEqual(sentFields()["scope"] as? String, "gallery")

        await api.play(id: "tv", CastRequest(kind: .video, item: "f-1", scope: .films, album: "a-1", positionMs: 95_000))
        XCTAssertEqual(Set(sentFields().keys), ["kind", "item", "scope", "album", "positionMs"])
        XCTAssertEqual(sentFields()["album"] as? String, "a-1")
        XCTAssertEqual(sentFields()["positionMs"] as? Int, 95_000)

        // A position of zero is the start, which is a word the screen has to hear.
        await api.play(id: "tv", CastRequest(kind: .video, item: "f-1", scope: .films, positionMs: 0))
        XCTAssertEqual(sentFields()["positionMs"] as? Int, 0)
    }

    func testTheIdIsEncodedIntoTheRoute() async {
        let api = ScreensAPI(client: StubURLProtocol.makeClient())
        StubURLProtocol.handler = { _ in .init(body: "{}") }
        await api.play(id: "tv stue/1", CastRequest(kind: .video, item: "f-1", scope: .films))
        XCTAssertEqual(StubURLProtocol.requests.last?.url?.absoluteString, "https://example.test/v1/screens/tv%20stue%2F1/play")
    }

    // MARK: The answers

    func testEveryAnswerAndRefusalOfTheContract() {
        let answers: [(status: Int, body: String, result: CastResult, notice: CastNotice)] = [
            // The screen took it: the two states the contract names.
            (200, #"{"ok":true,"state":"playing","item":"f-1"}"#, .cast(state: .playing, item: "f-1"), .playing(name: "Stue")),
            (200, #"{"ok":true,"state":"opening"}"#, .cast(state: .opening, item: "f-1"), .opening(name: "Stue")),
            (201, #"{"ok":true,"state":"opening","item":"f-2"}"#, .cast(state: .opening, item: "f-2"), .opening(name: "Stue")),
            // Not a cast, whatever the status said: the word `ok`, and only that word, is.
            (200, "{}", .refused(.screenUnreachable, message: ""), .unreachable),
            (200, #"{"ok":"true","state":"playing"}"#, .refused(.screenUnreachable, message: ""), .unreachable),
            (200, #"<html>502 Bad Gateway</html>"#, .refused(.screenUnreachable, message: ""), .unreachable),
            // The refusals, each in the owner's words.
            (400, #"{"ok":false,"error":"bad_request","message":"no such scope"}"#, .refused(.badRequest, message: "no such scope"), .badRequest),
            (404, #"{"ok":false,"error":"not_found","message":"gone"}"#, .refused(.notFound, message: "gone"), .notFound),
            (409, #"{"ok":false,"error":"busy","message":"playing something else"}"#, .refused(.busy, message: "playing something else"), .busy),
            (415, #"{"ok":false,"error":"unsupported","message":"no mkv"}"#, .refused(.unsupported, message: "no mkv"), .unsupported),
            (502, #"{"ok":false,"error":"screen_unreachable","message":"the screen is not answering"}"#, .refused(.screenUnreachable, message: "the screen is not answering"), .unreachable),
            // A screen that refuses without naming itself: the status is the contract's own word.
            (409, #"{"message":"wait"}"#, .refused(.busy, message: "wait"), .busy),
            (415, #"{"message":"wait"}"#, .refused(.unsupported, message: "wait"), .unsupported),
            // The gateway's "that id is not a screen" reads as one that did not answer, and it says the
            // list the button was built from is out of date (see the test of that name below).
            (404, #"{"ok":false,"error":"not_a_screen"}"#, .refused(.notAScreen, message: ""), .unreachable),
            // Only the screen's own `not_found` may say the item is missing: a 404 that names no code of
            // the contract is not an answer from a screen at all.
            (404, "not found", .refused(.screenUnreachable, message: ""), .unreachable),
            (404, #"{"error":{"code":"not_found"}}"#, .refused(.notFound, message: ""), .notFound),
            (500, #"{"ok":false,"code":"unsupported"}"#, .refused(.unsupported, message: ""), .unsupported),
        ]
        for answer in answers {
            let result = ScreensAPI.outcome(status: answer.status, body: Data(answer.body.utf8), asked: "f-1")
            XCTAssertEqual(result, answer.result, "HTTP \(answer.status) \(answer.body)")
            XCTAssertEqual(CastNotice(result, name: "Stue"), answer.notice, "the line for HTTP \(answer.status) \(answer.body)")
        }
    }

    func testARequestThatNeverReachedTheServerIsNoAnswer() async {
        let api = ScreensAPI(client: StubURLProtocol.makeClient())
        StubURLProtocol.handler = { _ in .init(error: URLError(.cannotConnectToHost)) }
        let result = await api.play(id: "tv", CastRequest(kind: .video, item: "f-1", scope: .films))
        if case .cast = result { XCTFail("nothing reached the screen, so nothing is playing: \(result)") }
        XCTAssertEqual(CastNotice(result, name: "Stue"), .unreachable)
    }

    /// A screen the owner uninstalled is still in the list a button was built from, and the gateway says so
    /// with `not_a_screen`. The line comes as soon as the screen answered and the list is read again behind it
    /// (screens.ts:262), so the row drops out by itself instead of when the app next comes to the front. The
    /// two reads answer with different listings, which is what lets this test see a row go away: an answer of
    /// `not_a_screen` against a list that never changes could not (N8), and a `play` that waited for the
    /// second read would leave `playing.isDone` false while that read is held.
    func testAScreenThatIsGoneDropsOutOfTheListBehindItsLine() async throws {
        let store = makeStore { request in
            switch request.url?.path {
            case "/v1/screens":
                return StubURLProtocol.requests(toPath: "/v1/screens").count > 1
                    ? .init(body: Self.listingWithoutStue, hold: "again")
                    : .init(body: Self.listing)
            case "/v1/screens/tv-stue/play":
                return .init(status: 404, body: #"{"ok":false,"error":"not_a_screen"}"#)
            default: return .init(status: 404, body: "{}")
            }
        }
        let screens = await store.load()
        let stale = try XCTUnwrap(screens.first { $0.id == "tv-stue" })
        let playing = Task { await store.play(on: stale, CastRequest(kind: .video, item: "f-1", scope: .films)) }
        await waitUntil { StubURLProtocol.requests(toPath: "/v1/screens").count == 2 }
        XCTAssertTrue(playing.isDone, "the answer is handed back while the read behind it is still out")
        let answer = await playing.value
        XCTAssertEqual(answer, .refused(.notAScreen, message: ""))
        XCTAssertEqual(CastNotice(answer, name: "Stue"), .unreachable, "the owner reads one line")
        // The read is held, so the old list still stands at this moment: the line did not wait for it.
        XCTAssertEqual(store.screens.map(\.id), ["tv-stue", "tv-sov", "tv-ny"])

        StubURLProtocol.releaseGate("again")
        _ = await store.load()
        XCTAssertEqual(store.screens.map(\.id), ["tv-sov"], "the row of the screen that is gone goes by itself")
    }

    func testTheMinuteAndTheAlbumTravelWithTheItem() async {
        // The minute is the player's own, read when the owner presses: the screen takes the film over from
        // there, so nobody watches the same minute twice.
        let store = makeStore { request in
            request.httpMethod == "POST" ? .init(body: #"{"ok":true,"state":"playing"}"#) : .init(body: Self.listing)
        }
        let screens = await store.load()
        let result = await store.play(on: screens[0], CastRequest(kind: .video, item: "f-1", scope: .films, album: "a-1", positionMs: 125_000))
        XCTAssertEqual(result, .cast(state: .playing, item: "f-1"))
        XCTAssertEqual(sentFields()["positionMs"] as? Int, 125_000)
        XCTAssertEqual(sentFields()["album"] as? String, "a-1")
    }

    // MARK: The mount

    /// The two questions a screen asks when it shows a "Play on TV" button, answered from the item and the
    /// state and never from the visible button: `ScreensReader`, on the body of the screen that owns the
    /// button, asks the first, and the button renders on the answer to the second. The first body of this
    /// change asked the first *inside* the guard of the second — `asked != nil` and
    /// `store.available(for: asked.kind)` — and nothing is available before the list is read, so the read
    /// never ran: `XCTAssertTrue(store.mustRead(for: film))` below is the line that fails there, while the
    /// matching `XCTAssertFalse(store.shows(for: film))` says the button is still hidden at that moment.
    func testAMountWithSomethingToCastAsksBeforeAnyButtonCanShow() async {
        let store = makeStore()
        let film = CastRequest(kind: .video, item: "f-1", scope: .films)
        XCTAssertTrue(store.mustRead(for: film), "a card mounting with a film asks for the list")
        XCTAssertFalse(store.shows(for: film), "…and its button is shown only when the answer comes")
        _ = await store.load()
        XCTAssertTrue(store.shows(for: film))
        XCTAssertFalse(store.mustRead(for: film), "a known list is not read again: thirty cards, one request")
        XCTAssertTrue(store.mustRead(for: film, foreground: true), "coming back to the app reads again")

        // Nothing to cast (the Drive, a chat file): no read and no button, whatever the house has.
        XCTAssertFalse(store.mustRead(for: nil))
        XCTAssertFalse(store.shows(for: nil))

        // A house with no route is asked once and then remembered, until something asks to read again.
        let cold = makeStore { _ in .init(status: 404, body: #"{"error":"no_route"}"#) }
        XCTAssertTrue(cold.mustRead(for: film))
        _ = await cold.load()
        XCTAssertFalse(cold.mustRead(for: film), "a request that cannot succeed is not carried into every card")
        XCTAssertFalse(cold.shows(for: film))
        XCTAssertTrue(cold.mustRead(for: film, foreground: true), "a TV that woke up is found on returning")
    }

    // MARK: The press

    /// Whether a press would be taken, as the button asks it before it starts anything: a screen that is
    /// off and an item that is not there are nothing to send, and a press already out is not a second one.
    /// The web's `playOn` opens the same way (`!base || !screen.online || busy()`, screens.ts:258) and sets
    /// its busy flag before the await, so a thumb that bounces twice on a row sends one request. The button
    /// cannot be hosted or tapped in this target, so the guard is the rule's own function (S6).
    func testAPressIsTakenOnceAtATime() {
        let awake = CastScreen(id: "tv", name: "TV", icon: nil, plays: [.video], online: true)
        let off = CastScreen(id: "tv", name: "TV", icon: nil, plays: [.video], online: false)
        let film = CastRequest(kind: .video, item: "f-1", scope: .films)
        XCTAssertTrue(PlayOnTvButton.canPress(screen: awake, busy: false, item: film))
        XCTAssertFalse(PlayOnTvButton.canPress(screen: awake, busy: true, item: film), "the second press of a bounce does nothing")
        XCTAssertFalse(PlayOnTvButton.canPress(screen: off, busy: false, item: film), "a screen that is off is not asked")
        XCTAssertFalse(PlayOnTvButton.canPress(screen: awake, busy: false, item: nil), "nothing to cast, nothing to send")
    }

    func testThePlayersMinuteGoesOnlyWhenThereIsOne() {
        // The web sends a minute only when the phone is past the start (Media.tsx:200, screens.ts:151):
        // a film at 0:00 plays from the position the screen kept for it, not from the beginning the phone
        // happens to sit at, and a minute that rounds away is no minute either.
        XCTAssertNil(MediaPlayer.castPosition(seconds: 0), "at the start nothing is sent")
        XCTAssertNil(MediaPlayer.castPosition(seconds: -30), "a position that has not arrived is no position")
        XCTAssertNil(MediaPlayer.castPosition(seconds: 0.0004), "under a millisecond is still the start")
        XCTAssertEqual(MediaPlayer.castPosition(seconds: 1.5), 1_500)
        XCTAssertEqual(MediaPlayer.castPosition(seconds: 95.0), 95_000)
    }

    func testTheRequestIsBuiltWithinTheContract() async {
        // The bounds sit where the request is built, so no caller can send what the gateway refuses: an
        // album the owner did not name is no album, and a minute is never before the start (screens.ts:150).
        let api = ScreensAPI(client: StubURLProtocol.makeClient())
        StubURLProtocol.handler = { _ in .init(body: #"{"ok":true,"state":"playing"}"#) }
        await api.play(id: "tv", CastRequest(kind: .video, item: "f-1", scope: .films, album: "", positionMs: -5_000))
        XCTAssertEqual(Set(sentFields().keys), ["kind", "item", "scope", "positionMs"], "no empty album goes out")
        XCTAssertEqual(sentFields()["positionMs"] as? Int, 0, "a minute before the start is the start")
    }

    // MARK: The show and hide rule

    func testTheButtonIsShownWhereAScreenCouldPlayThis() async {
        let store = makeStore()
        _ = await store.load()
        // A screen for this kind: the button. None: not shown at all, not greyed out.
        XCTAssertTrue(store.available(for: .video))
        XCTAssertTrue(store.available(for: .photo))
        XCTAssertEqual(store.playableScreens(for: .photo).map(\.id), ["tv-stue", "tv-ny"])
        // Nothing to cast (no item yet): no button, whatever the house has.
        XCTAssertFalse(store.available(for: nil))

        let oneKind = makeStore { _ in .init(body: #"{"screens":[{"id":"a","name":"A","plays":["photo"],"online":true}]}"#) }
        _ = await oneKind.load()
        XCTAssertTrue(oneKind.available(for: .photo))
        XCTAssertFalse(oneKind.available(for: .video), "a photo screen does not play films")
    }

    func testOneScreenPlaysAtOnceAndMoreGiveAPicker() async {
        let two = makeStore()
        _ = await two.load()
        // The video screens: the living room awake, the bedroom asleep → a list of two to pick from.
        XCTAssertEqual(two.playableScreens(for: .video).map(\.id), ["tv-stue", "tv-sov"])
        XCTAssertNil(two.onlyScreen(for: .video))
        XCTAssertTrue(two.awake(for: .video))

        let one = makeStore { _ in .init(body: #"{"screens":[{"id":"a","name":"A","plays":["video"],"online":true}]}"#) }
        _ = await one.load()
        XCTAssertEqual(one.onlyScreen(for: .video)?.id, "a")

        // One screen, asleep: still its one row, where its name can be read, and it cannot be pressed.
        let asleep = makeStore { _ in .init(body: #"{"screens":[{"id":"a","name":"A","plays":["video"],"online":false}]}"#) }
        _ = await asleep.load()
        XCTAssertEqual(asleep.onlyScreen(for: .video)?.id, "a")
        XCTAssertEqual(asleep.onlyScreen(for: .video)?.online, false)
        XCTAssertFalse(asleep.awake(for: .video))
        XCTAssertTrue(asleep.available(for: .video))
    }

    func testTheAwakeScreenComesFirstInThePicker() async {
        let store = makeStore { _ in
            .init(body: #"{"screens":[{"id":"off","name":"Off","plays":["video"],"online":false},{"id":"on","name":"On","plays":["video"],"online":false},{"id":"up","name":"Up","plays":["video"],"online":true}]}"#)
        }
        _ = await store.load()
        XCTAssertEqual(store.playableScreens(for: .video).map(\.name), ["Up", "Off", "On"])
    }

    func testThePlayerCastsAVideoWhoseLibraryItKnows() throws {
        let film = try Fixtures.decode(MediaItem.self, #"{"id":"f-1","kind":"video","title":"Film","duration_ms":60000}"#)
        let song = try Fixtures.decode(MediaItem.self, #"{"id":"a-1","kind":"audio","title":"Song"}"#)
        let films = CastSource(scope: .films, album: "folder-1")
        XCTAssertEqual(films.request(for: film), CastRequest(kind: .video, item: "f-1", scope: .films, album: "folder-1"))
        // A song is not what this button is for, and a queue whose library is not known (the Drive, a
        // chat file) has no source at all: the player then shows no button.
        XCTAssertNil(films.request(for: song))
        let none: CastSource? = nil
        XCTAssertNil(none?.request(for: film))
        // The Gallery's photos, in the album being browsed.
        XCTAssertEqual(CastSource(scope: .gallery, album: "album-7").request(for: film),
                       CastRequest(kind: .video, item: "f-1", scope: .gallery, album: "album-7"))
    }

    func testTheGalleryIsCastableAndTheDriveIsNot() {
        let silent: () -> GalleryAPI = { fatalError("no network in this test") }
        // The gateway's table knows `films` and `gallery`, and no other library.
        XCTAssertEqual(GalleryStore(api: silent, scope: "gallery").castScope, .gallery)
        XCTAssertNil(GalleryStore(api: silent, scope: "drive").castScope)
        XCTAssertNil(GalleryStore(api: silent).castScope)
        let gallery = GalleryStore(api: silent, scope: "gallery")
        gallery.filter.album = "album-7"
        XCTAssertEqual(gallery.castAlbum, "album-7")
    }
}
