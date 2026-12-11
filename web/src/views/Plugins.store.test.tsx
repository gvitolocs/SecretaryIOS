import { Route, Router } from "@solidjs/router";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import { stubFetch, type Call } from "../test/fetch";
import PluginsView from "./Plugins";

// The installed-plugin store and the add sheet (LT-C007), against the fetch mock. The
// built-in cards (Plugins.nclient.test.tsx) are unchanged by these — only the new sections.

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

describe("Plugins: installed store", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("lists an installed plugin with Open and Remove", async () => {
    stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [summary()], catalog: [catalogEntry({ installed: true })] } } : { body: { ok: true } }));
    renderPlugins();
    await waitFor(() => expect(screen.getByText("Demo")).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Open" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Remove" })).toBeInTheDocument();
  });

  it("shows Open and Remove only for installed plugins, not the catalog", async () => {
    stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [], catalog: [catalogEntry()] } } : { body: { ok: true } }));
    renderPlugins();
    await waitFor(() => expect(screen.getByRole("button", { name: /Add plugin/ })).toBeInTheDocument());
    expect(screen.queryByRole("button", { name: "Open" })).toBeNull();
  });

  it("removes a plugin after confirmation (DELETE /v1/plugins/{id})", async () => {
    const calls = stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [summary()], catalog: [] } } : { body: { ok: true, removed: true } }));
    vi.spyOn(window, "confirm").mockReturnValue(true);
    renderPlugins();
    await waitFor(() => expect(screen.getByRole("button", { name: "Remove" })).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "Remove" }));
    await waitFor(() =>
      expect(calls.some((c) => c.method === "DELETE" && c.url === "/v1/plugins/demo")).toBe(true),
    );
    expect(calls.find((c) => c.method === "DELETE")!.headers["x-secretary-csrf"]).toBe("1");
  });

  it("does not remove when the confirmation is refused", async () => {
    const calls = stubFetch((c) => (listUrl(c) ? { body: { ok: true, plugins: [summary()], catalog: [] } } : { body: { ok: true } }));
    vi.spyOn(window, "confirm").mockReturnValue(false);
    renderPlugins();
    await waitFor(() => expect(screen.getByRole("button", { name: "Remove" })).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "Remove" }));
    expect(calls.some((c) => c.method === "DELETE")).toBe(false);
  });

  it("installs a plugin Lucina offers (On Lucina tab)", async () => {
    const calls = stubFetch((c) =>
      listUrl(c)
        ? { body: { ok: true, plugins: [], catalog: [catalogEntry()] } }
        : { body: { ok: true, plugin: summary({ id: "lucina-trading", sourceKind: "lucina" }) } },
    );
    renderPlugins();
    await waitFor(() => expect(screen.getByRole("button", { name: /Add plugin/ })).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: /Add plugin/ }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Install" })).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(calls.some((c) => c.method === "POST" && c.url === "/v1/plugins/install" && (c.body as { lucinaId?: string }).lucinaId === "lucina-trading")).toBe(true),
    );
  });

  it("installs from an https manifest URL (From URL tab)", async () => {
    const calls = stubFetch((c) =>
      listUrl(c) ? { body: { ok: true, plugins: [], catalog: [] } } : { body: { ok: true, plugin: summary() } },
    );
    renderPlugins();
    fireEvent.click(await screen.findByRole("button", { name: /Add plugin/ }));
    fireEvent.click(screen.getByRole("button", { name: "From URL" }));
    fireEvent.input(await screen.findByLabelText("Manifest URL"), { target: { value: "https://example.com/plugin.json" } });
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(calls.some((c) => c.method === "POST" && (c.body as { sourceUrl?: string }).sourceUrl === "https://example.com/plugin.json")).toBe(true),
    );
  });

  it("installs a pasted HTML bundle (Bundle tab), with the id derived from the name", async () => {
    const calls = stubFetch((c) =>
      listUrl(c) ? { body: { ok: true, plugins: [], catalog: [] } } : { body: { ok: true, plugin: summary() } },
    );
    renderPlugins();
    fireEvent.click(await screen.findByRole("button", { name: /Add plugin/ }));
    fireEvent.click(screen.getByRole("button", { name: "Bundle" }));
    fireEvent.input(await screen.findByLabelText("Name"), { target: { value: "My Tool" } });
    fireEvent.input(screen.getByLabelText("Or paste the HTML"), { target: { value: "<html><body>hi</body></html>" } });
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() => {
      const c = calls.find((x) => x.method === "POST" && x.url === "/v1/plugins/install");
      expect(c?.body).toMatchObject({ bundle: { id: "my-tool", name: "My Tool", version: "1.0", html: "<html><body>hi</body></html>" } });
    });
  });

  it("shows the server's error text when an install is refused", async () => {
    stubFetch((c) =>
      listUrl(c)
        ? { body: { ok: true, plugins: [], catalog: [] } }
        : { status: 400, body: { error: { code: "bad_request", message: "sourceUrl: must be an https:// address" } } },
    );
    renderPlugins();
    fireEvent.click(await screen.findByRole("button", { name: /Add plugin/ }));
    fireEvent.click(screen.getByRole("button", { name: "From URL" }));
    fireEvent.input(await screen.findByLabelText("Manifest URL"), { target: { value: "http://x.example/p.json" } });
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() => expect(screen.getByText(/must be an https/)).toBeInTheDocument());
  });
});
