import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ALL,
  RECENT_LIMIT,
  asGroup,
  byAdded,
  byCountDesc,
  byPlace,
  byTitle,
  calmScroll,
  continueShelf,
  editionWords,
  groupFilms,
  groupFolders,
  groupOf,
  hasSubtitles,
  haystack,
  heroOf,
  isSeriesPill,
  lands,
  omitShown,
  pickFile,
  pillsOf,
  pillsWithSeries,
  recentlyOf,
  seriesIdOf,
  seriesPill,
  seriesShelves,
  shownFolders,
  shownSeries,
  splitTitle,
  stableGroups,
  type Film,
  type Folder,
  type Group,
} from "./theaterRules";

// The Theater's page rules (TC-C072): which film it opens with, which shelves it has and in what order, and what a
// pill or a search leaves standing. Made-up films only — these read the server's answer as a plain list.
// TC-C087 adds the grouping: which files are one film, which of them plays, the series and their places, and the words
// the server, the film and the file each contribute to a search.

function film(id: string, title: string, created?: string, duration?: number): Film {
  return { id, kind: "video", title, created_at: created, duration_ms: duration ?? 5_400_000 };
}

const UP = film("itm_up", "Up - Dansk dub + Dansk subs", "2026-11-02T09:00:00Z");
const CARS = film("itm_cars", "Biler - Dansk dub", "2026-10-01T09:00:00Z");
const SWORD = film("itm_sword", "The Sword in the Stone", "2026-12-20T09:00:00Z");
const NODATE = film("itm_older", "Rita", undefined);

const DANSK: Folder = { id: "alb_dansk", title: "Dansk film", films: [UP, CARS] };
const FILM_FOLDER: Folder = { id: "alb_film", title: "Film", films: [SWORD] };
const OLDEST: Folder = { id: "alb_old", title: "Sort-hvid", films: [NODATE] };

afterEach(() => vi.restoreAllMocks());

describe("the title and its edition", () => {
  it("splits at the first brace of the file name", () => {
    expect(splitTitle("Up - Dansk dub + Dansk subs")).toEqual({ name: "Up", edition: "Dansk dub + Dansk subs" });
    expect(splitTitle("Blade Runner - 2049 - Director's Cut")).toEqual({ name: "Blade Runner", edition: "2049 - Director's Cut" });
  });

  it("leaves a plain title alone", () => {
    expect(splitTitle("Rita")).toEqual({ name: "Rita", edition: null });
    expect(splitTitle("")).toEqual({ name: "", edition: null });
  });
});

describe("the order of the page", () => {
  it("names the folders biggest first, without touching the list it was given", () => {
    const list = [{ count: 1 }, { count: 40 }, { count: 2 }];
    expect(byCountDesc(list).map((f) => f.count)).toEqual([40, 2, 1]);
    expect(list.map((f) => f.count)).toEqual([1, 40, 2]);
  });

  it("reads films by title with the numbers as numbers", () => {
    const titles = ["Afvise 10", "Afvise 2", "Biler"];
    expect(byTitle(titles.map((title) => film(title, title))).map((f) => f.title)).toEqual(["Afvise 2", "Afvise 10", "Biler"]);
  });

  it("puts the newest film first and an undated one last", () => {
    expect(byAdded([CARS, NODATE, UP, SWORD]).map((f) => f.id)).toEqual(["itm_sword", "itm_up", "itm_cars", "itm_older"]);
  });
});

describe("the film the page opens with", () => {
  it("is the most recently watched unfinished one", () => {
    expect(heroOf([UP, CARS], [SWORD, UP])?.id).toBe("itm_up");
  });

  it("is the newest film when nothing is started", () => {
    expect(heroOf([], [CARS, SWORD])?.id).toBe("itm_sword");
    // A library with no dates on the server still opens with a film, never with nothing.
    expect(heroOf([], [NODATE, CARS])?.id).toBe("itm_cars");
  });

  it("is nothing for an empty library", () => {
    expect(heroOf([], [])).toBeNull();
  });
});

describe("the shelves", () => {
  const library = Array.from({ length: RECENT_LIMIT }, (_, i) => film(`itm_${i}`, `Film ${i}`, `2026-01-${i + 10}T00:00:00Z`));

  it("has no Recently added shelf for a library of twelve or fewer", () => {
    expect(recentlyOf(library)).toEqual([]);
    expect(recentlyOf([...library, film("itm_12", "Film 12", "2026-06-01T00:00:00Z")])).toHaveLength(RECENT_LIMIT);
  });

  it("takes Recently added newest first", () => {
    const thirteen = [...library, film("itm_new", "Ny film", "2026-12-24T00:00:00Z")];
    expect(recentlyOf(thirteen).map((f) => f.id)[0]).toBe("itm_new");
  });

  it("keeps Continue watching for the films the hero does not already show", () => {
    expect(continueShelf([UP, CARS], UP).map((f) => f.id)).toEqual(["itm_cars"]);
    expect(continueShelf([UP, CARS], null).map((f) => f.id)).toEqual(["itm_up", "itm_cars"]);
  });
});

describe("the pills", () => {
  it("starts with All and then names the folders as the server does", () => {
    expect(pillsOf([{ id: "alb_dansk", title: "Dansk film", count: 2 }], "All")).toEqual([
      { id: ALL, title: "All" },
      { id: "alb_dansk", title: "Dansk film" },
    ]);
  });

  it("needs no films to name a folder", () => {
    // Only `id` and `title` are read, so the album list answers this before a single film has arrived.
    const album = { id: "alb_x", title: "X", system_key: null, cover_item: null, count: 9 };
    expect(pillsOf([album], "Alle")[1]).toEqual({ id: "alb_x", title: "X" });
  });
});

describe("what the page shows", () => {
  const folders = [DANSK, FILM_FOLDER, OLDEST];

  it("shows every folder while All is chosen", () => {
    expect(shownFolders(folders, "", ALL).map((f) => f.id)).toEqual(["alb_dansk", "alb_film", "alb_old"]);
  });

  it("shows one folder when its pill is chosen", () => {
    expect(shownFolders(folders, "", "alb_film").map((f) => f.id)).toEqual(["alb_film"]);
  });

  it("searches the titles, whatever pill is chosen, and drops the folders that lose their films", () => {
    expect(shownFolders(folders, "DANSK", ALL).map((f) => f.id)).toEqual(["alb_dansk"]);
    expect(shownFolders(folders, " - ", ALL).map((f) => [f.id, f.films.length])).toEqual([["alb_dansk", 2]]);
    expect(shownFolders(folders, "up", "alb_dansk").map((f) => f.films.map((x) => x.id))).toEqual([["itm_up"]]);
    expect(shownFolders(folders, "nuget", ALL)).toEqual([]);
    // A pill that matches no folder leaves nothing, exactly as the search of a folder that has no hit does.
    expect(shownFolders(folders, "", "alb_gone")).toEqual([]);
    expect(shownFolders(folders, "   ", ALL).length).toBe(3);
  });

  it("keeps the order it was given and leaves the folder untouched", () => {
    const picked = shownFolders(folders, "biler", ALL);
    expect(picked[0]!.films.map((f) => f.id)).toEqual(["itm_cars"]);
    expect(DANSK.films).toHaveLength(2);
  });
});

describe("what a folder's read leaves", () => {
  it("is the films it answered with", () => {
    expect(lands([CARS, UP], undefined)).toEqual([CARS, UP]);
    expect(lands([], [UP])).toEqual([]);
  });

  it("is what the page already showed when the read failed", () => {
    // A refresh that could not be made is not the shelf going away.
    expect(lands(null, [UP])).toEqual([UP]);
    // A folder that was never read has nothing to keep: it lands empty, so its row stops waiting.
    expect(lands(null, undefined)).toEqual([]);
  });
});

describe("a shelf's move", () => {
  it("glides, unless the device asks for no motion", () => {
    expect(calmScroll()).toBe("smooth");
    vi.spyOn(window, "matchMedia").mockImplementation(
      (q: string) => ({ matches: q.includes("reduce"), media: q, addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList,
    );
    expect(calmScroll()).toBe("auto");
  });

  it("glides when the device cannot be asked", () => {
    vi.spyOn(window, "matchMedia").mockImplementation(() => {
      throw new Error("no media queries");
    });
    expect(calmScroll()).toBe("smooth");
  });
});

// ---- TC-C087: the files a film is made of, and the series that hold films ----------------------------

/** A file the server named a film for. `ed` is what tells it from the others of that film, `place` where the film
 *  sits in its series — null when the server does not know, which is not the same as being in no series. */
const SERIES_WORDS: Record<string, string> = { ser_hp: "Harry Potter", ser_pkm: "Pokémon", ser_dis: "Disney", ser_s: "Rækken" };

function held(
  id: string,
  key: string,
  name: string,
  opts: { year?: number | null; ed?: string | null; series?: string | null; place?: number | null; created?: string; title?: string } = {},
): Film {
  const edition = opts.ed ?? null;
  return {
    id,
    kind: "video",
    title: opts.title ?? `${name.replace(/[^A-Za-z0-9]+/g, ".")}.${opts.year ?? 2000}.${edition ?? "1080p"}.mkv`,
    created_at: opts.created ?? "2026-12-02T09:00:00Z",
    duration_ms: 9_120_000,
    film: {
      key,
      name,
      year: opts.year ?? null,
      edition,
      series: opts.series ? { id: opts.series, name: SERIES_WORDS[opts.series] ?? opts.series, order: opts.place ?? null } : null,
    },
  };
}

const HP1_1080 = held("itm_hp1_1080", "hp-1", "Harry Potter and the Philosopher's Stone", { year: 2001, ed: "1080p", series: "ser_hp", place: 1 });
const HP1_4K = held("itm_hp1_4k", "hp-1", "Harry Potter and the Philosopher's Stone", { year: 2001, ed: "4K HDR", series: "ser_hp", place: 1, created: "2026-12-14T09:00:00Z" });
const HP2 = held("itm_hp2", "hp-2", "Harry Potter and the Chamber of Secrets", { year: 2002, ed: null, series: "ser_hp", place: 2 });
const HP3 = held("itm_hp3", "hp-3", "Harry Potter and the Prisoner of Azkaban", { year: 2004, ed: null, series: "ser_hp", place: null });
const POKEMON1 = held("itm_pk1", "pk-1", "Pokémon: The First Movie", { year: 1998, ed: null, series: "ser_pkm", place: 1 });
const CARS_DUB = held("itm_cars_dub", "dis-cars", "Biler", { year: 2006, ed: "Dansk dub", series: "ser_dis", place: 1, created: "2026-10-18T09:00:00Z" });
const CARS_SUBS = held("itm_cars_subs", "dis-cars", "Biler", { year: 2006, ed: "1080p Multi SUB", series: "ser_dis", place: 1, created: "2026-10-20T09:00:00Z" });
const RITA_720 = held("itm_rita_720", "rita", "Rita", { year: 2023, ed: "720p" });
const RITA_DUB = held("itm_rita_dub", "rita", "Rita", { year: 2023, ed: "Dansk dub" });

describe("one film, however many files hold it", () => {
  it("reads files that share a film.key as one film", () => {
    const groups = groupFilms([HP1_1080, HP1_4K, HP2, RITA_720]);
    expect(groups.map((g) => g.key)).toEqual(["hp-1", "hp-2", "rita"]);
    const hp = groups[0]!;
    expect(hp.name).toBe("Harry Potter and the Philosopher's Stone");
    expect(hp.year).toBe(2001);
    expect(hp.series).toEqual({ id: "ser_hp", name: "Harry Potter", order: 1 });
    expect(hp.plain).toBe(false);
    // Two files, one film: the card is the film, and the file that plays leads the editions the menu offers.
    expect(hp.editions[0]!.id).toBe(hp.file.id);
    expect([...hp.editions.map((f) => f.id)].sort()).toEqual(["itm_hp1_1080", "itm_hp1_4k"]);
    expect(groups.map((g) => g.id)).toEqual([hp.id, "itm_hp2", "itm_rita_720"]);
  });

  it("plays the edition watched last, whatever else it is", () => {
    // The 4K is the one the owner was in, though the other edition carries the subtitles.
    const watched = (f: Film) => (f.id === "itm_hp1_4k" ? 5_000 : f.id === "itm_hp1_1080" ? 1_000 : 0);
    expect(pickFile([HP1_1080, HP1_4K], watched).id).toBe("itm_hp1_4k");
    expect(pickFile([HP1_4K, HP1_1080], watched).id).toBe("itm_hp1_4k");
    expect(groupFilms([HP1_1080, HP1_4K], watched)[0]!.file.id).toBe("itm_hp1_4k");
  });

  it("plays the edition with subtitles when none was watched", () => {
    expect(pickFile([CARS_DUB, CARS_SUBS]).id).toBe("itm_cars_subs");
    // The word the server gave, and the word the file name carries, both count.
    expect(hasSubtitles(CARS_SUBS)).toBe(true);
    expect(hasSubtitles(CARS_DUB)).toBe(false);
    expect(hasSubtitles(film("itm_title", "Biler - Multi Sub"))).toBe(true);
    expect(hasSubtitles(film("itm_uscore", "Biler_Dansk_subs.mkv"))).toBe(true);
    expect(hasSubtitles(film("itm_da", "Biler - Danske undertekster"))).toBe(true);
    expect(hasSubtitles(film("itm_sub", "Submarine.2010.1080p.mkv"))).toBe(false);
    expect(hasSubtitles(film("itm_plain", "Biler - Dansk dub"))).toBe(false);
  });

  it("plays the first edition by name when nothing tells them apart", () => {
    const theatrical = held("itm_br_t", "blade", "Blade Runner", { year: 1982, ed: "Theatrical" });
    const cut = held("itm_br_d", "blade", "Blade Runner", { year: 1982, ed: "Directors Cut" });
    // Neither was watched and neither brings subtitles, so the name of the file decides.
    expect(pickFile([theatrical, cut]).id).toBe("itm_br_d");
  });

  it("names an edition in the words the file carries", () => {
    expect(editionWords(CARS_SUBS)).toBe("1080p Multi SUB");
    expect(editionWords(HP2)).toBe("Harry.Potter.and.the.Chamber.of.Secrets.2002.1080p.mkv");
    expect(editionWords(UP)).toBe("Dansk dub + Dansk subs");
    expect(editionWords(NODATE)).toBe("Rita");
  });

  it("dates a film by its newest file, so a fresh edition arrives", () => {
    const [hp] = groupFilms([HP1_1080, HP1_4K]);
    expect(hp!.created_at).toBe("2026-12-14T09:00:00Z");
    // The film's own length is the playing file's, and so is the picture it shows with.
    expect(byAdded([hp!])[0]!.created_at).toBe("2026-12-14T09:00:00Z");
  });

  it("holds a film of one file on its own", () => {
    const [alone] = groupFilms([HP2]);
    expect(alone!.editions.map((f) => f.id)).toEqual(["itm_hp2"]);
    expect(alone!.file.id).toBe("itm_hp2");
    // A series of one film is still a shelf, and a film of one edition is still a film.
    expect(seriesShelves([alone!], []).map((s) => [s.name, s.films.length])).toEqual([["Harry Potter", 1]]);
  });

  it("is a card that knows its film, whatever it was handed", () => {
    // The page hands groups; a bare file is the film of one file it came from.
    const [hp] = groupFilms([HP1_1080, HP1_4K]);
    expect(asGroup(hp!)).toBe(hp);
    expect(asGroup(CARS)).toMatchObject({ key: "itm_cars", name: "Biler", plain: true, editions: [CARS] });
    expect(asGroup(UP).name).toBe("Up");
  });
});

describe("the films of a series, in their places", () => {
  it("puts the films with a place first, in it", () => {
    expect(byPlace(groupFilms([HP3, HP2, HP1_1080])).map((g) => g.key)).toEqual(["hp-1", "hp-2", "hp-3"]);
  });

  it("lands the films without a place after them, by year and then by name", () => {
    const unknown = [
      held("itm_x", "x-2010", "Atlas", { year: 2010, series: "ser_s", place: null }),
      held("itm_y", "y-2009", "Zorro", { year: 2009, series: "ser_s", place: null }),
      held("itm_z", "z-none", "Uden år", { year: null, series: "ser_s", place: null }),
      held("itm_w", "w-0001", "Sort-hvid", { year: 1901, series: "ser_s", place: 2 }),
    ];
    const placed = groupFilms(unknown);
    expect(byPlace(placed).map((g) => g.name)).toEqual(["Sort-hvid", "Zorro", "Atlas", "Uden år"]);
  });

  it("gives a shelf only to a series the library has a film in", () => {
    const groups = groupFilms([POKEMON1, HP1_1080, HP2, HP3, CARS_DUB, CARS_SUBS, RITA_720]);
    const listed = [
      { id: "ser_pkm", name: "Pokémon", films: 1, items: 1 },
      { id: "ser_hp", name: "Harry Potter", films: 3, items: 4 },
      { id: "ser_dis", name: "Disney", films: 1, items: 2 },
      { id: "ser_tom", name: "Tomme", films: 0, items: 0 },
    ];
    const shelves = seriesShelves(groups, listed);
    // The server's name as it is, the server's order, and none of the series nobody has a film of.
    expect(shelves.map((s) => [s.id, s.name, s.films.length])).toEqual([
      ["ser_pkm", "Pokémon", 1],
      ["ser_hp", "Harry Potter", 3],
      ["ser_dis", "Disney", 1],
    ]);
    // Two files of one film are one film on the shelf.
    expect(shelves[2]!.films.map((f) => f.key)).toEqual(["dis-cars"]);
  });

  it("names an unlisted series after the listed ones, in the words the films carry", () => {
    const groups = groupFilms([HP1_1080, POKEMON1]);
    const shelves = seriesShelves(groups, [{ id: "ser_hp", name: "Harry Potter", films: 1, items: 1 }]);
    expect(shelves.map((s) => s.id)).toEqual(["ser_hp", "ser_pkm"]);
    // A library whose films name a series the server never listed still reads its own name from the films.
    expect(shelves[1]!.name).toBe("Pokémon");
  });
});

describe("the band with series in it", () => {
  const folders = [{ id: "alb_film", title: "Film", count: 9 }, { id: "alb_dansk", title: "Dansk film", count: 4 }];

  it("names All, then the series as the server lists them, then the folders", () => {
    const shelves = [{ id: "ser_pkm", name: "Pokémon" }, { id: "ser_hp", name: "Harry Potter" }];
    expect(pillsWithSeries(shelves, byCountDesc(folders), "All").map((p) => [p.id, p.title])).toEqual([
      [ALL, "All"],
      [seriesPill("ser_pkm"), "Pokémon"],
      [seriesPill("ser_hp"), "Harry Potter"],
      ["alb_film", "Film"],
      ["alb_dansk", "Dansk film"],
    ]);
  });

  it("tells a series' pill from a folder's id", () => {
    expect(isSeriesPill(seriesPill("ser_hp"))).toBe(true);
    expect(isSeriesPill("alb_film")).toBe(false);
    expect(seriesIdOf(seriesPill("ser_hp"))).toBe("ser_hp");
  });

  it("needs no films to name a series", () => {
    expect(pillsWithSeries([{ id: "ser_hp", name: "Harry Potter" }], [], "All")).toHaveLength(2);
  });
});

describe("the search with films and series in it", () => {
  const groups = groupFilms([POKEMON1, HP1_1080, HP1_4K, HP2, CARS_DUB, CARS_SUBS, RITA_720, RITA_DUB]);
  const folders: Folder<Group>[] = [
    { id: "alb_film", title: "Film", films: groups.filter((g) => g.key !== "rita") },
    { id: "alb_dansk", title: "Dansk film", films: groups.filter((g) => g.key === "rita") },
  ];

  it("reads the clean name, the series' name and the file's title", () => {
    const hay = haystack(groups.find((g) => g.key === "hp-1")!);
    expect(hay).toContain("harry potter and the philosopher's stone");
    expect(hay).toContain("harry potter");
    // The words only the file names carry, of every edition and not just the one that plays.
    expect(hay).toContain("4k hdr.mkv");
    expect(hay).toContain("1080p.mkv");
    expect(shownFolders(folders, "potter", ALL).flatMap((f) => f.films).map((g) => g.key)).toEqual(["hp-1", "hp-2"]);
    expect(shownFolders(folders, "pokémon", ALL).flatMap((f) => f.films).map((g) => g.key)).toEqual(["pk-1"]);
    expect(shownFolders(folders, "multi", ALL).flatMap((f) => f.films).map((g) => g.key)).toEqual(["dis-cars"]);
    expect(shownFolders(folders, "ridder", ALL)).toEqual([]);
  });

  it("finds a film once, whatever pill is chosen", () => {
    // Rita's two files sit in two folders: the film is named once, in the folder of the file that plays.
    expect(shownFolders(folders, "rita", ALL).map((f) => [f.id, f.films.map((g) => g.id)])).toEqual([["alb_dansk", ["itm_rita_720"]]]);
    expect(shownSeries(seriesShelves(groups, []), "biler", ALL).map((s) => s.films.map((g) => g.key))).toEqual([["dis-cars"]]);
  });

  it("keeps a series' shelf under its own pill and drops it under a folder's", () => {
    const shelves = seriesShelves(groups, [{ id: "ser_hp", name: "Harry Potter", films: 3, items: 4 }]);
    // The listed series first, then the ones the library names without the server listing them, by name.
    expect(shownSeries(shelves, "", ALL).map((s) => s.id)).toEqual(["ser_hp", "ser_dis", "ser_pkm"]);
    expect(shownSeries(shelves, "", seriesPill("ser_hp")).map((s) => s.films.map((f) => f.key))).toEqual([["hp-1", "hp-2"]]);
    expect(shownSeries(shelves, "", "alb_film")).toEqual([]);
    // A shelf the search leaves without a film is no shelf.
    expect(shownSeries(shelves, "no such film", ALL)).toEqual([]);
    // Searching the server's canonical series name matches its films even when the files spell it differently.
    const accented = seriesShelves(
      groupFilms([held("itm_pk_ascii", "pk-ascii", "The First Movie", { year: 1998, series: "ser_pkm", place: 1, title: "Pokemon.1998.mkv" })]),
      [{ id: "ser_pkm", name: "Pokémon", films: 1, items: 1 }],
    );
    expect(shownSeries(accented, "pokémon", ALL).map((s) => s.films.map((f) => f.key))).toEqual([["pk-ascii"]]);
    // And the folders are the ones the pill names, as they were.
    expect(shownFolders(folders, "", seriesPill("ser_hp"))).toEqual([]);
    // During a search on All, films already shown in a matching series shelf are omitted from folder shelves so each film appears once.
    const matchedSeries = shownSeries(shelves, "potter", ALL);
    const matchedFolders = shownFolders(folders, "potter", ALL);
    expect(omitShown(matchedFolders, matchedSeries)).toEqual([]);
    const mixedFolders = omitShown(shownFolders(folders, "r", ALL), shownSeries(shelves, "r", ALL));
    expect(mixedFolders.flatMap((f) => f.films).map((g) => g.key)).toEqual(["rita"]);
  });
});

describe("a server that says nothing about films", () => {
  it("reads every file as the film it is, as the page did before", () => {
    const groups = groupFilms([UP, CARS, SWORD]);
    expect(groups.map((g) => [g.key, g.name, g.plain, g.editions.length])).toEqual([
      ["itm_up", "Up", true, 1],
      ["itm_cars", "Biler", true, 1],
      ["itm_sword", "The Sword in the Stone", true, 1],
    ]);
    expect(groups.map((g) => g.id)).toEqual(["itm_up", "itm_cars", "itm_sword"]);
    expect(groups.every((g) => g.year === null && g.series === null)).toBe(true);
    // No shelf, no series pill, and the folders hold their files.
    expect(seriesShelves(groups, [])).toEqual([]);
    const folders: Folder[] = [{ id: "alb_dansk", title: "Dansk film", films: groups.slice(0, 2) }, { id: "alb_film", title: "Film", films: groups.slice(2) }];
    expect(groupFolders(folders, groups).map((f) => f.films.map((g) => g.id))).toEqual([["itm_up", "itm_cars"], ["itm_sword"]]);
    // The newest file is the newest film, and the search reads the title as it always did.
    expect(heroOf([], groups)!.id).toBe("itm_sword");
    expect(shownFolders(folders, "sword", ALL).map((f) => f.films.length)).toEqual([1]);
    expect(shownSeries(seriesShelves(groups, []), "up", ALL)).toEqual([]);
  });

  it("ignores a film object that is not the shape agreed on", () => {
    // A `key` is what makes a file belong to a film: without it the file stands on its own, named by its title.
    const broken = { ...HP2, id: "itm_broken", film: { name: "Uden nøgle" } } as unknown as Film;
    const groups = groupFilms([broken, HP2]);
    expect(groups.map((g) => [g.key, g.plain])).toEqual([["itm_broken", true], ["hp-2", false]]);
    expect(groups[0]!.name).toBe("Harry.Potter.and.the.Chamber.of.Secrets.2002.1080p.mkv");
  });
});

describe("a card that stands while the library changes", () => {
  // Where the owner got to in Harry Potter 1: the disc, until the stream takes over.
  const onDisc = (f: Film) => (f.id === "itm_hp1_1080" ? 1_000 : 0);
  const onStream = (f: Film) => (f.id === "itm_hp1_4k" ? 5_000 : 0);
  const groups = groupFilms([HP1_1080, HP1_4K, HP2, RITA_720], onDisc);

  it("keeps the film that is the same film", () => {
    const again = groupFilms([HP1_1080, HP1_4K, HP2, RITA_720], onDisc);
    const kept = stableGroups(groups, again);
    expect(kept.map((g) => g.key)).toEqual(groups.map((g) => g.key));
    expect(kept.every((g, i) => g === groups[i])).toBe(true);
  });

  it("keeps a film when another film's edition starts playing", () => {
    expect(groups[0]!.file.id).toBe("itm_hp1_1080");
    // The owner moves to the stream: Harry Potter 1 becomes a new card, number 2 and Rita stay the cards they were.
    const next = stableGroups(groups, groupFilms([HP1_1080, HP1_4K, HP2, RITA_720], onStream));
    expect(next[0]!.file.id).toBe("itm_hp1_4k");
    expect(next[1]).toBe(groups[1]);
    expect(next[2]).toBe(groups[2]);
  });

  it("takes the new film when a fresh edition arrives", () => {
    const before = groupFilms([RITA_720], onDisc);
    const after = stableGroups(before, groupFilms([RITA_720, RITA_DUB], onDisc));
    // One file more is a different film: the menu has one more edition to offer.
    expect(after[0]).not.toBe(before[0]);
    expect(after[0]!.editions.map((f) => f.id)).toEqual(["itm_rita_720", "itm_rita_dub"]);
  });

  it("names the films behind files once each, in the order the files came", () => {
    // The owner has both editions in their watched list: one card, and the shelf is not built twice.
    expect(groupOf([RITA_720, HP1_4K, HP1_1080], groups).map((g) => g.key)).toEqual(["rita", "hp-1"]);
    expect(groupOf([HP1_1080, HP2, HP1_4K], groups).map((g) => g.id)).toEqual(["itm_hp1_1080", "itm_hp2"]);
  });

  it("gives a folder the films of the file that plays, and no other folder them too", () => {
    const folders: Folder[] = [
      { id: "alb_film", title: "Film", films: [HP1_1080, HP2] },
      { id: "alb_dansk", title: "Dansk film", films: [RITA_DUB] },
      { id: "alb_other", title: "Andet", films: [RITA_720] },
    ];
    const grouped = groupFilms([HP1_1080, HP2, RITA_DUB, RITA_720], onDisc);
    // Rita plays from "Andet", where the file that plays is, so "Dansk film" does not show her again.
    expect(groupFolders(folders, grouped).map((f) => f.films.map((g) => g.key))).toEqual([["hp-1", "hp-2"], [], ["rita"]]);
  });
});
