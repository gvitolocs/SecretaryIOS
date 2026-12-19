// "Add secret" (/v1/secrets*): the owner stores secrets in Infisical and
// creates projects. Names come back, never values; the value is sent once,
// in the body of the save, after the owner confirmed it.

import { request } from "./client";

export interface SecretEnvironment {
  slug: string;
  name: string;
}

export interface SecretProject {
  id: string;
  name: string;
  slug?: string | null;
  alias?: string | null;
  environments: SecretEnvironment[];
}

export interface SecretFolder {
  project: string;
  environment: string;
  path: string;
  folders: string[];
  secrets: { key: string; version?: number | null; updated_at?: string | null }[];
}

export interface SaveSecret {
  name: string;
  project: string;
  environment: string;
  path: string;
  overwrite: boolean;
  createFolder: boolean;
  /** Exactly one of value / held. */
  value?: string;
  held?: string;
  /** The queue entry this save answers (SecretCard). */
  request?: string;
}

/** One field of a multi-value card: a name, an optional label, how it is entered. Never a value. */
export interface SecretRequestField {
  name: string;
  label?: string;
  kind?: "text" | "secret";
  required?: boolean;
}

/** One field's outcome after a multi-value save: name and fingerprint, never a value. */
export interface SecretFieldResult {
  name: string;
  fingerprint?: string;
  action?: "created" | "updated";
}

/** A multi-value save for an open card: one name and value per field. Values go once, in the body. */
export interface SaveTileField {
  name: string;
  /** Exactly one of value / held. */
  value?: string;
  held?: string;
}

export interface SaveTile {
  request: string;
  project: string;
  environment: string;
  path: string;
  fields: SaveTileField[];
  overwrite?: boolean;
  createFolder?: boolean;
}

/** The receipt a tile save returns: one result per field, never a value. */
export interface TileReceipt {
  status: string;
  request: string;
  results: SecretFieldResult[];
  nextItemId?: string | null;
}

/** A request in Lucina's queue: names only. Empty name / project: the owner's card asks for them. */
export interface SecretRequestEntry {
  id: string;
  name: string;
  project: string;
  environment: string;
  path: string;
  reason: string;
  who: string;
  status: "queued" | "active" | "saved" | "dismissed" | "expired";
  fingerprint?: string;
  action?: "created" | "updated";
  /** A heading for a multi-value card; empty when the card says only the name. */
  title?: string;
  /** Where the secret belongs (account, device, context). */
  scope?: string;
  /** The named fields this card asks for at once; absent for a single secret. */
  fields?: SecretRequestField[];
  /** One result per field after a multi-value save. */
  fieldResults?: SecretFieldResult[];
  /** The client that opened a multi-value card to fill it now. */
  scopeOwner?: string;
}

export interface SecretQueue {
  requests: SecretRequestEntry[];
  active: string | null;
  queued: number;
}

export interface SecretReceipt {
  key: string;
  project: { id: string; name: string };
  environment: string;
  path: string;
  action: "created" | "updated";
  version?: number | null;
  fingerprint: string;
  receipt: string;
}

export interface CreatedProject {
  project: SecretProject;
  receipt: string;
}

function asProjects(v: unknown): SecretProject[] {
  const list = (v as { projects?: unknown })?.projects;
  if (!Array.isArray(list)) return [];
  return list
    .filter((p): p is SecretProject => !!p && typeof p === "object" && typeof (p as SecretProject).id === "string")
    .map((p) => ({
      id: p.id,
      name: typeof p.name === "string" ? p.name : p.id,
      slug: p.slug ?? null,
      alias: p.alias ?? null,
      environments: Array.isArray(p.environments)
        ? p.environments.filter((e) => e && typeof e.slug === "string").map((e) => ({ slug: e.slug, name: e.name || e.slug }))
        : [],
    }))
    .sort((a, b) => a.name.localeCompare(b.name));
}

export const secretsApi = {
  catalog: async () => asProjects(await request<unknown>("GET", "/v1/secrets/catalog")),
  folder: (project: string, environment: string, path: string) =>
    request<SecretFolder>(
      "GET",
      `/v1/secrets/names?project=${encodeURIComponent(project)}&environment=${encodeURIComponent(environment)}&path=${encodeURIComponent(path)}`,
    ),
  save: (body: SaveSecret) => request<SecretReceipt>("POST", "/v1/secrets", { body: { ...body, confirmed: true }, timeoutMs: 60_000 }),
  requests: () => request<SecretQueue>("GET", "/v1/secrets/requests"),
  dismissRequest: (id: string) => request<{ status: string }>("POST", `/v1/secrets/requests/${encodeURIComponent(id)}/dismiss`, { body: {} }),
  saveTile: (body: SaveTile) =>
    request<TileReceipt>("POST", "/v1/secrets/tile", { body: { ...body, confirmed: true }, timeoutMs: 60_000 }),
  activateRequest: (id: string) =>
    request<{ status: string; requestId?: string }>("POST", `/v1/secrets/requests/${encodeURIComponent(id)}/activate`, { body: {} }),
  createProject: (name: string) =>
    request<CreatedProject>("POST", "/v1/secrets/projects", { body: { name, confirmed: true }, timeoutMs: 60_000 }),
};
