// The Theater's library (TC-C087): invented film files, each with the `film` object the contract gives a
// `scope=films` item, so the page can be seen as one card per film — with series shelves, a version menu, and a
// folder that holds one film's two editions. mock/gallery.mjs seeds these into its items and answers
// `GET /v1/media/series?scope=films` from them; the two folders are the Theater's, not the Gallery's.
//
// The set is made to show every rule at once:
//   · a film of two editions in one folder (Harry Potter 1, Aladdin, Biler, Rita)
//   · a film whose two editions sit in two different folders (Rita) — the page names it once
//   · a series whose third film has no known place in it (Harry Potter 3), which lands after the ordered ones
//   · three files the owner was in, so the page opens with a hero, a Continue watching shelf, and an edition that
//     plays because it was watched last rather than because it has subtitles (Harry Potter 1: the 4K has none).

const ALBUM_DATE = "2026-09-01T10:00:00.000Z";

/** The two film folders. `film_scope` is what `scope=films` means here, and what keeps them out of the Gallery. */
export const FILM_ALBUMS = [
  { id: "alb_films", title: "Film", system_key: null, cover: "auto", film_scope: true, created_at: ALBUM_DATE, updated_at: "2026-12-21T09:00:00.000Z" },
  { id: "alb_danskfilm", title: "Dansk film", system_key: null, cover: "auto", film_scope: true, created_at: ALBUM_DATE, updated_at: "2026-12-20T09:00:00.000Z" },
];

/** The series, in the order the server's table has them: the shelf order and the pill order. */
export const FILM_SERIES = [
  { id: "ser_pokemon", name: "Pokémon" },
  { id: "ser_hp", name: "Harry Potter" },
  { id: "ser_disney", name: "Disney" },
];

const ser = (id, order) => ({ id, name: FILM_SERIES.find((s) => s.id === id).name, order });
const min = (m) => m * 60_000;

/** One file. `key` is shared by every file of one film, `ed` is what tells this file from the others of it, and
 *  `watched` is the minute the owner got to — the file with the newest one of those is the file that plays. */
const FILES = [
  // Pokémon: three films, each in its place, one file apiece.
  { id: "itm_tv_pokemon1", album: "alb_films", file: "Pokemon.The.First.Movie.1998.1080p.mkv", key: "pokemon-1", name: "Pokémon: The First Movie", year: 1998, series: ser("ser_pokemon", 1), added: "2026-11-06T09:00:00.000Z", ms: min(86), hue: 212 },
  { id: "itm_tv_pokemon2", album: "alb_films", file: "Pokemon.The.Movie.2000.1999.1080p.mkv", key: "pokemon-2", name: "Pokémon: The Movie 2000", year: 1999, series: ser("ser_pokemon", 2), added: "2026-11-08T09:00:00.000Z", ms: min(91), hue: 44 },
  { id: "itm_tv_pokemon3", album: "alb_films", file: "Pokemon.3.The.Movie.2000.720p.mkv", key: "pokemon-3", name: "Pokémon 3: The Movie", year: 2000, series: ser("ser_pokemon", 3), added: "2026-11-09T09:00:00.000Z", ms: min(75), hue: 12 },

  // Harry Potter: the first film is held by two editions, and the third has no known place in the series.
  { id: "itm_tv_hp1_1080", album: "alb_films", file: "Harry.Potter.1.Philosophers.Stone.2001.1080p.mkv", key: "hp-1", name: "Harry Potter and the Philosopher's Stone", year: 2001, ed: "1080p", series: ser("ser_hp", 1), added: "2026-12-02T09:00:00.000Z", ms: min(152), hue: 268 },
  { id: "itm_tv_hp1_4k", album: "alb_films", file: "Harry.Potter.1.Philosophers.Stone.2001.4K.HDR.mkv", key: "hp-1", name: "Harry Potter and the Philosopher's Stone", year: 2001, ed: "4K HDR", series: ser("ser_hp", 1), added: "2026-12-14T09:00:00.000Z", ms: min(152), hue: 196, watched: { at: 4_200_000, when: 5_000 } },
  { id: "itm_tv_hp2", album: "alb_films", file: "Harry.Potter.2.Chamber.of.Secrets.2002.1080p.mkv", key: "hp-2", name: "Harry Potter and the Chamber of Secrets", year: 2002, series: ser("ser_hp", 2), added: "2026-12-03T09:00:00.000Z", ms: min(161), hue: 240 },
  { id: "itm_tv_hp3", album: "alb_films", file: "Harry.Potter.3.Prisoner.of.Azkaban.2004.1080p.mkv", key: "hp-3", name: "Harry Potter and the Prisoner of Azkaban", year: 2004, series: ser("ser_hp", null), added: "2026-12-05T09:00:00.000Z", ms: min(142), hue: 158 },

  // Disney: two films, both held by two editions — one edition is the Danish dub, the other carries the subtitles.
  { id: "itm_tv_cars_dub", album: "alb_danskfilm", file: "Biler.2006.Dansk.dub.mkv", key: "disney-cars", name: "Biler", year: 2006, ed: "Dansk dub", series: ser("ser_disney", 1), added: "2026-10-18T09:00:00.000Z", ms: min(117), hue: 128 },
  { id: "itm_tv_cars_subs", album: "alb_danskfilm", file: "Biler.2006.1080p.Multi.SUB.mkv", key: "disney-cars", name: "Biler", year: 2006, ed: "1080p Multi SUB", series: ser("ser_disney", 1), added: "2026-10-20T09:00:00.000Z", ms: min(117), hue: 96 },
  { id: "itm_tv_aladdin_dub", album: "alb_films", file: "Aladdin.1992.Dansk.dub.+subs.mkv", key: "disney-aladdin", name: "Aladdin", year: 1992, ed: "Dansk dub + subs", series: ser("ser_disney", 2), added: "2026-12-10T09:00:00.000Z", ms: min(90), hue: 320, watched: { at: 1_200_000, when: 4_000 } },
  { id: "itm_tv_aladdin_1080", album: "alb_films", file: "Aladdin.1992.1080p.mkv", key: "disney-aladdin", name: "Aladdin", year: 1992, ed: "1080p", series: ser("ser_disney", 2), added: "2026-12-11T09:00:00.000Z", ms: min(90), hue: 288 },

  // Films in no series, in one folder or in two.
  { id: "itm_tv_anotherround", album: "alb_films", file: "Another.Round.2020.Dansk.subs.mkv", key: "another-round", name: "Another Round", year: 2020, ed: "Dansk subs", added: "2026-12-18T09:00:00.000Z", ms: min(117), hue: 172 },
  { id: "itm_tv_sword", album: "alb_films", file: "The.Sword.in.the.Stone.1963.1080p.mkv", key: "sword", name: "The Sword in the Stone", year: 1963, added: "2026-09-12T09:00:00.000Z", ms: min(80), hue: 52 },
  { id: "itm_tv_rita_720", album: "alb_films", file: "Rita.2023.720p.mkv", key: "rita", name: "Rita", year: 2023, ed: "720p", added: "2026-12-21T09:00:00.000Z", ms: min(96), hue: 8 },
  { id: "itm_tv_rita_dub", album: "alb_danskfilm", file: "Rita.2023.Dansk.dub.mkv", key: "rita", name: "Rita", year: 2023, ed: "Dansk dub", added: "2026-12-20T09:00:00.000Z", ms: min(96), hue: 36 },
  { id: "itm_tv_barbara", album: "alb_danskfilm", file: "Barbara.2021.1080p.mkv", key: "barbara", name: "Barbara", year: 2021, added: "2026-11-22T09:00:00.000Z", ms: min(105), hue: 300 },
  { id: "itm_tv_klown", album: "alb_danskfilm", file: "Klown.2010.Dansk.subs.mkv", key: "klown", name: "Klown", year: 2010, ed: "Dansk subs", added: "2026-10-05T09:00:00.000Z", ms: min(89), hue: 220, watched: { at: 3_000_000, when: 3_000 } },
  { id: "itm_tv_adams", album: "alb_danskfilm", file: "Adams.aebler.2005.1080p.mkv", key: "adams-aebler", name: "Adams æbler", year: 2005, added: "2026-09-28T09:00:00.000Z", ms: min(94), hue: 140 },
];

/** The files as the Gallery's library holds them: a video with the fields every route reads, plus the `film` object. */
function filmFile(row, n) {
  return {
    id: row.id,
    // The generated picture carries a number of its own; no page of the Theater shows it.
    index: 900 + n,
    kind: "video",
    title: row.file,
    caption: null,
    mime: "video/x-matroska",
    size: Math.round((row.ms / 1000) * 1_600_000),
    taken_at: null,
    created_at: row.added,
    sort_at: row.added,
    width: 1920,
    height: 1080,
    duration_ms: row.ms,
    place: null,
    camera: null,
    source: "import",
    device: null,
    device_name: null,
    origin: { filename: row.file, folder: row.album === "alb_danskfilm" ? "Film/Dansk film" : "Film", imported_from: "Theater (mock)" },
    favorite: false,
    rotation: 0,
    albums: [row.album],
    trashed_at: null,
    archived: false,
    hidden: false,
    hue: row.hue,
    // The two fields the Theater reads and the Gallery never asks for.
    filmScope: true,
    film: { key: row.key, name: row.name, year: row.year ?? null, edition: row.ed ?? null, series: row.series ?? null },
  };
}

/** The film files, newest first as the library pages them. */
export function filmFiles() {
  return [...FILES].sort((a, b) => (a.added === b.added ? (a.id < b.id ? 1 : -1) : a.added < b.added ? 1 : -1)).map(filmFile);
}

/** `GET /v1/media/series?scope=films`: the series the library holds at least one film of, in table order. */
export function seriesAnswer(items) {
  return FILM_SERIES.map((s) => {
    const files = items.filter((i) => i.film?.series?.id === s.id);
    const films = new Set(files.map((i) => i.film.key));
    return films.size ? { id: s.id, name: s.name, films: films.size, items: files.length } : null;
  }).filter(Boolean);
}

/** The owner's saved minutes, so the page opens with a film they are in. `when` is what tells one edition of a film
 *  from another as the file the card plays: the newest of them wins over an edition with subtitles. */
export function seedProgress() {
  const entries = [];
  for (const row of FILES) {
    if (!row.watched) continue;
    entries.push({
      id: row.id,
      position_ms: row.watched.at,
      duration_ms: row.ms,
      finished: false,
      updated_at: row.watched.when,
      device: "web",
    });
  }
  return entries;
}
