import { createMemoryHistory, MemoryRouter, Route } from "@solidjs/router";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { PokoinOverview } from "../api/pokoinOverview";
import { setLocale } from "../i18n";
import { stubFetch } from "../test/fetch";
import PokoinView from "./Pokoin";

function sampleOverview(overrides: Partial<PokoinOverview> = {}): PokoinOverview {
  return {
    generated_at: new Date().toISOString(),
    overall: "warn",
    attention_count: 1,
    sources: {
      pokoin_api: { ok: true, at: new Date().toISOString(), error: null },
      api_ready: { ok: true, at: new Date().toISOString(), error: null },
      cm_fleet: { ok: true, at: new Date().toISOString(), error: null },
      hosts: { ok: true, at: new Date().toISOString(), error: null },
    },
    attention: [
      {
        key: "fleet:challenge:nespc",
        severity: "warn",
        category: "fleet",
        title: "CM worker nespc waiting for Turnstile",
        summary: "Just a moment...",
        action_url: "https://getsecretary.tech/v1/voxl/nespc/",
        action_label: "Open voxl",
      },
    ],
    api: {
      ok: true,
      ready: true,
      latency_ms: 42,
      routes: 171,
      release: "abc1234",
      checks: { postgres: { ok: true, role: "required" } },
    },
    dumps: [
      {
        id: "cardtrader_facet_prices",
        label: "CardTrader Facet Prices",
        status: "ok",
        rows_total: 2_500_000,
        rows_24h: null,
        games_count: 16,
        latest_at: new Date().toISOString(),
        age_secs: 3600,
        sla_secs: 108_000,
        detail: null,
      },
    ],
    fleet: {
      ok: true,
      active_workers: 1,
      total_completed: 210,
      total_upserted: 3400,
      siblings_auto_satisfied: 45,
      queue: {
        daily: { total: 1123, due: 400, leased: 3 },
      },
      workers: [
        {
          worker_id: "nespc",
          state: "challenge_waiting",
          public_ip: "84.238.78.250",
          tailscale_ip: "100.96.218.60",
          voxl_url: "https://getsecretary.tech/v1/voxl/nespc/",
          pages_today: 210,
          offers_written_today: 3400,
          challenges_today: 1,
          errors_today: 0,
          last_seen: new Date().toISOString(),
          last_challenge_at: new Date().toISOString(),
          last_reason: "Just a moment...",
        },
      ],
      host_avail_mem_mb: 9800,
      host_load_ratio: 0.19,
    },
    users: {
      sessions_24h: 18,
      sessions_7d: 92,
      searches_24h: 40,
      searches_7d: 250,
      zero_result_searches_24h: 2,
      card_views_24h: 4100,
      card_clicks_24h: 120,
      ui_errors_24h: 3,
      ui_errors_7d: 19,
      top_searches_7d: [{ query: "charizard 151", count: 14 }],
    },
    marketplace: {
      active_listings: 14_715,
      active_sellers: 6,
      listings_added_24h: 42,
      open_buy_orders: 12,
      channel_orders_7d: 5,
    },
    database: {
      read_pool_size: 4,
      read_pool_idle: 3,
      pg_active_connections: 2,
      pg_total_connections: 34,
      pg_max_connections: 200,
      pg_database_size_bytes: 37_000_000_000,
    },
    hosts: [
      {
        id: "pi-home",
        role: "Primary API & CDN",
        state: "ok",
        reachable: true,
        cpus: 4,
        load: [0.35, 0.28, 0.22],
        mem_used_pct: 48,
        tctl: 54,
        uptime: "12d 3h",
        disks: [{ mount: "/", used_pct: 41 }],
        findings: [],
      },
    ],
    services: [
      { id: "pokoin-api", name: "Pokoin API", kind: "service", host: "pi-home", state: "ok", project: "pokoin" },
    ],
    ...overrides,
  };
}

function show(path = "/pokoin") {
  const history = createMemoryHistory();
  history.set({ value: path, scroll: false, replace: true });
  return render(() => (
    <MemoryRouter history={history}>
      <Route path="/pokoin/:section?" component={PokoinView} />
      <Route path="/plugins" component={() => <div />} />
    </MemoryRouter>
  ));
}

describe("Pokoin ops page", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    setLocale("en");
  });

  it("renders overview KPIs, attention with voxl action, dumps, and workers", async () => {
    const calls = stubFetch(() => ({ body: sampleOverview() }));
    show("/pokoin");
    expect(await screen.findByText("1 need attention")).toBeInTheDocument();
    expect(calls[0]!.url).toMatch(/\/v1\/pokoin\/overview$/);
    expect(screen.getByText("CM worker nespc waiting for Turnstile")).toBeInTheDocument();
    expect(screen.getByText("CardTrader Facet Prices")).toBeInTheDocument();
    const voxlLinks = screen.getAllByRole("link", { name: "Open voxl" });
    expect(voxlLinks[0]).toHaveAttribute("href", "https://getsecretary.tech/v1/voxl/nespc/");
  });

  it("supports switching sections and manual fresh=1 reload", async () => {
    const calls = stubFetch(() => ({ body: sampleOverview() }));
    show("/pokoin/users");
    expect(await screen.findByText("charizard 151")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Refresh Pokoin status" }));
    expect(await screen.findByText("charizard 151")).toBeInTheDocument();
    expect(calls.some((c) => c.url.includes("/v1/pokoin/overview?fresh=1"))).toBe(true);
  });
});
