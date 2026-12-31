import { Route, useLocation } from "@solidjs/router";
import { fireEvent, screen, waitFor, within } from "@solidjs/testing-library";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ALL } from "../components/theater/theaterRules";
import { choosePill } from "../components/theater/TheaterPills";
import { listScreens, resetScreens } from "../api/screens";
import { setLocale } from "../i18n";
import { media, playQueue } from "../state/media";
import { stubFetch } from "../test/fetch";
import { renderAt } from "../test/router";
import FilmsView from "./Films";

// The Theater as one card per film (TC-C087): the files a film is made of, the edition that plays, the series shelves
// on All, a series' own address, and the *Version* menu a film of two editions carries. The library is invented here;
// the rules behind it are tested in components/theater/theaterRules.test.ts.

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

/** One file. `film` is what the server says it belongs to; without it the file is from an older server. */
type Row = {
  id: string;
  title: string;
  created: string;
  ms: number;
  film?: { key: string; name: string; year: number | null; edition: string | null; series: { id: string; name: string; order: number | null } | null };
};

function file(
  id: string,
  title: string,
  created: string,
  ms: number,
  said?: { key: string; name: string; year?: number; ed?: string; series?: string; place?: number | null },
): Row {
  return {
    id,
    title,
    created,
    ms,
    film: said && {
      key: said.key,
      name: said.name,
      year: said.year ?? null,
      edition: said.ed ?? null,
      series: said.series ? { id: said.series, name: SERIES_WORDS[said.series] ?? said.series, order: said.place ?? null } : null,
    },
  };
}

/** The words the films' own `series` objects carry, deliberately unlike the series listing's. */
const SERIES_WORDS: Record<string, string> = { ser_pkm: "POKEMON", ser_hp: "HARRY POTTER", ser_dis: "DISNEY" };
const SERIESED = [
  { id: "ser_pkm", name: "Pokémon", films: 1, items: 1 },
  { id: "ser_hp", name: "Harry Potter", films: 3, items: 4 },
  { id: "ser_dis", name: "Disney", films: 2, items: 4 },
];

const ALBUMS = [
  { id: "alb_film", title: "Film", count: 7 },
  { id: "alb_dansk", title: "Dansk film", count: 3 },
  { id: "alb_nordic", title: "Nordisk", count: 1 },
];

// Eleven files, seven films. Never seeded with progress so every test using FILMS stays independent of the
// progress engine singleton. Biler has two editions and neither was started, so the subtitle edition plays;
// Rita's two editions sit in two different folders (Nordisk holds the first by title: 720p < Dansk dub);
// Harry Potter 3 has no known place in its series.
const FILMS: Record<string, Row[]> = {
  alb_film: [
    file("itm_hp1_disc", "Harry.Potter.1.2001.1080p.mkv", "2026-10-02T00:00:00Z", 9_000_000, { key: "hp-1", name: "Harry Potter and the Philosopher's Stone", year: 2001, ed: "1080p", series: "ser_hp", place: 1 }),
    file("itm_hp1_stream", "Harry.Potter.1.2001.4K.HDR.mkv", "2026-11-14T00:00:00Z", 9_000_000, { key: "hp-1", name: "Harry Potter and the Philosopher's Stone", year: 2001, ed: "4K HDR", series: "ser_hp", place: 1 }),
    file("itm_hp2", "Harry.Potter.2.2002.1080p.mkv", "2026-10-03T00:00:00Z", 9_600_000, { key: "hp-2", name: "Harry Potter and the Chamber of Secrets", year: 2002, series: "ser_hp", place: 2 }),
    file("itm_hp3", "Harry.Potter.3.2004.1080p.mkv", "2026-10-05T00:00:00Z", 8_400_000, { key: "hp-3", name: "Harry Potter and the Prisoner of Azkaban", year: 2004, series: "ser_hp", place: null }),
    file("itm_pk1", "Pokemon.The.First.Movie.1998.mkv", "2026-09-06T00:00:00Z", 5_100_000, { key: "pk-1", name: "Pokémon: The First Movie", year: 1998, series: "ser_pkm", place: 1 }),
    file("itm_aladdin_dub", "Aladdin.1992.Dansk.dub.mkv", "2026-12-10T00:00:00Z", 5_400_000, { key: "aladdin", name: "Aladdin", year: 1992, ed: "Dansk dub", series: "ser_dis", place: 2 }),
    file("itm_aladdin_1080", "Aladdin.1992.1080p.mkv", "2026-12-11T00:00:00Z", 5_400_000, { key: "aladdin", name: "Aladdin", year: 1992, ed: "1080p", series: "ser_dis", place: 2 }),
  ],
  alb_dansk: [
    file("itm_biler_dub", "Biler.2006.Dansk.dub.mkv", "2026-08-18T00:00:00Z", 7_020_000, { key: "biler", name: "Biler", year: 2006, ed: "Dansk dub", series: "ser_dis", place: 1 }),
    file("itm_biler_subs", "Biler.2006.1080p.Multi.SUB.mkv", "2026-08-20T00:00:00Z", 7_020_000, { key: "biler", name: "Biler", year: 2006, ed: "Multi SUB", series: "ser_dis", place: 1 }),
    file("itm_rita_dub", "Rita.2023.Dansk.dub.mkv", "2026-12-20T00:00:00Z", 5_760_000, { key: "rita", name: "Rita", year: 2023, ed: "Dansk dub" }),
  ],
  alb_nordic: [file("itm_rita_720", "Rita.2023.720p.mkv", "2026-12-21T00:00:00Z", 5_760_000, { key: "rita", name: "Rita", year: 2023, ed: "720p" })],
};

// Dedicated ids for tests that seed progress, so saved minutes never leak into unwatched tests.
const WATCHED_FILMS: Record<string, Row[]> = {
  alb_film: [
    file("itm_w_hp1_disc", "Harry.Potter.1.2001.1080p.mkv", "2026-10-02T00:00:00Z", 9_000_000, { key: "hp-1", name: "Harry Potter and the Philosopher's Stone", year: 2001, ed: "1080p", series: "ser_hp", place: 1 }),
    file("itm_w_hp1_stream", "Harry.Potter.1.2001.4K.HDR.mkv", "2026-11-14T00:00:00Z", 9_000_000, { key: "hp-1", name: "Harry Potter and the Philosopher's Stone", year: 2001, ed: "4K HDR", series: "ser_hp", place: 1 }),
    file("itm_w_hp2", "Harry.Potter.2.2002.1080p.mkv", "2026-10-03T00:00:00Z", 9_600_000, { key: "hp-2", name: "Harry Potter and the Chamber of Secrets", year: 2002, series: "ser_hp", place: 2 }),
    file("itm_w_pk1", "Pokemon.The.First.Movie.1998.mkv", "2026-09-06T00:00:00Z", 5_100_000, { key: "pk-1", name: "Pokémon: The First Movie", year: 1998, series: "ser_pkm", place: 1 }),
    file("itm_w_aladdin_dub", "Aladdin.1992.Dansk.dub.mkv", "2026-12-10T00:00:00Z", 5_400_000, { key: "aladdin", name: "Aladdin", year: 1992, ed: "Dansk dub", series: "ser_dis", place: 2 }),
    file("itm_w_aladdin_1080", "Aladdin.1992.1080p.mkv", "2026-12-11T00:00:00Z", 5_400_000, { key: "aladdin", name: "Aladdin", year: 1992, ed: "1080p", series: "ser_dis", place: 2 }),
  ],
};

/** The marks the owner left: the stream of Harry Potter 1 is the newest of them, so it is the file that plays. */
const HP1_STREAM = { id: "itm_w_hp1_stream", position_ms: 1_800_000, duration_ms: 9_000_000, finished: false, updated_at: 5_000 };
const ALADDIN_DUB = { id: "itm_w_aladdin_dub", position_ms: 600_000, duration_ms: 5_400_000, finished: false, updated_at: 4_000 };

/** A library of files the server said nothing about: an older server's answer, in the same folders. */
const PLAIN: Record<string, Row[]> = {
  alb_dansk: [file("itm_up", "Up - Dansk dub + Dansk subs", "2026-04-01T00:00:00Z", 5_400_000)],
  alb_film: [file("itm_ada", "Ada", "2026-06-01T00:00:00Z", 6_600_000)],
};

function serveTheater(
  options: { films?: Record<string, Row[]>; progress?: unknown[]; series?: unknown[]; screens?: unknown[]; noSeriesRoute?: boolean } = {},
) {
  const films = options.films ?? FILMS;
  const calls = stubFetch((call) => {
    if (call.url === "/v1/media/albums?scope=films") {
      return { body: { ok: true, albums: ALBUMS.map((a) => ({ ...a, system_key: null, cover_item: null, count: (films[a.id] ?? []).length })) } };
    }
    if (call.url === "/v1/media/series?scope=films") {
      return options.noSeriesRoute
        ? { status: 404, body: { ok: false, error: "not_found" } }
        : { body: { ok: true, series: options.series ?? SERIESED } };
    }
    if (call.url.startsWith("/v1/media/items")) {
      const album = new URLSearchParams(call.url.split("?")[1]).get("album") ?? "";
      return {
        body: {
          ok: true,
          next_cursor: null,
          items: (films[album] ?? []).map((r) => ({
            id: r.id,
            kind: "video",
            title: r.title,
            duration_ms: r.ms,
            created_at: r.created,
            poster_url: `/v1/media/s/t/${r.id}/poster.jpg`,
            ...(r.film ? { film: r.film } : {}),
          })),
        },
      };
    }
    if (call.url.startsWith("/v1/media/progress")) return { body: { ok: true, entries: options.progress ?? [], acks: [] } };
    if (call.url === "/v1/screens") return { body: { screens: options.screens ?? [] } };
    if (call.url.startsWith("/v1/screens/")) return { body: { ok: true, state: "playing", item: "itm_w_hp1_stream" } };
    return { status: 404, body: {} };
  });
  return { calls };
}

/** Tracks the router's live pathname so tests can assert navigation to and from `/films/series/:series`. */
let getPathname = () => "/films";

function Tracked() {
  const loc = useLocation();
  getPathname = () => loc.pathname;
  return <FilmsView />;
}

function renderTheater(at = "/films") {
  getPathname = () => at;
  return renderAt(at, () => (
    <>
      <Route path="/films" component={Tracked} />
      <Route path="/films/play/:id" component={Tracked} />
      <Route path="/films/series/:series" component={Tracked} />
    </>
  ));
}

const LIVING = { id: "plug_chromecast", name: "Living Room TV", icon: null, plays: ["video", "photo"], online: true };

async function landed() {
  return await screen.findAllByRole("button", { name: /^Harry Potter and the Philosopher/ });
}

/** The DOM element of one film's card, found in a given region or the first match on the page. */
async function cardElOf(title: RegExp, container?: HTMLElement): Promise<HTMLElement> {
  const button = container
    ? await within(container).findByRole("button", { name: title })
    : (await screen.findAllByRole("button", { name: title }))[0]!;
  return button.closest(".film-card") as HTMLElement;
}

async function shelfOf(name: string) {
  const shelf = await screen.findByRole("region", { name });
  await within(shelf).findAllByRole("button");
  return shelf;
}

/** The rows of a card's menu, opened the way a right click opens it. */
async function menuOf(card: HTMLElement, name: RegExp) {
  fireEvent.contextMenu(card.querySelector(".film-card__play")!, { clientX: 40, clientY: 40 });
  return await screen.findByRole("menu", { name });
}

beforeEach(() => {
  resetScreens();
  setLocale("en");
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

describe("one card per film", () => {
  it("counts the library as films and not as files", async () => {
    serveTheater();
    renderTheater();
    expect(await screen.findByRole("heading", { level: 1 })).toHaveTextContent("Theater");
    // Eleven files, seven films.
    expect(await screen.findByText("7 films")).toBeInTheDocument();
  });

  it("names the film the server's way, with the year and the length under it", async () => {
    serveTheater();
    renderTheater();
    const card = await cardElOf(/^Harry Potter and the Philosopher's Stone/);
    expect(within(card).getByText("2001 · 2:30:00")).toBeInTheDocument();
    // The file name's own words are gone from the card: it is the film, not the disc.
    expect(within(card).queryByText(/1080p|4K/)).toBeNull();
  });

  it("gives a film of two editions one card, in the folder of the file that plays", async () => {
    serveTheater();
    renderTheater();
    const film = await shelfOf("Film");
    expect(within(film).getAllByRole("button", { name: /^Harry Potter and the Philosopher/ })).toHaveLength(1);
    // Rita's two files sit in two folders, and her card stands in the one the file that plays is in.
    expect((await shelfOf("Nordisk")).querySelector('[data-media-id="itm_rita_720"]')).not.toBeNull();
    const dansk = await shelfOf("Dansk film");
    expect(dansk.querySelector('[data-media-id="itm_rita_dub"]')).toBeNull();
    expect(dansk.querySelector('[data-media-id="itm_biler_subs"]')).not.toBeNull();
  });

  it("plays the edition watched last, and keeps the progress of that file", async () => {
    serveTheater({ films: WATCHED_FILMS, progress: [HP1_STREAM, ALADDIN_DUB] });
    renderTheater();
    const hero = await screen.findByRole("region", { name: "Harry Potter and the Philosopher's Stone" });
    expect(within(hero).getByText("2001 · 2:00:00 left")).toBeInTheDocument();
    expect(within(hero).getByRole("button", { name: "Resume" })).toBeInTheDocument();

    const hp = await shelfOf("Harry Potter");
    const card = await cardElOf(/^Harry Potter and the Philosopher/, hp);
    expect(card).toHaveAttribute("data-media-id", "itm_w_hp1_stream");
    // A fifth of the file is gone, and the bar says so.
    expect(card.querySelector(".film-card__progress span")).toHaveStyle({ width: "20%" });
  });

  it("plays the edition with subtitles when none of them was watched", async () => {
    serveTheater();
    renderTheater();
    const disney = await shelfOf("Disney");
    const card = await cardElOf(/^Biler/, disney);
    expect(card).toHaveAttribute("data-media-id", "itm_biler_subs");
    expect(within(card).getByText("2006 · 1:57:00")).toBeInTheDocument();
  });

  it("sends the file that plays to the television", async () => {
    const { calls } = serveTheater({ films: WATCHED_FILMS, progress: [HP1_STREAM], screens: [LIVING] });
    renderTheater();
    const hp = await shelfOf("Harry Potter");
    const card = await cardElOf(/^Harry Potter and the Philosopher/, hp);
    await listScreens();
    fireEvent.click(within(card).getByRole("button", { name: "Play on TV" }));
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens/plug_chromecast/play")).toBe(true));
    expect(calls.find((c) => c.url === "/v1/screens/plug_chromecast/play")!.body).toEqual({
      kind: "video",
      item: "itm_w_hp1_stream",
      scope: "films",
      album: "alb_film",
    });
    await waitFor(() => expect(within(card).getByText("On TV")).toBeInTheDocument());
  });
});

describe("the editions of a film", () => {
  it("offers Version in a card's menu, in the editions' own words, the playing one marked", async () => {
    serveTheater({ films: WATCHED_FILMS, progress: [HP1_STREAM] });
    renderTheater();
    const hp = await shelfOf("Harry Potter");
    const card = await cardElOf(/^Harry Potter and the Philosopher/, hp);
    const menu = await menuOf(card, /^Play: Harry\.Potter\.1\.2001\.4K/);
    const rows = [...menu.querySelectorAll('[role="menuitem"]')];
    const words = rows.map((r) => r.textContent);
    expect(words).toEqual(["Play", "Play from the beginning", "Play on TV", "Version: 4K HDR", "Version: 1080p"]);
    // The one that plays carries the mark, and a line over the list of editions.
    expect(rows[3]!.querySelector(".cm-icon svg")).not.toBeNull();
    expect(rows[4]!.querySelector(".cm-icon svg")).toBeNull();
    expect(menu.querySelector(".cm-sep")).not.toBeNull();

    fireEvent.click(rows[4]!);
    await waitFor(() => expect(vi.mocked(playQueue)).toHaveBeenCalled());
    expect(vi.mocked(playQueue).mock.calls.at(-1)?.[0]).toEqual([expect.objectContaining({ id: "itm_w_hp1_disc" })]);
  });

  it("offers Version on the hero, and playing an edition goes to that file", async () => {
    serveTheater({ films: WATCHED_FILMS, progress: [HP1_STREAM] });
    renderTheater();
    const hero = await screen.findByRole("region", { name: "Harry Potter and the Philosopher's Stone" });
    const pill = within(hero).getByRole("button", { name: "Version" });
    expect(pill).toHaveAttribute("aria-haspopup", "menu");
    expect(pill).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(pill);
    const menu = await screen.findByRole("menu", { name: "Version: Harry Potter and the Philosopher's Stone" });
    expect(within(menu).getAllByRole("menuitem").map((r) => r.textContent)).toEqual(["Version: 4K HDR", "Version: 1080p"]);
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Version: 1080p" }));
    await waitFor(() => expect(vi.mocked(playQueue).mock.calls.at(-1)?.[0]).toEqual([expect.objectContaining({ id: "itm_w_hp1_disc" })]));
    expect(within(hero).getByRole("button", { name: "Resume" })).toBeInTheDocument();
  });

  it("offers no Version for a film of one edition", async () => {
    const singleHero: Record<string, Row[]> = {
      alb_film: [
        file("itm_solo_pk", "Pokemon.The.First.Movie.1998.mkv", "2026-12-28T00:00:00Z", 5_100_000, { key: "pk-1", name: "Pokémon: The First Movie", year: 1998, series: "ser_pkm", place: 1 }),
      ],
    };
    serveTheater({ films: singleHero, series: [{ id: "ser_pkm", name: "Pokémon", films: 1, items: 1 }] });
    renderTheater();
    const pkm = await shelfOf("Pokémon");
    const card = await cardElOf(/^Pokémon: The First Movie/, pkm);
    const menu = await menuOf(card, /^Play: Pokemon/);
    expect([...menu.querySelectorAll('[role="menuitem"]')].map((r) => r.textContent)).toEqual(["Play", "Play from the beginning", "Play on TV"]);

    const hero = await screen.findByRole("region", { name: "Pokémon: The First Movie" });
    expect(within(hero).queryByRole("button", { name: "Version" })).toBeNull();
  });
});

describe("the series on the page", () => {
  it("gives each series a shelf after Continue watching and Recently added and before the folders, named as the server names it", async () => {
    serveTheater({ films: WATCHED_FILMS, progress: [HP1_STREAM, ALADDIN_DUB] });
    renderTheater();
    await landed();
    const heads = screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent);
    expect(heads).toEqual([
      "Continue watching1",
      "Pokémon1",
      "Harry Potter2",
      "Disney1",
      "Film4",
    ]);
    // The listing's words, not the ones the films carry.
    expect(screen.getByRole("region", { name: "Harry Potter" })).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "HARRY POTTER" })).toBeNull();
  });

  it("places series after both Continue watching and Recently added when the library has more than twelve films", async () => {
    const extras = Array.from({ length: 10 }, (_, i) =>
      file(`itm_extra_${i}`, `Extra.${i}.2020.mkv`, `2026-07-${String(i + 10).padStart(2, "0")}T00:00:00Z`, 5_400_000, {
        key: `extra-${i}`,
        name: `Extra ${i}`,
        year: 2020,
      }),
    );
    serveTheater({
      films: { alb_film: [...WATCHED_FILMS.alb_film!, ...extras] },
      progress: [HP1_STREAM, ALADDIN_DUB],
    });
    renderTheater();
    await landed();
    const heads = screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent);
    expect(heads).toEqual([
      "Continue watching1",
      "Recently added12",
      "Pokémon1",
      "Harry Potter2",
      "Disney1",
      "Film14",
    ]);
  });

  it("orders a series by its places, with the films that have none after them", async () => {
    serveTheater();
    renderTheater();
    const hp = await shelfOf("Harry Potter");
    // Numeric title sort puts "4K" (4) before "1080p" (1080) when neither edition was watched.
    expect([...hp.querySelectorAll(".film-card")].map((c) => c.getAttribute("data-media-id"))).toEqual([
      "itm_hp1_stream",
      "itm_hp2",
      "itm_hp3",
    ]);
  });

  it("names the series in the band between All and the folders", async () => {
    serveTheater();
    renderTheater();
    const band = await screen.findByRole("group", { name: "Filter by folder" });
    expect(within(band).getAllByRole("button").map((b) => b.textContent)).toEqual([
      "All",
      "Pokémon",
      "Harry Potter",
      "Disney",
      "Film",
      "Dansk film",
      "Nordisk",
    ]);
  });

  it("filters the page to one series when its pill is chosen, hiding Continue watching and folders", async () => {
    serveTheater({ films: WATCHED_FILMS, progress: [HP1_STREAM, ALADDIN_DUB] });
    renderTheater();
    const band = await screen.findByRole("group", { name: "Filter by folder" });
    await landed();
    fireEvent.click(within(band).getByRole("button", { name: "Disney" }));
    await waitFor(() => expect(screen.queryByRole("region", { name: "Harry Potter" })).toBeNull());
    expect(screen.queryByRole("region", { name: "Continue watching" })).toBeNull();
    const disney = await shelfOf("Disney");
    expect(within(disney).getAllByRole("button", { name: /^Aladdin/ })).toHaveLength(1);
    expect(screen.queryByRole("region", { name: "Film" })).toBeNull();
  });

  it("opens a series at an address of its own, with the films in order and their places", async () => {
    serveTheater();
    renderTheater();
    const hp = await shelfOf("Harry Potter");
    fireEvent.click(within(hp).getByRole("button", { name: "See all" }));
    await waitFor(() => expect(document.querySelector(".tv-shelf__grid")).not.toBeNull());
    expect(getPathname()).toBe("/films/series/ser_hp");
    const open = screen.getByRole("region", { name: "Harry Potter" });
    expect(within(open).getByRole("heading", { level: 2 })).toHaveTextContent("Harry Potter3 films");
    expect(within(open).getAllByText(/^\d+\.$/).map((n) => n.textContent)).toEqual(["1.", "2."]);
    // The film whose place the server does not know is there, without a number.
    expect(within(open).getByRole("button", { name: /^Harry Potter and the Prisoner/ })).toBeInTheDocument();
    expect(screen.queryByText("3.")).toBeNull();
  });

  it("is the same page on a reload of that address, with its pill chosen and no Continue watching above it", async () => {
    serveTheater({ films: WATCHED_FILMS, progress: [HP1_STREAM, ALADDIN_DUB] });
    renderTheater("/films/series/ser_hp");
    const open = await shelfOf("Harry Potter");
    expect(open.querySelector(".tv-shelf__grid")).not.toBeNull();
    const band = screen.getByRole("group", { name: "Filter by folder" });
    expect(within(band).getByRole("button", { name: "Harry Potter" })).toHaveAttribute("aria-pressed", "true");
    // A series page is not the whole library: Continue watching and folders stand aside until another pill is chosen.
    expect(screen.queryByRole("region", { name: "Continue watching" })).toBeNull();
    expect(screen.queryByRole("region", { name: "Film" })).toBeNull();
  });

  it("leaves the series address when a pill is chosen", async () => {
    serveTheater();
    renderTheater("/films/series/ser_hp");
    await shelfOf("Harry Potter");
    const band = screen.getByRole("group", { name: "Filter by folder" });
    fireEvent.click(within(band).getByRole("button", { name: "All" }));
    await waitFor(() => expect(getPathname()).toBe("/films"));
    await waitFor(() => expect(screen.queryByRole("region", { name: "Film" })).not.toBeNull());
    expect(document.querySelector(".tv-shelf__grid")).toBeNull();
  });

  it("is the shelves it came from for an address that names no series", async () => {
    serveTheater();
    renderTheater("/films/series/ser_gone");
    await landed();
    expect(getPathname()).toBe("/films");
    expect(screen.queryByRole("region", { name: "ser_gone" })).toBeNull();
    expect(await shelfOf("Film")).toBeInTheDocument();
  });
});

describe("the search, the films and the series", () => {
  it("reads the clean name, the series' name and the file's title, finding each film once", async () => {
    serveTheater();
    renderTheater();
    await landed();
    const search = screen.getByRole("searchbox", { name: "Search films" });

    fireEvent.input(search, { target: { value: "azkaban" } });
    expect((await shelfOf("Harry Potter")).querySelectorAll(".film-card")).toHaveLength(1);
    expect(within(screen.getByRole("region", { name: "Harry Potter" })).getByText("2004 · 2:20:00")).toBeInTheDocument();
    // Found once on the whole page, not repeated in the Film folder shelf.
    expect(document.querySelectorAll(".film-card")).toHaveLength(1);

    // The series' own word, which no file name of this library carries.
    fireEvent.input(search, { target: { value: "disney" } });
    await waitFor(() => expect(screen.queryByRole("region", { name: "Harry Potter" })).toBeNull());
    expect((await shelfOf("Disney")).querySelectorAll(".film-card")).toHaveLength(2);
    expect(document.querySelectorAll(".film-card")).toHaveLength(2);

    // A word only one file's name carries still finds its film, once on the whole page.
    fireEvent.input(search, { target: { value: "4K" } });
    await waitFor(() => expect(screen.queryByRole("region", { name: "Disney" })).toBeNull());
    expect((await shelfOf("Harry Potter")).querySelectorAll(".film-card")).toHaveLength(1);
    expect(document.querySelectorAll(".film-card")).toHaveLength(1);
  });

  it("finds a film once whatever pill is chosen, and never the same card twice", async () => {
    serveTheater();
    renderTheater();
    await landed();
    fireEvent.input(screen.getByRole("searchbox", { name: "Search films" }), { target: { value: "rita" } });
    const nordic = await shelfOf("Nordisk");
    expect(within(nordic).getAllByRole("button", { name: /^Rita/ })).toHaveLength(1);
    expect(screen.queryByRole("region", { name: "Dansk film" })).toBeNull();
    expect(document.querySelectorAll(".film-card")).toHaveLength(1);
  });
});

describe("a server that says nothing about films", () => {
  it("reads every file as its own film, named by its title as before", async () => {
    serveTheater({ films: PLAIN, noSeriesRoute: true });
    renderTheater();
    expect(await screen.findByText("2 films")).toBeInTheDocument();
    // No series shelves, and the band is the one that was.
    const band = await screen.findByRole("group", { name: "Filter by folder" });
    expect(within(band).getAllByRole("button").map((b) => b.textContent)).toEqual(["All", "Film", "Dansk film"]);
    expect(screen.queryByRole("region", { name: "Pokémon" })).toBeNull();

    const card = await cardElOf(/^Up/);
    expect(within(card).getByText("1:30:00 · Dansk dub + Dansk subs")).toBeInTheDocument();
    const menu = await menuOf(card, /^Play: Up/);
    expect([...menu.querySelectorAll('[role="menuitem"]')].map((r) => r.textContent)).toEqual(["Play", "Play from the beginning", "Play on TV"]);

    const hero = await screen.findByRole("region", { name: "Ada" });
    expect(within(hero).queryByRole("button", { name: "Version" })).toBeNull();
    expect(within(hero).getByText("1:50:00")).toBeInTheDocument();
  });
});
