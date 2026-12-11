import { request } from "./client";

// Dynamic plugins (LT-C007), the web's half of the store the server defines in
// crates/secretary-server/src/plugins.rs. The request shapes mirror `InstallRequest`
// there exactly (camelCase, one source only); nothing here changes the server.
//
// GET    /v1/plugins                -> {ok, plugins: InstalledPlugin[], catalog: CatalogPlugin[]}
// POST   /v1/plugins/install        -> {ok, plugin}; 400/404/413/502/503 with {error:{code,message}}
// DELETE /v1/plugins/{id}           -> {ok, removed}
// GET    /v1/plugins/{id}/ui/       -> the sandboxed page (the pane frames it, never fetches it)
// ANY    /v1/plugins/{id}/api/<...> -> the relay (reached only through the bridge, see lib/pluginBridge.ts)

/** One installed plugin, as `InstalledPlugin::summary` answers it. */
export interface InstalledPlugin {
  id: string;
  name: string;
  version: string;
  description: string;
  icon: string | null;
  uiPath: string;
  apiPrefix: string;
  sourceKind: "lucina" | "manifest_url" | "bundle" | string;
  sourceUrl: string | null;
  apiBase: string | null;
  enabled: boolean;
  installedAt: string;
  hasInlineUi: boolean;
}

/** A plugin Lucina reports on its own machine (the `catalog` of the same reply). */
export interface CatalogPlugin {
  id: string;
  name: string;
  version: string | null;
  description: string | null;
  icon: string | null;
  sourceKind: "lucina";
  online: boolean;
  installed: boolean;
}

export interface PluginsList {
  ok: boolean;
  plugins: InstalledPlugin[];
  catalog: CatalogPlugin[];
}

export interface InstallResult {
  ok: boolean;
  plugin: InstalledPlugin;
}

export interface RemoveResult {
  ok: boolean;
  removed: boolean;
}

/** A bundle is self-contained HTML: `id`, `name`, `version` are required by the server. */
export interface BundleInput {
  id: string;
  name: string;
  version: string;
  description?: string;
  icon?: string;
  html: string;
}

/** Exactly one of the three, matching the server's `deny_unknown_fields`. */
export type InstallRequest =
  | { lucinaId: string }
  | { sourceUrl: string }
  | { bundle: BundleInput };

export const listPlugins = () => request<PluginsList>("GET", "/v1/plugins");

/** A `lucina://` install is a local manifest read; a URL one fetches over the internet. Both are slower than a call. */
export const installPlugin = (req: InstallRequest) =>
  request<InstallResult>("POST", "/v1/plugins/install", { body: req, timeoutMs: 30_000 });

export const removePlugin = (id: string) =>
  request<RemoveResult>("DELETE", `/v1/plugins/${encodeURIComponent(id)}`);
