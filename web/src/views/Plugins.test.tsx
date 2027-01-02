import { Route, Router } from "@solidjs/router";
import { render, screen } from "@solidjs/testing-library";
import { afterEach, describe, expect, it, vi } from "vitest";
import { setShowAdult } from "../lib/adult";
import { resetInstagramBadges, setInstagramBadges } from "../state/instagramBadge";
import PluginsView, { PLUGINS, visiblePlugins } from "./Plugins";

function renderPlugins() {
  render(() => (
    <Router>
      <Route path="*" component={PluginsView} />
    </Router>
  ));
}

describe("Plugins", () => {
  afterEach(() => vi.restoreAllMocks());

  it("lists the plugin cards", () => {
    renderPlugins();
    for (const name of ["Voice memos", "Theater", "Notes", "Tasks", "Connections", "Pokémon", "Lucina.s computer", "Lucina.s phone", "Wardrobe", "Server health"]) {
      expect(screen.getByRole("button", { name: new RegExp(name) })).toBeInTheDocument();
    }
  });

  it("has a phone card that opens /phone, beside the computer it shares its screen with", () => {
    renderPlugins();
    expect(PLUGINS.find((p) => p.id === "lucinaPhone")?.href).toBe("/phone");
    expect(PLUGINS.findIndex((p) => p.id === "lucinaPhone")).toBe(PLUGINS.findIndex((p) => p.id === "computer") + 1);
    expect(screen.getByRole("button", { name: /^Lucina's phone/ })).toHaveAttribute("data-plugin", "lucinaPhone");
  });

  it("has a Keep card that opens /keep", () => {
    renderPlugins();
    expect(screen.getByRole("button", { name: /^Keep/ })).toBeInTheDocument();
    expect(PLUGINS.find((p) => p.id === "keep")?.href).toBe("/keep");
  });

  it("has an Agents card that opens /agents", () => {
    renderPlugins();
    expect(PLUGINS.find((p) => p.id === "agents")?.href).toBe("/agents");
    expect(screen.getByRole("button", { name: /^Agents/ })).toHaveAttribute("data-plugin", "agents");
  });

  it("has a Parcels card that opens /parcels", () => {
    renderPlugins();
    expect(PLUGINS.find((p) => p.id === "parcels")?.href).toBe("/parcels");
    expect(screen.getByRole("button", { name: /^Parcels/ })).toHaveAttribute("data-plugin", "parcels");
  });

  it("has a Voice devices card that opens /voice", () => {
    renderPlugins();
    expect(PLUGINS.find((p) => p.id === "voice")?.href).toBe("/voice");
    expect(screen.getByRole("button", { name: /^Voice devices/ })).toHaveAttribute("data-plugin", "voice");
  });

  it("has an Instagram card that opens /instagram", () => {
    renderPlugins();
    expect(PLUGINS.find((p) => p.id === "instagram")?.href).toBe("/instagram");
    expect(PLUGINS.find((p) => p.id === "instagram")?.adult).toBeUndefined();
    expect(screen.getByRole("button", { name: /^Instagram/ })).toHaveAttribute("data-plugin", "instagram");
  });

  it("shows a red count on the Instagram card when watched accounts have news", () => {
    renderPlugins();
    expect(document.querySelector('[data-plugin="instagram"] .plugin-badge')).toBeNull();
    setInstagramBadges({ total: 3, accounts: { natgeo: 3 } });
    const badge = document.querySelector('[data-plugin="instagram"] .plugin-badge');
    expect(badge).toHaveTextContent("3");
    expect(badge).toHaveAttribute("aria-label", "3 new");
    resetInstagramBadges();
    expect(document.querySelector('[data-plugin="instagram"] .plugin-badge')).toBeNull();
  });

  it("opens the Theater from its card and has no Media card", () => {
    renderPlugins();
    expect(screen.getByRole("button", { name: "Theater" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^Media/ })).toBeNull();
  });

  it("has a Scan QR code card that opens /scan", () => {
    expect(PLUGINS.find((p) => p.id === "scan")?.href).toBe("/scan");
    renderPlugins();
    expect(screen.getByRole("button", { name: /Scan QR code/ })).toHaveAttribute("data-plugin", "scan");
  });

  it("has a Server health card that opens /server-health", () => {
    const server = PLUGINS.find((p) => p.id === "server");
    expect(server?.href).toBe("/server-health");
    renderPlugins();
    expect(screen.getByRole("button", { name: /Server health/ })).toHaveAttribute("data-plugin", "server");
  });

  it("shows the calls Phone card only inside the Android app (Lucina's phone is another card)", () => {
    renderPlugins();
    expect(screen.queryByRole("button", { name: /^Phone/ })).toBeNull();
    expect(screen.getByRole("button", { name: /^Lucina's phone/ })).toBeInTheDocument();
  });

  it("shows the Phone card when the user agent is the Android app's", () => {
    vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Linux; Android 15) SecretaryAndroid/0.2.0");
    renderPlugins();
    expect(screen.getByRole("button", { name: /^Phone/ })).toBeInTheDocument();
  });

  it("renders no description on any tile: an icon and the name, nothing else", () => {
    renderPlugins();
    expect(document.querySelector(".plugin-detail")).toBeNull();
    for (const plugin of visiblePlugins()) {
      const tile = screen.getByRole("button", { name: plugin.title() });
      expect(tile!.textContent).toBe(plugin.title());
    }
  });

  it("shows the store as one more tile, the last one in the grid", () => {
    renderPlugins();
    const tiles = Array.from(document.querySelectorAll(".plugin-card"));
    expect(tiles).toHaveLength(visiblePlugins().length + 1);
    expect(tiles.at(-1)).toHaveAttribute("data-plugin", "store");
    expect(screen.getByRole("button", { name: "Store" })).toHaveTextContent("Store");
  });

  it("hides adult plugins when this device's switch is off", () => {
    PLUGINS.push({ id: "adult-test", icon: () => null, title: () => "Adult test", adult: true, href: "/adult-test" });
    try {
      setShowAdult(true);
      expect(visiblePlugins().some((p) => p.id === "adult-test")).toBe(true);
      setShowAdult(false);
      expect(visiblePlugins().some((p) => p.id === "adult-test")).toBe(false);
      expect(localStorage.getItem("secretary.showAdultPlugins")).toBe("0");
      renderPlugins();
      expect(screen.getByRole("checkbox", { name: /Show adult plugins/ })).not.toBeChecked();
    } finally {
      PLUGINS.pop();
      setShowAdult(true);
    }
  });
});
