import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ALL,
  RECENT_LIMIT,
  byAdded,
  byCountDesc,
  byTitle,
  calmScroll,
  continueShelf,
  heroOf,
  lands,
  pillsOf,
  recentlyOf,
  shownFolders,
  splitTitle,
  type Film,
  type Folder,
} from "./theaterRules";

// The Theater's page rules (TC-C072): which film it opens with, which shelves it has and in what order, and what a
// pill or a search leaves standing. Made-up films only — these read the server's answer as a plain list.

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
