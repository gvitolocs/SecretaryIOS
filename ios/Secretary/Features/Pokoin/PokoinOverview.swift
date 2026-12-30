import Foundation

// Pokoin operations overview (`GET /v1/pokoin/overview` on secretary-server).
// Decoded leniently like `ServerOverview`, so partial source failures still render cleanly.

enum PokoinTab: String, CaseIterable, Identifiable {
    case overview, dumps, fleet, servers, users

    var id: String { rawValue }

    var title: String {
        switch self {
        case .overview: String(localized: "Overview")
        case .dumps: String(localized: "Dumps")
        case .fleet: String(localized: "Fleet")
        case .servers: String(localized: "Servers")
        case .users: String(localized: "Users")
        }
    }
}

struct PokoinOverview: Codable, Equatable, Sendable {
    var generatedAt: String?
    var overall: ServerHealth
    var attentionCount: Int
    var sources: [String: ServerSource]
    var attention: [PokoinAttention]
    var api: PokoinApiStatus
    var dumps: [PokoinDump]
    var fleet: PokoinFleet
    var users: PokoinUsers
    var marketplace: PokoinMarketplace
    var database: PokoinDatabase
    var hosts: [PokoinHost]
    var services: [PokoinService]

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        generatedAt = c.lenientOptional(String.self, .generatedAt)
        overall = ServerHealth(raw: c.lenientOptional(String.self, .overall))
        attention = c.serverList(PokoinAttention.self, .attention)
        attentionCount = c.serverInt(.attentionCount) ?? attention.count
        sources = c.lenientOptional([String: ServerSource].self, .sources) ?? [:]
        api = c.lenientOptional(PokoinApiStatus.self, .api) ?? PokoinApiStatus()
        dumps = c.serverList(PokoinDump.self, .dumps)
        fleet = c.lenientOptional(PokoinFleet.self, .fleet) ?? PokoinFleet()
        users = c.lenientOptional(PokoinUsers.self, .users) ?? PokoinUsers()
        marketplace = c.lenientOptional(PokoinMarketplace.self, .marketplace) ?? PokoinMarketplace()
        database = c.lenientOptional(PokoinDatabase.self, .database) ?? PokoinDatabase()
        hosts = c.serverList(PokoinHost.self, .hosts)
        services = c.serverList(PokoinService.self, .services)
    }

    private enum CodingKeys: String, CodingKey {
        case generatedAt = "generated_at", overall, attentionCount = "attention_count"
        case sources, attention, api, dumps, fleet, users, marketplace, database, hosts, services
    }

    var generatedDate: Date? { ServerDates.parse(generatedAt) }

    var needCount: Int { max(attentionCount, attention.count) }

    var failedSources: [(name: String, error: String?)] {
        sources.filter { !$0.value.ok }
            .sorted { $0.key < $1.key }
            .map { ($0.key, $0.value.error) }
    }
}

struct PokoinAttention: Codable, Equatable, Sendable, Identifiable {
    var id: String { key }
    var key: String
    var severity: ServerHealth
    var category: String
    var title: String
    var summary: String
    var actionUrl: String?
    var actionLabel: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = c.lenientOptional(String.self, .key) ?? UUID().uuidString
        severity = ServerHealth(raw: c.lenientOptional(String.self, .severity))
        category = c.lenientOptional(String.self, .category) ?? "pokoin"
        title = c.lenientOptional(String.self, .title) ?? ""
        summary = c.lenientOptional(String.self, .summary) ?? ""
        actionUrl = c.lenientOptional(String.self, .actionUrl)
        actionLabel = c.lenientOptional(String.self, .actionLabel)
    }

    private enum CodingKeys: String, CodingKey {
        case key, severity, category, title, summary
        case actionUrl = "action_url", actionLabel = "action_label"
    }
}

struct PokoinApiStatus: Codable, Equatable, Sendable {
    var ok: Bool = false
    var ready: Bool = false
    var latencyMs: Int?
    var routes: Int?
    var release: String = "unknown"

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ok = c.lenientOptional(Bool.self, .ok) ?? false
        ready = c.lenientOptional(Bool.self, .ready) ?? false
        latencyMs = c.serverInt(.latencyMs)
        routes = c.serverInt(.routes)
        release = c.lenientOptional(String.self, .release) ?? "unknown"
    }

    private enum CodingKeys: String, CodingKey {
        case ok, ready, latencyMs = "latency_ms", routes, release
    }
}

struct PokoinDump: Codable, Equatable, Sendable, Identifiable {
    var id: String
    var label: String
    var status: ServerHealth
    var rowsTotal: Int
    var rows24h: Int?
    var gamesCount: Int?
    var latestAt: String?
    var ageSecs: Int?
    var slaSecs: Int
    var detail: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenientOptional(String.self, .id) ?? UUID().uuidString
        label = c.lenientOptional(String.self, .label) ?? id
        status = ServerHealth(raw: c.lenientOptional(String.self, .status))
        rowsTotal = c.serverInt(.rowsTotal) ?? 0
        rows24h = c.serverInt(.rows24h)
        gamesCount = c.serverInt(.gamesCount)
        latestAt = c.lenientOptional(String.self, .latestAt)
        ageSecs = c.serverInt(.ageSecs)
        slaSecs = c.serverInt(.slaSecs) ?? 86_400
        detail = c.lenientOptional(String.self, .detail)
    }

    private enum CodingKeys: String, CodingKey {
        case id, label, status, detail
        case rowsTotal = "rows_total", rows24h = "rows_24h", gamesCount = "games_count"
        case latestAt = "latest_at", ageSecs = "age_secs", slaSecs = "sla_secs"
    }
}

struct PokoinQueueTier: Codable, Equatable, Sendable {
    var total: Int
    var due: Int
    var leased: Int

    var doneFraction: Double {
        guard total > 0 else { return 1.0 }
        return Double(max(0, total - due)) / Double(total)
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        total = c.serverInt(.total) ?? 0
        due = c.serverInt(.due) ?? 0
        leased = c.serverInt(.leased) ?? 0
    }

    private enum CodingKeys: String, CodingKey { case total, due, leased }
}

struct PokoinWorker: Codable, Equatable, Sendable, Identifiable {
    var id: String { workerId }
    var workerId: String
    var state: String
    var publicIp: String?
    var voxlUrl: String?
    var pagesToday: Int
    var offersWrittenToday: Int
    var challengesToday: Int
    var errorsToday: Int
    var lastReason: String?

    var health: ServerHealth {
        if state == "active" { return .ok }
        if state == "challenge_waiting" || state == "rate_limited" || state.hasPrefix("yielding") { return .warn }
        return .unknown
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        workerId = c.lenientOptional(String.self, .workerId) ?? "worker"
        state = c.lenientOptional(String.self, .state) ?? "unknown"
        publicIp = c.lenientOptional(String.self, .publicIp)
        voxlUrl = c.lenientOptional(String.self, .voxlUrl)
        pagesToday = c.serverInt(.pagesToday) ?? 0
        offersWrittenToday = c.serverInt(.offersWrittenToday) ?? 0
        challengesToday = c.serverInt(.challengesToday) ?? 0
        errorsToday = c.serverInt(.errorsToday) ?? 0
        lastReason = c.lenientOptional(String.self, .lastReason)
    }

    private enum CodingKeys: String, CodingKey {
        case workerId = "worker_id", state, publicIp = "public_ip", voxlUrl = "voxl_url"
        case pagesToday = "pages_today", offersWrittenToday = "offers_written_today"
        case challengesToday = "challenges_today", errorsToday = "errors_today"
        case lastReason = "last_reason"
    }
}

struct PokoinFleet: Codable, Equatable, Sendable {
    var ok: Bool = false
    var activeWorkers: Int = 0
    var totalCompleted: Int = 0
    var totalUpserted: Int = 0
    var siblingsAutoSatisfied: Int = 0
    var queue: [String: PokoinQueueTier] = [:]
    var workers: [PokoinWorker] = []
    var hostAvailMemMb: Int?
    var hostLoadRatio: Double?

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ok = c.lenientOptional(Bool.self, .ok) ?? false
        activeWorkers = c.serverInt(.activeWorkers) ?? 0
        totalCompleted = c.serverInt(.totalCompleted) ?? 0
        totalUpserted = c.serverInt(.totalUpserted) ?? 0
        siblingsAutoSatisfied = c.serverInt(.siblingsAutoSatisfied) ?? 0
        queue = c.lenientOptional([String: PokoinQueueTier].self, .queue) ?? [:]
        workers = c.serverList(PokoinWorker.self, .workers)
        hostAvailMemMb = c.serverInt(.hostAvailMemMb)
        hostLoadRatio = c.lenientOptional(Double.self, .hostLoadRatio)
    }

    private enum CodingKeys: String, CodingKey {
        case ok, queue, workers
        case activeWorkers = "active_workers", totalCompleted = "total_completed"
        case totalUpserted = "total_upserted", siblingsAutoSatisfied = "siblings_auto_satisfied"
        case hostAvailMemMb = "host_avail_mem_mb", hostLoadRatio = "host_load_ratio"
    }
}

struct PokoinSearchTerm: Codable, Equatable, Sendable, Identifiable {
    var id: String { query }
    var query: String
    var count: Int

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        query = c.lenientOptional(String.self, .query) ?? ""
        count = c.serverInt(.count) ?? 0
    }

    private enum CodingKeys: String, CodingKey { case query, count }
}

struct PokoinUsers: Codable, Equatable, Sendable {
    var sessions24h: Int = 0
    var sessions7d: Int = 0
    var searches24h: Int = 0
    var searches7d: Int = 0
    var zeroResultSearches24h: Int = 0
    var cardViews24h: Int = 0
    var cardClicks24h: Int = 0
    var uiErrors24h: Int = 0
    var uiErrors7d: Int = 0
    var topSearches7d: [PokoinSearchTerm] = []

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        sessions24h = c.serverInt(.sessions24h) ?? 0
        sessions7d = c.serverInt(.sessions7d) ?? 0
        searches24h = c.serverInt(.searches24h) ?? 0
        searches7d = c.serverInt(.searches7d) ?? 0
        zeroResultSearches24h = c.serverInt(.zeroResultSearches24h) ?? 0
        cardViews24h = c.serverInt(.cardViews24h) ?? 0
        cardClicks24h = c.serverInt(.cardClicks24h) ?? 0
        uiErrors24h = c.serverInt(.uiErrors24h) ?? 0
        uiErrors7d = c.serverInt(.uiErrors7d) ?? 0
        topSearches7d = c.serverList(PokoinSearchTerm.self, .topSearches7d)
    }

    private enum CodingKeys: String, CodingKey {
        case sessions24h = "sessions_24h", sessions7d = "sessions_7d"
        case searches24h = "searches_24h", searches7d = "searches_7d"
        case zeroResultSearches24h = "zero_result_searches_24h"
        case cardViews24h = "card_views_24h", cardClicks24h = "card_clicks_24h"
        case uiErrors24h = "ui_errors_24h", uiErrors7d = "ui_errors_7d"
        case topSearches7d = "top_searches_7d"
    }
}

struct PokoinMarketplace: Codable, Equatable, Sendable {
    var activeListings: Int = 0
    var activeSellers: Int = 0
    var listingsAdded24h: Int = 0
    var openBuyOrders: Int = 0
    var channelOrders7d: Int = 0

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        activeListings = c.serverInt(.activeListings) ?? 0
        activeSellers = c.serverInt(.activeSellers) ?? 0
        listingsAdded24h = c.serverInt(.listingsAdded24h) ?? 0
        openBuyOrders = c.serverInt(.openBuyOrders) ?? 0
        channelOrders7d = c.serverInt(.channelOrders7d) ?? 0
    }

    private enum CodingKeys: String, CodingKey {
        case activeListings = "active_listings", activeSellers = "active_sellers"
        case listingsAdded24h = "listings_added_24h", openBuyOrders = "open_buy_orders"
        case channelOrders7d = "channel_orders_7d"
    }
}

struct PokoinDatabase: Codable, Equatable, Sendable {
    var readPoolSize: Int?
    var readPoolIdle: Int?
    var pgActiveConnections: Int?
    var pgTotalConnections: Int?
    var pgMaxConnections: Int?
    var pgDatabaseSizeBytes: Int64?

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        readPoolSize = c.serverInt(.readPoolSize)
        readPoolIdle = c.serverInt(.readPoolIdle)
        pgActiveConnections = c.serverInt(.pgActiveConnections)
        pgTotalConnections = c.serverInt(.pgTotalConnections)
        pgMaxConnections = c.serverInt(.pgMaxConnections)
        pgDatabaseSizeBytes = c.lenientOptional(Int64.self, .pgDatabaseSizeBytes)
    }

    private enum CodingKeys: String, CodingKey {
        case readPoolSize = "read_pool_size", readPoolIdle = "read_pool_idle"
        case pgActiveConnections = "pg_active_connections", pgTotalConnections = "pg_total_connections"
        case pgMaxConnections = "pg_max_connections", pgDatabaseSizeBytes = "pg_database_size_bytes"
    }
}

struct PokoinHost: Codable, Equatable, Sendable, Identifiable {
    var id: String
    var role: String
    var state: ServerHealth
    var reachable: Bool
    var cpus: Int?
    var load: [Double]
    var memUsedPct: Double?
    var tctl: Double?
    var uptime: String?
    var findings: [String]

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenientOptional(String.self, .id) ?? "host"
        role = c.lenientOptional(String.self, .role) ?? "Pokoin Host"
        state = ServerHealth(raw: c.lenientOptional(String.self, .state))
        reachable = c.lenientOptional(Bool.self, .reachable) ?? false
        cpus = c.serverInt(.cpus)
        load = c.lenientOptional([Double].self, .load) ?? []
        memUsedPct = c.lenientOptional(Double.self, .memUsedPct)
        tctl = c.lenientOptional(Double.self, .tctl)
        uptime = c.lenientOptional(String.self, .uptime)
        findings = c.lenientOptional([String].self, .findings) ?? []
    }

    private enum CodingKeys: String, CodingKey {
        case id, role, state, reachable, cpus, load, tctl, uptime, findings
        case memUsedPct = "mem_used_pct"
    }
}

struct PokoinService: Codable, Equatable, Sendable, Identifiable {
    var id: String
    var name: String
    var kind: String
    var host: String?
    var state: ServerHealth

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = c.lenientOptional(String.self, .id) ?? UUID().uuidString
        name = c.lenientOptional(String.self, .name) ?? id
        kind = c.lenientOptional(String.self, .kind) ?? "service"
        host = c.lenientOptional(String.self, .host)
        state = ServerHealth(raw: c.lenientOptional(String.self, .state))
    }

    private enum CodingKeys: String, CodingKey { case id, name, kind, host, state }
}

enum PokoinFormat {
    static func age(_ secs: Int?) -> String {
        guard let secs else { return "—" }
        if secs < 60 { return "\(max(0, secs))s ago" }
        let mins = secs / 60
        if mins < 60 { return "\(mins)m ago" }
        let hrs = Double(secs) / 3600.0
        if hrs < 48 { return String(format: "%.1fh ago", hrs) }
        return String(format: "%.1fd ago", hrs / 24.0)
    }

    static func compact(_ n: Int) -> String {
        if abs(n) >= 1_000_000 { return String(format: "%.2fM", Double(n) / 1_000_000.0) }
        if abs(n) >= 10_000 { return String(format: "%.1fk", Double(n) / 1_000.0) }
        return "\(n)"
    }

    static func bytes(_ b: Int64?) -> String {
        guard let b, b > 0 else { return "—" }
        let gb = Double(b) / 1_073_741_824.0
        if gb >= 1.0 { return String(format: "%.1f GB", gb) }
        return String(format: "%.0f MB", Double(b) / 1_048_576.0)
    }
}
