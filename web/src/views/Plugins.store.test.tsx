import { Route, Router } from "@solidjs/router";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import { FilmIcon, PlugIcon, RemoteIcon } from "../components/Icons";
import { stubFetch, type Call } from "../test/fetch";
import PluginsView from "./Plugins";
import PluginStoreView from "./PluginStore";

// Plugins installed through the store are tiles of the same grid as Lucina's own apps (LT-C028):
// no section of their own, no rows, and nothing said under a name but a dot when a service is down.
// The store itself — the list, the "+" and the install forms — is a screen: PluginStore.test.tsx.

const summary = (over: Record<string, unknown> = {}) => ({
  id: "demo", name: "Demo", version: "1", description: "", icon: null,
  uiPath: "/ui/", apiPrefix: "/api", sourceKind: "bundle", sourceUrl: null, apiBase: null,
  enabled: true, installedAt: "2026-01-01T00:00:00Z", hasInlineUi: true, ...over,
});

const catalogEntry = (over: Record<string, unknown> = {}) => ({
  id: "lucina-trading", name: "LucinaTrading", version: "1", description: null, icon: null,
  sourceKind: "lucina", online: true, installed: false, ...over,
});

const renderPlugins = () =>
  render(() => (
    <Router>
      <Route path="*" component={PluginsView} />
    </Router>
  ));

const listUrl = (c: Call) => c.method === "GET" && c.url === "/v1/plugins";
const tile = (id: string) => document.querySelector(`[data-plugin="${id}"]`);
const tileIcon = (id: string) => tile(id)?.querySelector(".plugin-icon svg")?.outerHTML;
const svgOf = (Icon: () => unknown) => (Icon() as Element).outerHTML;
const tileIds = () => Array.from(document.querySelectorAll(".plugins-grid [data-plugin]")).map((el) => el.getAttribute("data-plugin"));

/** The menu of an installed tile, opened the way a pointer or a long press would. */
async function removeItem(id: string) {
  await waitFor(() => expect(tile(id)).toBeInTheDocument());
  fireEvent.contextMenu(tile(id)!);
  return screen.findByRole("menuitem", { name: "Remove" });
}

describe("Plugins: installed store plugins", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("wears the plugin's own icon, the plug for a word the app does not know, a built-in its own", async () => {
    const nasty = '<img src=x onerror=alert(1)>';
    stubFetch((c) =>
      listUrl(c)
        ? {
            body: {
              ok: true,
              plugins: [
                summary({ id: "vesta-remote", name: "TV remote", icon: "av.remote" }),
                summary({ id: "wide", name: "Wide", icon: "a/remote.png" }),
                summary({ id: "nasty", name: "Nasty", icon: nasty }),
              ],
              catalog: [],
            },
          }
        : { body: { ok: true } },
    );
    renderPlugins();
    await waitFor(() => expect(tile("nasty")).toBeInTheDocument());
    expect(tileIcon("vesta-remote")).toBe(svgOf(RemoteIcon));
    expect(tileIcon("wide")).toBe(svgOf(PlugIcon));
    expect(tileIcon("nasty")).toBe(svgOf(PlugIcon));
    expect(tileIcon("films")).toBe(svgOf(FilmIcon));
    expect(document.querySelector("img, script")).toBeNull();
    expect(document.body.innerHTML).not.toContain("onerror");
  });

  it("is a tile of the grid, named and saying nothing else", async () => {
    stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [summary()], catalog: [] } } : { body: { ok: true } }));
    renderPlugins();
    const card = await screen.findByRole("button", { name: "Demo" });
    expect(card).toHaveAttribute("data-plugin", "demo");
    expect(card.textContent).toBe("Demo");
  });

  it("has no installed section, no rows and no top-level Add button", async () => {
    stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [summary()], catalog: [catalogEntry()] } } : { body: { ok: true } }));
    renderPlugins();
    await waitFor(() => expect(tile("demo")).toBeInTheDocument());
    expect(document.querySelector(".plugins-installed, .plugins-installed-row, .plugins-section-title")).toBeNull();
    expect(screen.queryByRole("button", { name: /Add plugin/ })).toBeNull();
    expect(screen.queryByRole("button", { name: "Open" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Remove" })).toBeNull();
  });

  it("sorts after the built-in apps, with the store tile last", async () => {
    stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [summary()], catalog: [] } } : { body: { ok: true } }));
    renderPlugins();
    await waitFor(() => expect(tile("demo")).toBeInTheDocument());
    const ids = tileIds();
    expect(ids.at(-1)).toBe("store");
    expect(ids.indexOf("demo")).toBe(ids.length - 2);
    expect(ids.indexOf("demo")).toBeGreaterThan(ids.indexOf("films"));
  });

  it("opens the plugin from its tile", async () => {
    stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [summary()], catalog: [] } } : { body: { ok: true } }));
    renderPlugins();
    fireEvent.click(await screen.findByRole("button", { name: "Demo" }));
    await waitFor(() => expect(window.location.pathname).toBe("/plugins/demo"));
  });

  it("carries a small menu, and built-in tiles do not", async () => {
    stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [summary()], catalog: [] } } : { body: { ok: true } }));
    renderPlugins();
    await waitFor(() => expect(document.querySelectorAll(".plugin-tile-menu")).toHaveLength(1));
    expect(tile("demo")!.closest(".plugin-tile")!.querySelector(".plugin-tile-menu")).toBeInTheDocument();
    expect(tile("films")!.querySelector(".plugin-tile-menu")).toBeNull();
    expect(screen.getByRole("button", { name: "Options for Demo" })).toBeInTheDocument();
  });

  it("removes a plugin after confirmation (DELETE /v1/plugins/{id})", async () => {
    const calls = stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [summary()], catalog: [] } } : { body: { ok: true, removed: true } }));
    vi.spyOn(window, "confirm").mockReturnValue(true);
    renderPlugins();
    fireEvent.click(await removeItem("demo"));
    expect(window.confirm).toHaveBeenCalledWith("Remove Demo?");
    await waitFor(() =>
      expect(calls.some((c) => c.method === "DELETE" && c.url === "/v1/plugins/demo")).toBe(true),
    );
    expect(calls.find((c) => c.method === "DELETE")!.headers["x-secretary-csrf"]).toBe("1");
  });

  it("does not remove when the confirmation is refused", async () => {
    const calls = stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [summary()], catalog: [] } } : { body: { ok: true } }));
    vi.spyOn(window, "confirm").mockReturnValue(false);
    renderPlugins();
    fireEvent.click(await removeItem("demo"));
    await new Promise((r) => setTimeout(r, 0));
    expect(calls.some((c) => c.method === "DELETE")).toBe(false);
  });

  it("shows a grey dot on a plugin whose service on Lucina is offline", async () => {
    stubFetch((c) =>
      listUrl(c)
        ? { body: { ok: true, plugins: [summary({ id: "lucina-trading", name: "LucinaTrading", sourceKind: "lucina" })], catalog: [catalogEntry({ installed: true, online: false })] } }
        : { body: { ok: true } },
    );
    renderPlugins();
    await waitFor(() => expect(tile("lucina-trading")).toBeInTheDocument());
    const dot = tile("lucina-trading")!.querySelector(".plugin-dot");
    expect(dot).toBeInTheDocument();
    expect(dot).toHaveAttribute("aria-label", "Offline");
    // The word is gone from the tile itself: only the name is read there.
    expect(tile("lucina-trading")!.querySelector(".plugin-title")!.textContent).toBe("LucinaTrading");
  });

  it("shows no dot while the service answers, nor for a plugin stored here", async () => {
    stubFetch((c) =>
      listUrl(c)
        ? {
            body: {
              ok: true,
              plugins: [
                summary({ id: "lucina-trading", name: "LucinaTrading", sourceKind: "lucina" }),
                summary({ id: "demo", name: "Demo" }),
              ],
              catalog: [catalogEntry({ installed: true, online: true })],
            },
          }
        : { body: { ok: true } },
    );
    renderPlugins();
    await waitFor(() => expect(tile("demo")).toBeInTheDocument());
    expect(tile("lucina-trading")!.querySelector(".plugin-dot")).toBeNull();
    expect(tile("demo")!.querySelector(".plugin-dot")).toBeNull();
  });

  it("installs a pasted HTML bundle (Bundle tab), with the id derived from the name", async () => {
    const calls = stubFetch((c) =>
      listUrl(c) ? { body: { ok: true, plugins: [], catalog: [] } } : { body: { ok: true, plugin: summary() } },
    );
    // The whole way in, as a person walks it: the grid, the store tile, its "+", the bundle form.
    render(() => (
      <Router>
        <Route path="/plugins/store" component={PluginStoreView} />
        <Route path="*" component={PluginsView} />
      </Router>
    ));
    fireEvent.click(await screen.findByRole("button", { name: "Store" }));
    fireEvent.click(await screen.findByRole("button", { name: "Add plugin" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Bundle" }));
    fireEvent.input(await screen.findByLabelText("Name"), { target: { value: "My Tool" } });
    fireEvent.input(screen.getByLabelText("Or paste the HTML"), { target: { value: "<html><body>hi</body></html>" } });
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() => {
      const c = calls.find((x) => x.method === "POST" && x.url === "/v1/plugins/install");
      expect(c?.body).toMatchObject({ bundle: { id: "my-tool", name: "My Tool", version: "1.0", html: "<html><body>hi</body></html>" } });
    });
  });

  it("keeps the one line of a removal the server refuses", async () => {
    stubFetch((c) =>
      listUrl(c)
        ? { body: { ok: true, plugins: [summary()], catalog: [] } }
        : { status: 500, body: { error: { code: "server_error", message: "the plugin is busy" } } },
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    renderPlugins();
    fireEvent.click(await removeItem("demo"));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("the plugin is busy"));
  });
});
