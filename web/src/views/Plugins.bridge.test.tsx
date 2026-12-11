import { Route } from "@solidjs/router";
import { waitFor } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import { handleBridgeMessage, type BridgeReply } from "../lib/pluginBridge";
import { renderAt } from "../test/router";
import { stubFetch } from "../test/fetch";
import PluginPaneView from "./PluginPane";

// The parent side of BRIDGE_JS (lib/pluginBridge.ts) and the pane that wires it (views/PluginPane.tsx).

const PREFIX = "/v1/plugins/demo/api/";
const FRAME = () => ({}) as object;

describe("plugin bridge: the parent side", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("refuses a message that does not come from the framed page", async () => {
    const frame = FRAME();
    const foreign = FRAME();
    const posted: BridgeReply[] = [];
    const handled = await handleBridgeMessage(
      { source: foreign, data: { __secretaryPluginFetch: true, id: "p1", method: "GET", path: `${PREFIX}status` } },
      frame,
      PREFIX,
      (r) => posted.push(r),
    );
    expect(handled).toBe(false);
    expect(posted).toHaveLength(0);
  });

  it("ignores a message from the frame that is not a bridge request", async () => {
    const frame = FRAME();
    const posted: BridgeReply[] = [];
    const handled = await handleBridgeMessage({ source: frame, data: { hello: "world" } }, frame, PREFIX, (r) => posted.push(r));
    expect(handled).toBe(false);
    expect(posted).toHaveLength(0);
  });

  it("relays a call to the right URL and posts the answer back with the request id", async () => {
    const calls = stubFetch(() => ({ body: { value: 42 } }));
    const frame = FRAME();
    const posted: BridgeReply[] = [];
    const handled = await handleBridgeMessage(
      { source: frame, data: { __secretaryPluginFetch: true, id: "p1", method: "GET", path: `${PREFIX}status` } },
      frame,
      PREFIX,
      (r) => posted.push(r),
    );
    expect(handled).toBe(true);
    expect(calls).toHaveLength(1);
    expect(calls[0]).toMatchObject({ method: "GET", url: `${PREFIX}status` });
    expect(posted).toHaveLength(1);
    expect(posted[0]).toMatchObject({ __secretaryPluginResponse: true, id: "p1", status: 200, ok: true });
    expect(JSON.parse(posted[0]!.body)).toEqual({ value: 42 });
  });

  it("relays a POST JSON body with the session's CSRF header", async () => {
    const calls = stubFetch(() => ({ body: { ok: true } }));
    const frame = FRAME();
    const posted: BridgeReply[] = [];
    await handleBridgeMessage(
      { source: frame, data: { __secretaryPluginFetch: true, id: "p2", method: "POST", path: `${PREFIX}orders`, body: JSON.stringify({ a: 1 }), contentType: "application/json" } },
      frame,
      PREFIX,
      (r) => posted.push(r),
    );
    expect(calls[0]).toMatchObject({ method: "POST", url: `${PREFIX}orders`, body: { a: 1 } });
    expect(calls[0]!.headers["x-secretary-csrf"]).toBe("1");
    expect(posted[0]).toMatchObject({ id: "p2", status: 200, ok: true });
  });

  it("refuses a method outside the five, without reaching the network", async () => {
    const calls = stubFetch(() => ({ body: {} }));
    const frame = FRAME();
    const posted: BridgeReply[] = [];
    await handleBridgeMessage(
      { source: frame, data: { __secretaryPluginFetch: true, id: "p3", method: "OPTIONS", path: `${PREFIX}x` } },
      frame,
      PREFIX,
      (r) => posted.push(r),
    );
    expect(calls).toHaveLength(0);
    expect(posted[0]).toMatchObject({ id: "p3", status: 405, ok: false });
  });

  it("refuses a path outside this plugin's own relay prefix", async () => {
    const calls = stubFetch(() => ({ body: {} }));
    const frame = FRAME();
    const posted: BridgeReply[] = [];
    await handleBridgeMessage(
      { source: frame, data: { __secretaryPluginFetch: true, id: "p4", method: "GET", path: "/v1/plugins/other/api/x" } },
      frame,
      PREFIX,
      (r) => posted.push(r),
    );
    expect(calls).toHaveLength(0);
    expect(posted[0]).toMatchObject({ id: "p4", ok: false });
  });

  it("refuses a non-JSON body", async () => {
    const calls = stubFetch(() => ({ body: {} }));
    const frame = FRAME();
    const posted: BridgeReply[] = [];
    await handleBridgeMessage(
      { source: frame, data: { __secretaryPluginFetch: true, id: "p5", method: "POST", path: `${PREFIX}x`, body: "raw", contentType: "text/plain" } },
      frame,
      PREFIX,
      (r) => posted.push(r),
    );
    expect(calls).toHaveLength(0);
    expect(posted[0]).toMatchObject({ id: "p5", status: 415, ok: false });
  });

  it("relays a real HTTP status transparently so the page can read res.ok", async () => {
    stubFetch(() => ({ status: 404, body: { error: { code: "not_found", message: "nope" } } }));
    const frame = FRAME();
    const posted: BridgeReply[] = [];
    await handleBridgeMessage(
      { source: frame, data: { __secretaryPluginFetch: true, id: "p6", method: "GET", path: `${PREFIX}missing` } },
      frame,
      PREFIX,
      (r) => posted.push(r),
    );
    expect(posted[0]).toMatchObject({ id: "p6", status: 404, ok: true });
    expect(JSON.parse(posted[0]!.body)).toMatchObject({ error: { code: "not_found" } });
  });
});

describe("plugin pane: the frame it relays for", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("frames the sandboxed UI with no same-origin and relays only its own frame", async () => {
    const calls = stubFetch((c) => (c.url === "/v1/plugins" ? { body: { ok: true, plugins: [], catalog: [] } } : { body: { value: 7 } }));
    renderAt("/plugins/demo", () => <Route path="/plugins/:id" component={PluginPaneView} />);
    const iframe = document.querySelector("iframe.plugin-pane-frame") as HTMLIFrameElement | null;
    expect(iframe).not.toBeNull();
    expect(iframe!.getAttribute("src")).toBe("/v1/plugins/demo/ui/");
    expect(iframe!.getAttribute("sandbox")).toBe("allow-scripts allow-forms");
    expect(iframe!.getAttribute("sandbox")).not.toContain("allow-same-origin");

    const win = iframe!.contentWindow;
    expect(win).not.toBeNull();
    const relay = (source: MessageEventSource | null) =>
      window.dispatchEvent(new MessageEvent("message", { source, data: { __secretaryPluginFetch: true, id: "x", method: "GET", path: `${PREFIX}ping` } }));

    // A foreign source is ignored entirely.
    relay(null);
    // The frame's own message is relayed to the right URL.
    relay(win);
    await waitFor(() => expect(calls.some((c) => c.url === `${PREFIX}ping`)).toBe(true));
    expect(calls.filter((c) => c.url === `${PREFIX}ping`)).toHaveLength(1);
  });
});
