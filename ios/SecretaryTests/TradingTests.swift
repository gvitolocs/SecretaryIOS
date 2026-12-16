import XCTest
@testable import Secretary

/// The LucinaTrading contract (`lucina-trading serve`, read here through the gateway's plugin proxy) as this app
/// decodes it: the same field under both spellings, a default instead of a broken screen when a field never came,
/// the journal's rows whatever shape they arrive in, and the server's own sentence on a refusal.
@MainActor
final class TradingTests: XCTestCase {
    override func setUp() {
        super.setUp()
        StubURLProtocol.requests = []
        StubURLProtocol.handler = nil
    }

    override func tearDown() {
        StubURLProtocol.handler = nil
        StubURLProtocol.requests = []
        super.tearDown()
    }

    // MARK: Fixtures

    private enum Fixture {
        /// The whole desk: one paper venue that answers and one live venue that is named but failing.
        static let overview = """
        {"asOf":"2026-12-16T09:14:00Z","totalValueEur":1234.5,
         "policy":{"baseCurrency":"EUR","experimentalCapital":500,"liveAuthorized":false,
                   "maximumDailyLoss":25,"maximumPositionSize":100},
         "venues":[{"venue":"bitvavo","mode":"paper",
                    "cash":[{"currency":"EUR","available":400.25,"inOrder":10}],
                    "positions":[{"symbol":"BTC","quantity":0.01,"avg_price":40000,"lastPrice":41000,
                                  "valueEur":410,"unrealisedEur":10}],
                    "openOrders":[{"orderId":"o-1","symbol":"BTC","side":"buy","orderType":"limit",
                                   "quantity":0.01,"price":39000,"status":"open"}]},
                   {"venue":"kraken","mode":"live","error":"the keys are frozen",
                    "open_orders":[{"symbol":"ETH","side":"sell","type":"market","status":"unknown"}]}]}
        """

        static let watchlist = """
        {"watchlist":[{"symbol":"btc/eur","venue":"bitvavo","strategies":["ma-cross","grid"]},
                      {"symbol":"ETH"}]}
        """

        /// A strategy list that names one of them only by its own title.
        static let strategies = """
        {"strategies":[{"id":"ma-cross","name":"Moving average cross","description":"Follows two averages"},
                       {"name":"grid"}]}
        """

        /// The one answer the service writes in snake_case.
        static let meter = """
        {"as_of":"2026-12-16T09:00:00Z","bars_available":180,"close":41234.5,"score":0.62,
         "label":"Moderate buy","confidence":0.4,"disclaimer":"This is not investment advice.",
         "components":[{"name":"trend","score":0.8,"weight":0.5,
                        "groups":[{"name":"ema","score":0.9}],
                        "votes":[{"indicator":"ema_50_200","value":1.2,"vote":0.7,"reason":"the fast line is above"},
                                 {"indicator":"adx","withheld":true}]}]}
        """

        /// The signals list under the name the plugin gave it in the newer build.
        static let signals = """
        {"items":[{"symbol":"BTC","venue":"bitvavo","meter":{"score":0.6,"label":"Moderate buy","confidence":0.4},
                   "strategies":[{"id":"ma-cross","signal":"enter","edge_verdict":"edge"},
                                 {"strategy":"grid","action":"exit","verdict":"no edge"}],
                   "holding":{"qty":0.01,"entry_price":40000,
                              "hold_check":{"action":"stop-loss","stop":39000,"reason":"under the trail"}}}]}
        """

        static let signalsUnderAnotherName = """
        {"signals":[{"symbol":"ETH","venue":"kraken","strategies":[{"strategyId":"grid","signal":"hold"}]}]}
        """

        /// One proposal the owner can still approve, and one the desk has already answered for.
        static let proposals = """
        {"proposals":[{"id":"p-1","createdAt":"2026-12-16T09:00:00Z","expiresAt":"2099-01-01T00:00:00Z",
                       "status":"pending","symbol":"BTC","venue":"bitvavo","side":"buy","orderType":"limit",
                       "quantity":0.01,"limitPrice":40000,"estimatedValueEur":400,
                       "rationale":["the trend is up","there is edge"],
                       "meter":{"score":0.6,"label":"Moderate buy"},"strategies":["ma-cross"],
                       "risk":{"decision":"allow","reasons":[]}},
                      {"proposal_id":"p-2","status":"approved","symbol":"ETH","side":"SELL",
                       "expiresAt":"2020-01-01T00:00:00Z","risk":{"decision":"blocked","reasons":["the daily loss"]}}]}
        """

        static let approve = """
        {"proposal":{"id":"p-1","status":"approved","symbol":"BTC","side":"buy"},
         "confirm":{"code":"481920","expiresAt":"2026-12-16T09:01:00Z"}}
        """

        static let confirmPlaced = """
        {"proposal":{"id":"p-1","status":"placed"},
         "order":{"orderId":"o-9","status":"open","symbol":"BTC","side":"buy",
                  "filled_quantity":0.004,"average_price":40100}}
        """

        static let confirmRefused = """
        {"order":{"status":"rejected","error":"not enough EUR"}}
        """

        /// The confirm call's other answer: the desk is still waiting on the exchange.
        static let confirmMystery = """
        {"order":{"orderId":"o-9","status":"submitted"},"proposal":{"id":"p-1","status":"pending"}}
        """

        /// A journal the plugin wrote with fields this app has never been told about.
        static let journal = """
        {"orders":[{"symbol":"BTC","venue":"bitvavo","side":"buy","status":"open","quantity":0.01,"price":40000,
                    "created_at":"2026-12-16T09:00:00Z","extra":"kept","note":null},
                   {"name":"grid recheck","decision":"wait"},
                   "a line that is not an object"],
         "fills":[{"symbol":"ETH","filled_quantity":2}],
         "decisions":[]}
        """

        static let refusal = """
        {"error":{"code":"risk_blocked","message":"The daily loss limit is spent."}}
        """

        /// A server that wrote its sentence where the object belongs.
        static let plainRefusal = """
        {"error":"no such plugin"}
        """
    }

    // MARK: The desk

    func testTheOverviewReadsEveryVenueAndItsRows() throws {
        let overview = try Fixtures.decode(TradingOverview.self, Fixture.overview)
        XCTAssertEqual(overview.totalValueEur, 1234.5)
        XCTAssertEqual(overview.asOfDate?.timeIntervalSince1970 ?? 0, 1_797_412_440, accuracy: 1)
        XCTAssertEqual(overview.policy.baseCurrency, "EUR")
        XCTAssertEqual(overview.policy.experimentalCapital, 500)
        XCTAssertFalse(overview.policy.liveAuthorized, "the desk is on paper until it says otherwise")
        XCTAssertEqual(overview.positionCount, 1)
        XCTAssertEqual(overview.openOrderCount, 2, "the second venue writes its orders in snake_case")
        XCTAssertEqual(overview.venues.map(\.venue), ["bitvavo", "kraken"])
        XCTAssertEqual(overview.venues[0].kind, .paper)
        XCTAssertEqual(overview.venues[0].kind.title, "Paper")
        XCTAssertEqual(overview.venues[1].kind, .live)
        XCTAssertEqual(overview.venues[1].error, "the keys are frozen")
    }

    func testAVenuesMoneyAndOrdersAreReadUnderBothSpellings() throws {
        let venue = try Fixtures.decode(TradingOverview.self, Fixture.overview).venues
        let bitvavo = venue[0]
        XCTAssertEqual(bitvavo.cash.map(\.currency), ["EUR"])
        XCTAssertEqual(bitvavo.cash.first?.available, 400.25)
        XCTAssertEqual(bitvavo.cash.first?.inOrder, 10)
        let position = try XCTUnwrap(bitvavo.positions.first)
        XCTAssertEqual(position.quantity, 0.01)
        XCTAssertEqual(position.avgPrice, 40000, "avg_price is the same field")
        XCTAssertEqual(position.valueEur, 410)
        XCTAssertTrue(position.isGain)
        XCTAssertEqual(bitvavo.openOrders.first?.id, "o-1")
        XCTAssertTrue(try XCTUnwrap(bitvavo.openOrders.first).canCancel)

        let kraken = try XCTUnwrap(venue.last?.openOrders.first)
        XCTAssertFalse(kraken.canCancel, "an order the server never named cannot be cancelled")
        XCTAssertEqual(kraken.id, "ETH-sell-market-unknown", "so the row is keyed by what it says")
        XCTAssertEqual(kraken.orderType, "market", "type is the same field")
        XCTAssertNil(kraken.quantity)
    }

    func testADeskThatAnswersWithNothingIsAPortfolioOfZero() throws {
        XCTAssertEqual(try Fixtures.decode(TradingOverview.self, "{}"), TradingOverview.empty)
        XCTAssertEqual(TradingOverview.empty.policy, TradingPolicy.fallback)
        XCTAssertNil(TradingOverview.empty.asOfDate)
        XCTAssertEqual(TradingOverview.empty.positionCount, 0)
    }

    func testAVenueThatNamesItsModeInAnotherWayIsStillOff() {
        XCTAssertEqual(TradingVenueKind(raw: " LIVE "), .live)
        XCTAssertEqual(TradingVenueKind(raw: "paper"), .paper)
        XCTAssertEqual(TradingVenueKind(raw: ""), .off)
        XCTAssertEqual(TradingVenueKind(raw: "disabled"), .off)
        XCTAssertEqual(TradingVenueKind(raw: "off").title, "Off")
    }

    // MARK: Watchlist and strategies

    func testTheWatchlistUpperCasesTheSymbolAndKeysItByItsVenue() throws {
        let list = try Fixtures.decode(TradingWatchlist.self, Fixture.watchlist)
        XCTAssertEqual(list.items.count, 2)
        XCTAssertEqual(list.items[0].symbol, "BTC/EUR")
        XCTAssertEqual(list.items[0].id, "bitvavo|BTC/EUR")
        XCTAssertEqual(list.items[0].strategies, ["ma-cross", "grid"])
        XCTAssertEqual(list.items[1].venue, "")
        XCTAssertEqual(list.items[1].strategies, [])
        XCTAssertEqual(try Fixtures.decode(TradingWatchlist.self, "{}"), TradingWatchlist.empty)
    }

    func testTheWatchlistGoesBackTheWayTheServerWroteIt() throws {
        let list = try Fixtures.decode(TradingWatchlist.self, Fixture.watchlist)
        let data = try JSONEncoder().encode(list)
        let body = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(Set(body.keys), ["items"], "the PUT body is the list and nothing else")
        let items = try XCTUnwrap(body["items"] as? [[String: Any]])
        XCTAssertEqual(Set(try XCTUnwrap(items.first).keys), ["symbol", "venue", "strategies"])
        XCTAssertEqual(items[0]["symbol"] as? String, "BTC/EUR")
        XCTAssertEqual(try Fixtures.decode(TradingWatchlist.self, String(data: data, encoding: .utf8) ?? ""), list,
                       "what this app sends is what the server sent")
    }

    func testAStrategyWithoutAnIdIsNamedByItsTitle() throws {
        let strategies = try Fixtures.decode(TradingStrategiesResponse.self, Fixture.strategies).strategies
        XCTAssertEqual(strategies.map(\.id), ["ma-cross", "grid"])
        XCTAssertEqual(strategies[0].detail, "Follows two averages")
        XCTAssertEqual(strategies[1].name, "grid")
        XCTAssertTrue(strategies[1].detail.isEmpty)
        XCTAssertTrue(try Fixtures.decode(TradingStrategiesResponse.self, "{}").strategies.isEmpty)
    }

    // MARK: The meter

    func testTheMeterIsReadOutOfTheSnakeCaseAnswer() throws {
        let meter = try Fixtures.decode(TradingMeter.self, Fixture.meter)
        XCTAssertEqual(meter.asOf, "2026-12-16T09:00:00Z")
        XCTAssertEqual(meter.barsAvailable, 180)
        XCTAssertEqual(meter.close, 41234.5)
        XCTAssertEqual(try XCTUnwrap(meter.score), 0.62, accuracy: 0.0001)
        XCTAssertEqual(meter.label, "Moderate buy")
        XCTAssertEqual(try XCTUnwrap(meter.confidence), 0.4, accuracy: 0.0001)
        XCTAssertEqual(meter.disclaimer, "This is not investment advice.")
        let component = try XCTUnwrap(meter.components.first)
        XCTAssertEqual(component.name, "trend")
        XCTAssertEqual(try XCTUnwrap(component.weight), 0.5, accuracy: 0.0001)
        XCTAssertEqual(component.groups.map(\.name), ["ema"])
        XCTAssertEqual(component.votes.count, 2)
        XCTAssertEqual(component.votes[0].indicator, "ema_50_200")
        XCTAssertEqual(component.votes[0].reason, "the fast line is above")
        XCTAssertTrue(component.votes[1].withheld)
        XCTAssertNil(component.votes[1].vote, "a withheld vote carries no number")
    }

    func testTheNeedleStaysInsideTheScale() throws {
        let meter = try Fixtures.decode(TradingMeter.self, Fixture.meter)
        XCTAssertEqual(meter.needle, 0.62, accuracy: 0.0001)
        XCTAssertEqual(try Fixtures.decode(TradingMeter.self, #"{"score":3}"#).needle, 1)
        XCTAssertEqual(try Fixtures.decode(TradingMeter.self, #"{"score":-9}"#).needle, -1)
        let empty = try Fixtures.decode(TradingMeter.self, "{}")
        XCTAssertEqual(empty.needle, 0)
        XCTAssertNil(empty.label)
        XCTAssertTrue(empty.components.isEmpty)
    }

    // MARK: Signals

    func testTheSignalsComeWhicheverNameThePluginGaveThem() throws {
        let items = try Fixtures.decode(TradingSignalsResponse.self, Fixture.signals).items
        XCTAssertEqual(items.count, 1)
        let btc = items[0]
        XCTAssertEqual(btc.id, "bitvavo|BTC")
        XCTAssertEqual(btc.meter?.label, "Moderate buy")
        XCTAssertEqual(btc.strategies.count, 2)
        XCTAssertEqual(btc.strategies[0].id, "ma-cross")
        XCTAssertEqual(btc.strategies[0].kind, .enter)
        XCTAssertEqual(btc.strategies[0].kind.title, "Enter")
        XCTAssertEqual(btc.strategies[0].edgeVerdict, "edge", "edge_verdict is the same field")
        XCTAssertEqual(btc.strategies[1].id, "grid", "a strategy is keyed by its own name")
        XCTAssertEqual(btc.strategies[1].kind, .exit, "action is the same field")
        XCTAssertEqual(try XCTUnwrap(btc.holding).quantity, 0.01)
        XCTAssertEqual(try XCTUnwrap(btc.holding).entryPrice, 40000)
        let check = try XCTUnwrap(btc.holding?.holdCheck)
        XCTAssertEqual(check.action, "stop-loss")
        XCTAssertEqual(check.stop, 39000)
        XCTAssertEqual(check.rationale, "under the trail", "reason is the same field")

        let other = try Fixtures.decode(TradingSignalsResponse.self, Fixture.signalsUnderAnotherName).items
        XCTAssertEqual(other.map(\.symbol), ["ETH"])
        XCTAssertEqual(other.first?.strategies.first?.id, "grid")
        XCTAssertEqual(other.first?.strategies.first?.kind, .hold, "a word this app does not know is a hold")
        XCTAssertNil(other.first?.meter)
        XCTAssertNil(other.first?.holding)
        XCTAssertTrue(try Fixtures.decode(TradingSignalsResponse.self, "{}").items.isEmpty)
    }

    func testTheItemsNameWinsOverTheSignalsName() throws {
        let both = try Fixtures.decode(TradingSignalsResponse.self,
                                      #"{"items":[{"symbol":"BTC"}],"signals":[]}"#).items
        XCTAssertEqual(both.map(\.symbol), ["BTC"])
    }

    // MARK: Proposals

    func testAProposalKnowsWhetherItCanStillBeApproved() throws {
        let proposals = try Fixtures.decode(TradingProposalsResponse.self, Fixture.proposals).proposals
        XCTAssertEqual(proposals.count, 2)
        let open = proposals[0]
        XCTAssertEqual(open.id, "p-1")
        XCTAssertEqual(open.status, "pending")
        XCTAssertTrue(open.isBuy)
        XCTAssertEqual(open.quantity, 0.01)
        XCTAssertEqual(open.limitPrice, 40000)
        XCTAssertEqual(open.estimatedValueEur, 400)
        XCTAssertEqual(open.rationale, ["the trend is up", "there is edge"])
        XCTAssertEqual(open.strategies, ["ma-cross"])
        XCTAssertEqual(open.meter?.label, "Moderate buy")
        XCTAssertFalse(open.isExpired)
        XCTAssertFalse(open.isRiskBlocked)
        XCTAssertTrue(open.canApprove)

        let decided = proposals[1]
        XCTAssertEqual(decided.id, "p-2", "proposal_id is the same field")
        XCTAssertFalse(decided.isBuy)
        XCTAssertTrue(decided.isExpired)
        XCTAssertTrue(decided.isRiskBlocked)
        XCTAssertFalse(decided.canApprove, "a proposal that is already answered has nothing left to approve")
        XCTAssertEqual(decided.risk?.title, "Blocked")
        XCTAssertEqual(decided.risk?.reasons, ["the daily loss"])
        XCTAssertTrue(try Fixtures.decode(TradingProposalsResponse.self, "{}").proposals.isEmpty)
    }

    func testTheRiskGateSaysWhatItDecidedInWordsTheOwnerReads() throws {
        XCTAssertEqual(try Fixtures.decode(TradingRisk.self, #"{"decision":"allow"}"#).title, "Allowed")
        XCTAssertEqual(try Fixtures.decode(TradingRisk.self, #"{"verdict":""}"#).title, "Allowed")
        XCTAssertEqual(try Fixtures.decode(TradingRisk.self, #"{"decision":"warn"}"#).title, "With a warning")
        XCTAssertFalse(try Fixtures.decode(TradingRisk.self, #"{"decision":"pass"}"#).isBlocked)
        let blocked = try Fixtures.decode(TradingRisk.self, #"{"decision":"no","reasons":["the daily loss"]}"#)
        XCTAssertTrue(blocked.isBlocked)
        XCTAssertEqual(blocked.reasons, ["the daily loss"])
        XCTAssertEqual(try Fixtures.decode(TradingRisk.self, #"{"decision":"maybe"}"#).title, "maybe",
                       "a word this app has not met is the desk's own word")
    }

    func testApprovingHandsBackTheCodeAndWhenItStopsWorking() throws {
        let reply = try Fixtures.decode(TradingApproveResponse.self, Fixture.approve)
        XCTAssertEqual(reply.proposal?.status, "approved")
        XCTAssertEqual(reply.confirm?.code, "481920")
        XCTAssertNotNil(reply.confirm?.expiresAtDate)
        let nothing = try Fixtures.decode(TradingApproveResponse.self, "{}")
        XCTAssertNil(nothing.proposal)
        XCTAssertNil(nothing.confirm)
    }

    // MARK: What a confirmation ended as

    func testTheProposalsOwnStatusIsReadFromTheAnswer() throws {
        let reply = try Fixtures.decode(TradingConfirmResponse.self, Fixture.confirmPlaced)
        XCTAssertEqual(reply.proposal?.status, "placed")
        let order = try XCTUnwrap(reply.order)
        XCTAssertTrue(order.isPlaced)
        XCTAssertFalse(order.isUnknown)
        XCTAssertFalse(order.isFailed)
        XCTAssertEqual(order.filledQuantity, 0.004)
        XCTAssertEqual(order.averagePrice, 40100)
        XCTAssertEqual(TradingStore.outcome(order: order, proposal: reply.proposal),
                       .placed("Order o-9 is at the venue."))
    }

    func testAVenueThatRefusedTheOrderSaysWhy() throws {
        let reply = try Fixtures.decode(TradingConfirmResponse.self, Fixture.confirmRefused)
        let order = try XCTUnwrap(reply.order)
        XCTAssertTrue(order.isFailed)
        XCTAssertEqual(TradingStore.outcome(order: order, proposal: reply.proposal),
                       .failed("not enough EUR"))
    }

    func testAnAnswerTheDeskCannotNameIsUnknownAndIsNeverSentAgain() throws {
        let reply = try Fixtures.decode(TradingConfirmResponse.self, Fixture.confirmMystery)
        let order = try XCTUnwrap(reply.order)
        XCTAssertTrue(order.isUnknown, "submitted is still an answer the exchange owes")
        XCTAssertFalse(order.isPlaced)
        XCTAssertEqual(TradingStore.outcome(order: order, proposal: reply.proposal), .unknown)

        // No order at all: only the proposal's own word decides, and anything else stays unknown.
        let pending = try Fixtures.decode(TradingConfirmResponse.self, #"{"proposal":{"id":"p-1","status":"pending"}}"#)
        XCTAssertEqual(TradingStore.outcome(order: nil, proposal: pending.proposal), .unknown)
        let sent = try Fixtures.decode(TradingConfirmResponse.self, #"{"proposal":{"id":"p-1","status":"filled"}}"#)
        XCTAssertEqual(TradingStore.outcome(order: nil, proposal: sent.proposal),
                       .placed("The order was sent. The Desk shows what came of it."))
        let refused = try Fixtures.decode(TradingConfirmResponse.self,
                                         #"{"proposal":{"id":"p-1","status":"rejected","error":"the market closed"}}"#)
        XCTAssertEqual(TradingStore.outcome(order: nil, proposal: refused.proposal), .failed("the market closed"))
        XCTAssertEqual(TradingStore.outcome(order: nil, proposal: nil), .unknown)
    }

    // MARK: Journal

    func testAJournalRowShowsTheFieldsItActuallyCarried() throws {
        let journal = try Fixtures.decode(TradingJournal.self, Fixture.journal)
        XCTAssertEqual(journal.orders.count, 3)
        XCTAssertEqual(journal.fills.count, 1)
        XCTAssertTrue(journal.decisions.isEmpty)
        XCTAssertFalse(journal.isEmpty)

        let first = journal.orders[0]
        XCTAssertEqual(first.title, "BTC")
        XCTAssertEqual(first.lines.map { $0.key },
                       ["symbol", "venue", "side", "status", "quantity", "price", "created_at", "extra"],
                       "the readable fields first, then whatever else came, alphabetically")
        XCTAssertEqual(first.lines.map { $0.text }, ["BTC", "bitvavo", "buy", "open", "0.01", "40000",
                                                     "2026-12-16T09:00:00Z", "kept"],
                       "a whole number loses its fraction, and a null is no line at all")
        XCTAssertEqual(journal.orders[1].title, "grid recheck", "a row without a symbol is titled by its name")
        XCTAssertEqual(journal.orders[1].lines.map { $0.key }, ["decision", "name"])
        XCTAssertEqual(journal.orders[2].lines.map { $0.text }, ["a line that is not an object"])
        XCTAssertTrue(journal.orders[2].title.isEmpty)
        XCTAssertEqual(journal.fills[0].lines.map { $0.text }, ["ETH", "2"])
        XCTAssertTrue(try Fixtures.decode(TradingJournal.self, "{}").isEmpty)
    }

    // MARK: Refusals

    func testTheServersOwnSentenceIsWhatTheScreenSays() throws {
        let refusal = try Fixtures.decode(TradingAPIError.self, Fixture.refusal)
        XCTAssertEqual(refusal.error?.code, "risk_blocked")
        XCTAssertEqual(refusal.sentence(status: 400), "The daily loss limit is spent.")
        XCTAssertEqual(try Fixtures.decode(TradingAPIError.self, Fixture.plainRefusal).sentence(status: 400),
                       "no such plugin")
    }

    func testARefusalThatSaidNothingGetsThisAppsOwn() throws {
        XCTAssertEqual(try Fixtures.decode(TradingAPIError.self, "{}").sentence(status: 404),
                       TradingClient.fallbackMessage(status: 404))
        XCTAssertEqual(TradingClient.fallbackMessage(status: 404), "The trading desk refused the request (404).")
        XCTAssertEqual(TradingClient.fallbackMessage(status: 503), "The trading desk had a problem. Please try again.")
    }

    func testA401NeverSaysUnauthorized() throws {
        XCTAssertEqual(try Fixtures.decode(TradingAPIError.self, Fixture.refusal).sentence(status: 401),
                       TradingClient.unreachableMessage,
                       "to the owner a bad token only means the desk is not there")
        XCTAssertEqual(try Fixtures.decode(TradingAPIError.self, "{}").sentence(status: 401),
                       TradingClient.unreachableMessage)
    }

    // MARK: Addresses

    func testEveryCallIsMadeThroughThePluginsOwnProxy() throws {
        XCTAssertEqual(TradingClient.apiPath(pluginId: "lucina-trading", "overview"),
                       "/v1/plugins/lucina-trading/api/overview")
        XCTAssertEqual(TradingClient.apiPath(pluginId: "a b/c", "x"), "/v1/plugins/a%20b%2Fc/api/x",
                       "an id can never open a route that is not its own")
        XCTAssertEqual(TradingClient.segment("BTC/EUR"), "BTC%2FEUR")
        XCTAssertEqual(TradingProposalFilter.open.rawValue, "open")
        XCTAssertEqual(TradingProposalFilter.all.title, "All")
    }

    func testAnAddressIsBuiltOnTopOfTheServersOwnBase() throws {
        let client = TradingClient(baseURL: URL(string: "https://gateway.test/base")!,
                                   pluginId: "lucina-trading", token: "t")
        let query = [URLQueryItem(name: "symbol", value: "BTC-EUR"), URLQueryItem(name: "status", value: "open")]
        let meter = try XCTUnwrap(client.url("meter", query: query))
        XCTAssertEqual(meter.path, "/base/v1/plugins/lucina-trading/api/meter")
        XCTAssertEqual(meter.query, "symbol=BTC-EUR&status=open")
        XCTAssertEqual(client.url("overview")?.scheme, "https")
        let elsewhere = TradingClient(baseURL: URL(string: "ftp://gateway.test")!, pluginId: "x", token: "t")
        XCTAssertNil(elsewhere.url("overview"), "a desk this app cannot reach securely is no address at all")
    }

    // MARK: Dates

    func testATimeIsReadWithOrWithoutItsFractionOfASecond() throws {
        XCTAssertNotNil(TradingDate.parse("2026-12-16T09:14:00Z"))
        XCTAssertNotNil(TradingDate.parse("2026-12-16T09:14:00.250Z"))
        XCTAssertNil(TradingDate.parse(nil))
        XCTAssertNil(TradingDate.parse("  "))
        XCTAssertNil(TradingDate.parse("yesterday"))
        XCTAssertEqual(TradingDate.label(nil), "—")
        XCTAssertEqual(TradingDate.label("nonsense"), "—")
        XCTAssertFalse(TradingDate.label("2026-12-16T09:14:00Z").isEmpty)
        let nanos = try XCTUnwrap(TradingDate.parse("2026-12-16T09:14:00.123456789Z"),
                                  "the cached formatters still read nine digits of a second")
        let plain = try XCTUnwrap(TradingDate.parse("2026-12-16T09:14:00Z"))
        XCTAssertEqual(nanos.timeIntervalSince1970 - plain.timeIntervalSince1970, 0.123456789, accuracy: 0.000001)
    }

    // MARK: The live desk's fixes

    func testACryptoAmountKeepsItsFraction() throws {
        let btc = TradingFormat.amount(0.00227488, "BTC")
        XCTAssertTrue(btc.hasSuffix(" BTC"), "an asset's code rides after the quantity: \(btc)")
        XCTAssertEqual(btc.filter(\.isNumber), "000227488", "0.00227488 BTC is never rounded to 0,00 or 0.00")
        XCTAssertEqual(TradingFormat.amount(1.5, "ETH"), TradingFormat.quantity(1.5) + " ETH")
        XCTAssertEqual(TradingFormat.amount(1234.5, "EUR"), (1234.5).formatted(.currency(code: "EUR")),
                       "fiat keeps the owner's own currency spelling")
        XCTAssertNotEqual(TradingFormat.amount(1234.5, "EUR"), "1234.5 EUR")
    }

    func testTheVenueIsShownInWordsTheOwnerReads() throws {
        XCTAssertEqual(TradingFormat.venue("bitvavo"), "Bitvavo")
        XCTAssertEqual(TradingFormat.venue("t212"), "Trading 212")
        XCTAssertEqual(TradingFormat.venue("trading212"), "Trading 212")
        XCTAssertEqual(TradingFormat.venue("trading_212"), "Trading 212")
        XCTAssertEqual(TradingFormat.venue("kraken"), "Kraken")
        XCTAssertEqual(TradingFormat.venue("coinbase"), "Coinbase")
        XCTAssertEqual(TradingFormat.venue("binance"), "Binance")
        XCTAssertEqual(TradingFormat.venue(""), "Venue")
        XCTAssertEqual(TradingFormat.venue("gemini"), "Gemini")
    }

    func testTheHoldCheckActionIsHumanized() throws {
        XCTAssertEqual(TradingFormat.holdAction("nothing"), "Hold")
        XCTAssertEqual(TradingFormat.holdAction(""), "Hold")
        XCTAssertEqual(TradingFormat.holdAction("stop-loss"), "Stop-loss")
        XCTAssertEqual(TradingFormat.holdAction("exit"), "Exit")
        XCTAssertEqual(TradingFormat.holdAction("enter"), "Enter")
    }

    func testTheLiveDeskItsAcceptIsAllowed() throws {
        let accepted = try Fixtures.decode(TradingRisk.self, #"{"decision":"accept"}"#)
        XCTAssertEqual(accepted.title, "Allowed")
        XCTAssertFalse(accepted.isBlocked)
        XCTAssertEqual(try Fixtures.decode(TradingRisk.self, #"{"decision":"accepted"}"#).title, "Allowed")
    }

    func testACancelledCallIsACancellationAndNeverABlameOnTheDesk() async throws {
        let cancelled = TradingClient(baseURL: URL(string: "https://gateway.test")!, pluginId: "p", token: "t",
                                      loader: { _ in throw URLError(.cancelled) })
        do {
            _ = try await cancelled.overview()
            XCTFail("a cancelled request throws a cancellation")
        } catch is CancellationError {
            // The owner left: that is not a transport failure and never becomes a TradingCallError.
        } catch {
            XCTFail("URLError(.cancelled) must not become a TradingCallError: \(error)")
        }

        let store = TradingStore(client: { cancelled })
        await store.start()
        XCTAssertNil(store.error, "start() does not blame the desk for a cancellation")
        XCTAssertFalse(store.isLoading)
        store.tab = .proposals
        await store.refresh()
        XCTAssertNil(store.error, "refresh() does not blame the desk for a cancellation")
        XCTAssertFalse(store.isLoading)
    }

    func testTheDeskIsReadThroughTheAppsOwnClient() async throws {
        StubURLProtocol.handler = { _ in .init(body: Fixture.overview) }
        let desk = TradingClient(api: StubURLProtocol.makeClient(key: "sec_abc"), pluginId: "lucina-trading")
        let overview = try await desk.overview()
        XCTAssertEqual(overview.totalValueEur, 1234.5)
        XCTAssertEqual(overview.venues.map(\.venue), ["bitvavo", "kraken"])
        let request = try XCTUnwrap(StubURLProtocol.requests.first)
        XCTAssertEqual(request.url?.path, "/v1/plugins/lucina-trading/api/overview")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer sec_abc")
        XCTAssertEqual(request.httpMethod, "GET")
    }

    func testRefusalsRideTheSameEnvelopeThroughTheAppsOwnClient() async throws {
        let desk = TradingClient(api: StubURLProtocol.makeClient(key: "sec_abc"), pluginId: "lucina-trading")

        StubURLProtocol.handler = { _ in
            .init(status: 401, body: #"{"error":{"code":"unauthorized","message":"revoked"}}"#)
        }
        do {
            _ = try await desk.overview()
            XCTFail("expected a refusal")
        } catch let failure as TradingCallError {
            XCTAssertEqual(failure.status, 401)
            XCTAssertEqual(failure.sentence, TradingClient.unreachableMessage,
                           "a 401 through APIClient still reads as the desk not being there")
        }

        StubURLProtocol.handler = { _ in .init(status: 422, body: Fixture.refusal) }
        do {
            _ = try await desk.createProposal(TradingProposalRequest(venue: "bitvavo", symbol: "BTC-EUR",
                                                                      side: "buy", orderType: "market",
                                                                      quantity: nil, amountQuote: 50,
                                                                      limitPrice: nil, stopPrice: nil))
            XCTFail("expected a refusal")
        } catch let failure as TradingCallError {
            XCTAssertEqual(failure.status, 422)
            XCTAssertEqual(failure.code, "risk_blocked")
            XCTAssertEqual(failure.sentence, "The daily loss limit is spent.")
        }
    }

    func testACancellationThroughTheAppsOwnClientIsStillACancellation() async throws {
        StubURLProtocol.handler = { _ in .init(error: URLError(.cancelled)) }
        let desk = TradingClient(api: StubURLProtocol.makeClient(), pluginId: "lucina-trading")
        do {
            _ = try await desk.watchlist()
            XCTFail("expected a cancellation")
        } catch is CancellationError {
            // right
        } catch {
            XCTFail("URLError(.cancelled) must not become a TradingCallError: \(error)")
        }
    }

    func testStartReadsTheTrayWithTheDeskInOneRoundTrip() async throws {
        StubURLProtocol.handler = { request in
            switch request.url?.path {
            case "/v1/plugins/lucina-trading/api/overview": return .init(body: Fixture.overview)
            case "/v1/plugins/lucina-trading/api/watchlist": return .init(body: Fixture.watchlist)
            case "/v1/plugins/lucina-trading/api/strategies": return .init(body: Fixture.strategies)
            case "/v1/plugins/lucina-trading/api/proposals": return .init(body: Fixture.proposals)
            default: return .init(status: 404, body: "{}")
            }
        }
        let desk = TradingClient(api: StubURLProtocol.makeClient(key: "sec_abc"), pluginId: "lucina-trading")
        let store = TradingStore(client: { desk })
        await store.start()
        XCTAssertNil(store.error)
        XCTAssertEqual(store.overview?.totalValueEur, 1234.5)
        XCTAssertEqual(store.openProposalCount, 1, "the tray came with the desk, so the pill counts at once")
        XCTAssertEqual(StubURLProtocol.requests(toPath: "/v1/plugins/lucina-trading/api/proposals").count, 1)
    }

    func testAProposalsHiccupCannotBreakTheDeskLoad() async throws {
        StubURLProtocol.handler = { request in
            switch request.url?.path {
            case "/v1/plugins/lucina-trading/api/overview": return .init(body: Fixture.overview)
            case "/v1/plugins/lucina-trading/api/watchlist": return .init(body: Fixture.watchlist)
            case "/v1/plugins/lucina-trading/api/strategies": return .init(body: Fixture.strategies)
            case "/v1/plugins/lucina-trading/api/proposals":
                return .init(status: 503, body: #"{"error":{"code":"desk_down","message":"the tray is busy"}}"#)
            default: return .init(status: 404, body: "{}")
            }
        }
        let desk = TradingClient(api: StubURLProtocol.makeClient(key: "sec_abc"), pluginId: "lucina-trading")
        let store = TradingStore(client: { desk })
        await store.start()
        XCTAssertNil(store.error, "a proposals hiccup is not a Desk failure")
        XCTAssertEqual(store.overview?.totalValueEur, 1234.5)
        XCTAssertTrue(store.proposals.isEmpty)
        XCTAssertFalse(store.isLoading)
    }
}
