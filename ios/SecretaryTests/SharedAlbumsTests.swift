import XCTest
@testable import Secretary

/// Shared albums (LE-C047): what the app asks the server, what it reads from the answers, and which picture comes
/// after a decision. The contract is docs/media-library.md, "Share links" and "Guest pictures".
@MainActor
final class SharedAlbumsTests: XCTestCase {
    override func setUp() {
        StubURLProtocol.requests = []
        StubURLProtocol.handler = nil
        StubURLProtocol.resetGates()
    }

    private static let shares = """
    {"shares":[
      {"token":"T1","url_path":"/v1/media/a/T1","public_path":"/a/T1","kind":"album","album_id":"alb_1","title":"Trip","count":69,
       "cover_item":"itm_1","cover_thumb":"/v1/media/s/t/itm_1/thumb.jpg","created_at":"2027-01-01T10:00:00.000Z","expires_at":null,
       "revoked_at":null,"allow_original":false,"allow_upload":true,"views":3,"last_view_at":null,"live":true},
      {"token":"OLD","public_path":"/a/OLD","kind":"album","album_id":"alb_1","title":null,"count":0,"cover_thumb":null,
       "created_at":"2026-10-01T10:00:00.000Z","expires_at":"2026-10-08T10:00:00.000Z","allow_original":true,"views":0,"live":false}]}
    """

    private static let uploads = """
    {"uploads":[
      {"id":"gst_1","token":"T1","guest":"Anna","title":"Trip","preview":"/v1/media/share-uploads/gst_1/preview","width":4,"height":3},
      {"id":"gst_2","token":"T1","guest":null,"title":"Trip","preview":"/v1/media/share-uploads/gst_2/preview","width":4,"height":3}]}
    """

    private func makeStore(decide: String = #"{"approved":[{"id":"gst_1","item_id":"itm_9"}],"rejected":[],"failed":[]}"#,
                           status: Int = 200) -> SharedAlbumsStore {
        StubURLProtocol.handler = { request in
            switch request.url?.path {
            case "/v1/media/share-uploads/decide": .init(status: status, body: decide)
            case "/v1/media/share-uploads": .init(body: Self.uploads)
            default: .init(body: Self.shares)
            }
        }
        return SharedAlbumsStore(api: { GalleryAPI(client: StubURLProtocol.makeClient()) })
    }

    func testReadsTheLinksAndThePicturesThatWait() async {
        let store = makeStore()
        await store.reload()
        XCTAssertNil(store.error)
        XCTAssertEqual(store.live.map(\.token), ["T1"], "an expired link is not shown")
        XCTAssertEqual(store.live.first?.url.absoluteString, "https://getsecretary.tech/a/T1", "always the public address")
        XCTAssertEqual(store.live.first?.allowUpload, true)
        XCTAssertNil(store.shares.last?.allowUpload, "an older server does not say")
        XCTAssertNotNil(store.shares.last?.expires)
        XCTAssertEqual(store.waiting.map(\.guest), ["Anna", nil])
    }

    func testApprovingSendsTheIdAndTakesThePictureAway() async throws {
        let store = makeStore()
        await store.reload()
        let gone = await store.decide(["gst_1"], approve: true)
        XCTAssertEqual(gone, ["gst_1"])
        XCTAssertFalse(store.busy)
        let request = try XCTUnwrap(StubURLProtocol.requests.first { $0.url?.path == "/v1/media/share-uploads/decide" })
        let body = try XCTUnwrap(JSONSerialization.jsonObject(with: request.httpBody ?? Data()) as? [String: [String]])
        XCTAssertEqual(body, ["approve": ["gst_1"], "reject": []])
    }

    func testARefusedDecisionKeepsThePicture() async {
        let store = makeStore(decide: #"{"error":"down"}"#, status: 500)
        await store.reload()
        let gone = await store.decide(["gst_2"], approve: false)
        XCTAssertEqual(gone, [])
        XCTAssertEqual(store.waiting.count, 2)
        XCTAssertNotNil(store.error)
        XCTAssertFalse(store.busy)
    }

    func testTheNextPictureAfterADecision() {
        let list = ["a", "b", "c"].map { GuestPicture(id: $0, guest: nil, title: "", preview: "") }
        XCTAssertEqual(SharedAlbumsStore.next(after: "a", in: list, without: ["a"])?.id, "b")
        XCTAssertEqual(SharedAlbumsStore.next(after: "c", in: list, without: ["c"])?.id, "b")
        XCTAssertNil(SharedAlbumsStore.next(after: "a", in: list, without: ["a", "b", "c"]))
        XCTAssertNil(SharedAlbumsStore.next(after: "x", in: list, without: []))
    }
}
