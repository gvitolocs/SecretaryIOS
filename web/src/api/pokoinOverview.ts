import { request } from "./client";

export type PokoinState = "ok" | "warn" | "crit" | "unknown";
export type PokoinSourceName = "pokoin_api" | "api_ready" | "cm_fleet" | "hosts";

export interface PokoinSourceStatus {
  ok: boolean;
  at: string | null;
  error: string | null;
}

export interface PokoinAttentionItem {
  key: string;
  severity: "crit" | "warn";
  category: "dumps" | "fleet" | "servers" | "users" | string;
  title: string;
  summary: string;
  action_url: string | null;
  action_label: string | null;
}

export interface PokoinDump {
  id: string;
  label: string;
  status: PokoinState;
  rows_total: number;
  rows_24h: number | null;
  games_count: number | null;
  latest_at: string | null;
  age_secs: number | null;
  sla_secs: number;
  detail: string | null;
}

export interface PokoinQueueTier {
  total: number;
  due: number;
  leased: number;
}

export interface PokoinWorker {
  worker_id: string;
  state: string;
  public_ip: string | null;
  tailscale_ip: string | null;
  voxl_url: string | null;
  pages_today: number;
  offers_written_today: number;
  challenges_today: number;
  errors_today: number;
  last_seen: string | null;
  last_challenge_at: string | null;
  last_reason: string | null;
}

export interface PokoinFleet {
  ok: boolean;
  started_at?: string | null;
  active_workers: number;
  active_leases?: number;
  total_completed?: number;
  total_urgent_completed?: number;
  total_released?: number;
  siblings_auto_satisfied?: number;
  total_upserted?: number;
  queue: Partial<Record<"urgent" | "daily" | "weekly" | "catalog", PokoinQueueTier>>;
  workers: PokoinWorker[];
  host_avail_mem_mb?: number | null;
  host_load_ratio?: number | null;
  host_pressure?: string | null;
  live_probe_active?: boolean;
}

export interface PokoinApiStatus {
  ok: boolean;
  ready: boolean;
  latency_ms: number | null;
  routes: number | null;
  release: string;
  checks: Record<string, { ok?: boolean; role?: string }>;
}

export interface PokoinUsers {
  sessions_24h?: number;
  sessions_7d?: number;
  visitors_24h?: number;
  visitors_7d?: number;
  signed_in_events_24h?: number;
  signed_in_events_7d?: number;
  page_views_24h?: number;
  human_page_views_24h?: number;
  page_views_7d?: number;
  card_views_24h?: number;
  card_clicks_24h?: number;
  searches_24h?: number;
  searches_7d?: number;
  zero_result_searches_24h?: number;
  ui_errors_24h?: number;
  ui_errors_7d?: number;
  cart_adds_24h?: number;
  listing_starts_24h?: number;
  top_searches_7d?: { query: string; count: number }[];
}

export interface PokoinMarketplace {
  active_listings?: number;
  active_sellers?: number;
  listings_added_24h?: number;
  open_buy_orders?: number;
  channel_orders_24h?: number;
  channel_orders_7d?: number;
}

export interface PokoinDatabase {
  read_pool_size?: number;
  read_pool_idle?: number;
  pg_active_connections?: number;
  pg_total_connections?: number;
  pg_max_connections?: number;
  pg_database_size_bytes?: number;
}

export interface PokoinHostDisk {
  mount: string;
  used_pct: number;
  free_gb?: number;
  size_gb?: number;
}

export interface PokoinHost {
  id: string;
  role: string;
  state: PokoinState;
  reachable: boolean;
  cpus: number | null;
  load: [number, number, number] | null;
  mem_used_pct: number | null;
  tctl: number | null;
  uptime: string | null;
  disks: PokoinHostDisk[];
  findings: string[];
}

export interface PokoinService {
  id: string;
  name: string;
  kind: string;
  host: string | null;
  state: PokoinState;
  project: string;
}

export interface PokoinOverview {
  generated_at: string;
  overall: PokoinState;
  attention_count: number;
  sources: Record<PokoinSourceName, PokoinSourceStatus>;
  attention: PokoinAttentionItem[];
  api: PokoinApiStatus;
  dumps: PokoinDump[];
  fleet: PokoinFleet;
  users: PokoinUsers;
  marketplace: PokoinMarketplace;
  database: PokoinDatabase;
  hosts: PokoinHost[];
  services: PokoinService[];
}

export const pokoinOverviewApi = {
  get: (fresh = false) =>
    request<PokoinOverview>("GET", fresh ? "/v1/pokoin/overview?fresh=1" : "/v1/pokoin/overview"),
};

export function formatAge(secs: number | null | undefined): string {
  if (secs == null || !Number.isFinite(secs)) return "—";
  if (secs < 60) return `${Math.max(0, Math.round(secs))}s ago`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ago`;
  const hrs = secs / 3600;
  if (hrs < 48) return `${hrs.toFixed(1)}h ago`;
  return `${(hrs / 24).toFixed(1)}d ago`;
}

export function formatSla(secs: number): string {
  const hrs = Math.round(secs / 3600);
  return `${hrs}h SLO`;
}

export function formatCompact(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n)) return "—";
  if (Math.abs(n) >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (Math.abs(n) >= 10_000) return `${(n / 1_000).toFixed(1)}k`;
  return n.toLocaleString("en-US");
}

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes <= 0) return "—";
  const gb = bytes / (1024 ** 3);
  if (gb >= 1) return `${gb.toFixed(1)} GB`;
  return `${(bytes / (1024 ** 2)).toFixed(0)} MB`;
}

export function queueDonePct(tier: PokoinQueueTier | undefined): number {
  if (!tier || tier.total <= 0) return 100;
  const done = Math.max(0, tier.total - tier.due);
  return Math.round((done / tier.total) * 100);
}
