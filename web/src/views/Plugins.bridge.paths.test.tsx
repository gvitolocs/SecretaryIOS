import { afterEach, describe, expect, it, vi } from "vitest";
import { handleBridgeMessage, type BridgeReply } from "../lib/pluginBridge";
import { stubFetch } from "../test/fetch";

// A3: what the bridge accepts as a path. The page's `api/…` string is relayed as written, so a path
// the URL parser would still resolve, decode or truncate is refused here — and never fetched.

const PREFIX = "/v1/plugins/demo/api/";
const FRAME = () => ({}) as object;

async function relay(path: string) {
  const calls = stubFetch(() => ({ body: {} }));
  const frame = FRAME();
  const posted: BridgeReply[] = [];
  const handled = await handleBridgeMessage(
    { source: frame, data: { __secretaryPluginFetch: true, id: "p", method: "GET", path } },
    frame,
    PREFIX,
    (r) => posted.push(r),
  );
  return { calls, posted, handled };
}

describe("plugin bridge: the path it will relay", () => {
  afterEach(() => vi.unstubAllGlobals());

  it.each([
    "/v1/plugins/demo/api/../secret",
    "/v1/plugins/demo/api/./x",
    "/v1/plugins/demo/api/a/../../b",
    "/v1/plugins/demo/api/%2e%2e/secret",
    "/v1/plugins/demo/api/%252e%252e/x",
    "/v1/plugins/demo/api/a%2fb",
    "/v1/plugins/demo/api/a%5cb",
    "/v1/plugins/demo/api/a\\b",
    "/v1/plugins/demo/api/x#frag",
    "/v1/plugins/demo/api//../x",
    "/v1/plugins/other/api/x",
    "/v1/plugins/demo/apiary/x",
    "//v1/plugins/demo/api/x",
    "https://evil.test/x",
    "",
  ])("refuses %s without reaching the network", async (path) => {
    const { calls, posted, handled } = await relay(path);
    expect(handled).toBe(true);
    expect(calls).toHaveLength(0);
    expect(posted).toHaveLength(1);
    expect(posted[0]).toMatchObject({ id: "p", status: 400, ok: false });
  });

  it("relays a nested path of its own, query and all", async () => {
    const { calls, posted, handled } = await relay(`${PREFIX}trade/preview?dry=1`);
    expect(handled).toBe(true);
    expect(calls).toHaveLength(1);
    expect(calls[0]).toMatchObject({ method: "GET", url: `${PREFIX}trade/preview?dry=1` });
    expect(posted[0]).toMatchObject({ id: "p", status: 200, ok: true });
  });
});
