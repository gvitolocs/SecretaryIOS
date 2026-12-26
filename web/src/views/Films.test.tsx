import { Route } from "@solidjs/router";
import { fireEvent, screen, waitFor, within } from "@solidjs/testing-library";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MediaItem } from "../api/player";
import { resetScreens } from "../api/screens";
import { media, playQueue } from "../state/media";
import { stubFetch } from "../test/fetch";
import { renderAt } from "../test/router";
import { stubWide } from "../test/wide";
import FilmsView, { splitTitle } from "./Films";

// The real engine from the committed module (the page fetches it; jsdom cannot).
vi.mock("../lib/playerCore", async (original) => {
  const mod = await original<typeof import("../lib/playerCore")>();
  const { readFileSync } = await import("node:fs");
  const { join } = await import("node:path");
  const core = mod.coreFromBytes(readFileSync(join(process.cwd(), "src/lib/player-core.wasm")));
  return { ...mod, playerCore: () => core };
});

// Playback itself is the player's business (state/media.ts); here only what the page asks for.
vi.mock("../state/media", async (original) => {
  const mod = await original<typeof import("../state/media")>();
  return { ...mod, playQueue: vi.fn(async () => undefined) };
});

const ALBUMS = [
  { id: "alb_film", title: "Film", system_key: null, cover_item: null, count: 1 },
  { id: "alb_dansk", title: "Dansk film", system_key: null, cover_item: "itm_up", count: 2 },
  { id: "alb_recent", title: "Recents", system_key: "recent", cover_item: null, count: 40 },
  { id: "alb_empty", title: "Empty", system_key: null, cover_item: null, count: 0 },
];

const FILMS: Record<string, unknown[]> = {
  alb_film: [{ id: "itm_sword", kind: "video", title: "The Sword in the Stone", duration_ms: 4_577_960, poster_url: "/v1/media/s/t/itm_sword/poster.jpg" }],
  alb_dansk: [
    { id: "itm_up", kind: "video", title: "Up - Dansk dub + Dansk subs", duration_ms: 5_400_000 },
    { id: "itm_cars", kind: "video", title: "Biler - Dansk dub", duration_ms: 7_020_000 },
  ],
};

function serve(progress: unknown[] = []) {
  return stubFetch((call) => {
    if (call.url === "/v1/media/albums?scope=films") return { body: { ok: true, albums: ALBUMS } };
    if (call.url.startsWith("/v1/media/items")) {
      const album = new URLSearchParams(call.url.split("?")[1]).get("album") ?? "";
      return { body: { ok: true, items: FILMS[album] ?? [], next_cursor: null } };
    }
    if (call.url.startsWith("/v1/media/progress")) return { body: { ok: true, entries: progress, acks: [] } };
    return { status: 404, body: {} };
  });
}

function renderFilms() {
  renderAt("/films", () => <Route path="/films" component={FilmsView} />);
}

describe("Films", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.mocked(playQueue).mockClear();
  });

  it("shows the film folders, biggest first, with their films", async () => {
    const calls = serve();
    renderFilms();
    expect(await screen.findByRole("button", { name: /^The Sword in the Stone/ })).toBeInTheDocument();
    const headings = screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent);
    expect(headings).toEqual(["Dansk film2", "Film1"]);
    const dansk = screen.getByRole("region", { name: /^Dansk film/ });
    expect(within(dansk).getAllByRole("button").map((b) => b.textContent)).toEqual([
      "Biler1:57:00 · Dansk dub",
      "Up1:30:00 · Dansk dub + Dansk subs",
    ]);
    expect(calls.some((c) => c.url === "/v1/media/items?scope=films&kind=video&album=alb_dansk&limit=200")).toBe(true);
    expect(calls.some((c) => c.url.includes("album=alb_recent") || c.url.includes("album=alb_empty"))).toBe(false);
    expect(screen.queryByRole("heading", { name: "Continue watching" })).toBeNull();
  });

  it("puts a started film in Continue watching with the time left", async () => {
    serve([{ id: "itm_up", position_ms: 1_800_000, duration_ms: 5_400_000, finished: false, updated_at: 1_000 }]);
    renderFilms();
    const row = await screen.findByRole("region", { name: "Continue watching" });
    expect(within(row).getByRole("button", { name: /^Up1:00:00 left · Dansk dub \+ Dansk subs/ })).toBeInTheDocument();
    expect(within(row).getByRole("button", { name: "Play from the beginning: Up - Dansk dub + Dansk subs" })).toBeInTheDocument();
  });

  it("filters by title", async () => {
    serve();
    renderFilms();
    await screen.findByRole("region", { name: /^Dansk film/ });
    fireEvent.input(screen.getByRole("searchbox", { name: "Search films" }), { target: { value: "sword" } });
    await waitFor(() => expect(screen.queryByRole("region", { name: /^Dansk film/ })).toBeNull());
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["The Sword in the Stone1:16:17"]);
  });

  it("plays only the clicked film, or from the beginning", async () => {
    serve([{ id: "itm_up", position_ms: 1_800_000, duration_ms: 5_400_000, finished: false, updated_at: 1_000 }]);
    renderFilms();
    const dansk = await screen.findByRole("region", { name: /^Dansk film/ });
    fireEvent.click(within(dansk).getByRole("button", { name: /^Biler/ }));
    expect(playQueue).toHaveBeenLastCalledWith([expect.objectContaining({ id: "itm_cars" })], 0, { fromStart: false });
    expect(vi.mocked(playQueue).mock.calls[0]![0]).toHaveLength(1);
    fireEvent.click(await within(dansk).findByRole("button", { name: /^Play from the beginning: Up/ }));
    expect(playQueue).toHaveBeenLastCalledWith([expect.objectContaining({ id: "itm_up" })], 0, { fromStart: true });
  });

  it("plays the film a /films/play/<id> link names", async () => {
    serve();
    renderAt("/films/play/itm_up", () => (
      <>
        <Route path="/films" component={FilmsView} />
        <Route path="/films/play/:id" component={FilmsView} />
      </>
    ));
    await waitFor(() => expect(playQueue).toHaveBeenLastCalledWith([expect.objectContaining({ id: "itm_up" })], 0, { fromStart: false }));
  });

  it("shows an empty state when no folder has films", async () => {
    stubFetch((call) => {
      if (call.url.startsWith("/v1/media/albums")) return { body: { ok: true, albums: [] } };
      if (call.url.startsWith("/v1/media/progress")) return { body: { ok: true, entries: [], acks: [] } };
      return { status: 404, body: {} };
    });
    renderFilms();
    expect(await screen.findByText("No films yet")).toBeInTheDocument();
  });

  it("splits the edition off the title", () => {
    expect(splitTitle("Up - Dansk dub + Dansk subs")).toEqual({ name: "Up", edition: "Dansk dub + Dansk subs" });
    expect(splitTitle("Film")).toEqual({ name: "Film", edition: null });
  });
});

describe("Films desktop", () => {
  beforeEach(() => stubWide());
  afterEach(() => vi.unstubAllGlobals());

  it("uses the page header, collection cards and empty state", async () => {
    stubFetch((call) => {
      if (call.url.startsWith("/v1/media/albums")) return { body: { ok: true, albums: [] } };
      if (call.url.startsWith("/v1/media/progress")) return { body: { ok: true, entries: [], acks: [] } };
      return { status: 404, body: {} };
    });
    renderFilms();
    expect(await screen.findByRole("heading", { level: 1 })).toHaveTextContent("Films");
    expect(document.querySelector("#films-title")).toBeNull();
    expect(document.querySelectorAll(".pg-cta")).toHaveLength(0);
    expect(screen.getByRole("searchbox", { name: "Search films" })).toHaveClass("pg-input");
    expect(await screen.findByText("No films yet")).toBeInTheDocument();
  });

  it("groups folders in cards on a full grid", async () => {
    serve();
    renderFilms();
    expect(await screen.findByRole("heading", { level: 1 })).toHaveTextContent("Films");
    expect(await screen.findByText("3 films")).toBeInTheDocument();
    const dansk = screen.getByRole("region", { name: "Dansk film" });
    expect(within(dansk).getByRole("button", { name: /^Biler/ })).toBeInTheDocument();
    expect(document.querySelector(".films-row")).toBeNull();
  });
});

// "in the film app or in the gallery I should have the button to play them on TV" (owner, TC-C049). The gateway's
// screen routes are faked here; the button only appears where a screen could play the film.

const LIVING = { id: "plug_chromecast", name: "Living Room TV", icon: null, plays: ["video", "photo"], online: true };
const KITCHEN = { id: "plug_kitchen", name: "Kitchen", icon: null, plays: ["video"], online: false };
const BEDROOM = { id: "plug_bedroom", name: "Bedroom TV", icon: null, plays: ["video"], online: true };

/** `answer` is what a press gets back, with its contract status. `gone` is what the list reads as from the second
 *  read on: a press the gateway answers `not_a_screen` reads it again, and the screen it lost is not in it. */
function serveCast(screens: unknown[], answer: { status?: number; body?: unknown } = { body: { ok: true, state: "playing", item: "itm_cars" } }, gone: unknown[] = screens) {
  let reads = 0;
  return stubFetch((call) => {
    if (call.url === "/v1/media/albums?scope=films") return { body: { ok: true, albums: ALBUMS } };
    if (call.url.startsWith("/v1/media/items")) {
      const album = new URLSearchParams(call.url.split("?")[1]).get("album") ?? "";
      return { body: { ok: true, items: FILMS[album] ?? [], next_cursor: null } };
    }
    if (call.url.startsWith("/v1/media/progress")) return { body: { ok: true, entries: [], acks: [] } };
    if (call.url === "/v1/screens") { reads++; return { body: { screens: reads === 1 ? screens : gone } }; }
    if (call.url.startsWith("/v1/screens/")) return answer;
    return { status: 404, body: {} };
  });
}

/** The film's card once the screens are known: the button appears only after the list arrives. */
async function castButtonIn(album: string, film: RegExp) {
  const region = await screen.findByRole("region", { name: new RegExp(`^${album}`) });
  const card = (await within(region).findByRole("button", { name: film })).closest(".film-card") as HTMLElement;
  return within(card).findByRole("button", { name: /Play on TV/ });
}

/** The queue, the film routes and the screens: the player of this page loads what it is handed, so its own `/play`
 *  answer is served too. */
function serveQueue(screens: unknown[], answer: { status?: number; body?: unknown } = { body: { ok: true, state: "playing", item: "itm_up" } }) {
  return stubFetch((call) => {
    if (call.url === "/v1/media/albums?scope=films") return { body: { ok: true, albums: ALBUMS } };
    if (call.url.startsWith("/v1/media/items") && call.url.endsWith("/play")) {
      const id = decodeURIComponent(call.url.split("/")[4] ?? "");
      return { body: { ok: true, id, kind: "video", title: id, mode: "direct", url: `/v1/media/f/1/${id}/file`, file_url: `/v1/media/f/1/${id}/file`, hls_url: null, poster_url: null, duration_ms: 5_400_000, subtitles: [], bitmap_subtitles: 0, expires_at: 0, progress: null, resume_ms: 0 } };
    }
    if (call.url.startsWith("/v1/media/items")) {
      const album = new URLSearchParams(call.url.split("?")[1]).get("album") ?? "";
      return { body: { ok: true, items: FILMS[album] ?? [], next_cursor: null } };
    }
    if (call.url.startsWith("/v1/media/progress")) return { body: { ok: true, entries: [], acks: [] } };
    if (call.url === "/v1/screens") return { body: { screens } };
    if (call.url.startsWith("/v1/screens/")) return answer;
    return { status: 404, body: {} };
  });
}

/** The queue another page filled — `/drive` and `/media/library` play through the same player. */
const FOREIGN: MediaItem = { id: "itm_dji_clip", kind: "video", title: "DJI clip", duration_ms: 240_000 };
const UP: MediaItem = { id: "itm_up", kind: "video", title: "Up - Dansk dub + Dansk subs", duration_ms: 5_400_000 };

/** The queue of the app, from the real module: `playQueue` is mocked for this file's card clicks. */
async function queueForReal(...items: MediaItem[]) {
  const { playQueue: queue } = await vi.importActual<typeof import("../state/media")>("../state/media");
  void queue(items, 0);
  await waitFor(() => expect(media.current()?.id).toBe(items[0]?.id));
}

describe("Films · Play on TV", () => {
  beforeEach(() => resetScreens());
  afterEach(() => {
    media.setOpen(false);
    resetScreens();
  });

  it("shows nothing while no screen can play a film", async () => {
    const calls = serveCast([]);
    renderFilms();
    await screen.findByRole("region", { name: /^Dansk film/ });
    // The empty answer came from the gateway: the app asked it and got nothing to show, rather than settling for a
    // read the page above had failed.
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens")).toBe(true));
    expect(screen.queryByRole("button", { name: /Play on TV/ })).toBeNull();
  });

  it("plays at once on the only screen, by id, with its album", async () => {
    const calls = serveCast([LIVING]);
    renderFilms();
    fireEvent.click(await castButtonIn("Dansk film", /^Biler/));
    await waitFor(() => expect(calls.some((c) => c.url.startsWith("/v1/screens/"))).toBe(true));
    const play = calls.find((c) => c.url.startsWith("/v1/screens/"))!;
    expect(play.url).toBe("/v1/screens/plug_chromecast/play");
    expect(play.body).toEqual({ kind: "video", item: "itm_cars", scope: "films", album: "alb_dansk" });
    expect(await screen.findByText("Playing on Living Room TV.")).toBeInTheDocument();
  });

  it("asks which screen when there are several, and will not pick a sleeping one", async () => {
    serveCast([LIVING, KITCHEN]);
    renderFilms();
    const button = await castButtonIn("Dansk film", /^Biler/);
    expect(button).toHaveAttribute("aria-haspopup", "menu");
    fireEvent.click(button);
    const menu = await screen.findByRole("menu", { name: "Choose a screen" });
    expect(within(menu).getByRole("menuitem", { name: "Living Room TV" })).not.toBeDisabled();
    const asleep = within(menu).getByRole("menuitem", { name: "Kitchen · Offline" });
    expect(asleep).toBeDisabled();
    fireEvent.click(asleep);
    expect(screen.queryByText("Playing on Kitchen.")).toBeNull();
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Living Room TV" }));
    expect(await screen.findByText("Playing on Living Room TV.")).toBeInTheDocument();
  });

  // One line per answer of the contract (PLAY-ON-TV-CONTRACT.md), never the raw error.
  for (const [answer, line] of [
    [{ body: { ok: true, state: "opening", item: "itm_cars" } }, "Opening on Living Room TV."],
    [{ status: 502, body: { ok: false, error: "screen_unreachable", message: "connection refused" } }, "The screen did not answer."],
    [{ status: 415, body: { ok: false, error: "unsupported", message: "no such codec" } }, "It can't play this."],
    [{ status: 409, body: { ok: false, error: "busy", message: "a call is on screen" } }, "The screen is busy."],
    [{ status: 404, body: { ok: false, error: "not_found", message: "no such item" } }, "The screen can't find it."],
    [{ status: 400, body: { ok: false, error: "bad_request", message: "kind must be video or photo" } }, "The screen did not take that."],
  ] as const) {
    it(`says "${line}" when the screen answers that`, async () => {
      serveCast([LIVING], answer);
      renderFilms();
      fireEvent.click(await castButtonIn("Dansk film", /^Biler/));
      expect(await screen.findByText(line)).toBeInTheDocument();
    });
  }

  // A bare gateway 404 ("that id is not a screen") is not the screen's own "the film is not there" (finding 6).
  it("says the screen did not answer for the gateway's unnamed 404, not that the film is missing", async () => {
    serveCast([LIVING], { status: 404, body: { ok: false, message: "Not found." } });
    renderFilms();
    fireEvent.click(await castButtonIn("Dansk film", /^Biler/));
    expect(await screen.findByText("The screen did not answer.")).toBeInTheDocument();
    expect(screen.queryByText("The screen can't find it.")).toBeNull();
  });

  // A 200 whose body says it failed is a failure, never announced as success (finding 7).
  it("reads a 200 that says it failed as a failure, and never announces success", async () => {
    serveCast([LIVING], { body: { ok: false, error: "busy", message: "a call is on screen" } });
    renderFilms();
    fireEvent.click(await castButtonIn("Dansk film", /^Biler/));
    expect(await screen.findByText("The screen is busy.")).toBeInTheDocument();
    expect(screen.queryByText("Playing on Living Room TV.")).toBeNull();
  });

  // Every row of the list carries its own television icon; a node shared by all rows shows on only the last (finding 1).
  it("gives every row of the screen list its own icon", async () => {
    serveCast([LIVING, BEDROOM]);
    renderFilms();
    fireEvent.click(await castButtonIn("Dansk film", /^Biler/));
    const menu = await screen.findByRole("menu", { name: "Choose a screen" });
    const rows = within(menu).getAllByRole("menuitem");
    expect(rows).toHaveLength(2);
    for (const row of rows) expect(row.querySelector(".cm-icon svg")).not.toBeNull();
  });

  // The refresh that drops a screen the gateway no longer knows must not drop the line that answers the press: one
  // screen in the house, and the answer outlives the button it came from (finding 1).
  it("keeps answering the press after the press took the screen's row away", async () => {
    const calls = serveCast([LIVING], { status: 404, body: { ok: false, error: "not_a_screen", message: "no such plugin" } }, []);
    renderFilms();
    fireEvent.click(await castButtonIn("Dansk film", /^Biler/));
    // The list came back without the plugin: the card has nothing left to press.
    await waitFor(() => expect(screen.queryByRole("button", { name: /Play on TV/ })).toBeNull());
    expect(calls.filter((c) => c.url === "/v1/screens")).toHaveLength(2);
    expect(screen.getByText("The screen did not answer.")).toBeInTheDocument();
  });

  // The Films page's player is the app's player, and the queue is the app's: a Drive file or a phone backup playing
  // here is not a film. The library comes from the item, so a video this page's folders do not hold gets no button —
  // one that named `films` for it answered "The screen can't find it." for a file that exists (finding M1).
  it("shows the player no button for a video the film folders do not hold", async () => {
    const calls = serveQueue([LIVING]);
    renderFilms();
    await queueForReal(FOREIGN);
    // A screen awake for a video is known by now: the page's own cards have their buttons.
    await castButtonIn("Dansk film", /^Biler/);
    fireEvent.click(screen.getByRole("button", { name: "Open player" }));
    const player = await screen.findByRole("dialog", { name: FOREIGN.title });
    expect(within(player).queryByRole("button", { name: /Play on TV/ })).toBeNull();
    expect(calls.some((c) => c.url.startsWith("/v1/screens/"))).toBe(false);
  });

  // …and a film of this page's library keeps its button however the owner queued it, with the folder id the cards send.
  it("sends the player the film's own library, however it was queued", async () => {
    const calls = serveQueue([LIVING]);
    renderFilms();
    await queueForReal(UP);
    fireEvent.click(screen.getByRole("button", { name: "Open player" }));
    const player = await screen.findByRole("dialog", { name: UP.title });
    fireEvent.click(await within(player).findByRole("button", { name: /Play on TV/ }));
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens/plug_chromecast/play")).toBe(true));
    expect(calls.find((c) => c.url === "/v1/screens/plug_chromecast/play")!.body).toEqual({
      kind: "video", item: "itm_up", scope: "films", album: "alb_dansk",
    });
    expect(await within(player).findByText("Playing on Living Room TV.")).toBeInTheDocument();
  });
});
