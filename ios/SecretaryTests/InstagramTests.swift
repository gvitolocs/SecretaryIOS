import UIKit
import XCTest
@testable import Secretary

@MainActor
final class InstagramTests: XCTestCase {
    override func setUp() {
        // Signed plugin pictures are fetched by `SignedImageLoader`'s own session: registered here as well, so a tile
        // or a video link can be answered (and refused) like any other call.
        URLProtocol.registerClass(StubURLProtocol.self)
        StubURLProtocol.requests = []
        StubURLProtocol.handler = nil
        StubURLProtocol.resetGates()
    }
    override func tearDown() {
        URLProtocol.unregisterClass(StubURLProtocol.self)
        StubURLProtocol.handler = nil
        StubURLProtocol.resetGates()
    }

    func testProfileBundleAndTolerantFields() throws {
        let answer = try Fixtures.decode(IgEnvelope<IgProfileBundle>.self, """
        {"ok":true,"data":{"profile":{"username":"natgeo","fullName":"National Geographic",
        "biography":"Explore","picUrl":"/v1/instagram/s/9/x/avatar","profileUrl":"https://www.instagram.com/natgeo/",
        "mediaCount":30000,"followerCount":268000000,"followingCount":100,"isPrivate":false,
        "hasStories":true,"isVerified":true,"userId":12345,"externalUrl":null},
        "posts":{"items":[{"id":123,"kind":"image","url":"/v1/instagram/s/9/x/p1","thumbUrl":null,
        "takenAt":1700000000,"caption":"caption p1","likeCount":12,"commentCount":3}],"nextCursor":"A+B/c="},
        "highlights":[{"id":"highlight:1","title":"Best of","coverUrl":null,"mediaCount":null}]}}
        """)
        XCTAssertEqual(answer.data.profile.userId, "12345")
        XCTAssertEqual(answer.data.profile.followerCount, 268_000_000)
        XCTAssertTrue(answer.data.profile.isVerified)
        XCTAssertEqual(answer.data.posts.items.first?.id, "123")
        XCTAssertEqual(answer.data.posts.nextCursor, "A+B/c=")
        XCTAssertNil(answer.data.highlights.first?.mediaCount)
        let sparse = try Fixtures.decode(IgProfileBundle.self, #"{"profile":{"username":"nasa","fullName":12,"isPrivate":"unknown"},"posts":null,"highlights":null}"#)
        XCTAssertEqual(sparse.profile.username, "nasa")
        XCTAssertEqual(sparse.profile.fullName, "")
        XCTAssertFalse(sparse.profile.isPrivate)
        XCTAssertEqual(sparse.posts, IgPage())
        XCTAssertTrue(sparse.highlights.isEmpty)
    }
    func testPagesCarouselsAndArchive() throws {
        let page = try Fixtures.decode(IgPage.self, """
        {"items":[{"id":"c1","kind":"carousel","url":"/v1/instagram/s/9/x/c0","thumbUrl":null,
        "takenAt":null,"children":[{"id":1,"kind":"image","url":"/v1/instagram/s/9/x/c0","thumbUrl":null},
        {"id":"c1_1","kind":"video","url":"/v1/instagram/s/9/x/c1"}]}],"nextCursor":null,"exhausted":true}
        """)
        XCTAssertTrue(page.exhausted)
        XCTAssertNil(page.nextCursor)
        XCTAssertEqual(page.items[0].children.map(\.id), ["1", "c1_1"])
        XCTAssertEqual(page.items[0].children[1].kind, "video")
        XCTAssertNil(page.items[0].takenAt)
        let archive = try Fixtures.decode(IgPage.self, #"{"items":[{"id":"a1","mediaId":"itm_1","kind":"image","url":"/v1/instagram/a/9/x/itm_1","thumbUrl":"/v1/media/items/itm_1/thumb?size=256","savedAt":1700000000,"auto":true}],"nextCursor":"30"}"#)
        XCTAssertEqual(archive.items[0].url, "/v1/instagram/a/9/x/itm_1")
        XCTAssertEqual(archive.nextCursor, "30")
        XCTAssertFalse(archive.exhausted)
    }
    func testWatchSettingsBadgesRecentAndSaveResults() throws {
        let watched = try Fixtures.decode([IgWatch].self, #"[{"username":"natgeo","autoSave":false,"lastCheck":null,"newStories":2,"newPosts":1,"private":null},{"username":"nasa"}]"#)
        XCTAssertFalse(watched[0].autoSave)
        XCTAssertNil(watched[0].isPrivate)
        XCTAssertNil(watched[1].nextCheck)
        XCTAssertTrue(watched[1].autoSave)
        XCTAssertFalse(watched[1].gone)
        let settings = try Fixtures.decode(IgWatchSettings.self, #"{"intervalHours":12,"defaultHours":23,"jitterMinutes":30,"choices":[6,12,23]}"#)
        XCTAssertEqual(settings.intervalHours, 12)
        XCTAssertEqual(settings.choices, [6, 12, 23])
        let badges = try Fixtures.decode(IgBadges.self, #"{"total":3,"accounts":{"natgeo":3}}"#)
        XCTAssertEqual(badges.accounts["natgeo"], 3)
        let recent = try Fixtures.decode(IgList<IgRecent>.self, #"{"items":[{"username":"nasa","fullName":"NASA","isVerified":true,"picUrl":null,"openedAt":1}]}"#)
        XCTAssertEqual(recent.items[0].openedAt, 1)
        let result = try Fixtures.decode(IgSaveResult.self, #"{"saved":[{"index":0,"itemId":123,"duplicate":true}],"failed":[{"index":1,"error":"expired"}]}"#)
        XCTAssertEqual(result.saved[0].itemId, "123")
        XCTAssertTrue(result.saved[0].duplicate)
        XCTAssertEqual(result.failed[0].error, "expired")
        XCTAssertEqual(try Fixtures.decode(IgSaveResult.self, "{}"), IgSaveResult())
        XCTAssertThrowsError(try Fixtures.decode(IgEnvelope<IgPage>.self, #"{"ok":false,"data":{}}"#))
    }
    func testSearchParsing() {
        for input in ["@natgeo", "natgeo", " NATGEO ", "https://www.instagram.com/natgeo/", "instagram.com/natgeo/"] {
            XCTAssertEqual(InstagramText.parse(input), .profile("natgeo"), input)
        }
        XCTAssertEqual(InstagramText.parse("instagram.com/p/abc/"), .resolve("https://instagram.com/p/abc/", username: nil))
        XCTAssertEqual(InstagramText.parse("https://www.instagram.com/natgeo/reel/abc/?x=1"), .resolve("https://www.instagram.com/natgeo/reel/abc/?x=1", username: "natgeo"))
        for input in ["", "not a username", "https://example.com/natgeo", "instagram.com/accounts/", "https://instagram.com.evil.test/p/abc/", "@bad-name", "instagram.com/p/", String(repeating: "a", count: 31)] {
            XCTAssertNil(InstagramText.parse(input), input)
        }
        XCTAssertTrue(InstagramText.validUsername("na.t_geo"))
        XCTAssertFalse(InstagramText.validUsername("a/b"))
        XCTAssertEqual(InstagramText.profileLink("natgeo")?.absoluteString, "https://www.instagram.com/natgeo/")
        XCTAssertNil(InstagramText.profileLink("a/b"))
    }
    func testMonthChipsUseViewersZoneAndSkipUndatedItems() throws {
        let utc = try XCTUnwrap(TimeZone(secondsFromGMT: 0))
        let west = try XCTUnwrap(TimeZone(secondsFromGMT: -3600))
        let locale = Locale(identifier: "en_US_POSIX")
        let date = try XCTUnwrap(ISO8601DateFormatter().date(from: "2026-11-01T00:30:00Z"))
        let items = [IgItem(id: "1", takenAt: date.timeIntervalSince1970), IgItem(id: "2"),
                     IgItem(id: "3", takenAt: date.timeIntervalSince1970 - 3600),
                     IgItem(id: "4", takenAt: date.timeIntervalSince1970 - 7200)]
        let formatter = DateFormatter()
        formatter.locale = locale; formatter.calendar = Calendar(identifier: .gregorian); formatter.timeZone = utc
        formatter.setLocalizedDateFormatFromTemplate("MMM yyyy")
        let chips = InstagramText.monthChips(items, timeZone: utc, locale: locale)
        XCTAssertEqual(chips, [formatter.string(from: date), nil, formatter.string(from: date.addingTimeInterval(-3600)), nil])
        formatter.timeZone = west
        XCTAssertEqual(InstagramText.monthChips(items, timeZone: west, locale: locale), [formatter.string(from: date), nil, nil, nil])
        XCTAssertEqual(items.map(\.id), ["1", "2", "3", "4"])
        XCTAssertEqual(InstagramText.monthChips([IgItem(takenAt: .infinity)], timeZone: utc, locale: locale), [nil])
    }
    func testCompactCounts() {
        let locale = Locale(identifier: "en_US_POSIX")
        for (count, expected) in [(0, "0"), (1234, "1234"), (12500, "12.5K"), (268000000, "268M"), (1500000000, "1.5B"), (-12500, "-12.5K")] {
            XCTAssertEqual(InstagramText.compact(count, locale: locale), expected)
        }
        XCTAssertEqual(InstagramText.compact(12500, locale: Locale(identifier: "da_DK")), "12,5K")
    }
    func testANextPageWhileTheViewerIsOpenKeepsTheSelectedSlide() throws {
        let first = (0..<12).map { IgItem(id: "p\($0)", url: "u\($0)") }
        let selected = IgSlide.startID(first, itemIndex: 4)
        XCTAssertEqual(IgSlide.index(of: selected, in: IgSlide.slides(first)), 4)
        // The next page lands (with one item again that the store drops as a duplicate).
        let more = first + (12..<24).map { IgItem(id: "p\($0)", url: "u\($0)") }
        XCTAssertEqual(IgSlide.index(of: selected, in: IgSlide.slides(more)), 4)
        XCTAssertEqual(IgSlide.slides(more)[4].item.id, "p4")
        // Even items before it (a refresh with a new story first) keep the viewer on the same item.
        let refreshed = [IgItem(id: "new", url: "n")] + more
        let moved = try XCTUnwrap(IgSlide.index(of: selected, in: IgSlide.slides(refreshed)))
        XCTAssertEqual(IgSlide.slides(refreshed)[moved].item.id, "p4")
        // A carousel's frames keep their own ids, so the frame on screen stays too.
        let carousel = IgItem(id: "c", kind: "carousel", url: "c0", children: [IgChild(id: "a", kind: "image", url: "a"), IgChild(id: "b", kind: "image", url: "b")])
        let frame = IgSlide.slides([carousel])[1].id
        XCTAssertEqual(IgSlide.index(of: frame, in: IgSlide.slides([IgItem(id: "x", url: "x"), carousel])), 2)
    }
    func testCarouselSlidesAndSavePayloads() throws {
        let item = IgItem(id: "c", kind: "carousel", url: "first", takenAt: 5, caption: "caption", children: [
            IgChild(id: "a", kind: "image", url: "image"), IgChild(id: "b", kind: "video", url: "video")])
        let slides = IgSlide.slides([item, IgItem(id: "after", kind: "video", url: "end")])
        XCTAssertEqual(slides.map(\.child.url), ["image", "video", "end"])
        XCTAssertEqual(slides.map(\.frames), [2, 2, 1])
        XCTAssertEqual(slides.map(\.frame), [0, 1, 0])
        XCTAssertEqual(IgSlide.startIndex([item, IgItem(id: "after")], itemIndex: 1), 2)
        XCTAssertEqual(IgSlide.startIndex([item], itemIndex: -1), 0)
        XCTAssertEqual(InstagramText.saveItems(item, username: "natgeo").map(\.kind), ["image", "video"])
        let one = InstagramText.saveItems(item, username: "natgeo", child: item.children[1])
        XCTAssertEqual(one, [IgSaveItem(url: "video", kind: "video", username: "natgeo", takenAt: 5, caption: "caption")])
        XCTAssertEqual(InstagramText.saveItems(IgItem(id: "x", kind: "carousel", url: "first"), username: "nasa")[0].kind, "image")
        let body = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(one)) as? [[String: Any]])
        XCTAssertEqual(body[0]["username"] as? String, "natgeo")
        XCTAssertEqual(body[0]["takenAt"] as? Double, 5)
    }
    func testPathAndQueryEncoding() {
        XCTAssertEqual(InstagramAPI.segment("a/b c"), "a%2Fb%20c")
        XCTAssertEqual(InstagramAPI.segment("na.t_geo"), "na.t_geo")
        XCTAssertTrue(InstagramAPI.cursorQuery(nil).isEmpty)
        XCTAssertTrue(InstagramAPI.cursorQuery("").isEmpty)
        XCTAssertEqual(InstagramAPI.cursorQuery("A+B/c="), [URLQueryItem(name: "cursor", value: "A+B/c=")])
    }
    func testAPIRoutesUnwrapAndEncodeQueries() async throws {
        StubURLProtocol.handler = { request in
            let path = request.url!.path
            if path.hasSuffix("/recent") || path.hasSuffix("/highlights/natgeo") { return .init(body: #"{"ok":true,"data":{"items":[]}}"#) }
            if path.hasSuffix("/save") { return .init(body: #"{"ok":true,"data":{"saved":[{"index":0,"itemId":"itm_1","duplicate":false}],"failed":[]}}"#) }
            if path.hasSuffix("/watch/natgeo") {
                if request.httpMethod == "DELETE" { return .init(body: #"{"ok":true,"data":{"removed":true}}"#) }
                return .init(body: #"{"ok":true,"data":{"username":"natgeo","autoSave":false}}"#)
            }
            if path.hasSuffix("/watch-settings") { return .init(body: #"{"ok":true,"data":{"intervalHours":12}}"#) }
            return .init(body: #"{"ok":true,"data":{"items":[],"nextCursor":null}}"#)
        }
        let api = InstagramAPI(client: StubURLProtocol.makeClient())
        _ = try await api.page(.posts, username: "na.t_geo", cursor: "A+B/c=")
        _ = try await api.page(.reels, username: "natgeo")
        _ = try await api.page(.stories, username: "natgeo")
        _ = try await api.page(.archive, username: "natgeo", cursor: "30")
        _ = try await api.highlights("natgeo")
        _ = try await api.highlightItems("highlight:1", cursor: "x y")
        _ = try await api.resolve("https://www.instagram.com/p/abc/?x=1&y=2")
        _ = try await api.recent()
        let watched = try await api.watch("natgeo", autoSave: false)
        XCTAssertFalse(watched.autoSave)
        try await api.unwatch("natgeo")
        let settings = try await api.setWatchSettings(12)
        XCTAssertEqual(settings.intervalHours, 12)
        let saved = try await api.save([IgSaveItem(url: "/v1/instagram/s/9/x/p1", kind: "image", username: "natgeo", takenAt: 5, caption: "caption")])
        XCTAssertEqual(saved.saved[0].itemId, "itm_1")
        let first = try XCTUnwrap(StubURLProtocol.requests.first?.url)
        XCTAssertEqual(first.path, "/v1/instagram/posts/na.t_geo")
        XCTAssertEqual(URLComponents(url: first, resolvingAgainstBaseURL: false)?.queryItems?.first?.value, "A+B/c=")
        let highlight = try XCTUnwrap(StubURLProtocol.requests.first { $0.url?.path == "/v1/instagram/highlights/items" }?.url)
        XCTAssertEqual(URLComponents(url: highlight, resolvingAgainstBaseURL: false)?.queryItems,
                       [URLQueryItem(name: "id", value: "highlight:1"), URLQueryItem(name: "cursor", value: "x y")])
        let put = try XCTUnwrap(StubURLProtocol.requests.first { $0.httpMethod == "PUT" && $0.url?.path == "/v1/instagram/watch/natgeo" })
        let putData = try XCTUnwrap(put.httpBody)
        let body = try XCTUnwrap(JSONSerialization.jsonObject(with: putData) as? [String: Any])
        XCTAssertEqual(body["autoSave"] as? Bool, false)
    }
    func testReadTimeoutAndRateLimitBody() async throws {
        StubURLProtocol.handler = { request in
            XCTAssertEqual(request.timeoutInterval, 60)
            XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer sec_test")
            return .init(status: 429, body: #"{"ok":false,"error":"rate_limited","retryAfter":12}"#)
        }
        let api = InstagramAPI(client: StubURLProtocol.makeClient())
        do { _ = try await api.profile("natgeo"); XCTFail("Expected 429") }
        catch let error as APIError {
            XCTAssertEqual(error, .rateLimited(code: "rate_limited", retryAfter: 12, message: ""))
            XCTAssertEqual(InstagramText.error(error), String(localized: "Instagram is busy, try again in \(12) s"))
        }
        XCTAssertEqual(InstagramText.error(.server(status: 404, code: "not_found", message: "")), String(localized: "No account with that name."))
        XCTAssertEqual(InstagramText.error(.timeout), APIError.timeout.userMessage)
    }
    func testStoreKeepsPagesOnFailureStopsExhaustedAndClearsBadge() async {
        var fail = false
        StubURLProtocol.handler = { request in
            let path = request.url!.path
            if path == "/v1/instagram/watch" { return .init(body: #"{"ok":true,"data":[{"username":"natgeo"}]}"#) }
            if path.hasSuffix("/opened") { return .init(body: #"{"ok":true,"data":{"total":0,"accounts":{}}}"#) }
            if path.hasSuffix("/badges") { return .init(body: #"{"ok":true,"data":{"total":3,"accounts":{"natgeo":3}}}"#) }
            if path.hasSuffix("/watch-settings") { return .init(body: #"{"ok":true,"data":{"intervalHours":12}}"#) }
            if path.hasSuffix("/profile/natgeo") { return .init(body: #"{"ok":true,"data":{"profile":{"username":"natgeo"},"posts":{"items":[{"id":"p1"}],"nextCursor":"next"}}}"#) }
            if fail { return .init(status: 502, body: #"{"ok":false,"error":"upstream_unavailable"}"#) }
            return .init(body: #"{"ok":true,"data":{"items":[{"id":"p1"}],"nextCursor":"ignored","exhausted":true}}"#)
        }
        let api = InstagramAPI(client: StubURLProtocol.makeClient())
        let store = InstagramStore(api: { api })
        await store.refreshWatching()
        XCTAssertEqual(store.badges.total, 3)
        await store.open("natgeo")
        XCTAssertEqual(store.badges.total, 0)
        XCTAssertTrue(StubURLProtocol.requests.contains { $0.url?.path.hasSuffix("/opened") == true })
        await store.load(.posts, username: "natgeo", more: true)
        XCTAssertEqual(store.pages["posts"]?.items.map(\.id), ["p1"])
        XCTAssertTrue(store.pages["posts"]?.exhausted == true)
        let count = StubURLProtocol.requests.count
        await store.load(.posts, username: "natgeo", more: true)
        XCTAssertEqual(StubURLProtocol.requests.count, count)
        fail = true
        await store.load(.posts, username: "natgeo", refresh: true)
        XCTAssertEqual(store.pages["posts"]?.items.map(\.id), ["p1"])
        XCTAssertNotNil(store.errors["posts"])
    }

    // MARK: - P1 fixes (LS-C025)

    /// (IGI-01) A `/badges` read that started before `open` must not put the counter back after it cleared it.
    func testOpenedBadgesBeatAnEarlierBadgesFetch() async throws {
        StubURLProtocol.handler = igRoutes([
            "GET /v1/instagram/watch": .init(body: igOK([["username": "natgeo"]])),
            "GET /v1/instagram/badges": .init(body: igOK(["total": 3, "accounts": ["natgeo": 3]]), hold: "badges"),
            "POST /v1/instagram/watch/natgeo/opened": .init(body: igOK(["total": 0, "accounts": [String: Int]()])),
        ])
        let store = makeStore()
        let stale = Task { await store.refreshWatching() }
        await waitUntil { !StubURLProtocol.requests(toPath: "/v1/instagram/badges").isEmpty }
        XCTAssertEqual(store.watched.map(\.username), ["natgeo"], "natgeo is watched")
        XCTAssertEqual(store.badges.total, 0, "the read that would say 3 has not answered yet")
        await store.open("natgeo")
        XCTAssertEqual(store.badges.total, 0, "`opened` writes the count the server just confirmed")
        StubURLProtocol.releaseGate("badges")
        await stale.value
        XCTAssertEqual(store.badges.total, 0, "the answer an earlier read was holding cannot bring the badge back")
        XCTAssertNotNil(store.entry("natgeo"), "and the watch list it read stands too")
    }

    /// (IGI-02) A watch list that was already on its way may not undo a watch/unwatch made while it was in flight.
    func testChangeWatchSurvivesAnEarlierWatchList() async throws {
        StubURLProtocol.handler = igRoutes([
            "GET /v1/instagram/watch": .init(body: igOK([["username": "natgeo"]])),
            "DELETE /v1/instagram/watch/natgeo": .init(body: igOK(["removed": true])),
        ])
        let store = makeStore()
        await store.refreshWatching()
        XCTAssertEqual(store.watched.map(\.username), ["natgeo"])
        // A second read goes out and stops half way, still carrying the old list.
        StubURLProtocol.handler = igRoutes([
            "GET /v1/instagram/watch": .init(body: igOK([["username": "natgeo"]]), hold: "watch"),
            "DELETE /v1/instagram/watch/natgeo": .init(body: igOK(["removed": true])),
        ])
        let stale = Task { await store.refreshWatching() }
        await waitUntil { StubURLProtocol.requests(toPath: "/v1/instagram/watch").count == 2 }
        await store.changeWatch("natgeo")
        XCTAssertFalse(store.watched.contains { $0.username == "natgeo" }, "unwatched at once")
        StubURLProtocol.releaseGate("watch")
        await stale.value
        XCTAssertFalse(store.watched.contains { $0.username == "natgeo" }, "the list on its way cannot put it back")
        // The other way round, with a list that does not know about a watch made just now.
        StubURLProtocol.handler = igRoutes([
            "GET /v1/instagram/watch": .init(body: igOK([String]()), hold: "watch2"),
            "PUT /v1/instagram/watch/nasa": .init(body: igOK(["username": "nasa", "autoSave": false])),
        ])
        let behind = Task { await store.refreshWatching() }
        await waitUntil { StubURLProtocol.requests(toPath: "/v1/instagram/watch").count == 3 }
        await store.changeWatch("nasa", autoSave: false)
        XCTAssertEqual(store.watched.map(\.username), ["nasa"], "watched at once")
        StubURLProtocol.releaseGate("watch2")
        await behind.value
        XCTAssertEqual(store.watched.map(\.username), ["nasa"], "and it stays watched")
    }

    /// (IGI-03) A load that is cancelled (or never answers) used to hold its tab's mutex: pressing the tab again did
    /// nothing and the grid stayed empty.
    func testSwitchingTabsWhileLoadingDoesNotStrandTheTab() async throws {
        StubURLProtocol.handler = igRoutes([
            "GET /v1/instagram/posts/natgeo": .init(body: igPage(items: ["p1"], cursor: "c1"), hold: "first"),
        ])
        let store = makeStore()
        let cancelled = Task { await store.load(.posts, username: "natgeo") }
        await waitUntil { !StubURLProtocol.requests(toPath: "/v1/instagram/posts/natgeo").isEmpty }
        XCTAssertTrue(store.loading.contains("posts"), "the tab is working")
        cancelled.cancel()
        // The owner presses the tab again while the first request is still held.
        StubURLProtocol.handler = igRoutes(["GET /v1/instagram/posts/natgeo": .init(body: igPage(items: ["p2"], cursor: "c2"))])
        await store.load(.posts, username: "natgeo")
        XCTAssertEqual(store.pages["posts"]?.items.map(\.id), ["p2"], "the tab loads again instead of staying empty")
        XCTAssertFalse(store.loading.contains("posts"), "and the spinner goes away")
        StubURLProtocol.releaseGate("first")
        try await Task.sleep(nanoseconds: 150_000_000)
        XCTAssertEqual(store.pages["posts"]?.items.map(\.id), ["p2"], "the answer to the load nobody waits for lands on nothing")
        XCTAssertFalse(store.loading.contains("posts"), "it does not strand the tab either")
        XCTAssertNil(store.errors["posts"], "a cancelled load is not an error the owner is told about")
    }

    /// (IGI-04) `open` returns when the profile is in; the waiting for it to fill in runs beside it, so the tabs load.
    func testOpenReturnsWhileSettling() async throws {
        let fallback = igRoutes([
            "GET /v1/instagram/profile/natgeo": .init(body: igProfile(refreshing: true, items: ["p1"], cursor: "c1")),
            "GET /v1/instagram/reels/natgeo": .init(body: igPage(items: ["r1"], cursor: "cr")),
        ])
        StubURLProtocol.handler = { request in
            // The second profile read is the settling: it is held, so the test can watch what happens beside it.
            if request.url?.path == "/v1/instagram/profile/natgeo",
               StubURLProtocol.requests(toPath: "/v1/instagram/profile/natgeo").count > 1 {
                return .init(body: igProfile(refreshing: false, items: ["p1", "p2"]), hold: "settle")
            }
            return fallback(request)
        }
        let store = makeStore(settleInterval: .milliseconds(20))
        await store.open("natgeo")
        XCTAssertTrue(store.refreshingProfile, "the profile is still filling in")
        XCTAssertEqual(store.pages["posts"]?.items.map(\.id), ["p1"])
        // A tab used to wait out the whole settling window before its own first request.
        await store.load(.reels, username: "natgeo")
        XCTAssertEqual(store.pages["reels"]?.items.map(\.id), ["r1"], "the tab filled while the profile settled")
        XCTAssertTrue(store.refreshingProfile, "and the settling is still going")
        StubURLProtocol.releaseGate("settle")
        await waitUntil { !store.refreshingProfile }
        XCTAssertFalse(store.refreshingProfile, "it says when the server is done")
        XCTAssertEqual(store.pages["posts"]?.items.map(\.id), ["p1", "p2"], "what the settling found lands")
        XCTAssertFalse(store.loading.contains("profile"), "nothing is left working")
    }

    /// (IGI-05) The settling writes page 1 over what is shown: the pages paged in below them stay, with their cursor.
    func testSettleMergesWithoutDroppingAppendedPages() async throws {
        let fresh = IgPage(items: [IgItem(id: "p1", url: "u1"), IgItem(id: "p0", url: "u0")], nextCursor: "c1")
        let appended = IgPage(items: [IgItem(id: "p1", url: "u1"), IgItem(id: "p2", url: "u2")], nextCursor: "c2")
        let merged = IgPage.mergeFirstPage(fresh: fresh, existing: appended)
        XCTAssertEqual(merged.items.map(\.id), ["p1", "p0", "p2"])
        XCTAssertEqual(merged.nextCursor, "c2", "the cursor that reaches the appended page is the one that got it")
        XCTAssertFalse(merged.exhausted)
        XCTAssertEqual(IgPage.mergeFirstPage(fresh: fresh, existing: nil).items.map(\.id), ["p1", "p0"])
        XCTAssertEqual(IgPage.mergeFirstPage(fresh: fresh, existing: IgPage()), fresh)
        XCTAssertEqual(IgPage.mergeFirstPage(fresh: fresh, existing: fresh).nextCursor, "c1", "nothing appended, page 1 alone")

        // The whole store: a page paged in while the server settles is still there when it lands.
        let fallback = igRoutes([
            "GET /v1/instagram/profile/natgeo": .init(body: igProfile(refreshing: true, items: ["p1"], cursor: "c1")),
            "GET /v1/instagram/posts/natgeo": .init(body: igPage(items: ["p2"], cursor: "c2")),
        ])
        StubURLProtocol.handler = { request in
            if request.url?.path == "/v1/instagram/profile/natgeo",
               StubURLProtocol.requests(toPath: "/v1/instagram/profile/natgeo").count > 1 {
                return .init(body: igProfile(refreshing: false, items: ["p1", "p0"], cursor: "c1"), hold: "settle")
            }
            return fallback(request)
        }
        let store = makeStore(settleInterval: .milliseconds(20))
        await store.open("natgeo")
        XCTAssertEqual(store.pages["posts"]?.items.map(\.id), ["p1"])
        await store.load(.posts, username: "natgeo", more: true)
        XCTAssertEqual(store.pages["posts"]?.items.map(\.id), ["p1", "p2"])
        StubURLProtocol.releaseGate("settle")
        await waitUntil { !store.refreshingProfile }
        XCTAssertEqual(store.pages["posts"]?.items.map(\.id), ["p1", "p0", "p2"], "the settling did not throw the paged-in page away")
        XCTAssertEqual(store.pages["posts"]?.nextCursor, "c2")
    }

    /// (IGI-05) When the slide on screen is gone the viewer says so: it does not slide to the first item of a list
    /// nobody asked for.
    func testMissingSlideIDDoesNotTeleportToZero() {
        let slides = IgSlide.slides([IgItem(id: "p1", url: "u1"), IgItem(id: "p2", url: "u2")])
        XCTAssertEqual(IgSlide.index(of: "p2:0", in: slides), 1)
        XCTAssertNil(IgSlide.index(of: "gone:0", in: slides), "the item is not in the list any more")
        XCTAssertEqual(IgSlide.position(of: "p2:0", in: slides), "2 of 2")
        XCTAssertEqual(IgSlide.position(of: "gone:0", in: slides), String(localized: "Item unavailable"))
        XCTAssertTrue(IgSlide.mediaWindow(in: slides, selection: nil).isEmpty, "while it is gone no slide owns media")
    }

    /// (IGI-06) A link that carries its own query is sent as path + query: handed over whole, "?" became "%3F".
    func testMediaThumbPathKeepsItsQuery() async throws {
        let small = png(width: 2, height: 2)
        StubURLProtocol.handler = { request in
            guard request.url?.path == "/v1/media/items/itm_1/thumb" else { return .init(body: igOK([:] as [String: String])) }
            return .init(status: 200, data: small, headers: ["Content-Type": "image/png"])
        }
        let store = makeStore()
        let image = await InstagramPictureLoader.image(store: store, path: "/v1/media/items/itm_1/thumb?size=256")
        XCTAssertNotNil(image, "the thumb comes back")
        let sent = try XCTUnwrap(StubURLProtocol.requests(toPath: "/v1/media/items/itm_1/thumb").first?.url)
        XCTAssertEqual(URLComponents(url: sent, resolvingAgainstBaseURL: false)?.queryItems, [URLQueryItem(name: "size", value: "256")])
        XCTAssertFalse(sent.absoluteString.contains("%3F"), "the '?' belongs to the URL, not to the path")
        // An already encoded path keeps its encoding and still loses its query.
        let (route, query) = APIClient.splitQuery("/v1/media/items/itm%201/thumb?size=256&x=1")
        XCTAssertEqual(route, "/v1/media/items/itm%201/thumb")
        XCTAssertEqual(query, [URLQueryItem(name: "size", value: "256"), URLQueryItem(name: "x", value: "1")])
        let untouched = APIClient.splitQuery("/v1/instagram/s/9/x/p1")
        XCTAssertEqual(untouched.path, "/v1/instagram/s/9/x/p1")
        XCTAssertEqual(untouched.query, [])
    }

    /// (IGI-07) A tile reused for another picture must not be written by the answer to the one it showed before.
    func testStaleImageAnswerDoesNotOverwriteANewPath() async throws {
        let big = png(width: 6, height: 6)
        let small = png(width: 2, height: 2)
        StubURLProtocol.handler = { request in
            switch request.url?.path {
            case "/v1/media/stale/thumb": return .init(status: 200, data: big, hold: "stale")
            case "/v1/media/fresh/thumb": return .init(status: 200, data: small)
            default: return .init(body: igOK([:] as [String: String]))
            }
        }
        let store = makeStore()
        let model = IgPictureModel(maxAttempts: 4, waits: [0, 0], jitter: 0)
        let first = Task { await model.load(store: store, path: "/v1/media/stale/thumb") }
        await waitUntil { model.currentPath == "/v1/media/stale/thumb" && !StubURLProtocol.requests(toPath: "/v1/media/stale/thumb").isEmpty }
        // The grid is scrolled: the same tile now shows another picture, and that one comes back at once.
        await model.load(store: store, path: "/v1/media/fresh/thumb")
        XCTAssertEqual(model.image?.size, CGSize(width: 2, height: 2))
        XCTAssertEqual(model.status, .loaded)
        StubURLProtocol.releaseGate("stale")
        await first.value
        XCTAssertEqual(model.image?.size, CGSize(width: 2, height: 2), "the late answer for the picture nobody shows stays out of it")
        XCTAssertEqual(model.currentPath, "/v1/media/fresh/thumb")
        XCTAssertEqual(model.status, .loaded)
    }

    /// (IGI-08) Tiles that expire together are resigned together, and a picture that never comes back is asked for a
    /// bounded number of times.
    func testResignsAreBatchedAndCapped() async throws {
        StubURLProtocol.handler = { request in
            guard let url = request.url else { return .init(body: igOK([:] as [String: String])) }
            if url.path == "/v1/instagram/resign" { return .init(body: igOK(["urls": igRelign(igBodyURLs(request))])) }
            return .init(body: igOK([:] as [String: String]))
        }
        let store = makeStore()
        let paths = (0..<12).map { "/v1/instagram/s/9/tile\($0)" }
        let answers = await withTaskGroup(of: (Int, String?).self) { group in
            for (index, path) in paths.enumerated() { group.addTask { (index, await store.resigned(path)) } }
            var out: [(Int, String?)] = []
            for await one in group { out.append(one) }
            return out.sorted { $0.0 < $1.0 }.map(\.1)
        }
        let religned = (0..<12).map { "/v1/instagram/s/10/tile\($0)" }
        XCTAssertEqual(answers.compactMap { $0 }, religned)
        let batches = StubURLProtocol.requests(toPath: "/v1/instagram/resign", method: "POST")
        XCTAssertEqual(batches.count, 1, "a grid that expires at once makes one call, not twelve")
        XCTAssertEqual(igBodyURLs(batches[0]).count, 12)
        let signed = await store.resigned(paths[0])
        XCTAssertEqual(signed, "/v1/instagram/s/10/tile0", "a link signed a moment ago is handed back from the map")
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/instagram/resign", method: "POST").count, 1)

        // A picture that stays dead: it stops, and leaves a real "Try again" behind rather than a spinner forever.
        StubURLProtocol.requests = []
        StubURLProtocol.handler = { request in
            guard let url = request.url else { return .init(body: igOK([:] as [String: String])) }
            if url.path == "/v1/instagram/resign" { return .init(body: igOK(["urls": igRelign(igBodyURLs(request))])) }
            return .init(status: 410, body: "")
        }
        let model = IgPictureModel(maxAttempts: 3, waits: [0, 0], jitter: 0)
        await model.load(store: store, path: "/v1/instagram/s/9/dead")
        XCTAssertNil(model.image)
        XCTAssertEqual(model.status, .gaveUp)
        XCTAssertEqual(model.attempts, 3, "a bounded number of tries")
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/instagram/s/9/dead").count, 1)
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/instagram/s/10/dead").count, 2, "the link signed for it is tried, then the tile gives up")
        StubURLProtocol.requests = []
        await model.retry(store: store)
        XCTAssertEqual(model.currentPath, "/v1/instagram/s/9/dead", "its button starts the same picture over")
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/instagram/resign", method: "POST").count, 0, "what was signed a moment ago is not asked for again")
    }

    /// (IGI-08) A tile whose link the CDN refused is signed again and shows the new one.
    func testATileWithAnExpiredLinkIsSignedAgainAndShowsTheNewPicture() async throws {
        let picture = png(width: 3, height: 3)
        StubURLProtocol.handler = { request in
            guard let url = request.url else { return .init(body: igOK([:] as [String: String])) }
            switch url.path {
            case "/v1/instagram/resign": return .init(body: igOK(["urls": igRelign(igBodyURLs(request))]))
            case "/v1/instagram/s/10/live": return .init(status: 200, data: picture, headers: ["Content-Type": "image/png"])
            default: return .init(status: 410, body: "")
            }
        }
        let store = makeStore(resignWindow: .milliseconds(5))
        let model = IgPictureModel(maxAttempts: 4, waits: [0, 0], jitter: 0)
        await model.load(store: store, path: "/v1/instagram/s/9/live")
        XCTAssertEqual(model.image?.size, CGSize(width: 3, height: 3))
        XCTAssertEqual(model.status, .loaded)
        XCTAssertEqual(model.attempts, 2, "the first link was dead, the one signed for it is not")
    }

    /// The loader's own bookkeeping: a picture is fetched once for its link and kept after decoding, and a tile that
    /// goes away mid-download does not strand the tiles that stayed on the same picture.
    func testAPictureIsDownloadedOnceAndACancellingTileLeavesTheOthers() async throws {
        let picture = png(width: 4, height: 4)
        let once = URL(string: "https://example.test/v1/instagram/s/9/once")!
        let shared = URL(string: "https://example.test/v1/instagram/s/9/shared")!
        StubURLProtocol.handler = { request in
            switch request.url?.path {
            case "/v1/instagram/s/9/once": return .init(status: 200, data: picture)
            case "/v1/instagram/s/9/shared": return .init(status: 200, data: picture, hold: "shared")
            default: return .init(body: igOK([:] as [String: String]))
            }
        }
        let loader = SignedImageLoader.shared
        let first = await loader.image(once)
        XCTAssertEqual(first?.size, CGSize(width: 4, height: 4))
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/instagram/s/9/once").count, 1)
        _ = await loader.image(once)
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/instagram/s/9/once").count, 1, "the loader kept what it decoded")

        let leaving = Task { await loader.image(shared) }
        let staying = Task { await loader.image(shared) }
        await waitUntil { !StubURLProtocol.requests(toPath: "/v1/instagram/s/9/shared").isEmpty }
        leaving.cancel()
        StubURLProtocol.releaseGate("shared")
        let stayed = await staying.value
        XCTAssertEqual(stayed?.size, CGSize(width: 4, height: 4), "the tile that stayed gets its picture")
        _ = await leaving.value
    }

    /// (IGI-09) A video the viewer is asked for is played from a link signed fresh, and the player is put down when
    /// the slide lets go of it.
    func testExpiredVideoPathIsResignedBeforePlaying() async throws {
        let video = "/v1/instagram/s/9/video1"
        StubURLProtocol.handler = { request in
            guard let url = request.url else { return .init(body: igOK([:] as [String: String])) }
            if url.path == "/v1/instagram/resign" { return .init(body: igOK(["urls": igRelign(igBodyURLs(request))])) }
            return .init(body: igOK([:] as [String: String]))
        }
        let store = makeStore()
        let plain = await store.freshURL(for: video)
        XCTAssertEqual(plain, store.absolute(video), "asked plainly, the link it has is used")
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/instagram/resign", method: "POST").count, 0)
        let resignedVideo = await store.freshURL(for: video, forceResign: true)
        XCTAssertEqual(resignedVideo, store.absolute("/v1/instagram/s/10/video1"))
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/instagram/resign", method: "POST").count, 1)
        let model = InstagramVideoModel()
        await model.start(store: store, path: video, active: false)
        XCTAssertNotNil(model.player, "the slide stands a player up")
        XCTAssertFalse(model.failed)
        await model.retry(store: store, path: video)
        XCTAssertNotNil(model.player, "a player that failed is rebuilt on a new link")
        XCTAssertFalse(model.failed)
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/instagram/resign", method: "POST").count, 1, "the link signed a moment ago is still fresh")
        model.release()
        XCTAssertNil(model.player, "and the slide hands it back when it goes away")
    }

    /// (IGI-10) Only the slide on screen and its neighbours hold a picture or a player.
    func testOnlyNeighbouringSlidesOwnMedia() {
        let slides = IgSlide.slides((0..<6).map { IgItem(id: "p\($0)", url: "u\($0)") })
        XCTAssertEqual(slides.map(\.id), (0..<6).map { "p\($0):0" })
        XCTAssertEqual(IgSlide.mediaWindow(in: slides, selection: 0), ["p0:0", "p1:0"])
        XCTAssertEqual(IgSlide.mediaWindow(in: slides, selection: 2), ["p1:0", "p2:0", "p3:0"])
        XCTAssertEqual(IgSlide.mediaWindow(in: slides, selection: 5), ["p4:0", "p5:0"])
        XCTAssertEqual(IgSlide.mediaWindow(in: slides, selection: 2, radius: 2).count, 5)
        XCTAssertTrue(IgSlide.mediaWindow(in: slides, selection: nil).isEmpty)
        XCTAssertLessThan(IgSlide.mediaWindow(in: slides, selection: 2).count, slides.count, "a long reel list is not a row of players")
        // The frames of the carousel on screen belong to it, so paging within it shows a picture.
        let carousel = IgItem(id: "c", kind: "carousel", url: "c0", children: [
            IgChild(id: "a", kind: "image", url: "a"), IgChild(id: "b", kind: "video", url: "b")])
        let mixed = IgSlide.slides([IgItem(id: "x", url: "x"), carousel, IgItem(id: "y", url: "y")])
        XCTAssertEqual(mixed.map(\.id), ["x:0", "c:0", "c:1", "y:0"])
        XCTAssertEqual(IgSlide.mediaWindow(in: mixed, selection: 0), ["x:0", "c:0"])
        XCTAssertEqual(IgSlide.mediaWindow(in: mixed, selection: 2), ["c:0", "c:1", "y:0"])
    }

    // MARK: - What the backend says about itself (TC-C070)

    func testABackendStateIsReadOffEveryAnswer() throws {
        let bundle = try Fixtures.decode(IgProfileBundle.self, """
        {"profile":{"username":"natgeo"},
         "posts":{"items":[{"id":"p1"}],"backend":{"state":"throttled","since":1700000000}},
         "highlights":[],"backend":{"state":"throttled","since":1700000000}}
        """)
        XCTAssertEqual(bundle.backend, IgBackend(state: "throttled", since: 1_700_000_000))
        XCTAssertEqual(bundle.posts.backend?.state, "throttled")
        let tray = try Fixtures.decode(IgList<IgHighlight>.self,
            #"{"items":[{"id":"h1","title":"Best of"}],"backend":{"state":"needs_account_check","since":5}}"#)
        XCTAssertEqual(tray.items.map(\.id), ["h1"])
        XCTAssertEqual(tray.backend, IgBackend(state: "needs_account_check", since: 5))
        let page = try Fixtures.decode(IgPage.self, #"{"items":[{"id":"s1"}],"backend":{"state":"session_expired"}}"#)
        XCTAssertEqual(page.backend, IgBackend(state: "session_expired", since: 0))
        // A healthy backend's answer is byte for byte what it was: nothing there to read.
        let plain = try Fixtures.decode(IgProfileBundle.self, #"{"profile":{"username":"natgeo"},"posts":{"items":[]}}"#)
        XCTAssertNil(plain.backend)
        XCTAssertNil(plain.posts.backend)
    }
    func testTheQuietLineNamesTheStateSinceWhenAndTheSavedPages() throws {
        let now = Date(timeIntervalSince1970: 1_700_000_600)
        let locale = Locale(identifier: "en_US")
        XCTAssertNil(InstagramText.backendLine(nil, now: now, locale: locale))
        XCTAssertNil(InstagramText.backendLine(IgBackend(state: "ok", since: 1_700_000_000), now: now, locale: locale))
        XCTAssertNil(InstagramText.backendLine(IgBackend(state: "", since: 1), now: now, locale: locale))
        let stuck = try XCTUnwrap(InstagramText.backendLine(IgBackend(state: "throttled", since: 1_700_000_000),
                                                            now: now, locale: locale))
        XCTAssertTrue(stuck.hasPrefix(String(localized: "Instagram answers too slowly, so nothing is being refreshed.")), stuck)
        XCTAssertTrue(stuck.contains("Since 10 minutes ago."), stuck)
        XCTAssertTrue(stuck.contains(String(localized: "What is shown here is what was saved earlier.")), stuck)
        XCTAssertFalse(stuck.contains(String(localized: "Open the Instagram app and confirm the account.")),
                       "only a state that waits on the owner tells him what to do")
        let account = try XCTUnwrap(InstagramText.backendLine(IgBackend(state: "needs_account_check", since: 1_699_993_400),
                                                              now: now, locale: locale))
        XCTAssertTrue(account.hasPrefix(String(localized: "Instagram asks you to confirm the account in the Instagram app.")), account)
        XCTAssertTrue(account.contains("Since 2 hours ago."), account)
        XCTAssertTrue(account.hasSuffix(String(localized: "Open the Instagram app and confirm the account.")), account)
        // A state the screens don't know is still worth saying: the service isn't answering.
        let odd = try XCTUnwrap(InstagramText.backendLine(IgBackend(state: "locked_out", since: 1_699_993_400),
                                                          now: now, locale: locale))
        XCTAssertTrue(odd.hasPrefix(String(localized: "The Instagram service isn't answering, so nothing is being refreshed.")), odd)
        let expired = try XCTUnwrap(InstagramText.backendLine(IgBackend(state: "session_expired", since: 1_699_993_400),
                                                              now: now, locale: locale))
        XCTAssertTrue(expired.hasPrefix(String(localized: "The Instagram sign-in expired.")), expired)
        let noSignIn = try XCTUnwrap(InstagramText.backendLine(IgBackend(state: "no_session", since: 1_699_993_400),
                                                               now: now, locale: locale))
        XCTAssertTrue(noSignIn.hasPrefix(String(localized: "The Instagram service has no sign-in to refresh with.")), noSignIn)
    }
    /// An answer sets the line; the screens' own minute is what takes it away again.
    func testABackendStateReadOffAnAnswerClearsItself() async throws {
        StubURLProtocol.handler = igRoutes([
            "GET /v1/instagram/profile/natgeo": .init(body: igOK(["profile": ["username": "natgeo"],
                                                                  "posts": ["items": [["id": "p1"]]],
                                                                  "backend": ["state": "session_expired", "since": 1_700_000_000]])),
            "GET /v1/instagram/backend": .init(body: igOK(["state": "session_expired", "since": 1_700_000_000])),
        ])
        let store = makeStore()
        XCTAssertNil(store.backend, "nothing has been read yet")
        await store.open("natgeo")
        XCTAssertEqual(store.backend?.state, "session_expired")
        XCTAssertNotNil(InstagramText.backendLine(store.backend))
        // The service answers `ok`: the line goes away with the owner doing nothing.
        StubURLProtocol.handler = igRoutes(["GET /v1/instagram/backend": .init(body: igOK(["state": "ok", "since": 0]))])
        await store.refreshBackend()
        XCTAssertNil(store.backend)
        XCTAssertNil(InstagramText.backendLine(store.backend))
        // A call that does not answer at all is not news: nothing new is said and nothing is cleared.
        StubURLProtocol.handler = igRoutes(["GET /v1/instagram/backend": .init(status: 503, body: #"{"ok":false,"error":"upstream_unavailable"}"#)])
        await store.refreshBackend()
        XCTAssertNil(store.backend)
        // A page's own field sets it again, and a page without the field keeps what the last answer said.
        StubURLProtocol.handler = igRoutes(["GET /v1/instagram/stories/natgeo":
            .init(body: igOK(["items": [["id": "s1"]], "backend": ["state": "throttled", "since": 1_700_000_000]]))])
        await store.load(.stories, username: "natgeo")
        XCTAssertEqual(store.backend?.state, "throttled")
        StubURLProtocol.handler = igRoutes(["GET /v1/instagram/stories/natgeo": .init(body: igOK(["items": [["id": "s2"]]]))])
        await store.load(.stories, username: "natgeo", refresh: true)
        XCTAssertEqual(store.backend?.state, "throttled", "an answer with nothing to say is not news either way")
    }
    /// A `GET /backend` that answers late, after a fresher answer, may not bring the line back.
    func testALateBackendAnswerDoesNotBringTheLineBack() async throws {
        StubURLProtocol.handler = igRoutes([
            "GET /v1/instagram/backend": .init(body: igOK(["state": "no_session", "since": 1_700_000_000]), hold: "backend"),
        ])
        let store = makeStore()
        let poll = Task { await store.refreshBackend() }
        await waitUntil { !StubURLProtocol.requests(toPath: "/v1/instagram/backend").isEmpty }
        // The page that arrives meanwhile says the pages are fresh again.
        store.noteBackend(IgBackend(state: "ok", since: 0))
        XCTAssertNil(store.backend)
        StubURLProtocol.releaseGate("backend")
        await poll.value
        XCTAssertNil(store.backend, "an older read cannot bring a state back over a newer answer")
    }

    // MARK: - Test support

    private func makeStore(settleInterval: Duration = .seconds(3), resignWindow: Duration = .milliseconds(50)) -> InstagramStore {
        let api = InstagramAPI(client: StubURLProtocol.makeClient())
        return InstagramStore(api: { api }, settleInterval: settleInterval, resignWindow: resignWindow)
    }
    /// A picture of exactly this many pixels (scale 1), so a test can tell two answers apart by their size.
    private func png(width: Int, height: Int) -> Data {
        let size = CGSize(width: CGFloat(width), height: CGFloat(height))
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        let picture = UIGraphicsImageRenderer(size: size, format: format).image { context in
            UIColor.systemIndigo.setFill()
            context.cgContext.fill(CGRect(origin: .zero, size: size))
        }
        return picture.pngData() ?? Data()
    }
    /// Yields the main actor to the work under test until `condition` holds (or the timeout runs out).
    private func waitUntil(timeout: TimeInterval = 5, _ condition: @MainActor () -> Bool) async {
        let stop = Date().addingTimeInterval(timeout)
        while Date() < stop {
            if condition() { return }
            try? await Task.sleep(nanoseconds: 25_000_000)
        }
    }
}

// MARK: - Stub answers, shaped like docs/instagram.md

private func igJSON(_ object: Any) -> String {
    guard let out = try? JSONSerialization.data(withJSONObject: object), let text = String(data: out, encoding: .utf8) else { return "{}" }
    return text
}
private func igOK(_ data: Any) -> String { igJSON(["ok": true, "data": data]) }
private func igPage(items: [String], cursor: String? = nil, exhausted: Bool = false) -> String {
    var page: [String: Any] = ["items": items.map { ["id": $0] }]
    if let cursor { page["nextCursor"] = cursor }
    if exhausted { page["exhausted"] = true }
    return igOK(page)
}
private func igProfile(refreshing: Bool, items: [String], cursor: String? = nil) -> String {
    var page: [String: Any] = ["items": items.map { ["id": $0] }]
    if let cursor { page["nextCursor"] = cursor }
    return igOK(["profile": ["username": "natgeo"], "posts": page, "refreshing": refreshing])
}
/// The urls of a `POST /resign` body.
private func igBodyURLs(_ request: URLRequest) -> [String] {
    guard let body = request.httpBody, let json = try? JSONSerialization.jsonObject(with: body) as? [String: Any],
          let urls = json["urls"] as? [String] else { return [] }
    return urls
}
/// What the service answers: a new signature for every link it signed itself.
private func igRelign(_ urls: [String]) -> [String: String] {
    Dictionary(uniqueKeysWithValues: urls.map { ($0, $0.replacingOccurrences(of: "/s/9/", with: "/s/10/")) })
}
/// Routes `"METHOD /path"` to an answer; anything else gets the empty shape its reader takes.
private func igRoutes(_ table: [String: StubURLProtocol.Reply]) -> (URLRequest) -> StubURLProtocol.Reply {
    let empty: [String: Any] = [
        "GET /v1/instagram/watch": [String](),
        "GET /v1/instagram/badges": ["total": 0, "accounts": [String: Int]()],
        "GET /v1/instagram/watch-settings": ["intervalHours": 23],
        "GET /v1/instagram/recent": ["items": [String]()],
        "POST /v1/instagram/resign": ["urls": [String: String]()],
    ]
    return { request in
        guard let url = request.url else { return .init(body: igOK([:] as [String: String])) }
        let key = "\(request.httpMethod ?? "GET") \(url.path)"
        if let reply = table[key] { return reply }
        if let data = empty[key] { return .init(body: igOK(data)) }
        return .init(body: igOK([:] as [String: String]))
    }
}
