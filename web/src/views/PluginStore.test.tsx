import { Route } from "@solidjs/router";
import { fireEvent, screen, waitFor } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ChartUpIcon, FilmIcon, PlugIcon, RemoteIcon } from "../components/Icons";
import { stubFetch, type Call } from "../test/fetch";
import { renderAt } from "../test/router";
import PluginsView from "./Plugins";
import PluginStoreView from "./PluginStore";

// The store as one more app (LT-C028): a tile in the Plugins grid opens a screen that lists every
// app the same way — an icon, a name, one button — with the two manual installs behind a "+".

const summary = (over: Record<string, unknown> = {}) => ({
  id: "demo", name: "Demo", version: "1", description: "", icon: null,
  uiPath: "/ui/", apiPrefix: "/api", sourceKind: "bundle", sourceUrl: null, apiBase: null,
  enabled: true, installedAt: "2026-01-01T00:00:00Z", hasInlineUi: true, ...over,
});

const catalogEntry = (over: Record<string, unknown> = {}) => ({
  id: "lucina-trading", name: "LucinaTrading", version: "1", description: null, icon: null,
  sourceKind: "lucina", online: true, installed: false, ...over,
});

const listUrl = (c: Call) => c.method === "GET" && c.url === "/v1/plugins";
const ok = (body: unknown) => ({ body });

/** The real route order: /plugins, then the store, then a plugin's own pane. */
const routes = () => (
  <>
    <Route path="/plugins" component={PluginsView} />
    <Route path="/plugins/store" component={PluginStoreView} />
    <Route path="/plugins/:id" component={() => <p>Pane opened</p>} />
    <Route path="/films" component={() => <p>Theater opened</p>} />
  </>
);

const renderStore = (handler: Parameters<typeof stubFetch>[0]) => {
  const calls = stubFetch(handler);
  renderAt("/plugins/store", routes);
  return calls;
};

const rowOf = (name: string) =>
  Array.from(document.querySelectorAll<HTMLLIElement>(".pluginstore-row")).find((r) => r.querySelector(".pluginstore-name")?.textContent === name);

const buttonOf = async (name: string) => {
  await waitFor(() => expect(rowOf(name)).toBeDefined());
  return rowOf(name)!.querySelector("button")!;
};

/** The picture a row carries, and the picture of a component of the app's own set. */
const rowIcon = (name: string) => rowOf(name)?.querySelector(".pluginstore-icon svg")?.outerHTML;
const svgOf = (Icon: () => unknown) => (Icon() as Element).outerHTML;

/** The "+" of the header: the two manual ways in, tucked away. */
async function openAddMenu() {
  fireEvent.click(screen.getByRole("button", { name: "Add plugin" }));
  return screen.findByRole("menu");
}

describe("Plugin store", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("is the screen /plugins/store routes to, ahead of the plugin pane", async () => {
    renderStore((c) => (listUrl(c) ? ok({ ok: true, plugins: [], catalog: [] }) : ok({ ok: true })));
    expect(await screen.findByRole("heading", { name: "Store" })).toBeInTheDocument();
    // A plugin pane is an iframe of the plugin's own UI; the store is a list.
    expect(document.querySelector("iframe")).toBeNull();
    expect(screen.queryByText("Pane opened")).toBeNull();
  });

  it("opens from its tile in the grid", async () => {
    stubFetch((c) => (listUrl(c) ? ok({ ok: true, plugins: [], catalog: [] }) : ok({ ok: true })));
    renderAt("/plugins", routes);
    fireEvent.click(await screen.findByRole("button", { name: "Store" }));
    expect(await screen.findByRole("heading", { name: "Store" })).toBeInTheDocument();
  });

  it("lists every app once: built-ins, installed plugins and the offers on Lucina", async () => {
    renderStore((c) =>
      listUrl(c) ? ok({ ok: true, plugins: [summary()], catalog: [catalogEntry(), catalogEntry({ id: "demo", name: "Demo", installed: true })] }) : ok({ ok: true }),
    );
    await waitFor(() => expect(rowOf("LucinaTrading")).toBeDefined());
    expect(rowOf("Theater")).toBeDefined();
    expect(rowOf("Demo")).toBeDefined();
    // Once each.
    const names = Array.from(document.querySelectorAll(".pluginstore-name")).map((n) => n.textContent);
    expect(names.filter((n) => n === "Demo")).toHaveLength(1);
    expect(names.filter((n) => n === "LucinaTrading")).toHaveLength(1);
  });

  it("says Installed for a built-in and an installed plugin, Get for an offer", async () => {
    renderStore((c) =>
      listUrl(c) ? ok({ ok: true, plugins: [summary()], catalog: [catalogEntry()] }) : ok({ ok: true }),
    );
    expect(await buttonOf("Theater")).toHaveTextContent("Installed");
    expect(await buttonOf("Demo")).toHaveTextContent("Installed");
    expect(await buttonOf("LucinaTrading")).toHaveTextContent("Get");
  });

  it("says nothing else on a row: an icon, a name and one button", async () => {
    renderStore((c) => (listUrl(c) ? ok({ ok: true, plugins: [summary()], catalog: [catalogEntry()] }) : ok({ ok: true })));
    await waitFor(() => expect(rowOf("Demo")).toBeDefined());
    for (const row of Array.from(document.querySelectorAll(".pluginstore-row"))) {
      expect(row.querySelectorAll("button")).toHaveLength(1);
      expect(row!.textContent).toBe(`${row!.querySelector(".pluginstore-name")!.textContent}${row!.querySelector("button")!.textContent}`);
    }
  });

  it("opens an app from its row, and a plugin pane for an installed plugin", async () => {
    renderStore((c) => (listUrl(c) ? ok({ ok: true, plugins: [summary()], catalog: [] }) : ok({ ok: true })));
    fireEvent.click(await buttonOf("Theater"));
    expect(await screen.findByText("Theater opened")).toBeInTheDocument();
  });

  it("opens an installed plugin's pane from its row", async () => {
    renderStore((c) => (listUrl(c) ? ok({ ok: true, plugins: [summary()], catalog: [] }) : ok({ ok: true })));
    fireEvent.click(await buttonOf("Demo"));
    expect(await screen.findByText("Pane opened")).toBeInTheDocument();
  });

  it("installs an offer on Get and the row then says Open", async () => {
    let onLucina = false;
    const calls = renderStore((c) => {
      if (listUrl(c)) {
        return ok({
          ok: true,
          plugins: onLucina ? [summary({ id: "lucina-trading", name: "LucinaTrading", sourceKind: "lucina" })] : [],
          catalog: [catalogEntry({ installed: onLucina })],
        });
      }
      if (c.method === "POST") {
        onLucina = true;
        return ok({ ok: true, plugin: summary({ id: "lucina-trading", name: "LucinaTrading", sourceKind: "lucina" }) });
      }
      return ok({ ok: true });
    });
    fireEvent.click(await buttonOf("LucinaTrading"));
    await waitFor(() =>
      expect(calls.some((c) => c.method === "POST" && c.url === "/v1/plugins/install" && (c.body as { lucinaId?: string }).lucinaId === "lucina-trading")).toBe(true),
    );
    await screen.findByRole("button", { name: "Open" });
    fireEvent.click(screen.getByRole("button", { name: "Open" }));
    expect(await screen.findByText("Pane opened")).toBeInTheDocument();
  });

  it("installs from an https manifest URL, behind the + menu", async () => {
    const calls = renderStore((c) => (listUrl(c) ? ok({ ok: true, plugins: [], catalog: [] }) : ok({ ok: true, plugin: summary() })));
    const menu = await openAddMenu();
    fireEvent.click(Array.from(menu.querySelectorAll<HTMLElement>("[role=menuitem]"))[0]!);
    fireEvent.input(await screen.findByLabelText("Manifest URL"), { target: { value: "https://example.com/plugin.json" } });
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(calls.some((c) => c.method === "POST" && (c.body as { sourceUrl?: string }).sourceUrl === "https://example.com/plugin.json")).toBe(true),
    );
  });

  it("installs a pasted HTML bundle, with the id derived from the name", async () => {
    const calls = renderStore((c) => (listUrl(c) ? ok({ ok: true, plugins: [], catalog: [] }) : ok({ ok: true, plugin: summary() })));
    const menu = await openAddMenu();
    fireEvent.click(Array.from(menu.querySelectorAll<HTMLElement>("[role=menuitem]"))[1]!);
    fireEvent.input(await screen.findByLabelText("Name"), { target: { value: "My Tool" } });
    fireEvent.input(screen.getByLabelText("Or paste the HTML"), { target: { value: "<html><body>hi</body></html>" } });
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() => {
      const c = calls.find((x) => x.method === "POST" && x.url === "/v1/plugins/install");
      expect(c?.body).toMatchObject({ bundle: { id: "my-tool", name: "My Tool", version: "1.0", html: "<html><body>hi</body></html>" } });
    });
  });

  it("shows the server's error text when an install is refused", async () => {
    renderStore((c) =>
      listUrl(c) ? ok({ ok: true, plugins: [], catalog: [] }) : { status: 400, body: { error: { code: "bad_request", message: "sourceUrl: must be an https:// address" } } },
    );
    const menu = await openAddMenu();
    fireEvent.click(Array.from(menu.querySelectorAll<HTMLElement>("[role=menuitem]"))[0]!);
    fireEvent.input(await screen.findByLabelText("Manifest URL"), { target: { value: "http://x.example/p.json" } });
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/must be an https/);
  });

  it("draws a store plugin by the icon it names, and a built-in row with its own picture", async () => {
    renderStore((c) =>
      listUrl(c)
        ? ok({
            ok: true,
            plugins: [summary({ id: "vesta-remote", name: "TV remote", icon: "av.remote" }), summary()],
            catalog: [catalogEntry({ icon: "chart" })],
          })
        : ok({ ok: true }),
    );
    await waitFor(() => expect(rowOf("Demo")).toBeDefined());
    expect(rowIcon("TV remote")).toBe(svgOf(RemoteIcon));
    expect(rowIcon("LucinaTrading")).toBe(svgOf(ChartUpIcon));
    expect(rowIcon("Demo")).toBe(svgOf(PlugIcon));
    expect(rowIcon("Theater")).toBe(svgOf(FilmIcon));
  });

  it("draws the plug for a word the app does not know, and keeps the word off the page", async () => {
    const nasty = '<img src=x onerror=alert(1)>';
    renderStore((c) =>
      listUrl(c)
        ? ok({
            ok: true,
            plugins: [summary({ name: "Nasty", icon: nasty }), summary({ id: "wide", name: "Wide", icon: "a/remote.png" })],
            catalog: [catalogEntry({ icon: "https://example.com/evil.svg" })],
          })
        : ok({ ok: true }),
    );
    await waitFor(() => expect(rowOf("Nasty")).toBeDefined());
    expect(rowIcon("Nasty")).toBe(svgOf(PlugIcon));
    expect(rowIcon("Wide")).toBe(svgOf(PlugIcon));
    expect(rowIcon("LucinaTrading")).toBe(svgOf(PlugIcon));
    expect(document.querySelector("img, script")).toBeNull();
    expect(document.body.innerHTML).not.toContain("onerror");
    expect(document.body.innerHTML).not.toContain("evil.svg");
  });

  it("removes an installed plugin from a press on its row, with one short line", async () => {
    const calls = renderStore((c) => (listUrl(c) ? ok({ ok: true, plugins: [summary()], catalog: [] }) : ok({ ok: true, removed: true })));
    vi.spyOn(window, "confirm").mockReturnValue(true);
    await buttonOf("Demo");
    fireEvent.contextMenu(rowOf("Demo")!);
    fireEvent.click(await screen.findByRole("menuitem", { name: "Remove" }));
    expect(window.confirm).toHaveBeenCalledWith("Remove Demo?");
    await waitFor(() => expect(calls.some((c) => c.method === "DELETE" && c.url === "/v1/plugins/demo")).toBe(true));
  });

  it("offers no removal for a built-in app", async () => {
    renderStore((c) => (listUrl(c) ? ok({ ok: true, plugins: [], catalog: [] }) : ok({ ok: true })));
    await buttonOf("Theater");
    fireEvent.contextMenu(rowOf("Theater")!);
    await new Promise((r) => setTimeout(r, 0));
    expect(screen.queryByRole("menuitem", { name: "Remove" })).toBeNull();
  });
});
