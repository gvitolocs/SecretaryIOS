import XCTest
@testable import Secretary

/// The dynamic-plugins contract (`crates/secretary-server/src/plugins.rs`) as this app reads it: the calls it
/// builds, the answers it decodes, the server's own sentence on a refusal — and every way a plugin page can ask
/// the bridge for something it should not get.
@MainActor
final class DynamicPluginsTests: XCTestCase {
    override func setUp() {
        StubURLProtocol.requests = []
        StubURLProtocol.handler = nil
    }

    // MARK: Fixtures

    /// The paths, spelled once, exactly as the gateway routes them.
    private enum Pane {
        static let id = "orders-tracker"
        static let api = "/v1/plugins/orders-tracker/api/"
        static let ui = "/v1/plugins/orders-tracker/ui/"
    }

    private enum Fixture {
        static let orders = """
        {"id":"orders-tracker","name":"Orders","version":"0.3","description":"Tracks the shop's orders",
         "icon":"box","uiPath":"/ui/","apiPrefix":"/api","sourceKind":"manifest_url",
         "sourceUrl":"https://example.com/plugin.json","apiBase":null,"enabled":true,
         "installedAt":"2026-12-01T09:00:00Z","hasInlineUi":true}
        """

        /// The answer of `GET /v1/plugins`: two installed, one of them Lucina's and in her catalog.
        static let list = """
        {"ok":true,
         "plugins":[\(Fixture.orders),
                    {"id":"lucina-notes","name":"Notes","version":"1.0","sourceKind":"lucina","hasInlineUi":false}],
         "catalog":[{"id":"lucina-notes","name":"Notes","version":"1.0","description":"Her notes","online":true,"installed":true},
                    {"id":"lucina-ftp","name":"FTP","online":false,"installed":false}]}
        """
    }

    private func makeStore(_ client: APIClient) -> DynamicPluginsStore {
        DynamicPluginsStore(api: { DynamicPluginsAPI(client: client) })
    }

    private func body(of request: URLRequest) throws -> [String: Any] {
        try XCTUnwrap(JSONSerialization.jsonObject(with: request.httpBody ?? Data()) as? [String: Any])
    }

    private func sent(method: String, path: String) -> [URLRequest] {
        StubURLProtocol.requests.filter { $0.httpMethod == method && $0.url?.path == path }
    }

    /// The envelope's own fields, read back out of an answer the app wrote.
    private func errorFields(_ text: String) throws -> [String: Any] {
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any])
        return try XCTUnwrap(json["error"] as? [String: Any])
    }

    private func plugin(_ json: String = Fixture.orders) throws -> DynamicPlugin {
        try Fixtures.decode(DynamicPlugin.self, json)
    }

    // MARK: The list

    func testTheListIsAGetOnV1PluginsWithTheDeviceToken() async throws {
        StubURLProtocol.handler = { _ in .init(body: Fixture.list) }
        let store = makeStore(StubURLProtocol.makeClient())
        await store.load()
        let request = try XCTUnwrap(sent(method: "GET", path: "/v1/plugins").first)
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer sec_test")
        XCTAssertEqual(store.installed.map(\.id), ["lucina-notes", "orders-tracker"], "by name, whatever order the server answers in")
        XCTAssertEqual(store.catalog.count, 2)
        XCTAssertEqual(store.offers.map(\.id), ["lucina-ftp"], "what she offers that is not installed yet")
        XCTAssertTrue(store.hasLoaded)
        XCTAssertFalse(store.isLoading)
        XCTAssertNil(store.loadError)
    }

    func testTheOnlineDotComesFromLucinaAlone() async throws {
        StubURLProtocol.handler = { _ in .init(body: Fixture.list) }
        let store = makeStore(StubURLProtocol.makeClient())
        await store.load()
        let notes = try XCTUnwrap(store.installed.first { $0.id == "lucina-notes" })
        let orders = try XCTUnwrap(store.installed.first { $0.id == "orders-tracker" })
        XCTAssertEqual(store.onlineState(of: notes), .online)
        XCTAssertEqual(store.onlineState(of: orders), .unknown, "only Lucina can say, and only about her own")
    }

    func testALostListKeepsTheRowsAndSaysSoQuietly() async throws {
        var fail = false
        StubURLProtocol.handler = { _ in
            fail ? .init(status: 503, body: #"{"error":{"code":"unavailable","message":"the plugin store is not reachable"}}"#)
                 : .init(body: Fixture.list)
        }
        let store = makeStore(StubURLProtocol.makeClient())
        await store.load()
        XCTAssertEqual(store.installed.count, 2)
        fail = true
        await store.load()
        XCTAssertEqual(store.installed.count, 2, "the last list stays on screen")
        XCTAssertEqual(try XCTUnwrap(store.loadError), "the plugin store is not reachable")
    }

    func testAnAnswerThisAppDoesNotUnderstandIsSaidInItsOwnWords() async throws {
        StubURLProtocol.handler = { _ in .init(body: #"{"plugins": 5}"#) }
        let store = makeStore(StubURLProtocol.makeClient())
        await store.load()
        XCTAssertTrue(store.installed.isEmpty)
        XCTAssertEqual(try XCTUnwrap(store.loadError),
                       "The server sent an answer this version of the app doesn't understand.")
    }

    func testASignedOutStoreSaysSoWithoutARequest() async throws {
        let store = DynamicPluginsStore(api: { nil })
        await store.load()
        let installed = await store.installFromLucina("lucina-notes")
        XCTAssertFalse(installed)
        XCTAssertEqual(try XCTUnwrap(store.actionError), DynamicPluginsStore.signedOutMessage)
        let removed = await store.remove(id: "orders-tracker")
        XCTAssertFalse(removed)
        XCTAssertNil(store.paneURL(for: try plugin()))
        XCTAssertTrue(StubURLProtocol.requests.isEmpty)
    }

    // MARK: The contract JSON

    func testAPluginDecodesEverySummaryField() throws {
        let plugin = try self.plugin()
        XCTAssertEqual(plugin.id, "orders-tracker")
        XCTAssertEqual(plugin.name, "Orders")
        XCTAssertEqual(plugin.version, "0.3")
        XCTAssertEqual(plugin.versionLabel, "v0.3")
        XCTAssertEqual(plugin.description, "Tracks the shop's orders")
        XCTAssertEqual(plugin.icon, "box")
        XCTAssertEqual(plugin.uiPath, "/ui/")
        XCTAssertEqual(plugin.apiPrefix, "/api")
        XCTAssertEqual(plugin.sourceKind, .manifestUrl)
        XCTAssertEqual(plugin.sourceUrl, "https://example.com/plugin.json")
        XCTAssertNil(plugin.apiBase)
        XCTAssertTrue(plugin.enabled)
        XCTAssertTrue(plugin.hasInlineUi)
        XCTAssertTrue(plugin.hasPage)
        XCTAssertFalse(plugin.isLucina)
    }

    func testAMissingFieldAndAnUnknownKindDecodeIntoDefaults() throws {
        let plugin = try self.plugin(#"{"id":"a-b","sourceKind":"future"}"#)
        XCTAssertEqual(plugin.name, "a-b", "a plugin with no name answers with its id")
        XCTAssertEqual(plugin.version, "")
        XCTAssertNil(plugin.versionLabel)
        XCTAssertEqual(plugin.sourceKind, .other)
        XCTAssertEqual(plugin.uiPath, "/ui/")
        XCTAssertEqual(plugin.apiPrefix, "/api")
        XCTAssertTrue(plugin.enabled)
        XCTAssertFalse(plugin.hasInlineUi)
        XCTAssertFalse(plugin.hasPage)
    }

    func testALucinaPluginIsProxiedWithoutAnInlinePage() throws {
        let plugin = try self.plugin(#"{"id":"lucina-notes","name":"Notes","sourceKind":"lucina","hasInlineUi":false}"#)
        XCTAssertTrue(plugin.isLucina)
        XCTAssertTrue(plugin.hasPage, "her own service answers for the page")
    }

    func testTheListDecodesBothSidesAndABareObjectAnswersEmpty() throws {
        let list = try Fixtures.decode(DynamicPluginsList.self, Fixture.list)
        XCTAssertEqual(list.plugins.count, 2)
        XCTAssertEqual(list.catalog.count, 2)
        XCTAssertEqual(list.catalog[0].name, "Notes")
        XCTAssertTrue(list.catalog[0].online)
        XCTAssertTrue(list.catalog[0].installed)
        XCTAssertFalse(list.catalog[1].online)
        let empty = try Fixtures.decode(DynamicPluginsList.self, "{}")
        XCTAssertTrue(empty.plugins.isEmpty)
        XCTAssertTrue(empty.catalog.isEmpty)
    }

    // MARK: Install and remove

    func testEachInstallSendsExactlyOneSource() async throws {
        StubURLProtocol.handler = { _ in .init(status: 201, body: #"{"ok":true,"plugin":\#(Fixture.orders)}"#) }
        let store = makeStore(StubURLProtocol.makeClient())
        let sources = ["lucinaId", "sourceUrl", "bundle"]
        func oneSource() throws -> [String] {
            let body = try self.body(of: try XCTUnwrap(sent(method: "POST", path: "/v1/plugins/install").last))
            return body.keys.filter { sources.contains($0) }.sorted()
        }

        let byLucina = await store.installFromLucina("lucina-notes")
        XCTAssertTrue(byLucina)
        XCTAssertEqual(try oneSource(), ["lucinaId"])
        let byURL = await store.installFromURL("  https://example.com/plugin.json  ")
        XCTAssertTrue(byURL)
        XCTAssertEqual(try oneSource(), ["sourceUrl"])
        let bundled = await store.installBundle(name: "Track My Parcels!", html: "<p>hi</p>")
        XCTAssertTrue(bundled)
        XCTAssertEqual(try oneSource(), ["bundle"])

        let install = try body(of: try XCTUnwrap(sent(method: "POST", path: "/v1/plugins/install").last))
        let bundle = try XCTUnwrap(install["bundle"] as? [String: Any])
        XCTAssertEqual(bundle.keys.sorted(), ["html", "id", "name", "version"], "an absent description and icon are not sent")
        XCTAssertEqual(bundle["id"] as? String, "track-my-parcels")
        XCTAssertEqual(bundle["name"] as? String, "Track My Parcels!")
        XCTAssertEqual(bundle["version"] as? String, "1.0")
        XCTAssertEqual(bundle["html"] as? String, "<p>hi</p>")

        // The reply's plugin joins the list, once: an install of the same id is an update.
        XCTAssertEqual(store.installed.map(\.id), ["orders-tracker"])
        XCTAssertNil(store.actionError)
        XCTAssertFalse(store.isWorking)
    }

    func testAnInstallNamesTheBundleIdItWasGiven() async throws {
        StubURLProtocol.handler = { _ in .init(body: #"{"ok":true,"plugin":\#(Fixture.orders)}"#) }
        let store = makeStore(StubURLProtocol.makeClient())
        let bundled = await store.installBundle(name: "Notes", id: "  her-notes  ", version: "2.1", html: "<b>x</b>")
        XCTAssertTrue(bundled)
        let install = try body(of: try XCTUnwrap(sent(method: "POST", path: "/v1/plugins/install").last))
        let bundle = try XCTUnwrap(install["bundle"] as? [String: Any])
        XCTAssertEqual(bundle["id"] as? String, "her-notes", "what the owner typed wins, trimmed")
        XCTAssertEqual(bundle["version"] as? String, "2.1")
    }

    func testAnEmptySourceIsRefusedBeforeTheNetwork() async throws {
        let store = makeStore(StubURLProtocol.makeClient())
        let noAddress = await store.installFromURL("   ")
        XCTAssertFalse(noAddress)
        XCTAssertEqual(try XCTUnwrap(store.actionError), "Give the address of a plugin manifest.")
        store.actionError = nil
        let noName = await store.installBundle(name: "  ", html: "<p>x</p>")
        XCTAssertFalse(noName)
        XCTAssertEqual(try XCTUnwrap(store.actionError), "Give the bundle a name.")
        store.actionError = nil
        let noHTML = await store.installBundle(name: "Notes", html: "\n  ")
        XCTAssertFalse(noHTML)
        XCTAssertEqual(try XCTUnwrap(store.actionError), "Paste the bundle's HTML, or pick its file.")
        store.actionError = nil
        let tooBig = await store.installBundle(name: "Notes", html: String(repeating: "a", count: DynamicPluginsAPI.maxBundleBytes + 1))
        XCTAssertFalse(tooBig)
        XCTAssertEqual(try XCTUnwrap(store.actionError), "This bundle is bigger than the 1 MB the server keeps.")
        XCTAssertTrue(StubURLProtocol.requests.isEmpty)
    }

    func testTheServersOwnSentenceIsWhatASourceIsWrongAbout() async throws {
        StubURLProtocol.handler = { _ in
            .init(status: 400, body: #"{"ok":false,"error":{"code":"bad_request","message":"sourceUrl: must be an https:// address"}}"#)
        }
        let store = makeStore(StubURLProtocol.makeClient())
        let installed = await store.installFromURL("http://example.com/plugin.json")
        XCTAssertFalse(installed)
        XCTAssertEqual(try XCTUnwrap(store.actionError), "sourceUrl: must be an https:// address")
        XCTAssertTrue(store.installed.isEmpty)
        XCTAssertFalse(store.isWorking)
    }

    func testARemovalDeletesThePluginAndClearsTheCatalogFlag() async throws {
        StubURLProtocol.handler = { request in
            switch (request.httpMethod, request.url?.path) {
            case ("GET", "/v1/plugins"): return .init(body: Fixture.list)
            case ("DELETE", "/v1/plugins/lucina-notes"): return .init(body: #"{"ok":true,"removed":true}"#)
            default: return .init(status: 500, body: "{}")
            }
        }
        let store = makeStore(StubURLProtocol.makeClient())
        await store.load()
        let removed = await store.remove(id: "lucina-notes")
        XCTAssertTrue(removed)
        XCTAssertEqual(sent(method: "DELETE", path: "/v1/plugins/lucina-notes").count, 1)
        XCTAssertEqual(store.installed.map(\.id), ["orders-tracker"])
        XCTAssertFalse(store.catalog[0].installed)
        XCTAssertNil(store.actionError)
    }

    func testARemovalTheServerRefusesKeepsTheRow() async throws {
        StubURLProtocol.handler = { _ in
            .init(status: 404, body: #"{"error":{"code":"plugin_not_found","message":"no plugin with this id"}}"#)
        }
        let store = makeStore(StubURLProtocol.makeClient())
        let removed = await store.remove(id: "gone")
        XCTAssertFalse(removed)
        XCTAssertEqual(try XCTUnwrap(store.actionError), "no plugin with this id")
        XCTAssertTrue(store.installed.isEmpty)
    }

    // MARK: The pane's address

    func testThePaneIsThePluginsOwnUIOnTheActiveServer() throws {
        let store = makeStore(StubURLProtocol.makeClient())
        XCTAssertEqual(store.paneURL(for: try plugin())?.absoluteString, "https://example.test\(Pane.ui)")
        // An id the server would not accept cannot make a new segment of the address.
        let loose = try plugin(#"{"id":"..%2Fother","name":"Loose","sourceKind":"bundle","hasInlineUi":true}"#)
        XCTAssertNil(store.paneURL(for: loose))
    }

    func testThePathsFollowTheGatewayRoutes() {
        XCTAssertEqual(DynamicPluginsAPI.listPath, "/v1/plugins")
        XCTAssertEqual(DynamicPluginsAPI.installPath, "/v1/plugins/install")
        XCTAssertEqual(DynamicPluginsAPI.uiPath(Pane.id), Pane.ui)
        XCTAssertEqual(DynamicPluginsAPI.apiPath(Pane.id), Pane.api)
        XCTAssertEqual(DynamicPluginsAPI.pluginPath("a b"), "/v1/plugins/a%20b")
    }

    func testTheRelayPathSplitsAtTheFirstQuestionMark() {
        let (head, query) = DynamicPluginsAPI.split(Pane.api + "orders?page=2&limit=10")
        XCTAssertEqual(head, Pane.api + "orders")
        XCTAssertEqual(query, [URLQueryItem(name: "page", value: "2"), URLQueryItem(name: "limit", value: "10")])
        let (bare, none) = DynamicPluginsAPI.split(Pane.api + "orders")
        XCTAssertEqual(bare, Pane.api + "orders")
        XCTAssertTrue(none.isEmpty)
        XCTAssertEqual(DynamicPluginsAPI.queryItems("flag"), [URLQueryItem(name: "flag", value: nil)])
    }

    // MARK: The pane's calls

    func testABridgeCallGoesToTheRelayWithThisDevicesToken() async throws {
        StubURLProtocol.handler = { _ in .init(status: 201, body: #"{"ok":true,"total":3}"#) }
        let store = makeStore(StubURLProtocol.makeClient())
        let call = PluginBridge.Call(id: "p7", method: "POST", path: Pane.api + "orders",
                                     body: #"{"n":1}"#, contentType: "application/json")
        let reply = await store.relay(call)
        let request = try XCTUnwrap(sent(method: "POST", path: Pane.api + "orders").first)
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer sec_test")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Content-Type"), "application/json")
        XCTAssertEqual(String(data: request.httpBody ?? Data(), encoding: .utf8), #"{"n":1}"#)
        XCTAssertEqual(reply, PluginReply(status: 201, ok: true, body: #"{"ok":true,"total":3}"#, contentType: "application/json"))
    }

    func testAQueryStringStaysAQueryInTheCall() async throws {
        StubURLProtocol.handler = { _ in .init(body: "[]") }
        let store = makeStore(StubURLProtocol.makeClient())
        _ = await store.relay(PluginBridge.Call(id: "p8", method: "GET", path: Pane.api + "orders?page=2&limit=10"))
        let request = try XCTUnwrap(StubURLProtocol.requests.first { $0.url?.path == Pane.api + "orders" })
        XCTAssertEqual(request.httpMethod, "GET")
        XCTAssertEqual(request.url?.query, "page=2&limit=10")
    }

    func testAPluginsOwnFailureComesBackInTheGatewayEnvelope() async throws {
        StubURLProtocol.handler = { _ in
            .init(status: 404, body: #"{"error":{"code":"plugin_api_missing","message":"this plugin has no api"}}"#)
        }
        let store = makeStore(StubURLProtocol.makeClient())
        let reply = await store.relay(PluginBridge.Call(id: "p1", method: "GET", path: Pane.api + "orders"))
        XCTAssertEqual(reply.status, 404)
        XCTAssertFalse(reply.ok)
        XCTAssertEqual(reply.contentType, "application/json")
        let error = try errorFields(reply.body)
        XCTAssertEqual(error["code"] as? String, "plugin_api_missing")
        XCTAssertEqual(error["message"] as? String, "this plugin has no api")
    }

    func testABridgeCallWithoutAServerAnswersSignedOut() async throws {
        let store = DynamicPluginsStore(api: { nil })
        let reply = await store.relay(PluginBridge.Call(id: "p1", method: "GET", path: Pane.api + "orders"))
        XCTAssertEqual(reply.status, 401)
        XCTAssertFalse(reply.ok)
        XCTAssertEqual(try errorFields(reply.body)["code"] as? String, "signed_out")
        XCTAssertTrue(StubURLProtocol.requests.isEmpty)
    }

    // MARK: The bundle id the app suggests

    func testTheSuggestedIdIsOneTheServerAccepts() {
        XCTAssertEqual(PluginBundle.suggestedId(from: "Track My Parcels!"), "track-my-parcels")
        XCTAssertEqual(PluginBundle.suggestedId(from: "  Élan 99  "), "lan-99", "a letter that is not ASCII cannot be an id")
        XCTAssertEqual(PluginBundle.suggestedId(from: "orders-tracker"), "orders-tracker")
        XCTAssertEqual(PluginBundle.suggestedId(from: "***"), "")
        XCTAssertEqual(PluginBundle.suggestedId(from: String(repeating: "a", count: 200)).count, 64)
        XCTAssertTrue(PluginBridge.isPluginId(PluginBundle.suggestedId(from: "Track My Parcels!")))
    }

    // MARK: The bridge: what a page may ask

    private func outcome(_ fields: [String: Any], isMainFrame: Bool = true,
                         framePath: String? = Pane.ui, pluginId: String = Pane.id) -> PluginBridge.Outcome {
        PluginBridge.validate(fields, isMainFrame: isMainFrame, framePath: framePath, pluginId: pluginId)
    }

    private func refusal(_ fields: [String: Any], isMainFrame: Bool = true,
                         framePath: String? = Pane.ui, pluginId: String = Pane.id) -> (id: String?, reason: PluginBridge.Refusal)? {
        guard case let .refused(id, reason) = outcome(fields, isMainFrame: isMainFrame, framePath: framePath, pluginId: pluginId) else { return nil }
        return (id, reason)
    }

    private func acceptedCall(_ fields: [String: Any], isMainFrame: Bool = true,
                              framePath: String? = Pane.ui, pluginId: String = Pane.id) -> PluginBridge.Call? {
        guard case let .call(call) = outcome(fields, isMainFrame: isMainFrame, framePath: framePath, pluginId: pluginId) else { return nil }
        return call
    }

    private func request(_ rest: String, method: String = "GET") -> [String: Any] {
        ["id": "p1", "method": method, "path": Pane.api + rest]
    }

    func testAGoodCallIsTakenAsThePageWroteIt() throws {
        let call = try XCTUnwrap(acceptedCall(["id": "p1", "method": "get", "path": Pane.api + "orders?page=2"]))
        XCTAssertEqual(call.id, "p1")
        XCTAssertEqual(call.method, "GET", "the relay wants it uppercased")
        XCTAssertEqual(call.path, Pane.api + "orders?page=2", "the prefix and the query go along unchanged")
        XCTAssertNil(call.body)
        XCTAssertNil(call.contentType)
        for method in ["GET", "post", "Put", "PATCH", "delete"] {
            XCTAssertNotNil(acceptedCall(request("orders", method: method)), method)
        }
    }

    func testTheBareApiRootIsForwardedForTheServerToJudge() throws {
        XCTAssertNotNil(acceptedCall(["id": "p1", "method": "GET", "path": Pane.api]))
    }

    func testAMethodOutsideTheFiveIsRefusedAndAnsweredToThePage() throws {
        for method in ["HEAD", "OPTIONS", "TRACE", "CONNECT", "PATCHED", ""] {
            let refused = try XCTUnwrap(refusal(["id": "p1", "method": method, "path": Pane.api + "orders"]))
            XCTAssertEqual(refused.reason, .badMethod, method)
            XCTAssertEqual(refused.id, "p1")
            XCTAssertEqual(refused.reason.status, 405)
            XCTAssertEqual(refused.reason.code, "plugin_bridge_method")
        }
    }

    func testAMessageFromAnywhereButThisPanesMainFrameGetsNothing() throws {
        let fields = request("orders")
        // A child frame the plugin embedded.
        XCTAssertEqual(try XCTUnwrap(refusal(fields, isMainFrame: false, framePath: Pane.ui)).reason, .notThisPane)
        XCTAssertEqual(try XCTUnwrap(refusal(fields, isMainFrame: false, framePath: nil)).reason, .notThisPane)
        // The pane's own frame, on a page that walked out of the prefix.
        XCTAssertEqual(try XCTUnwrap(refusal(fields, framePath: "/v1/plugins/other/ui/")).reason, .notThisPane)
        XCTAssertEqual(try XCTUnwrap(refusal(fields, framePath: "/v1/chat")).reason, .notThisPane)
        XCTAssertEqual(try XCTUnwrap(refusal(fields, framePath: "/v1/plugins")).reason, .notThisPane)
        // Another plugin's pane, even on its own address.
        XCTAssertEqual(try XCTUnwrap(refusal(fields, pluginId: "other")).reason, .notThisPane)
        // A frame that says nothing about its address is taken on the main-frame word alone.
        XCTAssertNotNil(acceptedCall(fields, framePath: nil))
        XCTAssertNil(refusal(fields, framePath: nil))
    }

    func testAPathThatLeavesThePluginsOwnApiIsRefused() throws {
        let escapes = [
            Pane.api + "../secret",
            Pane.api + "%2e%2e/secret",
            Pane.api + "orders/../../x",
            Pane.api + "orders%2F..%2F..%2Fx",
            Pane.api + "./x",
            Pane.api + "orders//x",
            Pane.api + "orders?q=a b",
            Pane.api + "orders#",
            "/v1/plugins/other/api/x",
            "/v1/plugins/orders-tracker/apis/x",
            "/v1/chat",
            "v1/plugins/orders-tracker/api/orders",
            "//evil.example/v1/plugins/orders-tracker/api/orders",
        ]
        for path in escapes {
            let refused = try XCTUnwrap(refusal(["id": "p1", "method": "GET", "path": path]), path)
            XCTAssertEqual(refused.reason, .badPath, path)
            XCTAssertEqual(refused.reason.status, 403)
            XCTAssertEqual(refused.reason.code, "plugin_bridge_path")
        }
    }

    func testAPathIsRefusedWhenThePluginIdIsNotOneTheServerAccepts() throws {
        // A pane of a plugin whose id the gateway would not name has nothing to relay to.
        let fields: [String: Any] = ["id": "p1", "method": "GET", "path": "/v1/plugins/a_b/api/x"]
        XCTAssertEqual(try XCTUnwrap(refusal(fields, framePath: "/v1/plugins/a_b/ui/", pluginId: "a_b")).reason, .badPath)
        XCTAssertEqual(try XCTUnwrap(refusal(fields, framePath: nil, pluginId: "a_b")).reason, .badPath)
    }

    func testABodyThisAppCannotSendIsRefused() throws {
        XCTAssertNil(refusal(request("orders", method: "POST").merging(["body": ""], uniquingKeysWith: { _, new in new })), "an empty body is no body")
        XCTAssertNil(refusal(["id": "p1", "method": "POST", "path": Pane.api + "orders", "body": NSNull()]))
        XCTAssertEqual(try XCTUnwrap(refusal(["id": "p1", "method": "POST", "path": Pane.api + "orders", "body": ["n": 1]])).reason, .badBody)
        XCTAssertEqual(try XCTUnwrap(refusal(["id": "p1", "method": "POST", "path": Pane.api + "orders", "body": 7])).reason, .badBody)
        XCTAssertEqual(try XCTUnwrap(refusal(["id": "p1", "method": "POST", "path": Pane.api + "orders",
                                              "body": String(repeating: "a", count: PluginBridge.maxBodyBytes + 1)])).reason, .badBody)
        XCTAssertNil(refusal(["id": "p1", "method": "POST", "path": Pane.api + "orders",
                              "body": String(repeating: "a", count: PluginBridge.maxBodyBytes)]), "the limit itself goes through")
        let refused = try XCTUnwrap(refusal(["id": "p1", "method": "POST", "path": Pane.api + "orders", "body": ["n": 1]]))
        XCTAssertEqual(refused.reason.status, 400)
        XCTAssertEqual(refused.reason.code, "plugin_bridge_body")
    }

    func testOnlyAJSONBodyTypePasses() throws {
        for type in ["text/plain", "application/x-www-form-urlencoded", "multipart/form-data", "text/json"] {
            let refused = try XCTUnwrap(refusal(["id": "p1", "method": "POST", "path": Pane.api + "x", "body": "{}", "contentType": type]))
            XCTAssertEqual(refused.reason, .badContentType, type)
            XCTAssertEqual(refused.reason.code, "plugin_bridge_content_type")
        }
        for type in ["application/json", " application/JSON ;charset=utf-8", "application/vnd.secretary+json"] {
            let call = try XCTUnwrap(acceptedCall(["id": "p1", "method": "POST", "path": Pane.api + "x", "body": "{}", "contentType": type]), type)
            XCTAssertEqual(call.contentType, type.trimmingCharacters(in: .whitespaces), "the page's own type is what is sent")
        }
    }

    func testAMessageThatIsNotARequestIsRefusedWithoutAnIdToAnswer() throws {
        for fields in [[String: Any](), ["id": ""], ["method": "GET"], ["id": 4, "method": "GET"],
                       ["id": String(repeating: "p", count: 65), "method": "GET"]] {
            let refused = try XCTUnwrap(refusal(fields))
            XCTAssertEqual(refused.reason, .malformed, "\(fields)")
            XCTAssertNil(refused.id, "there is nothing to answer back to")
        }
        let refused = try XCTUnwrap(refusal(["id": "p1", "path": Pane.api + "orders"]))
        XCTAssertEqual(refused.reason, .badMethod, "no method is not GET")
        XCTAssertEqual(refused.id, "p1")
    }

    // MARK: The answers themselves

    /// The arguments `replyScript` hands to the page's callback.
    private func arguments(of script: String) throws -> [Any] {
        guard let open = script.firstIndex(of: "["), let close = script.lastIndex(of: "]"), close > open else {
            throw NSError(domain: "test", code: 2, userInfo: [NSLocalizedDescriptionKey: "no argument array in \(script)"])
        }
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(script[open...close].utf8)) as? [Any])
    }

    func testTheAnswerCarriesItsArgumentsAsJSONSoThePageCannotBeToldToRunSomething() throws {
        // Everything a page could put in a body: quotes, a backslash, a newline, and the words that would end
        // the script and start another statement if the answer were built out of text.
        let body = #"""
            { "a\": 1 }
            </script>"); window.evil("x")
            """#
        let reply = PluginReply(status: 204, ok: true, body: body, contentType: "application/json; charset=utf-8")
        let script = try XCTUnwrap(PluginBridge.replyScript("p9", reply: reply))
        XCTAssertTrue(script.hasPrefix("if (window.\(PluginBridge.replyFunction)) window.\(PluginBridge.replyFunction).apply(null, ["))
        let args = try arguments(of: script)
        XCTAssertEqual(args.count, 5)
        XCTAssertEqual(args[0] as? String, "p9")
        XCTAssertEqual(args[1] as? Int, 204)
        XCTAssertEqual(args[2] as? Bool, true)
        XCTAssertEqual(args[3] as? String, body)
        XCTAssertEqual(args[4] as? String, "application/json; charset=utf-8")
        XCTAssertNil(PluginBridge.replyScript("", reply: reply))
        XCTAssertNil(PluginBridge.replyScript(String(repeating: "p", count: 65), reply: reply))
    }

    func testARefusalIsAnsweredToTheIdItCameWithAndDroppedWithoutOne() throws {
        let script = try XCTUnwrap(PluginBridge.refusalScript("p3", reason: .badMethod))
        let args = try arguments(of: script)
        XCTAssertEqual(args[0] as? String, "p3")
        XCTAssertEqual(args[1] as? Int, 405)
        XCTAssertEqual(args[2] as? Bool, false)
        XCTAssertEqual(args[4] as? String, "application/json")
        let error = try errorFields(XCTUnwrap(args[3] as? String))
        XCTAssertEqual(error["code"] as? String, "plugin_bridge_method")
        XCTAssertNotNil(error["message"] as? String)
        XCTAssertNil(PluginBridge.refusalScript(nil, reason: .malformed))
    }

    func testTheErrorBodyIsTheShapeEveryAppAlreadyReads() throws {
        let error = try errorFields(PluginBridge.errorBody(code: "plugin_bridge_path", message: "The call must stay inside this plugin's own api/."))
        XCTAssertEqual(error["code"] as? String, "plugin_bridge_path")
        XCTAssertEqual(error["message"] as? String, "The call must stay inside this plugin's own api/.")
    }

    // MARK: The rules the server spells

    func testThePluginIdRuleMirrorsTheServer() {
        for id in ["x", "0", "orders-tracker", "a0", String(repeating: "a", count: 64)] {
            XCTAssertTrue(PluginBridge.isPluginId(id), id)
        }
        for id in ["", "-x", "Orders", "a_b", "a.b", "a b", "ü", "../x", String(repeating: "a", count: 65)] {
            XCTAssertFalse(PluginBridge.isPluginId(id), id)
        }
    }

    func testTheSafeRestRuleMirrorsTheServer() {
        for rest in ["", "/orders/", "orders", "orders/1/items", "a-b_c.d~e", "f:g@h",
                     String(repeating: "a", count: 512)] {
            XCTAssertTrue(PluginBridge.isSafeRest(rest), rest)
        }
        for rest in ["orders/../x", "orders/./x", "orders//x", "orders?", "a b", "ö",
                     "orders#x", String(repeating: "a", count: 513)] {
            XCTAssertFalse(PluginBridge.isSafeRest(rest), rest)
        }
    }

    func testTheJSONTypeRule() {
        XCTAssertTrue(PluginBridge.isJSON("application/json"))
        XCTAssertTrue(PluginBridge.isJSON("application/json;charset=utf-8"))
        XCTAssertTrue(PluginBridge.isJSON("application/vnd.api+json"))
        XCTAssertFalse(PluginBridge.isJSON("text/json"))
        XCTAssertFalse(PluginBridge.isJSON("application/octet-stream"))
        XCTAssertFalse(PluginBridge.isJSON(""))
    }

    func testOnlyThePagesOwnAddressIsThePane() {
        XCTAssertTrue(PluginBridge.isPanePath(Pane.ui, pluginId: Pane.id))
        XCTAssertTrue(PluginBridge.isPanePath("/v1/plugins/orders-tracker/ui", pluginId: Pane.id))
        XCTAssertTrue(PluginBridge.isPanePath(Pane.ui + "deep/page.html", pluginId: Pane.id))
        XCTAssertFalse(PluginBridge.isPanePath(Pane.api + "orders", pluginId: Pane.id))
        XCTAssertFalse(PluginBridge.isPanePath("/v1/plugins/other/ui/", pluginId: Pane.id))
        XCTAssertFalse(PluginBridge.isPanePath("/v1/plugins", pluginId: Pane.id))
    }

    // MARK: Nothing written as an escape

    /// A `%` is refused where it is written, so there is no decoding step left that a `..` could arrive through.
    func testAnEscapeIsRefusedAsWrittenAndNotDecodedFirst() throws {
        let escapes = ["%2e%2e/secret", "orders/%2e%2e/admin", "orders/%2E%2E/admin", "orders/%252e%252e/admin",
                       "orders/%252E%252E/admin", "orders%2F..%2F..%2Fx", "x%2Fitems", "orders%20x", "orders%23x",
                       "%2f", "%", "orders/%00x"]
        for rest in escapes {
            XCTAssertFalse(PluginBridge.isSafeRest(rest), rest)
            XCTAssertNil(PluginBridge.relayPath(Pane.api + rest, pluginId: Pane.id), rest)
            XCTAssertEqual(try XCTUnwrap(refusal(["id": "p1", "method": "GET", "path": Pane.api + rest])).reason,
                           .badPath, rest)
        }
    }

    func testABackslashAndAHashAreNotPathCharacters() throws {
        let marks = ["orders\\admin", "orders\\..\\admin", "..\\admin", "orders#top", "orders#", "a#b"]
        for rest in marks {
            XCTAssertFalse(PluginBridge.isSafeRest(rest), rest)
            XCTAssertNil(PluginBridge.relayPath(Pane.api + rest, pluginId: Pane.id), rest)
            XCTAssertEqual(try XCTUnwrap(refusal(["id": "p1", "method": "GET", "path": Pane.api + rest])).reason,
                           .badPath, rest)
        }
    }

    // MARK: The address a call really lands on

    func testTheCallIsRebuiltOnTheGatewayAndKeepsItsOwnPrefix() throws {
        let base = try XCTUnwrap(URL(string: "https://gateway.test:8443"))
        let nested = try XCTUnwrap(PluginBridge.relayURL(base: base, pluginId: Pane.id,
                                                         path: Pane.api + "orders/1/items?page=2"))
        XCTAssertEqual(nested.scheme, "https")
        XCTAssertEqual(nested.host, "gateway.test")
        XCTAssertEqual(nested.port, 8443)
        XCTAssertEqual(nested.path, Pane.api + "orders/1/items", "a plain nested path arrives as itself")
        XCTAssertTrue(nested.absoluteString.hasPrefix("https://gateway.test:8443" + Pane.api), "and stays under it")
        XCTAssertNotNil(PluginBridge.relayURL(base: base, pluginId: Pane.id, path: Pane.api),
                        "the plugin's own root is its own too")
        XCTAssertNotNil(PluginBridge.relayURL(base: base, pluginId: Pane.id, path: Pane.api + "orders/"),
                        "a trailing slash does not move the path")
        // The gateway's own address is what counts: a base that is not http, or is another host, sends nothing.
        XCTAssertNil(PluginBridge.relayURL(base: try XCTUnwrap(URL(string: "file:///tmp")), pluginId: Pane.id,
                                           path: Pane.api + "orders"))
        XCTAssertNil(PluginBridge.relayURL(base: base, pluginId: Pane.id, path: "https://evil.test" + Pane.api + "x"))
    }

    func testAnAddressThatIsNotThisPluginsOwnApiIsRefused() throws {
        let base = try XCTUnwrap(URL(string: "https://gateway.test"))
        let leaves = [
            "/v1/plugins/other/api/x",                     // another plugin, however plainly written
            "/v1/plugins/orders-tracker/ui/page.html",     // the page is not the api
            "/v1/plugins/orders-tracker/apis/x",
            Pane.api + "%2e%2e/admin",
            Pane.api + "orders/%252e%252e/admin",
            Pane.api + "orders%2F..%2F..%2Fx",
            Pane.api + "orders\\admin",
            Pane.api + "orders#x",
            Pane.api + "../x",
            "/v1/plugins/orders-tracker/api",
            "/v1/chat",
            "v1/plugins/orders-tracker/api/orders",
            "//evil.test/v1/plugins/orders-tracker/api/x",
        ]
        for path in leaves {
            XCTAssertNil(PluginBridge.relayURL(base: base, pluginId: Pane.id, path: path), path)
        }
    }

    func testThePaneKeepsOnlyAnAddressOfItsOwnSpelledPlainly() {
        XCTAssertTrue(PluginBridge.paneStaysHere(Pane.ui, pluginId: Pane.id))
        XCTAssertTrue(PluginBridge.paneStaysHere(Pane.ui + "deep/page.html", pluginId: Pane.id))
        XCTAssertTrue(PluginBridge.paneStaysHere("/v1/plugins/orders-tracker/ui", pluginId: Pane.id))
        let leaves = [
            "/v1/plugins/orders-tracker/ui/%2e%2e/admin",
            "/v1/plugins/orders-tracker/ui/%252e%252e/admin",
            "/v1/plugins/orders-tracker/ui/%2fsecret",
            "/v1/plugins/orders-tracker/ui/%2Fsecret",
            "/v1/plugins/orders-tracker/ui\\..\\admin",
            "/v1/plugins/orders-tracker/ui#x",
            "/v1/plugins/other/ui/",
            "/v1/chat",
        ]
        for written in leaves {
            XCTAssertFalse(PluginBridge.paneStaysHere(written, pluginId: Pane.id), written)
        }
        XCTAssertFalse(PluginBridge.isPlainPath("/a%2eb"), "%2e is refused wherever it is written")
        XCTAssertFalse(PluginBridge.isPlainPath("/a%2Fb"))
        XCTAssertFalse(PluginBridge.isPlainPath("/a\\b"))
        XCTAssertTrue(PluginBridge.isPlainPath(Pane.ui + "orders.json"))
        // A walk-out written straight into the path is refused too, not only an escape-written one.
        XCTAssertFalse(PluginBridge.paneStaysHere("/v1/plugins/orders-tracker/ui/../x", pluginId: Pane.id))
        XCTAssertFalse(PluginBridge.paneStaysHere("/v1/plugins/orders-tracker/ui/./x", pluginId: Pane.id))
    }

    // MARK: The store checks the address before it sends

    func testACallForAnotherPluginIsAnsweredWithoutReachingTheNetwork() async throws {
        StubURLProtocol.handler = { _ in .init(body: "{}") }
        let store = makeStore(StubURLProtocol.makeClient())
        let reply = await store.relay(PluginBridge.Call(id: "p9", method: "GET", path: "/v1/plugins/other/api/x"),
                                      pluginId: Pane.id)
        XCTAssertEqual(reply.status, 403)
        XCTAssertFalse(reply.ok)
        XCTAssertEqual(try errorFields(reply.body)["code"] as? String, "plugin_bridge_path")
        XCTAssertTrue(StubURLProtocol.requests.isEmpty, "nothing left the phone")
    }

    func testANestedCallOfThisPluginsOwnStillGoesOut() async throws {
        StubURLProtocol.handler = { _ in .init(body: #"{"ok":true}"#) }
        let store = makeStore(StubURLProtocol.makeClient())
        let reply = await store.relay(PluginBridge.Call(id: "p10", method: "GET", path: Pane.api + "orders/1/items"),
                                      pluginId: Pane.id)
        XCTAssertTrue(reply.ok)
        let request = try XCTUnwrap(sent(method: "GET", path: Pane.api + "orders/1/items").first)
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer sec_test")
    }
}
