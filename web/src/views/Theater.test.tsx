import { Route } from "@solidjs/router";
import { cleanup, fireEvent, screen, waitFor, within } from "@solidjs/testing-library";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ALL } from "../components/theater/theaterRules";
import { choosePill } from "../components/theater/TheaterPills";
import { listScreens, resetScreens, screensFor } from "../api/screens";
import { setLocale } from "../i18n";
import { media, playQueue } from "../state/media";
import { deferred, stubFetch } from "../test/fetch";
import { renderAt } from "../test/router";
import { stubWide } from "../test/wide";
import FilmsView from "./Films";

// The Theater's own page test (TC-C072): the hero the page opens with, the pills that filter it, the shelves in the
// order the folders are named, and the television button that is there whatever the house answers. The films are
// made up here; `Films.test.tsx` is the older layout's record.

vi.mock("../lib/playerCore", async (original) => {
  const mod = await original<typeof import("../lib/playerCore")>();
  const { readFileSync } = await import("node:fs");
  const { join } = await import("node:path");
  const core = mod.coreFromBytes(readFileSync(join(process.cwd(), "src/lib/player-core.wasm")));
  return { ...mod, playerCore: () => core };
});

vi.mock("../state/media", async (original) => {
  const mod = await original<typeof import("../state/media")>();
  return { ...mod, playQueue: vi.fn(async () => undefined) };
});

const ALBUMS = [
  { id: "alb_nordic", title: "Nordisk", system_key: null, cover_item: null, count: 1 },
  { id: "alb_dansk", title: "Dansk film", system_key: null, cover_item: "itm_up", count: 3 },
  { id: "alb_film", title: "Film", system_key: null, cover_item: null, count: 2 },
  { id: "alb_recents", title: "Recents", system_key: "recent", cover_item: null, count: 40 },
  { id: "alb_empty", title: "Empty", system_key: null, cover_item: null, count: 0 },
];

type Row = { id: string; title: string; created: string; ms: number };

const FILMS: Record<string, Row[]> = {
  alb_dansk: [
    { id: "itm_up", title: "Up - Dansk dub + Dansk subs", created: "2026-04-01T00:00:00Z", ms: 5_400_000 },
    { id: "itm_cars", title: "Biler - Dansk dub", created: "2026-05-01T00:00:00Z", ms: 6_420_000 },
    { id: "itm_ada", title: "Ada", created: "2026-06-01T00:00:00Z", ms: 6_600_000 },
  ],
  alb_film: [
    { id: "itm_sword", title: "The Sword in the Stone", created: "2026-02-01T00:00:00Z", ms: 4_577_960 },
    { id: "itm_babette", title: "Babettes gæstebud", created: "2026-03-01T00:00:00Z", ms: 6_000_000 },
  ],
  alb_nordic: [{ id: "itm_ring", title: "Ringen", created: "2026-01-01T00:00:00Z", ms: 1_200_000 }],
};

/** Two films with a saved minute, under ids nothing else in this file uses: the progress engine is one instance for
 *  the whole file, and an entry it kept would make another test's hero a film that test never started. */
const SEEDED: Record<string, Row[]> = {
  alb_dansk: [
    { id: "itm_seen_up", title: "Up - Dansk dub + Dansk subs", created: "2026-04-01T00:00:00Z", ms: 5_400_000 },
    { id: "itm_seen_cars", title: "Biler - Dansk dub", created: "2026-05-01T00:00:00Z", ms: 6_420_000 },
  ],
};
const SEEN_UP = { id: "itm_seen_up", position_ms: 1_800_000, duration_ms: 5_400_000, finished: false, updated_at: 2_000 };
const SEEN_CARS = { id: "itm_seen_cars", position_ms: 600_000, duration_ms: 6_420_000, finished: false, updated_at: 1_000 };

/** `hold` leaves one folder's answer for the test to release, so the page can be read half-filled; `broken` is a folder
 *  read that cannot be made. */
function serveTheater(
  options: { progress?: unknown[]; screens?: unknown[]; films?: Record<string, Row[]>; hold?: string; broken?: () => boolean } = {},
) {
  const films = options.films ?? FILMS;
  const gate = options.hold ? deferred<void>() : null;
  const calls = stubFetch((call) => {
    if (call.url === "/v1/media/albums?scope=films") {
      return { body: { ok: true, albums: ALBUMS.map((a) => ({ ...a, count: a.system_key ? a.count : (films[a.id] ?? []).length })) } };
    }
    if (call.url.startsWith("/v1/media/items")) {
      const album = new URLSearchParams(call.url.split("?")[1]).get("album") ?? "";
      if (options.broken?.()) return { status: 500, body: { ok: false, error: "gateway_unreachable" } };
      const body = {
        ok: true,
        next_cursor: null,
        items: (films[album] ?? []).map((r) => ({
          id: r.id,
          kind: "video",
          title: r.title,
          duration_ms: r.ms,
          created_at: r.created,
          poster_url: `/v1/media/s/t/${r.id}/poster.jpg`,
        })),
      };
      if (album === options.hold) return gate!.promise.then(() => ({ body }));
      return { body };
    }
    if (call.url.startsWith("/v1/media/progress")) return { body: { ok: true, entries: options.progress ?? [], acks: [] } };
    if (call.url === "/v1/screens") return { body: { screens: options.screens ?? [] } };
    if (call.url.startsWith("/v1/screens/")) return { body: { ok: true, state: "playing", item: "itm_up" } };
    return { status: 404, body: {} };
  });
  return { calls, gate };
}

function renderTheater() {
  renderAt("/films", () => <Route path="/films" component={FilmsView} />);
}

/** A shelf is named by its folder before its films arrive, so a test that counts cards, presses a pill or opens the
 *  grid waits for a film to be on the page first. */
async function landed(name: RegExp = /^Ada/) {
  return await screen.findByRole("button", { name });
}

/** The card of one film, found by the title a card shows (the edition cut off). */
async function cardOf(title: string) {
  const button = await screen.findByRole("button", { name: new RegExp(`^${title}`) });
  return within(button.closest(".film-card") as HTMLElement);
}

const LIVING = { id: "plug_chromecast", name: "Living Room TV", icon: null, plays: ["video", "photo"], online: true };
const KITCHEN = { id: "plug_kitchen", name: "Kitchen", icon: null, plays: ["video"], online: false };

/** The screens as the app has read them: a card is on the page before the answer about the house is, so a test that
 *  presses waits here — a press made while the list is still on its way joins that read instead of asking again. */
async function screensRead(count: number) {
  await listScreens();
  expect(screensFor("video")).toHaveLength(count);
}

/** Thirteen films, the newest last, for the shelves that count the library. */
function many(count: number): Row[] {
  return Array.from({ length: count }, (_, i) => ({
    id: `itm_${i}`,
    title: `Film ${i}`,
    created: `2026-01-${i + 10}T00:00:00Z`,
    ms: 5_400_000,
  }));
}

beforeEach(() => {
  resetScreens();
  setLocale("en");
  // The chosen pill lives as long as the app does, so a test starts where the owner does: on All.
  choosePill(ALL);
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.mocked(playQueue).mockClear();
  media.setOpen(false);
  resetScreens();
  setLocale("en");
  choosePill(ALL);
});

describe("the Theater page", () => {
  it("is named the Theater and counts its films", async () => {
    serveTheater();
    renderTheater();
    expect(await screen.findByRole("heading", { level: 1 })).toHaveTextContent("Theater");
    expect(await screen.findByText("6 films")).toBeInTheDocument();
    expect(document.querySelector("#films-title")).not.toBeNull();
  });

  it("says the Theater and its empty state in every language the app has", async () => {
    serveTheater({ films: {} });
    setLocale("da");
    renderTheater();
    expect(await screen.findByRole("heading", { level: 1 })).toHaveTextContent("Theater");
    expect(await screen.findByText("Intet i Theater endnu")).toBeInTheDocument();
    cleanup();
    setLocale("it");
    renderTheater();
    expect(await screen.findByRole("heading", { level: 1 })).toHaveTextContent("Theater");
    expect(await screen.findByText("Ancora niente nel Theater")).toBeInTheDocument();
  });

  it("opens with the film the owner is watching, with the time left and the edition", async () => {
    serveTheater({ films: SEEDED, progress: [SEEN_UP] });
    renderTheater();
    const hero = await screen.findByRole("region", { name: "Up" });
    expect(within(hero).getByText("1:00:00 left · Dansk dub + Dansk subs")).toBeInTheDocument();
    expect(within(hero).getByRole("button", { name: "Resume" })).toBeInTheDocument();
    expect(within(hero).getByRole("button", { name: "Play on TV" })).toBeInTheDocument();
    expect(within(hero).getByRole("button", { name: "Play from the beginning: Up - Dansk dub + Dansk subs" })).toBeInTheDocument();
    // The hero is the page's one started film, so there is no Continue watching shelf under it.
    expect(screen.queryByRole("region", { name: "Continue watching" })).toBeNull();
  });

  it("opens with the newest film when nothing is started, and offers Play with no round button", async () => {
    serveTheater();
    renderTheater();
    const hero = await screen.findByRole("region", { name: "Ada" });
    expect(within(hero).getByRole("button", { name: "Play" })).toBeInTheDocument();
    expect(within(hero).getByText("1:50:00")).toBeInTheDocument();
    expect(within(hero).queryByRole("button", { name: /^Play from the beginning/ })).toBeNull();
    expect(screen.queryByRole("region", { name: "Continue watching" })).toBeNull();
  });

  it("puts the other started films in Continue watching, beside the hero", async () => {
    serveTheater({ films: SEEDED, progress: [SEEN_UP, SEEN_CARS] });
    renderTheater();
    await screen.findByRole("region", { name: "Up" });
    const goOn = await screen.findByRole("region", { name: "Continue watching" });
    expect(within(goOn).getByRole("button", { name: /^Biler/ })).toBeInTheDocument();
    expect(within(goOn).queryByRole("button", { name: /^Up/ })).toBeNull();
    expect(within(goOn).getByText("1:37:00 left · Dansk dub")).toBeInTheDocument();
  });

  it("shows one shelf per folder, biggest first, with its count and a See all", async () => {
    serveTheater();
    renderTheater();
    await landed();
    const heads = screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent);
    expect(heads).toEqual(["Dansk film3", "Film2", "Nordisk1"]);
    const dansk = screen.getByRole("region", { name: "Dansk film" });
    expect(within(dansk).getByRole("button", { name: "See all" })).toBeInTheDocument();
    expect(within(dansk).getByRole("button", { name: /^Ada/ })).toBeInTheDocument();
  });

  it("has no Recently added shelf for a library of twelve", async () => {
    serveTheater({ films: { alb_dansk: many(12) } });
    renderTheater();
    await landed(/^Film 0/);
    expect(screen.queryByRole("region", { name: "Recently added" })).toBeNull();
  });

  it("adds the twelve newest of thirteen as Recently added", async () => {
    serveTheater({ films: { alb_dansk: many(13) } });
    renderTheater();
    const recent = await screen.findByRole("region", { name: "Recently added" });
    expect(await within(recent).findAllByRole("button", { name: /^Film \d+/ })).toHaveLength(12);
    expect(within(recent).getByRole("heading", { level: 2 })).toHaveTextContent("Recently added12");
    // The oldest of the thirteen is not among them.
    expect(within(recent).queryByRole("button", { name: /^Film 0\b/ })).toBeNull();
  });

  it("names the folders as pills, All first, and filters the page with one", async () => {
    serveTheater();
    renderTheater();
    const band = await screen.findByRole("group", { name: "Filter by folder" });
    expect(within(band).getAllByRole("button").map((b) => b.textContent)).toEqual(["All", "Dansk film", "Film", "Nordisk"]);
    await landed();
    expect(within(band).getByRole("button", { name: "All" })).toHaveAttribute("aria-pressed", "true");

    fireEvent.click(within(band).getByRole("button", { name: "Film" }));
    await waitFor(() => expect(screen.queryByRole("region", { name: "Dansk film" })).toBeNull());
    expect(within(band).getByRole("button", { name: "Film" })).toHaveAttribute("aria-pressed", "true");
    expect(await screen.findByRole("region", { name: "Film" })).toBeInTheDocument();
  });

  it("keeps the chosen pill while the app is open", async () => {
    serveTheater();
    renderTheater();
    const band = await screen.findByRole("group", { name: "Filter by folder" });
    await landed();
    fireEvent.click(within(band).getByRole("button", { name: "Nordisk" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: /^Ada/ })).toBeNull());

    // Away and back: the same shelves, because the choice is the app's and not the page's.
    cleanup();
    renderTheater();
    const again = await screen.findByRole("group", { name: "Filter by folder" });
    expect(within(again).getByRole("button", { name: "Nordisk" })).toHaveAttribute("aria-pressed", "true");
    expect(await screen.findByRole("region", { name: "Nordisk" })).toBeInTheDocument();
  });

  it("opens a shelf's See all as the same page's grid", async () => {
    serveTheater();
    renderTheater();
    const dansk = await screen.findByRole("region", { name: "Dansk film" });
    await within(dansk).findByRole("button", { name: /^Ada/ });
    fireEvent.click(within(dansk).getByRole("button", { name: "See all" }));
    await waitFor(() => expect(document.querySelector(".tv-shelf__grid")).not.toBeNull());
    expect(document.querySelector(".tv-shelf__row")).toBeNull();
    expect(screen.getByRole("button", { name: "Dansk film" })).toHaveAttribute("aria-pressed", "true");
  });

  it("filters the shelves with the search, as it always did", async () => {
    serveTheater();
    renderTheater();
    await landed();
    fireEvent.input(screen.getByRole("searchbox", { name: "Search films" }), { target: { value: "biler" } });
    await waitFor(() => expect(screen.queryByRole("button", { name: /^Ada/ })).toBeNull());
    expect(screen.getByRole("region", { name: "Dansk film" })).toBeInTheDocument();
    // A search answers within the chosen pill, which is not moved by it.
    expect(screen.getAllByRole("button", { name: "All" })[0]).toHaveAttribute("aria-pressed", "true");
  });

  it("reads every folder at once and fills each shelf as its own answer comes", async () => {
    const { calls, gate } = serveTheater({ hold: "alb_film" });
    renderTheater();
    await waitFor(() => expect(document.querySelectorAll(".tv-skeleton").length).toBeGreaterThan(0));
    expect(document.querySelector('[aria-busy="true"]')).not.toBeNull();
    // While it waits the page shows the shapes of the cards and nothing else: no spinner over the placeholders.
    expect(document.querySelectorAll(".spinner, [role='progressbar'], .media-loading")).toHaveLength(0);
    // Every folder has its row already, the waiting ones filled with placeholders in their cards' shape.
    expect(await screen.findByRole("region", { name: "Nordisk" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Film" }).querySelectorAll(".tv-skeleton").length).toBeGreaterThan(0);
    expect(document.querySelector(".tv-shelf__grid")).toBeNull();
    const asked = calls.filter((c) => c.url.includes("/v1/media/items")).map((c) => new URLSearchParams(c.url.split("?")[1]!).get("album"));
    expect(asked).toEqual(expect.arrayContaining(["alb_dansk", "alb_film", "alb_nordic"]));
    expect(asked).not.toContain("alb_recents");
    expect(asked).not.toContain("alb_empty");

    gate!.resolve();
    expect(await within(screen.getByRole("region", { name: "Film" })).findByRole("button", { name: /^Babettes/ })).toBeInTheDocument();
    await waitFor(() => expect(document.querySelector('[aria-busy="true"]')).toBeNull());
    expect(document.querySelectorAll(".tv-skeleton")).toHaveLength(0);
  });

  // A shelf is the row it was, not one built again: `setFiles` hands the page a new object for every folder when any
  // one of them answers, so the row reads its own folder inside itself and only its cards and its count change.
  it("keeps a folder's row standing while another folder answers", async () => {
    const { gate } = serveTheater({ hold: "alb_film" });
    renderTheater();
    const dansk = await screen.findByRole("region", { name: "Dansk film" });
    const ada = await within(dansk).findByRole("button", { name: /^Ada/ });
    const card = ada.closest(".film-card");
    gate!.resolve();
    await within(screen.getByRole("region", { name: "Film" })).findByRole("button", { name: /^Babettes/ });

    expect(screen.getByRole("region", { name: "Dansk film" })).toBe(dansk);
    expect(ada.isConnected).toBe(true);
    expect(card?.isConnected).toBe(true);
  });

  it("keeps the films on the page when a refresh cannot read a folder", async () => {
    let broken = false;
    const { calls } = serveTheater({ broken: () => broken });
    renderTheater();
    const dansk = await screen.findByRole("region", { name: "Dansk film" });
    await within(dansk).findByRole("button", { name: /^Ada/ });
    const asked = () => calls.filter((c) => c.url.startsWith("/v1/media/items")).length;
    expect(asked()).toBe(3);

    // The owner leaves for another page and comes back with the gateway in a bad moment: the shelves it had stay.
    broken = true;
    document.dispatchEvent(new Event("visibilitychange"));
    await waitFor(() => expect(asked()).toBeGreaterThan(3));
    expect(screen.getByRole("region", { name: "Dansk film" })).toBeInTheDocument();
    expect(within(screen.getByRole("region", { name: "Dansk film" })).getByRole("button", { name: /^Ada/ })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Film" })).toBeInTheDocument();
    // …and it stays a filled page: no row went back to placeholders, and nothing spins over it.
    expect(document.querySelectorAll(".tv-skeleton")).toHaveLength(0);
    expect(document.querySelector('[aria-busy="true"]')).toBeNull();
    expect(document.querySelectorAll(".spinner, [role='progressbar']")).toHaveLength(0);
  });

  it("has the television button on every card and on the hero, with nothing set up", async () => {
    serveTheater({ screens: [] });
    renderTheater();
    const hero = await screen.findByRole("region", { name: "Ada" });
    expect(within(hero).getByRole("button", { name: "Play on TV" })).toBeInTheDocument();
    const up = await cardOf("Up");
    expect(up.getByRole("button", { name: "Play on TV" })).toBeInTheDocument();
    // Six films and the hero: one button each.
    await waitFor(() => expect(screen.getAllByRole("button", { name: "Play on TV" })).toHaveLength(7));
  });

  it("opens a sheet saying what is missing, and reads the list again on Check again", async () => {
    const { calls } = serveTheater({ screens: [] });
    renderTheater();
    const hero = await screen.findByRole("region", { name: "Ada" });
    await screensRead(0);
    fireEvent.click(within(hero).getByRole("button", { name: "Play on TV" }));
    const sheet = await screen.findByRole("dialog", { name: "Play on TV" });
    expect(within(sheet).getByText("No TV is set up for films yet")).toBeInTheDocument();
    expect(within(sheet).getByText("The TV needs the Vesta plugin with film playback.")).toBeInTheDocument();
    const reads = calls.filter((c) => c.url === "/v1/screens").length;
    fireEvent.click(within(sheet).getByRole("button", { name: "Check again" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Play on TV" })).toBeNull());
    await waitFor(() => expect(calls.filter((c) => c.url === "/v1/screens")).toHaveLength(reads + 1));
  });

  it("plays at once on the only screen, and marks the film On TV", async () => {
    const { calls } = serveTheater({ screens: [LIVING] });
    renderTheater();
    const up = await cardOf("Up");
    await screensRead(1);
    fireEvent.click(up.getByRole("button", { name: "Play on TV" }));
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens/plug_chromecast/play")).toBe(true));
    expect(calls.find((c) => c.url === "/v1/screens/plug_chromecast/play")!.body).toEqual({
      kind: "video",
      item: "itm_up",
      scope: "films",
      album: "alb_dansk",
    });
    expect(await up.findByText("Playing on Living Room TV.")).toBeInTheDocument();
    expect(up.getByText("On TV")).toBeInTheDocument();
  });

  it("opens the list of names when there are several, and keeps the sleeping one", async () => {
    serveTheater({ screens: [LIVING, KITCHEN] });
    renderTheater();
    const up = await cardOf("Up");
    await screensRead(2);
    const button = up.getByRole("button", { name: "Play on TV" });
    expect(button).toHaveAttribute("aria-haspopup", "menu");
    fireEvent.click(button);
    const menu = await screen.findByRole("menu", { name: "Choose a screen" });
    expect(within(menu).getByRole("menuitem", { name: "Living Room TV" })).not.toBeDisabled();
    expect(within(menu).getByRole("menuitem", { name: "Kitchen · Offline" })).toBeDisabled();
  });

  it("has an arrow at each end of a shelf only on a wide page", async () => {
    serveTheater();
    renderTheater();
    await screen.findByRole("region", { name: "Dansk film" });
    expect(screen.queryByRole("button", { name: "Scroll right" })).toBeNull();

    cleanup();
    stubWide();
    serveTheater();
    renderTheater();
    await screen.findByRole("region", { name: "Dansk film" });
    expect(screen.getAllByRole("button", { name: "Scroll left" }).length).toBeGreaterThan(0);
    expect(screen.getAllByRole("button", { name: "Scroll right" }).length).toBeGreaterThan(0);
  });
});
