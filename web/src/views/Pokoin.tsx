import { A, useParams } from "@solidjs/router";
import { createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { toApiError } from "../api/client";
import {
  formatAge,
  formatBytes,
  formatCompact,
  formatSla,
  pokoinOverviewApi,
  queueDonePct,
  type PokoinDump,
  type PokoinHost,
  type PokoinOverview,
  type PokoinSourceName,
  type PokoinState,
  type PokoinWorker,
} from "../api/pokoinOverview";
import { BackIcon, RefreshIcon } from "../components/Icons";
import { relativeTime } from "../components/NotificationBell";
import { Card, EmptyState, ErrorState, LoadingState, Page, PageHeader, SectionNav } from "../components/page";
import { Dot } from "../components/server/parts";
import { t, type MessageKey } from "../i18n";
import "../styles/server-health.css";
import "../styles/pokoin.css";

export const REFRESH_MS = 60_000;
export const BASE = "/pokoin";

type Section = "overview" | "dumps" | "fleet" | "servers" | "users";
const SECTIONS: Section[] = ["overview", "dumps", "fleet", "servers", "users"];
const sectionPath = (s: Section) => (s === "overview" ? BASE : `${BASE}/${s}`);

const SOURCE_TEXT: Record<PokoinSourceName, MessageKey> = {
  pokoin_api: "pokoin.sourcePokoinApi",
  api_ready: "pokoin.sourceApiReady",
  cm_fleet: "pokoin.sourceCmFleet",
  hosts: "pokoin.sourceHosts",
};

function workerStateTone(state: string): PokoinState {
  if (state === "active") return "ok";
  if (state === "challenge_waiting" || state === "rate_limited" || state.startsWith("yielding")) return "warn";
  return "unknown";
}

export default function PokoinView() {
  const params = useParams<{ section?: string }>();
  const section = (): Section =>
    SECTIONS.includes(params.section as Section) ? (params.section as Section) : "overview";

  const [data, setData] = createSignal<PokoinOverview | null>(null);
  const [error, setError] = createSignal<string | null>(null);
  const [loading, setLoading] = createSignal(false);
  const [now, setNow] = createSignal(Date.now());
  let seq = 0;

  const load = async (fresh = false) => {
    if (loading() || (!fresh && document.hidden)) return;
    const mine = ++seq;
    setLoading(true);
    try {
      const next = await pokoinOverviewApi.get(fresh);
      if (mine !== seq) return;
      setData(next);
      setError(null);
    } catch (e) {
      if (mine !== seq) return;
      setError(toApiError(e).message || t("pokoin.loadError"));
    } finally {
      if (mine === seq) setLoading(false);
      setNow(Date.now());
    }
  };

  onMount(() => {
    void load();
    const timer = window.setInterval(() => {
      if (!document.hidden) void load();
    }, REFRESH_MS);
    const tick = window.setInterval(() => setNow(Date.now()), 30_000);
    const onVisible = () => {
      if (!document.hidden) void load();
    };
    document.addEventListener("visibilitychange", onVisible);
    window.addEventListener("focus", onVisible);
    onCleanup(() => {
      ++seq;
      window.clearInterval(timer);
      window.clearInterval(tick);
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener("focus", onVisible);
    });
  });

  const status = () => {
    if (error() && !data()) return { state: "crit" as const, text: t("pokoin.unreachable") };
    const d = data();
    if (!d) return null;
    if (d.attention_count === 0) return { state: "ok" as const, text: t("pokoin.allNormal") };
    return {
      state: d.overall === "crit" ? ("crit" as const) : ("warn" as const),
      text: t("pokoin.needAttentionCount", { count: d.attention_count }),
    };
  };

  const updated = () => {
    const d = data();
    return d ? t("pokoin.updated", { time: relativeTime(Date.parse(d.generated_at), now()) }) : null;
  };

  const brokenSources = () => {
    const s = data()?.sources;
    return s ? (Object.keys(SOURCE_TEXT) as PokoinSourceName[]).filter((k) => s[k] && !s[k].ok) : [];
  };

  const navItems = () =>
    SECTIONS.map((s) => ({
      label: t(`pokoin.${s}`),
      href: sectionPath(s),
      current: section() === s,
    }));

  return (
    <Page class="sh-page" label={t("pokoin.title")}>
      <A href="/plugins" class="pg-link pg-back">
        <BackIcon /> {t("pokoin.back")}
      </A>
      <PageHeader
        title={t("pokoin.title")}
        context={
          <Show when={status()} fallback={t("pokoin.loading")}>
            {(s) => (
              <span class="sh-status" data-state={s().state}>
                <Dot state={s().state} />
                <span class="sh-status-text">{s().text}</span>
                <Show when={updated()}>
                  <span class="sh-updated">
                    <span class="sh-updated-dot"> · </span>
                    {updated()}
                  </span>
                </Show>
              </span>
            )}
          </Show>
        }
        nav={<SectionNav label={t("pokoin.sections")} items={navItems()} />}
        action={
          <button
            type="button"
            class="pg-icon-btn sh-refresh"
            classList={{ "sh-refresh--busy": loading() }}
            aria-label={t("pokoin.refresh")}
            aria-busy={loading()}
            disabled={loading()}
            onClick={() => void load(true)}
          >
            <RefreshIcon />
          </button>
        }
      />

      <Show
        when={data()}
        fallback={
          <Show when={error()} fallback={<LoadingState label={t("pokoin.loading")} />}>
            <ErrorState
              message={t("pokoin.loadError")}
              retryLabel={t("pokoin.retry")}
              onRetry={() => void load(true)}
            />
          </Show>
        }
      >
        {(d) => (
          <div class="pk-stack">
            <Show when={error()}>
              <p class="sh-banner sh-banner--error" role="alert">
                {t("pokoin.refreshError", { error: error()! })}
              </p>
            </Show>
            <For each={brokenSources()}>
              {(src) => (
                <p class="sh-banner" data-source={src}>
                  {t(SOURCE_TEXT[src])}
                </p>
              )}
            </For>

            <Show when={section() === "overview"}>
              <OverviewSection data={d()} />
            </Show>
            <Show when={section() === "dumps"}>
              <DumpsSection dumps={d().dumps} />
            </Show>
            <Show when={section() === "fleet"}>
              <FleetSection fleet={d().fleet} />
            </Show>
            <Show when={section() === "servers"}>
              <ServersSection data={d()} />
            </Show>
            <Show when={section() === "users"}>
              <UsersSection data={d()} />
            </Show>
          </div>
        )}
      </Show>
    </Page>
  );
}

function OverviewSection(props: { data: PokoinOverview }) {
  const d = () => props.data;
  const dumpsOk = () => d().dumps.filter((x) => x.status === "ok").length;
  const pagesToday = () => d().fleet.workers.reduce((sum, w) => sum + (w.pages_today || 0), 0);

  return (
    <div class="pk-stack">
      <Show
        when={d().attention.length > 0}
        fallback={
          <div class="pk-calm">
            <Dot state="ok" />
            <span>{t("pokoin.nothingNeedsAttention")}</span>
          </div>
        }
      >
        <Card title={t("pokoin.needsAttention")}>
          <ul class="pk-attention-list" aria-label={t("pokoin.needsAttention")}>
            <For each={d().attention}>
              {(item) => (
                <li class="pk-attention-row">
                  <div class="pk-attention-main">
                    <Dot state={item.severity} />
                    <div>
                      <div class="pk-attention-title">{item.title}</div>
                      <div class="pk-attention-summary">{item.summary}</div>
                    </div>
                  </div>
                  <Show when={item.action_url}>
                    <a
                      class="pg-btn"
                      href={item.action_url!}
                      target="_blank"
                      rel="noopener noreferrer"
                    >
                      {item.action_label || t("pokoin.openVoxl")}
                    </a>
                  </Show>
                </li>
              )}
            </For>
          </ul>
        </Card>
      </Show>

      <div class="pk-kpis">
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.dumps")}</span>
          <span class="pk-kpi-value">
            {dumpsOk()}/{d().dumps.length}
          </span>
          <span class="pk-kpi-sub">within SLO</span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.activeWorkers")}</span>
          <span class="pk-kpi-value">
            {d().fleet.active_workers}/{d().fleet.workers.length}
          </span>
          <span class="pk-kpi-sub">{formatCompact(pagesToday())} pages today</span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.apiLatency")}</span>
          <span class="pk-kpi-value">
            {d().api.latency_ms != null ? `${d().api.latency_ms} ms` : "—"}
          </span>
          <span class="pk-kpi-sub">{d().api.ready ? "readyz OK" : "degraded"}</span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.activeListings")}</span>
          <span class="pk-kpi-value">{formatCompact(d().marketplace.active_listings)}</span>
          <span class="pk-kpi-sub">{formatCompact(d().marketplace.active_sellers)} sellers</span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.sessions24h")}</span>
          <span class="pk-kpi-value">{formatCompact(d().users.sessions_24h)}</span>
          <span class="pk-kpi-sub">{formatCompact(d().users.searches_24h)} searches</span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.uiErrors24h")}</span>
          <span class="pk-kpi-value">{formatCompact(d().users.ui_errors_24h)}</span>
          <span class="pk-kpi-sub">{formatCompact(d().users.ui_errors_7d)} in 7d</span>
        </div>
      </div>

      <DumpsSection dumps={d().dumps} />
      <FleetSection fleet={d().fleet} />
    </div>
  );
}

function DumpsSection(props: { dumps: PokoinDump[] }) {
  return (
    <Card title={t("pokoin.dumpsTitle")}>
      <Show when={props.dumps.length > 0} fallback={<EmptyState message={t("pokoin.noDumps")} />}>
        <div class="pk-grid-2">
          <For each={props.dumps}>
            {(dump) => (
              <div class="pk-dump-row" data-dump={dump.id}>
                <div class="pk-row-head">
                  <span class="pk-row-title">
                    <Dot state={dump.status} />
                    {dump.label}
                  </span>
                  <span class="pk-pill" data-state={dump.status}>
                    {formatAge(dump.age_secs)}
                  </span>
                </div>
                <div class="pk-meta-line">
                  <span>{formatCompact(dump.rows_total)} rows</span>
                  <Show when={dump.rows_24h != null}>
                    <span>{formatCompact(dump.rows_24h)} in 24h</span>
                  </Show>
                  <Show when={dump.games_count != null}>
                    <span>{dump.games_count} TCGs</span>
                  </Show>
                  <span>{formatSla(dump.sla_secs)}</span>
                </div>
                <Show when={dump.detail}>
                  <div class="pk-meta-line">{dump.detail}</div>
                </Show>
              </div>
            )}
          </For>
        </div>
      </Show>
    </Card>
  );
}

function FleetSection(props: { fleet: PokoinOverview["fleet"] }) {
  const f = () => props.fleet;
  const tiers = () =>
    [
      { key: "urgent" as const, label: t("pokoin.queueUrgent") },
      { key: "daily" as const, label: t("pokoin.queueDaily") },
      { key: "weekly" as const, label: t("pokoin.queueWeekly") },
      { key: "catalog" as const, label: t("pokoin.queueCatalog") },
    ].filter((row) => f().queue?.[row.key]);

  return (
    <div class="pk-stack">
      <Card title={t("pokoin.fleetTitle")}>
        <div class="pk-stack">
          <div class="pk-meta-line">
            <span>
              {t("pokoin.activeWorkers")}: <strong>{f().active_workers}</strong>
            </span>
            <span>
              {t("pokoin.pagesToday")}: <strong>{formatCompact(f().total_completed)}</strong>
            </span>
            <span>
              {t("pokoin.offersToday")}: <strong>{formatCompact(f().total_upserted)}</strong>
            </span>
            <span>
              {t("pokoin.siblingsSaved")}: <strong>{formatCompact(f().siblings_auto_satisfied)}</strong>
            </span>
            <Show when={f().host_load_ratio != null}>
              <span>Hub load ratio: {f().host_load_ratio!.toFixed(2)}</span>
            </Show>
            <Show when={f().host_avail_mem_mb != null}>
              <span>Hub free RAM: {formatCompact(f().host_avail_mem_mb)} MB</span>
            </Show>
          </div>

          <Show when={tiers().length > 0}>
            <div class="pk-grid-2">
              <For each={tiers()}>
                {(row) => {
                  const q = () => f().queue[row.key]!;
                  const pct = () => queueDonePct(q());
                  return (
                    <div class="pk-dump-row">
                      <div class="pk-row-head">
                        <span class="pk-row-title">{row.label}</span>
                        <span class="pk-meta-line">
                          {pct()}% fresh · {formatCompact(q().due)} due
                        </span>
                      </div>
                      <div class="pk-progress" aria-label={`${row.label} ${pct()}%`}>
                        <div class="pk-progress-bar" style={{ width: `${pct()}%` }} />
                      </div>
                      <div class="pk-meta-line">
                        <span>Total {formatCompact(q().total)}</span>
                        <span>Leased {q().leased}</span>
                      </div>
                    </div>
                  );
                }}
              </For>
            </div>
          </Show>

          <Show when={f().workers.length > 0} fallback={<EmptyState message={t("pokoin.noWorkers")} />}>
            <div class="pk-grid-2">
              <For each={f().workers}>
                {(w: PokoinWorker) => {
                  const tone = () => workerStateTone(w.state);
                  return (
                    <div class="pk-worker-card" data-worker={w.worker_id}>
                      <div class="pk-row-head">
                        <span class="pk-row-title">
                          <Dot state={tone()} />
                          {w.worker_id}
                        </span>
                        <span class="pk-pill" data-state={tone()}>
                          {w.state}
                        </span>
                      </div>
                      <div class="pk-meta-line">
                        <Show when={w.public_ip}>
                          <span>IP {w.public_ip}</span>
                        </Show>
                        <span>{formatCompact(w.pages_today)} pages</span>
                        <span>{formatCompact(w.offers_written_today)} offers</span>
                        <Show when={w.challenges_today > 0}>
                          <span>{w.challenges_today} challenges</span>
                        </Show>
                      </div>
                      <Show when={w.last_reason}>
                        <div class="pk-worker-reason">{w.last_reason}</div>
                      </Show>
                      <Show when={w.voxl_url}>
                        <div>
                          <a
                            class="pg-btn"
                            href={w.voxl_url!}
                            target="_blank"
                            rel="noopener noreferrer"
                          >
                            {t("pokoin.openVoxl")}
                          </a>
                        </div>
                      </Show>
                    </div>
                  );
                }}
              </For>
            </div>
          </Show>
        </div>
      </Card>
    </div>
  );
}

function ServersSection(props: { data: PokoinOverview }) {
  const d = () => props.data;
  const checkEntries = () => Object.entries(d().api.checks || {});

  return (
    <div class="pk-stack">
      <div class="pk-kpis">
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.apiLatency")}</span>
          <span class="pk-kpi-value">
            {d().api.latency_ms != null ? `${d().api.latency_ms} ms` : "—"}
          </span>
          <span class="pk-kpi-sub">
            {d().api.routes != null ? `${d().api.routes} routes` : d().api.release}
          </span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.dbConnections")}</span>
          <span class="pk-kpi-value">
            {d().database.pg_active_connections ?? "—"} / {d().database.pg_total_connections ?? "—"}
          </span>
          <span class="pk-kpi-sub">max {d().database.pg_max_connections ?? "—"}</span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.dbSize")}</span>
          <span class="pk-kpi-value">{formatBytes(d().database.pg_database_size_bytes)}</span>
          <span class="pk-kpi-sub">
            API pool {d().database.read_pool_size ?? "—"} ({d().database.read_pool_idle ?? "—"} idle)
          </span>
        </div>
      </div>

      <Show when={checkEntries().length > 0}>
        <Card title="API Readiness Checks">
          <div class="pk-chips">
            <For each={checkEntries()}>
              {([name, check]) => (
                <span class="pk-pill" data-state={check.ok ? "ok" : "crit"}>
                  <Dot state={check.ok ? "ok" : "crit"} />
                  {name} {check.role ? `(${check.role})` : ""}
                </span>
              )}
            </For>
          </div>
        </Card>
      </Show>

      <Card title={t("pokoin.serversTitle")}>
        <Show when={d().hosts.length > 0} fallback={<EmptyState message={t("pokoin.noHosts")} />}>
          <div class="pk-grid-2">
            <For each={d().hosts}>
              {(h: PokoinHost) => (
                <div class="pk-worker-card" data-host={h.id}>
                  <div class="pk-row-head">
                    <span class="pk-row-title">
                      <Dot state={h.state} />
                      {h.id}
                    </span>
                    <span class="pk-pill" data-state={h.state}>
                      {h.role}
                    </span>
                  </div>
                  <div class="pk-meta-line">
                    <Show when={h.load}>
                      <span>
                        Load {h.load![0].toFixed(2)} {h.load![1].toFixed(2)}
                        {h.cpus ? ` (${h.cpus}c)` : ""}
                      </span>
                    </Show>
                    <Show when={h.mem_used_pct != null}>
                      <span>RAM {Math.round(h.mem_used_pct!)}%</span>
                    </Show>
                    <Show when={h.tctl != null}>
                      <span>{Math.round(h.tctl!)} °C</span>
                    </Show>
                    <Show when={h.uptime}>
                      <span>up {h.uptime}</span>
                    </Show>
                  </div>
                  <Show when={h.disks.length > 0}>
                    <div class="pk-meta-line">
                      <For each={h.disks.slice(0, 2)}>
                        {(disk) => (
                          <span>
                            {disk.mount}: {Math.round(disk.used_pct)}%
                          </span>
                        )}
                      </For>
                    </div>
                  </Show>
                  <Show when={h.findings.length > 0}>
                    <div class="pk-worker-reason">{h.findings.join(" · ")}</div>
                  </Show>
                </div>
              )}
            </For>
          </div>
        </Show>
      </Card>

      <Show when={d().services.length > 0}>
        <Card title={t("pokoin.servicesTitle")}>
          <div class="pk-grid-2">
            <For each={d().services}>
              {(svc) => (
                <div class="pk-dump-row">
                  <div class="pk-row-head">
                    <span class="pk-row-title">
                      <Dot state={svc.state} />
                      {svc.name}
                    </span>
                    <span class="sh-chip">{svc.host || svc.kind}</span>
                  </div>
                </div>
              )}
            </For>
          </div>
        </Card>
      </Show>
    </div>
  );
}

function UsersSection(props: { data: PokoinOverview }) {
  const u = () => props.data.users;
  const m = () => props.data.marketplace;

  return (
    <div class="pk-stack">
      <div class="pk-kpis">
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.sessions24h")}</span>
          <span class="pk-kpi-value">{formatCompact(u().sessions_24h)}</span>
          <span class="pk-kpi-sub">{formatCompact(u().sessions_7d)} in 7d</span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.searches24h")}</span>
          <span class="pk-kpi-value">{formatCompact(u().searches_24h)}</span>
          <span class="pk-kpi-sub">
            {formatCompact(u().searches_7d)} in 7d · {u().zero_result_searches_24h ?? 0} zero-result
          </span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">Card views (24h)</span>
          <span class="pk-kpi-value">{formatCompact(u().card_views_24h)}</span>
          <span class="pk-kpi-sub">{formatCompact(u().card_clicks_24h)} clicks</span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.uiErrors24h")}</span>
          <span class="pk-kpi-value">{formatCompact(u().ui_errors_24h)}</span>
          <span class="pk-kpi-sub">{formatCompact(u().ui_errors_7d)} in 7d</span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.activeListings")}</span>
          <span class="pk-kpi-value">{formatCompact(m().active_listings)}</span>
          <span class="pk-kpi-sub">+{formatCompact(m().listings_added_24h)} in 24h</span>
        </div>
        <div class="pk-kpi">
          <span class="pk-kpi-label">{t("pokoin.activeSellers")}</span>
          <span class="pk-kpi-value">{formatCompact(m().active_sellers)}</span>
          <span class="pk-kpi-sub">
            {formatCompact(m().open_buy_orders)} buy orders · {formatCompact(m().channel_orders_7d)} orders (7d)
          </span>
        </div>
      </div>

      <Card title={t("pokoin.topSearchesTitle")}>
        <Show
          when={(u().top_searches_7d?.length ?? 0) > 0}
          fallback={<EmptyState message={t("pokoin.noSearches")} />}
        >
          <div class="pk-chips">
            <For each={u().top_searches_7d ?? []}>
              {(row) => (
                <span class="pk-search-chip">
                  {row.query}
                  <span>{row.count}</span>
                </span>
              )}
            </For>
          </div>
        </Show>
      </Card>
    </div>
  );
}
