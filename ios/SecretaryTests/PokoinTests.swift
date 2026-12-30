import XCTest
@testable import Secretary

final class PokoinTests: XCTestCase {
    func testLenientDecodingHandlesCompleteAndPartialPayloads() throws {
        let json = """
        {
          "generated_at": "2026-12-30T18:00:00Z",
          "overall": "warn",
          "attention_count": 1,
          "sources": {
            "pokoin_api": {"ok": true, "at": "2026-12-30T18:00:00Z", "error": null},
            "cm_fleet": {"ok": true, "at": "2026-12-30T18:00:00Z", "error": null}
          },
          "attention": [{
            "key": "fleet:challenge:nespc",
            "severity": "warn",
            "category": "fleet",
            "title": "CM worker nespc waiting for Turnstile",
            "summary": "Just a moment...",
            "action_url": "https://getsecretary.tech/v1/voxl/nespc/",
            "action_label": "Open voxl"
          }],
          "api": {"ok": true, "ready": true, "latency_ms": 44, "routes": 171, "release": "abc1234"},
          "dumps": [{
            "id": "cardtrader_facet_prices",
            "label": "CardTrader Facet Prices",
            "status": "ok",
            "rows_total": 2500000,
            "games_count": 16,
            "age_secs": 3600,
            "sla_secs": 108000
          }],
          "fleet": {
            "ok": true,
            "active_workers": 0,
            "total_completed": 500,
            "queue": {"daily": {"total": 1000, "due": 250, "leased": 3}},
            "workers": [{
              "worker_id": "nespc",
              "state": "challenge_waiting",
              "voxl_url": "https://getsecretary.tech/v1/voxl/nespc/",
              "pages_today": 100,
              "offers_written_today": 2000
            }]
          },
          "users": {"sessions_24h": 12, "searches_24h": 34, "top_searches_7d": [{"query": "charizard", "count": 9}]},
          "marketplace": {"active_listings": 14715, "active_sellers": 6},
          "database": {"pg_active_connections": 2, "pg_total_connections": 34, "pg_database_size_bytes": 37000000000},
          "hosts": [{"id": "pi-home", "role": "Primary API & CDN", "state": "ok", "reachable": true, "load": [0.3]}]
        }
        """
        let overview = try JSONDecoder().decode(PokoinOverview.self, from: Data(json.utf8))
        XCTAssertEqual(overview.overall, .warn)
        XCTAssertEqual(overview.needCount, 1)
        XCTAssertEqual(overview.dumps.first?.gamesCount, 16)
        XCTAssertEqual(overview.fleet.queue["daily"]?.doneFraction ?? 0, 0.75, accuracy: 0.001)
        XCTAssertEqual(overview.fleet.workers.first?.health, .warn)
        XCTAssertEqual(overview.users.topSearches7d.first?.query, "charizard")
        XCTAssertEqual(PokoinFormat.compact(2_500_000), "2.50M")
        XCTAssertEqual(PokoinFormat.age(3600), "1.0h ago")
    }
}
