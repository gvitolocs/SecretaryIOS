// The parent half of the plugin fetch bridge (BRIDGE_JS, crates/secretary-server/src/plugins.rs).
//
// A plugin page is framed sandboxed with no same-origin, so `connect-src 'none'` and an opaque
// origin stop it reaching /v1 itself. Its relative `api/…` calls are handed up with postMessage as
// `{__secretaryPluginFetch, id, method, path, body, contentType}`; the app makes them with the web
// session and answers with `{__secretaryPluginResponse, id, status, ok, body, contentType}`.
//
// Three rules, all enforced here:
//   - only the framed page may ask — the caller checks `event.source === iframe.contentWindow`;
//   - only the five methods, and only a JSON body;
//   - only this plugin's own relay prefix (`/v1/plugins/{id}/api/`), never another path.
//
// A real HTTP status from the plugin is relayed with ok=true so the page reads res.ok/res.status
// itself; ok=false is reserved for a refusal or a transport failure (which the page's fetch rejects).

import { request, toApiError, type ApiError } from "../api/client";

/** The methods a plugin may call through the bridge — nothing else is forwarded. */
const METHODS: ReadonlySet<string> = new Set(["GET", "POST", "PUT", "PATCH", "DELETE"]);
/** A method that must not carry a body. */
const NO_BODY: ReadonlySet<string> = new Set(["GET", "HEAD"]);

export interface BridgeReply {
  __secretaryPluginResponse: true;
  id: string;
  status: number;
  ok: boolean;
  body: string;
  contentType: string;
}

interface BridgeRequest {
  __secretaryPluginFetch?: unknown;
  id?: unknown;
  method?: unknown;
  path?: unknown;
  body?: unknown;
  contentType?: unknown;
}

/** The reply shape the child's `message` listener settles on. */
export function makeReply(id: string, status: number, ok: boolean, body: string, contentType: string): BridgeReply {
  return { __secretaryPluginResponse: true, id, status, ok, body, contentType };
}

/** A refused request: the page's fetch rejects, and nothing is sent upstream. */
function refuse(id: string, status: number, why: string): BridgeReply {
  return makeReply(id, status, false, why, "text/plain");
}

/**
 * A same-origin relay path that stays under this plugin's own `/api/` prefix.
 *
 * The page is sandboxed and its `api/…` calls are read here as written, so anything the URL
 * parser would still change on the way to the wire is refused: a percent (the form is decoded,
 * so it means a second encoding waiting to be undone once more), a backslash, a fragment, a `.`
 * or `..` step. Then the parser itself has to agree: `pathname` back equal to what was asked
 * for, and under the prefix.
 */
function insideRelay(rawPath: string, prefix: string): boolean {
  if (!rawPath || rawPath.startsWith("//") || /^[a-zA-Z][a-zA-Z0-9+.\-]*:/.test(rawPath)) return false;
  if (/[%\\#]/.test(rawPath)) return false;
  const pathOnly = rawPath.split("?")[0] ?? rawPath;
  if (pathOnly.split("/").some((seg) => seg === "." || seg === "..")) return false;
  let parsed: URL;
  try {
    parsed = new URL(rawPath, "https://x.invalid");
  } catch {
    return false;
  }
  return parsed.pathname === pathOnly && pathOnly.startsWith(prefix);
}

/** The plugin's own error body, re-serialised so the page can read it back. */
function errorReply(id: string, err: ApiError): BridgeReply {
  const body = err.body;
  if (typeof body === "string") return makeReply(id, err.status, true, body, "text/plain");
  if (body !== undefined && body !== null) return makeReply(id, err.status, true, JSON.stringify(body), "application/json");
  return makeReply(id, err.status, true, JSON.stringify({ error: { code: err.code, message: err.message } }), "application/json");
}

/**
 * Handle one `message` event from a plugin frame. `frameWindow` is `iframe.contentWindow`; a
 * message whose `source` is not that window is ignored entirely (returns false, nothing posted).
 * Returns true when the message was one of ours (handled or refused).
 */
export async function handleBridgeMessage(
  event: { source: unknown; data: unknown },
  frameWindow: object | null,
  relayPrefix: string,
  post: (reply: BridgeReply) => void,
): Promise<boolean> {
  if (!frameWindow || event.source !== frameWindow) return false;
  const d = event.data as BridgeRequest | null;
  if (!d || d.__secretaryPluginFetch !== true) return false;

  const id = String(d.id ?? "");
  const method = String(d.method ?? "GET").toUpperCase();
  const rawPath = typeof d.path === "string" ? d.path.trim() : "";

  if (!METHODS.has(method)) {
    post(refuse(id, 405, "method not allowed"));
    return true;
  }
  if (!insideRelay(rawPath, relayPrefix)) {
    post(refuse(id, 400, "not this plugin's api path"));
    return true;
  }

  const bodyStr = typeof d.body === "string" ? d.body : "";
  let payload: unknown;
  if (bodyStr.length > 0) {
    if (NO_BODY.has(method)) {
      post(refuse(id, 400, "this method carries no body"));
      return true;
    }
    const ct = String(d.contentType ?? "").toLowerCase();
    if (ct && !ct.includes("application/json")) {
      post(refuse(id, 415, "only a JSON body is relayed"));
      return true;
    }
    try {
      payload = JSON.parse(bodyStr);
    } catch {
      post(refuse(id, 400, "the body is not JSON"));
      return true;
    }
  }

  try {
    const data = await request(method as "GET" | "POST" | "PUT" | "PATCH" | "DELETE", rawPath, payload !== undefined ? { body: payload } : undefined);
    post(makeReply(id, 200, true, data === undefined ? "" : JSON.stringify(data), "application/json"));
  } catch (e) {
    const err = toApiError(e);
    if (err.status >= 200 && err.status < 600) post(errorReply(id, err));
    else post(refuse(id, 0, err.message || "the plugin is unreachable"));
  }
  return true;
}
