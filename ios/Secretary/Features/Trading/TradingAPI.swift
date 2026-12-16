import Foundation
import os

// LucinaTrading, read natively. Every call goes through the gateway's plugin proxy —
// `/v1/plugins/<pluginId>/api/…` with this device's Bearer token, the same address the plugin's own page
// reaches through the bridge — and the shapes are `lucina-trading serve`'s. The service writes camelCase
// everywhere except its meter, so the fields this app reads are looked up under both spellings rather than
// guessed at, and a field that never came is a default rather than a failed screen.

// MARK: - Reading an answer that is not always written the same way

/// A key asked for by name, so one field can be read under two spellings.
private struct TradingKey: CodingKey {
    let stringValue: String
    let intValue: Int? = nil
    init(_ value: String) { stringValue = value }
    init?(stringValue: String) { self.init(stringValue) }
    init?(intValue: Int) { return nil }
}

private extension KeyedDecodingContainer where K == TradingKey {
    /// The first name that carries text; a field that is absent, null or empty gives nothing.
    func text(_ names: String...) -> String? {
        for name in names {
            let value: String? = (try? decodeIfPresent(String.self, forKey: TradingKey(name))) ?? nil
            let trimmed = value?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            if !trimmed.isEmpty { return trimmed }
        }
        return nil
    }

    func words(_ name: String) -> [String] {
        (try? decodeIfPresent([String].self, forKey: TradingKey(name))) ?? nil ?? []
    }

    func real(_ names: String...) -> Double? {
        for name in names {
            let value: Double? = (try? decodeIfPresent(Double.self, forKey: TradingKey(name))) ?? nil
            if let value { return value }
        }
        return nil
    }

    func whole(_ names: String...) -> Int? {
        for name in names {
            let value: Int? = (try? decodeIfPresent(Int.self, forKey: TradingKey(name))) ?? nil
            if let value { return value }
            if let value = real(name) { return Int(value) }
        }
        return nil
    }

    func flag(_ names: String...) -> Bool {
        for name in names {
            let value: Bool? = (try? decodeIfPresent(Bool.self, forKey: TradingKey(name))) ?? nil
            if let value { return value }
        }
        return false
    }

    func number(_ name: String) -> Double? { real(name) }

    /// A list of rows. Left out, written as null, or not a list at all: an empty list.
    func rows<T: Decodable>(_ type: T.Type, _ names: String...) -> [T] {
        for name in names {
            let value: [T]? = (try? decodeIfPresent([T].self, forKey: TradingKey(name))) ?? nil
            if let value { return value }
        }
        return []
    }

    /// A whole object the caller may not have gotten at all: nothing rather than a broken answer.
    func object<T: Decodable>(_ type: T.Type, _ name: String) -> T? {
        (try? decode(T.self, forKey: TradingKey(name))) ?? nil
    }
}

/// A short ISO-8601 time, with or without a fraction of a second.
enum TradingDate {
    /// Both formatters are made once and shared behind a lock: a parse used to allocate a pair of them every time.
    private static let fractionalSeconds = OSAllocatedUnfairLock<ISO8601DateFormatter>(initialState: {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return formatter
    }())
    private static let plain = OSAllocatedUnfairLock<ISO8601DateFormatter>(initialState: {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime]
        return formatter
    }())

    static func parse(_ raw: String?) -> Date? {
        guard let text = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty else { return nil }
        if let date = fractionalSeconds.withLock({ $0.date(from: text) }) { return date }
        return plain.withLock { $0.date(from: text) }
    }

    /// "11 Dec 2026 at 09:14", and an em dash for a time that never came.
    static func label(_ raw: String?) -> String {
        guard let date = parse(raw) else { return "—" }
        return date.formatted(date: .abbreviated, time: .shortened)
    }
}

// MARK: - Overview

/// `GET api/overview`: the portfolio, the limits the desk works inside, and one block per exchange.
struct TradingOverview: Decodable, Equatable, Sendable {
    var asOf: String?
    var totalValueEur: Double
    var policy: TradingPolicy
    var venues: [TradingVenue]

    var asOfDate: Date? { TradingDate.parse(asOf) }

    var positionCount: Int { venues.reduce(0) { $0 + $1.positions.count } }
    var openOrderCount: Int { venues.reduce(0) { $0 + $1.openOrders.count } }

    /// A desk that answers with nothing at all still shows a portfolio of zero.
    static let empty = TradingOverview(asOf: nil, totalValueEur: 0, policy: .fallback, venues: [])

    init(asOf: String?, totalValueEur: Double, policy: TradingPolicy, venues: [TradingVenue]) {
        self.asOf = asOf
        self.totalValueEur = totalValueEur
        self.policy = policy
        self.venues = venues
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        asOf = c.text("asOf", "as_of")
        totalValueEur = c.real("totalValueEur") ?? 0
        policy = c.object(TradingPolicy.self, "policy") ?? .fallback
        venues = c.rows(TradingVenue.self, "venues")
    }
}

/// The limits the trading service holds itself to.
struct TradingPolicy: Decodable, Equatable, Sendable {
    var baseCurrency: String
    var experimentalCapital: Double
    var liveAuthorized: Bool
    var maximumDailyLoss: Double
    var maximumPositionSize: Double

    static let fallback = TradingPolicy(baseCurrency: "EUR", experimentalCapital: 0, liveAuthorized: false,
                                        maximumDailyLoss: 0, maximumPositionSize: 0)

    init(baseCurrency: String, experimentalCapital: Double, liveAuthorized: Bool,
         maximumDailyLoss: Double, maximumPositionSize: Double) {
        self.baseCurrency = baseCurrency
        self.experimentalCapital = experimentalCapital
        self.liveAuthorized = liveAuthorized
        self.maximumDailyLoss = maximumDailyLoss
        self.maximumPositionSize = maximumPositionSize
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        baseCurrency = c.text("baseCurrency", "base_currency", "currency") ?? Self.fallback.baseCurrency
        experimentalCapital = c.real("experimentalCapital", "experimental_capital") ?? 0
        liveAuthorized = c.flag("liveAuthorized", "live_authorized")
        maximumDailyLoss = c.real("maximumDailyLoss", "maximum_daily_loss") ?? 0
        maximumPositionSize = c.real("maximumPositionSize", "maximum_position_size") ?? 0
    }
}

/// One exchange the desk is wired to.
struct TradingVenue: Decodable, Equatable, Sendable {
    var venue: String
    var mode: String
    var error: String?
    var cash: [TradingCash]
    var positions: [TradingPosition]
    var openOrders: [TradingOpenOrder]

    var id: String { venue }
    var kind: TradingVenueKind { TradingVenueKind(raw: mode) }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        venue = c.text("venue", "name", "id") ?? ""
        mode = c.text("mode", "status") ?? "off"
        error = c.text("error")
        cash = c.rows(TradingCash.self, "cash", "balances")
        positions = c.rows(TradingPosition.self, "positions")
        openOrders = c.rows(TradingOpenOrder.self, "openOrders", "open_orders")
    }
}

enum TradingVenueKind: Equatable, Sendable {
    case live, paper, off

    init(raw: String) {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "live": self = .live
        case "paper": self = .paper
        default: self = .off
        }
    }

    var title: String {
        switch self {
        case .live: return "Live"
        case .paper: return "Paper"
        case .off: return "Off"
        }
    }
}

struct TradingCash: Decodable, Equatable, Sendable {
    var currency: String
    var available: Double
    var inOrder: Double

    var id: String { currency }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        currency = c.text("currency", "code") ?? ""
        available = c.real("available", "free") ?? 0
        inOrder = c.real("inOrder", "in_order", "locked") ?? 0
    }
}

struct TradingPosition: Decodable, Equatable, Sendable {
    var symbol: String
    var quantity: Double
    var avgPrice: Double
    var lastPrice: Double
    var valueEur: Double
    var unrealisedEur: Double

    var id: String { symbol }
    var isGain: Bool { unrealisedEur >= 0 }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        symbol = c.text("symbol") ?? ""
        quantity = c.real("quantity", "qty") ?? 0
        avgPrice = c.real("avgPrice", "avg_price", "entryPrice", "entry_price") ?? 0
        lastPrice = c.real("lastPrice", "last_price", "price") ?? 0
        valueEur = c.real("valueEur", "value_eur") ?? 0
        unrealisedEur = c.real("unrealisedEur", "unrealizedEur", "unrealised_eur", "unrealized_eur") ?? 0
    }
}

/// An order sitting at the exchange, which the owner can take back.
struct TradingOpenOrder: Decodable, Equatable, Sendable {
    var orderId: String?
    var symbol: String
    var side: String
    var orderType: String?
    var quantity: Double?
    var price: Double?
    var status: String?

    /// Rows are keyed by what a cancel would send; an order the server never named is keyed by its own text.
    var id: String { orderId ?? "\(symbol)-\(side)-\(orderType ?? "")-\(status ?? "")" }

    /// Whether this app has anything to ask the venue to cancel.
    var canCancel: Bool { orderId?.isEmpty == false }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        orderId = c.text("orderId", "order_id", "id")
        symbol = c.text("symbol") ?? ""
        side = c.text("side") ?? ""
        orderType = c.text("orderType", "order_type", "type")
        quantity = c.real("quantity", "qty")
        price = c.real("price", "limitPrice", "limit_price")
        status = c.text("status", "state")
    }
}

// MARK: - Watchlist and strategies

/// `GET api/watchlist`, and the whole body of `PUT api/watchlist`.
struct TradingWatchlist: Decodable, Encodable, Equatable, Sendable {
    var items: [TradingWatchItem]

    static let empty = TradingWatchlist(items: [])

    private enum CodingKeys: String, CodingKey { case items }

    init(items: [TradingWatchItem]) { self.items = items }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        items = c.rows(TradingWatchItem.self, "items", "watchlist")
    }
}

/// One symbol the desk follows, and which strategies follow it.
struct TradingWatchItem: Decodable, Encodable, Equatable, Sendable {
    var symbol: String
    var venue: String
    var strategies: [String]

    var id: String { "\(venue)|\(symbol)" }

    private enum CodingKeys: String, CodingKey { case symbol, venue, strategies }

    init(symbol: String, venue: String, strategies: [String]) {
        self.symbol = symbol
        self.venue = venue
        self.strategies = strategies
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        symbol = c.text("symbol")?.uppercased() ?? ""
        venue = c.text("venue") ?? ""
        strategies = c.words("strategies")
    }
}

/// `GET api/strategies`.
struct TradingStrategy: Decodable, Equatable, Sendable, Identifiable {
    var id: String
    var name: String
    var detail: String

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        id = c.text("id") ?? c.text("name") ?? ""
        name = c.text("name") ?? id
        detail = c.text("description", "detail") ?? ""
    }
}

struct TradingStrategiesResponse: Decodable, Equatable, Sendable {
    var strategies: [TradingStrategy]

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        strategies = c.rows(TradingStrategy.self, "strategies")
    }
}

// MARK: - Meter

/// `GET api/meter?symbol=…&strategies=…` — the one answer written in snake_case.
struct TradingMeter: Decodable, Equatable, Sendable {
    var asOf: String?
    var barsAvailable: Int?
    var close: Double?
    var score: Double?
    var label: String?
    var confidence: Double?
    var disclaimer: String?
    var components: [TradingMeterComponent]

    /// The needle's place, clamped to the band the meter can ever name.
    var needle: Double { min(1, max(-1, score ?? 0)) }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        asOf = c.text("asOf", "as_of")
        barsAvailable = c.whole("barsAvailable", "bars_available")
        close = c.number("close")
        score = c.number("score")
        label = c.text("label")
        confidence = c.number("confidence")
        disclaimer = c.text("disclaimer")
        components = c.rows(TradingMeterComponent.self, "components")
    }
}

struct TradingMeterComponent: Decodable, Equatable, Sendable {
    var name: String
    var score: Double?
    var weight: Double?
    var groups: [TradingMeterGroup]
    var votes: [TradingMeterVote]

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        name = c.text("name", "component") ?? ""
        score = c.number("score")
        weight = c.number("weight")
        groups = c.rows(TradingMeterGroup.self, "groups")
        votes = c.rows(TradingMeterVote.self, "votes")
    }
}

struct TradingMeterGroup: Decodable, Equatable, Sendable {
    var name: String
    var score: Double?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        name = c.text("name") ?? ""
        score = c.number("score")
    }
}

struct TradingMeterVote: Decodable, Equatable, Sendable {
    var indicator: String
    var value: Double?
    var vote: Double?
    var reason: String?
    var withheld: Bool

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        indicator = c.text("indicator", "name") ?? ""
        value = c.number("value")
        vote = c.number("vote")
        reason = c.text("reason")
        withheld = c.flag("withheld")
    }
}

// MARK: - Signals

/// `GET api/signals`, which the plugin answers as `items` or as `signals`.
struct TradingSignalsResponse: Decodable, Equatable, Sendable {
    var items: [TradingSignalItem]

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        let named = c.rows(TradingSignalItem.self, "items")
        items = named.isEmpty ? c.rows(TradingSignalItem.self, "signals") : named
    }
}

struct TradingSignalItem: Decodable, Equatable, Sendable {
    var symbol: String
    var venue: String
    var meter: TradingSignalMeter?
    var strategies: [TradingStrategySignal]
    var holding: TradingHolding?

    var id: String { "\(venue)|\(symbol)" }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        symbol = c.text("symbol") ?? ""
        venue = c.text("venue") ?? ""
        meter = c.object(TradingSignalMeter.self, "meter")
        strategies = c.rows(TradingStrategySignal.self, "strategies")
        holding = c.object(TradingHolding.self, "holding")
    }
}

struct TradingSignalMeter: Decodable, Equatable, Sendable {
    var score: Double
    var label: String
    var confidence: Double

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        score = c.number("score") ?? 0
        label = c.text("label") ?? ""
        confidence = c.number("confidence") ?? 0
    }
}

struct TradingStrategySignal: Decodable, Equatable, Sendable {
    var id: String
    var signal: String
    var edgeVerdict: String

    var kind: TradingSignalKind { TradingSignalKind(raw: signal) }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        id = c.text("id", "strategy", "strategyId", "strategy_id") ?? ""
        signal = c.text("signal", "action") ?? ""
        edgeVerdict = c.text("edgeVerdict", "edge_verdict", "verdict") ?? ""
    }
}

enum TradingSignalKind: Equatable, Sendable {
    case enter, exit, hold

    init(raw: String) {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "enter", "buy", "long": self = .enter
        case "exit", "sell", "short", "close": self = .exit
        default: self = .hold
        }
    }

    var title: String {
        switch self {
        case .enter: return "Enter"
        case .exit: return "Exit"
        case .hold: return "Hold"
        }
    }
}

struct TradingHolding: Decodable, Equatable, Sendable {
    var quantity: Double
    var entryPrice: Double
    var holdCheck: TradingHoldCheck?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        quantity = c.real("quantity", "qty") ?? 0
        entryPrice = c.real("entryPrice", "entry_price") ?? 0
        holdCheck = c.object(TradingHoldCheck.self, "holdCheck") ?? c.object(TradingHoldCheck.self, "hold_check")
    }
}

struct TradingHoldCheck: Decodable, Equatable, Sendable {
    var action: String
    var stop: Double?
    var rationale: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        action = c.text("action", "decision") ?? ""
        stop = c.real("stop", "stopPrice", "stop_price")
        rationale = c.text("rationale", "reason")
    }
}

// MARK: - Proposals

/// `GET api/proposals?status=…` and `POST api/proposals/refresh`.
struct TradingProposalsResponse: Decodable, Equatable, Sendable {
    var proposals: [TradingProposal]

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        proposals = c.rows(TradingProposal.self, "proposals")
    }
}

struct TradingProposal: Decodable, Equatable, Sendable, Identifiable {
    var id: String
    var createdAt: String?
    var expiresAt: String?
    var status: String
    var symbol: String
    var venue: String
    var side: String
    var orderType: String
    var quantity: Double?
    var amountQuote: Double?
    var limitPrice: Double?
    var stopPrice: Double?
    var estimatedValueEur: Double?
    var rationale: [String]
    var meter: TradingProposalMeter?
    var strategies: [String]
    var risk: TradingRisk?
    var order: TradingOrderStatus?
    var error: String?

    var expiresAtDate: Date? { TradingDate.parse(expiresAt) }

    /// Past its own time, or refused by the risk gate: there is nothing left to approve.
    var isExpired: Bool { expiresAtDate.map { $0 <= Date() } ?? false }
    var isRiskBlocked: Bool { risk?.isBlocked ?? false }
    var canApprove: Bool { !isExpired && !isRiskBlocked && !isDecided }
    var isDecided: Bool {
        switch status.lowercased() {
        case "approved", "confirmed", "placed", "rejected", "expired", "cancelled", "canceled", "filled": return true
        default: return false
        }
    }
    var isBuy: Bool { side.lowercased() == "buy" }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        id = c.text("id", "proposalId", "proposal_id") ?? ""
        createdAt = c.text("createdAt", "created_at")
        expiresAt = c.text("expiresAt", "expires_at")
        status = c.text("status", "state") ?? ""
        symbol = c.text("symbol") ?? ""
        venue = c.text("venue") ?? ""
        side = c.text("side") ?? ""
        orderType = c.text("orderType", "order_type") ?? ""
        quantity = c.real("quantity", "qty")
        amountQuote = c.real("amountQuote", "amount_quote")
        limitPrice = c.real("limitPrice", "limit_price")
        stopPrice = c.real("stopPrice", "stop_price")
        estimatedValueEur = c.real("estimatedValueEur", "estimated_value_eur")
        rationale = c.words("rationale")
        meter = c.object(TradingProposalMeter.self, "meter")
        strategies = c.words("strategies")
        risk = c.object(TradingRisk.self, "risk")
        order = c.object(TradingOrderStatus.self, "order")
        error = c.text("error")
    }
}

struct TradingProposalMeter: Decodable, Equatable, Sendable {
    var score: Double
    var label: String

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        score = c.number("score") ?? 0
        label = c.text("label") ?? ""
    }
}

/// The desk's own risk gate: whether it lets the order through, and what it said against it.
struct TradingRisk: Decodable, Equatable, Sendable {
    var decision: String
    var reasons: [String]

    var isBlocked: Bool {
        switch decision.lowercased() {
        case "blocked", "reject", "rejected", "denied", "no", "fail", "failed": return true
        default: return false
        }
    }

    var title: String {
        switch decision.lowercased() {
        case "", "ok", "allow", "allowed", "pass", "passed", "approved", "yes", "accept", "accepted": return "Allowed"
        case "blocked", "reject", "rejected", "denied", "no", "fail", "failed": return "Blocked"
        case "warn", "warning", "caution": return "With a warning"
        default: return decision
        }
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        decision = c.text("decision", "verdict", "status") ?? ""
        reasons = c.words("reasons")
    }
}

/// An order at the exchange, however far its life has got.
struct TradingOrderStatus: Decodable, Equatable, Sendable {
    var orderId: String?
    var status: String?
    var symbol: String?
    var side: String?
    var quantity: Double?
    var filledQuantity: Double?
    var averagePrice: Double?
    var error: String?

    /// The desk never learned whether the order arrived. Only the venue can say, so the owner has to look.
    var isUnknown: Bool {
        guard let status = status?.lowercased(), !status.isEmpty else { return true }
        return ["unknown", "pending", "submitted"].contains(status)
    }

    var isPlaced: Bool {
        guard let status = status?.lowercased() else { return false }
        return ["open", "new", "accepted", "filled", "partially_filled", "partiallyfilled", "executed", "done", "closed"]
            .contains(status)
    }

    var isFailed: Bool {
        guard let status = status?.lowercased() else { return false }
        return ["rejected", "failed", "canceled", "cancelled", "expired"].contains(status)
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        orderId = c.text("orderId", "order_id", "id")
        status = c.text("status", "state")
        symbol = c.text("symbol")
        side = c.text("side")
        quantity = c.real("quantity", "qty")
        filledQuantity = c.real("filledQuantity", "filled_quantity", "filled")
        averagePrice = c.real("averagePrice", "average_price", "avgPrice", "avg_price")
        error = c.text("error", "message")
    }
}

/// `POST api/proposals`: the order the owner is asking the desk to place.
struct TradingProposalRequest: Encodable, Equatable, Sendable {
    var venue: String
    var symbol: String
    var side: String
    var orderType: String
    var quantity: Double?
    var amountQuote: Double?
    var limitPrice: Double?
    var stopPrice: Double?
}

/// `POST api/proposals/refresh`.
struct TradingRefreshRequest: Encodable, Equatable, Sendable {
    var withProtectiveStop: Bool
}

/// `POST api/proposals/{id}/confirm`.
struct TradingConfirmRequest: Encodable, Equatable, Sendable {
    var code: String
}

/// A call the server asks a body for that says nothing: `{}`.
struct TradingEmptyBody: Encodable, Sendable {}

/// `POST api/proposals/{id}/approve`.
struct TradingApproveResponse: Decodable, Equatable, Sendable {
    var proposal: TradingProposal?
    var confirm: TradingConfirm?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        proposal = c.object(TradingProposal.self, "proposal")
        confirm = c.object(TradingConfirm.self, "confirm")
    }
}

struct TradingConfirm: Decodable, Equatable, Sendable {
    var code: String
    var expiresAt: String?

    var expiresAtDate: Date? { TradingDate.parse(expiresAt) }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        code = c.text("code") ?? ""
        expiresAt = c.text("expiresAt", "expires_at")
    }
}

/// `POST api/proposals/{id}/confirm` and `…/reject`, which answer with the proposal and, sometimes, its order.
struct TradingConfirmResponse: Decodable, Equatable, Sendable {
    var proposal: TradingProposal?
    var order: TradingOrderStatus?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        proposal = c.object(TradingProposal.self, "proposal")
        order = c.object(TradingOrderStatus.self, "order")
    }
}

// MARK: - Journal

/// `GET api/journal`: three lists of rows the plugin never promised a shape for.
struct TradingJournal: Decodable, Equatable, Sendable {
    var orders: [TradingJournalRow]
    var fills: [TradingJournalRow]
    var decisions: [TradingJournalRow]

    var isEmpty: Bool { orders.isEmpty && fills.isEmpty && decisions.isEmpty }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        orders = c.rows(TradingJournalRow.self, "orders")
        fills = c.rows(TradingJournalRow.self, "fills")
        decisions = c.rows(TradingJournalRow.self, "decisions")
    }
}

/// One journal row, kept as the fields it came with, so a shape this app has not met still reads out.
struct TradingJournalRow: Equatable, Sendable {
    var fields: [String: JSONValue]

    /// What a row is about, from whichever of these the plugin wrote.
    var title: String {
        for key in Self.headlineKeys {
            if let text = fields[key]?.nonEmptyString { return text }
        }
        return ""
    }

    private static let headlineKeys = ["symbol", "name", "title", "action", "decision", "id"]

    /// The keys a person wants in this order; anything else the row carries follows, alphabetically.
    static let preferredOrder = ["symbol", "venue", "side", "status", "quantity", "price", "filledQuantity",
                                 "filled_quantity", "averagePrice", "average_price", "action", "decision",
                                 "createdAt", "created_at", "time", "note", "reason", "id"]

    /// Every scalar field of the row, in the order it is worth reading them.
    var lines: [(key: String, text: String)] {
        let known = Self.preferredOrder.filter { fields[$0] != nil }
        let rest = fields.keys.filter { !Self.preferredOrder.contains($0) }.sorted()
        return (known + rest).compactMap { key in
            let text = fields[key]?.displayText.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return text.isEmpty ? nil : (key, text)
        }
    }
}

extension TradingJournalRow: Decodable {
    init(from decoder: Decoder) throws {
        let single = try decoder.singleValueContainer()
        if let object = try? single.decode([String: JSONValue].self) {
            fields = object
        } else {
            fields = ["value": (try? single.decode(JSONValue.self)) ?? .null]
        }
    }
}

// MARK: - The error envelope

/// `{"error": { "code": "…", "message": "…" }}`: the shape every refusal comes in.
struct TradingAPIError: Decodable, Equatable, Sendable {
    struct Body: Decodable, Equatable, Sendable {
        var code: String?
        var message: String?

        init(code: String?, message: String?) {
            self.code = code
            self.message = message
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: TradingKey.self)
            code = c.text("code")
            message = c.text("message", "detail")
        }
    }

    var error: Body?

    init(error: Body?) { self.error = error }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: TradingKey.self)
        if let body = c.object(Body.self, "error") {
            error = body
        } else if let text = c.text("error") {
            // A server that wrote the sentence where it should have written an object.
            error = Body(code: nil, message: text)
        } else {
            error = nil
        }
    }

    /// What the screen says: the server's own sentence, or this app's when it wrote none. A 401 never says
    /// "unauthorized" — to the owner it only means the desk is not there.
    func sentence(status: Int) -> String {
        if status == 401 { return TradingClient.unreachableMessage }
        let message = error?.message?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return message.isEmpty ? TradingClient.fallbackMessage(status: status) : message
    }
}

/// A call that did not come back 2xx, or never came back. `sentence` is what the screen shows.
struct TradingCallError: Error, Equatable, Sendable {
    var status: Int
    var code: String
    var sentence: String
}

// MARK: - The client

/// The desk's calls, made the way the plugin's own page makes them: through the gateway's proxy, with this
/// device's token. The app builds one over its own `APIClient`; a test answers through `loader` without a network.
/// Both fill the same `transport` — one call, its raw bytes and status — so every call decodes refusals alike.
struct TradingClient: Sendable {
    static let defaultTimeout: TimeInterval = 20

    let baseURL: URL
    let pluginId: String
    let token: String
    var timeout: TimeInterval = defaultTimeout
    /// One call to the desk: the method, the route under `api/`, the query and the body, answered with the raw
    /// bytes and the status. A cancelled call throws `CancellationError`, never a transport failure.
    let transport: @Sendable (_ method: String, _ rest: String, _ query: [URLQueryItem], _ body: Data?) async throws -> (Data, Int)

    init(baseURL: URL, pluginId: String, token: String, timeout: TimeInterval = defaultTimeout,
         loader: (@Sendable (URLRequest) async throws -> (Data, HTTPURLResponse))? = nil) {
        self.baseURL = baseURL
        self.pluginId = pluginId
        self.token = token
        self.timeout = timeout
        let load = loader ?? TradingClient.sharedLoad
        self.transport = { method, rest, query, body in
            guard let target = Self.url(baseURL: baseURL, pluginId: pluginId, rest: rest, query: query) else {
                throw TradingCallError(status: 0, code: "bad_url", sentence: Self.unreachableMessage)
            }
            var request = URLRequest(url: target, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
            request.httpMethod = method
            request.setValue("application/json", forHTTPHeaderField: "Accept")
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
            if let body {
                request.httpBody = body
                request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            }
            let (data, http) = try await load(request)
            return (data, http.statusCode)
        }
    }

    /// The app's own client: the request rides the gateway's endpoint race and Bearer token like every other
    /// `/v1` call, and every status below 600 comes back as it is so `raw` decodes the desk's own envelope.
    init(api: APIClient, pluginId: String, timeout: TimeInterval = defaultTimeout) {
        self.baseURL = api.baseURL
        self.pluginId = pluginId
        self.token = api.accessKey ?? ""
        self.timeout = timeout
        self.transport = { method, rest, query, body in
            do {
                let response = try await api.send(method, Self.apiPath(pluginId: pluginId, rest), query: query, body: body,
                                                  timeout: timeout, passThrough: Set(100..<600), authenticated: true,
                                                  idempotent: method != "POST")
                return (response.data, response.status)
            } catch is CancellationError {
                throw CancellationError()
            } catch let cancelled as URLError where cancelled.code == .cancelled {
                throw CancellationError()
            } catch {
                let failure = error as NSError
                if failure.domain == NSURLErrorDomain, failure.code == NSURLErrorCancelled { throw CancellationError() }
                throw TradingCallError(status: 0, code: "transport", sentence: Self.unreachableMessage)
            }
        }
    }

    static let sharedLoad: @Sendable (URLRequest) async throws -> (Data, HTTPURLResponse) = { request in
        let (data, response) = try await URLSession.shared.data(for: request)
        guard let http = response as? HTTPURLResponse else {
            throw TradingCallError(status: 0, code: "not_http", sentence: TradingClient.unreachableMessage)
        }
        return (data, http)
    }

    /// A 401 in words the owner can act on.
    static let unreachableMessage = "The trading desk is not reachable from this app."

    static func fallbackMessage(status: Int) -> String {
        status >= 500 ? "The trading desk had a problem. Please try again." : "The trading desk refused the request (\(status))."
    }

    // MARK: Addresses

    /// `/v1/plugins/<pluginId>/api/<rest>`. The id is escaped exactly as the plugin store escapes it, so an id
    /// this app was handed can never open a route that is not its own.
    static func apiPath(pluginId: String, _ rest: String) -> String {
        "/v1/plugins/" + DynamicPluginsAPI.escaped(pluginId) + "/api/" + rest
    }

    /// A value written into a path segment — a venue, an order id, whatever the server handed back.
    static func segment(_ value: String) -> String {
        value.addingPercentEncoding(withAllowedCharacters: CharacterSet(charactersIn:
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._")) ?? value
    }

    static func url(baseURL: URL, pluginId: String, rest: String, query: [URLQueryItem] = []) -> URL? {
        guard var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false),
              let scheme = components.scheme?.lowercased(), scheme == "https" || scheme == "http" else { return nil }
        let base = components.percentEncodedPath.hasSuffix("/")
            ? String(components.percentEncodedPath.dropLast()) : components.percentEncodedPath
        components.percentEncodedPath = base + Self.apiPath(pluginId: pluginId, rest)
        if !query.isEmpty { components.queryItems = query }
        return components.url
    }

    func url(_ rest: String, query: [URLQueryItem] = []) -> URL? {
        Self.url(baseURL: baseURL, pluginId: pluginId, rest: rest, query: query)
    }

    // MARK: Calls

    func overview() async throws -> TradingOverview { try await load("overview") }

    /// `DELETE api/orders/{venue}/{orderId}`.
    func cancelOrder(venue: String, orderId: String) async throws {
        try await erase("DELETE", "orders/\(Self.segment(venue))/\(Self.segment(orderId))")
    }

    func watchlist() async throws -> TradingWatchlist { try await load("watchlist") }

    func saveWatchlist(_ items: [TradingWatchItem]) async throws -> TradingWatchlist {
        try await write("PUT", "watchlist", body: TradingWatchlist(items: items))
    }

    func strategies() async throws -> [TradingStrategy] {
        let reply: TradingStrategiesResponse = try await load("strategies")
        return reply.strategies
    }

    func meter(symbol: String, strategies: [String]) async throws -> TradingMeter {
        var query = [URLQueryItem(name: "symbol", value: symbol)]
        if !strategies.isEmpty {
            query.append(URLQueryItem(name: "strategies", value: strategies.joined(separator: ",")))
        }
        return try await load("meter", query: query)
    }

    func signals() async throws -> [TradingSignalItem] {
        let reply: TradingSignalsResponse = try await load("signals")
        return reply.items
    }

    func proposals(status: TradingProposalFilter) async throws -> [TradingProposal] {
        let reply: TradingProposalsResponse = try await load("proposals", query: [URLQueryItem(name: "status", value: status.rawValue)])
        return reply.proposals
    }

    func refreshProposals(withProtectiveStop: Bool) async throws -> [TradingProposal] {
        let reply: TradingProposalsResponse = try await write("POST", "proposals/refresh",
                                                              body: TradingRefreshRequest(withProtectiveStop: withProtectiveStop))
        return reply.proposals
    }

    /// `POST api/proposals` answers with the proposal itself.
    func createProposal(_ request: TradingProposalRequest) async throws -> TradingProposal {
        try await write("POST", "proposals", body: request)
    }

    func approve(proposalId: String) async throws -> TradingApproveResponse {
        try await write("POST", "proposals/\(Self.segment(proposalId))/approve", body: TradingEmptyBody())
    }

    func confirm(proposalId: String, code: String) async throws -> TradingConfirmResponse {
        try await write("POST", "proposals/\(Self.segment(proposalId))/confirm", body: TradingConfirmRequest(code: code))
    }

    func reject(proposalId: String) async throws -> TradingConfirmResponse {
        try await write("POST", "proposals/\(Self.segment(proposalId))/reject", body: TradingEmptyBody())
    }

    func journal() async throws -> TradingJournal { try await load("journal") }

    // MARK: One call

    private func load<T: Decodable>(_ rest: String, query: [URLQueryItem] = []) async throws -> T {
        try decoded(T.self, from: try await raw(method: "GET", rest, query: query, body: nil))
    }

    private func write<T: Decodable>(_ method: String, _ rest: String, body: some Encodable) async throws -> T {
        try decoded(T.self, from: try await raw(method: method, rest, query: [], body: try Self.encode(body)))
    }

    /// A call whose answer this app does not read.
    private func erase(_ method: String, _ rest: String) async throws {
        _ = try await raw(method: method, rest, query: [], body: nil)
    }

    static func encode(_ body: some Encodable) throws -> Data {
        do {
            return try JSONEncoder().encode(body)
        } catch {
            throw TradingCallError(status: 0, code: "encoding", sentence: "This app could not write the request.")
        }
    }

    private func raw(method: String, _ rest: String, query: [URLQueryItem], body: Data?) async throws -> Data {
        let data: Data
        let status: Int
        do {
            (data, status) = try await transport(method, rest, query, body)
        } catch let failure as TradingCallError {
            throw failure
        } catch is CancellationError {
            throw CancellationError()
        } catch let cancelled as URLError where cancelled.code == .cancelled {
            throw CancellationError()
        } catch {
            let failure = error as NSError
            if failure.domain == NSURLErrorDomain, failure.code == NSURLErrorCancelled { throw CancellationError() }
            throw TradingCallError(status: 0, code: "transport", sentence: Self.unreachableMessage)
        }
        guard (200..<300).contains(status) else {
            let envelope = try? JSONDecoder().decode(TradingAPIError.self, from: data)
            let code = envelope?.error?.code ?? "http_\(status)"
            let message = (envelope ?? TradingAPIError(error: nil)).sentence(status: status)
            throw TradingCallError(status: status, code: code, sentence: message)
        }
        return data
    }

    private func decoded<T: Decodable>(_ type: T.Type, from data: Data) throws -> T {
        do {
            return try JSONDecoder().decode(type, from: data.isEmpty ? Data("{}".utf8) : data)
        } catch {
            throw TradingCallError(status: 200, code: "decoding",
                                   sentence: "The trading desk sent an answer this version of the app doesn't understand.")
        }
    }
}

/// `status=open` asks for what is still waiting; `status=all` for everything recent.
enum TradingProposalFilter: String, CaseIterable, Identifiable, Sendable {
    case open
    case all

    var id: String { rawValue }
    var title: String { self == .open ? "Open" : "All" }
}
