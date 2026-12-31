import type { FilmInfo, FilmSeriesRef, MediaItem, MediaSeries } from "../../api/player";

// The Theater's rules (views/Films.tsx, components/theater/*) as pure functions over what the server answered: which
// film the page opens with, which shelves exist and in what order, which films a pill and the search leave standing.
// Words and pixels live in the components, so these read without a DOM — except `calmScroll`, which asks the device.

/** A film as the media server answers it: the player's fields plus the one "Recently added" reads. */
export interface Film extends MediaItem {
  /** RFC 3339, the day the file came in (the server's `added_at`); absent when the answer does not say. */
  created_at?: string;
}

/** One film as the page shows it (TC-C087): the name, year and series the server gives, and the files that hold it. A
 *  film an older server said nothing about is a group of one file, named as its title says — which is how the page
 *  read before the `film` object existed, and how it still reads for those items. */
export interface Group extends Film {
  /** What the server shares between every file of one film; the file's own id when it says nothing. */
  key: string;
  /** The clean title: the server's word, or the file name with its edition cut off. */
  name: string;
  year: number | null;
  series: FilmSeriesRef | null;
  /** The file the card plays: the one watched last, else the edition with subtitles, else the first by name. */
  file: Film;
  /** Every file of the film, that one first: what a *Version* list is made of. */
  editions: Film[];
  /** The server named no film for any of these files. */
  plain: boolean;
}

/** A series the page has a shelf for: the server's own words, and its films in their places. */
export interface Series {
  id: string;
  name: string;
  films: Group[];
}

/** One film folder as the server names it, with its films. */
export interface Folder<T extends Film = Film> {
  id: string;
  title: string;
  films: T[];
}

/** One row of the page: a shelf's name, the films in it, and what its own *See all* does. */
export interface Shelf {
  id: string;
  title: string;
  films: Film[];
  /** The films are still on their way: the row shows the shapes of its cards. */
  pending: boolean;
  /** A row that runs sideways, or the same films read as a grid — what a shelf's *See all* opens. */
  layout: "row" | "grid";
  /** *See all*, and where it leads. A shelf that has nothing to widen to has none. */
  action?: { label: string; run: () => void } | null;
  /** What kind of row it is, so the view can name and place its cards without guessing from the id. */
  kind?: "folder" | "series" | "goon" | "recent";
  /** A series names the place of each film on its page, where the server knows it. */
  places?: boolean;
  /** Words for the count when a page names them in full ("3 films") rather than a bare number. */
  countLabel?: string;
}

/** The pill that shows every folder. */
export const ALL = "all";

/** The ids of the two shelves the page has for the films themselves, not for a folder. */
export const CONTINUE = "continue";
export const RECENT = "recent";

/** How many films the "Recently added" shelf holds, and the least the library must have to earn the shelf. */
export const RECENT_LIMIT = 12;

/** The prefix that tells a series' pill from a folder's id: both name a filter of the same page. */
const SERIES_AT = "ser:";

/** The pill that filters the page to one series. */
export function seriesPill(id: string): string {
  return `${SERIES_AT}${id}`;
}

/** Whether the chosen pill names a series. */
export function isSeriesPill(pill: string): boolean {
  return pill.startsWith(SERIES_AT);
}

/** The series a pill names. */
export function seriesIdOf(pill: string): string {
  return pill.slice(SERIES_AT.length);
}

/** How many films a film folder is shown with before its own answer comes in. */
export const SHELF_PLACEHOLDERS = 6;

/** "Up - Dansk dub + Dansk subs" → the title and the edition. The name is what a card and a screen list show; the
 *  edition is the one quiet fact the line can carry. */
export function splitTitle(title: string): { name: string; edition: string | null } {
  const at = title.indexOf(" - ");
  return at < 0 ? { name: title, edition: null } : { name: title.slice(0, at), edition: title.slice(at + 3) };
}

/** The `film` object of a file, read as the contract describes it. Null for a server that says nothing, and for an
 *  answer whose shape is not the one agreed on: a film must not be named by a field that is not there. */
export function filmInfo(file: Film): FilmInfo | null {
  const raw = file.film as unknown;
  if (!raw || typeof raw !== "object") return null;
  const f = raw as Record<string, unknown>;
  if (typeof f.key !== "string" || !f.key) return null;
  const said = f.series;
  const series = said && typeof said === "object" ? (said as Record<string, unknown>) : null;
  const ref = series && typeof series.id === "string" && series.id ? {
    id: series.id,
    name: typeof series.name === "string" && series.name ? series.name : series.id,
    order: typeof series.order === "number" && Number.isFinite(series.order) ? series.order : null,
  } : null;
  return {
    key: f.key,
    name: typeof f.name === "string" ? f.name : "",
    year: typeof f.year === "number" && Number.isFinite(f.year) ? f.year : null,
    edition: typeof f.edition === "string" && f.edition ? f.edition : null,
    series: ref as FilmSeriesRef | null,
  };
}

/** The words that tell one file of a film from another: the server's `edition`, and what the file name says when it
 *  does not. These are what a *Version* list offers, in the editions' own words. */
export function editionWords(file: Film): string {
  const edition = filmInfo(file)?.edition;
  if (edition) return edition;
  return splitTitle(file.title).edition ?? file.title;
}

/** "…- Dansk subs", "…- Multi Sub", "…_subs": the word an edition carries when the file brings its own subtitles. */
const SUBTITLES = /(?:^|[^a-z])(subs?|subtitles?|subbed|undertekster)(?:$|[^a-z])/i;

/** Whether this file is the edition with subtitles — the one the page plays when the owner has watched neither. */
export function hasSubtitles(file: Film): boolean {
  return SUBTITLES.test(filmInfo(file)?.edition ?? "") || SUBTITLES.test(file.title);
}

/** The folders, biggest first: the order the pills and the shelves are fixed by. */
export function byCountDesc<T extends { count: number }>(list: T[]): T[] {
  return [...list].sort((a, b) => b.count - a.count);
}

/** Films in title order, "2" before "10", as the folders have always read. */
export function byTitle<T extends { title: string }>(list: T[]): T[] {
  return [...list].sort((a, b) => a.title.localeCompare(b.title, undefined, { numeric: true }));
}

/** Newest first; a film with no date on the server lands behind every dated one. */
export function byAdded(list: Film[]): Film[] {
  return [...list].sort((a, b) => (b.created_at ?? "").localeCompare(a.created_at ?? ""));
}

/**
 * The file of a film that plays: the one watched last, else the edition with subtitles, else the first by name.
 * `watched` is when a file was last opened (state/media.ts `watchedAt`), and is handed in so this reads without the
 * player: a film nobody started has nothing watched.
 */
export function pickFile(files: Film[], watched: (file: Film) => number = () => 0): Film {
  const ordered = byTitle(files);
  const seen = ordered.filter((f) => watched(f) > 0);
  if (seen.length) return seen.reduce((best, f) => (watched(f) > watched(best) ? f : best));
  return ordered.find(hasSubtitles) ?? ordered[0]!;
}

/**
 * The films the library holds, one entry per film (TC-C087): files that carry the same `film.key` are one film, and a
 * file the server said nothing about is a film of one. `watched` tells which edition the owner was last in, which is
 * the one the card plays; a film's date is its newest file's, so a fresh edition lands in "Recently added".
 */
export function groupFilms(files: Film[], watched: (file: Film) => number = () => 0): Group[] {
  const keys = new Map<string, Film[]>();
  for (const file of files) {
    const key = filmInfo(file)?.key ?? file.id;
    keys.set(key, [...(keys.get(key) ?? []), file]);
  }
  const groups: Group[] = [];
  for (const [key, held] of keys) {
    const files = held.filter((f, i) => held.findIndex((x) => x.id === f.id) === i);
    const file = pickFile(files, watched);
    const said = files.map(filmInfo).find((i): i is FilmInfo => i !== null);
    const newest = files.reduce((a, b) => ((b.created_at ?? "") > (a.created_at ?? "") ? b : a));
    groups.push({
      ...file,
      id: file.id,
      key,
      name: said?.name || splitTitle(file.title).name,
      year: said?.year ?? null,
      series: said?.series ?? null,
      file,
      editions: [file, ...byTitle(files.filter((f) => f.id !== file.id))],
      plain: !said,
      created_at: newest.created_at,
    });
  }
  return groups;
}

/** A film as a card reads it. The page hands groups, and anything else — an older server's list, a film the grouping
 *  never saw — is a film of one file that reads exactly as it did before the `film` object. */
export function asGroup(film: Film): Group {
  const group = film as Group;
  if (group.file) return group;
  const said = filmInfo(film);
  return {
    ...film,
    key: said?.key ?? film.id,
    name: said?.name || splitTitle(film.title).name,
    year: said?.year ?? null,
    series: said?.series ?? null,
    file: film,
    editions: [film],
    plain: !said,
  };
}

/** Whether a film is the card it was: the same name, the same file playing, the same editions. A card built again on
 *  every tick of the progress is a card whose open menu and pressed television button are gone. */
function sameGroup(a: Group, b: Group): boolean {
  return a.key === b.key
    && a.title === b.title
    && a.name === b.name
    && a.year === b.year
    && a.series?.id === b.series?.id
    && a.created_at === b.created_at
    && a.duration_ms === b.duration_ms
    && a.poster_url === b.poster_url
    && a.file.id === b.file.id
    && a.editions.length === b.editions.length
    && a.editions.every((f, i) => f.id === b.editions[i]?.id);
}

/** The films as they were while nothing of theirs changed: the same object for the same film, so a `For` keeps the
 *  card standing when another film's edition starts playing. */
export function stableGroups(previous: Group[], next: Group[]): Group[] {
  const had = new Map(previous.map((g) => [g.key, g]));
  return next.map((g) => {
    const was = had.get(g.key);
    return was && sameGroup(was, g) ? was : g;
  });
}

/** The films behind these files, once each, in the order the files came: what a watched list becomes when the owner
 *  has two editions open. */
export function groupOf(files: Film[], groups: Group[]): Group[] {
  const byFile = new Map<string, Group>();
  for (const group of groups) for (const file of group.editions) if (!byFile.has(file.id)) byFile.set(file.id, group);
  const seen = new Set<string>();
  const out: Group[] = [];
  for (const file of files) {
    const group = byFile.get(file.id);
    if (!group || seen.has(group.key)) continue;
    seen.add(group.key);
    out.push(group);
  }
  return out;
}

/** The folders with their films as the page shows them: a film stands in the folder of the file that plays, in that
 *  folder's own order, so it is named once however many folders hold its editions. */
export function groupFolders(folders: Folder[], groups: Group[]): Folder<Group>[] {
  const byFile = new Map(groups.map((g) => [g.file.id, g]));
  const placed = new Set<string>();
  return folders.map((folder) => {
    const films: Group[] = [];
    for (const file of folder.films) {
      const group = byFile.get(file.id);
      if (!group || placed.has(group.key)) continue;
      placed.add(group.key);
      films.push(group);
    }
    return { ...folder, films };
  });
}

/** A series' films: in their places, and the ones without a place after them, oldest year first and then by name. */
export function byPlace(films: Group[]): Group[] {
  return [...films].sort((a, b) => {
    const pa = a.series?.order ?? null;
    const pb = b.series?.order ?? null;
    if (pa !== null && pb !== null && pa !== pb) return pa - pb;
    if (pa === null && pb !== null) return 1;
    if (pb === null && pa !== null) return -1;
    const ay = a.year ?? Number.MAX_SAFE_INTEGER;
    const by = b.year ?? Number.MAX_SAFE_INTEGER;
    return ay !== by ? ay - by : a.name.localeCompare(b.name, undefined, { numeric: true });
  });
}

/**
 * The shelves the library is made of, one per series (TC-C087): only a series with a film here has one, the name is
 * the server's own words, and the order is the server's list. A series nothing lists comes last, by name.
 */
export function seriesShelves(groups: Group[], listed: MediaSeries[]): Series[] {
  const held = new Map<string, Group[]>();
  for (const group of groups) {
    const id = group.series?.id;
    if (!id) continue;
    held.set(id, [...(held.get(id) ?? []), group]);
  }
  const words = new Map(listed.map((s) => [s.id, s.name]));
  const place = new Map(listed.map((s, i) => [s.id, i]));
  const shelves: Series[] = [];
  for (const [id, films] of held) {
    const named = films.find((f) => f.series?.id === id)?.series;
    shelves.push({ id, name: words.get(id) ?? named?.name ?? id, films: byPlace(films) });
  }
  return shelves.sort((a, b) => {
    const pa = place.get(a.id);
    const pb = place.get(b.id);
    if (pa !== undefined && pb !== undefined) return pa - pb;
    if (pa !== undefined) return -1;
    if (pb !== undefined) return 1;
    return a.name.localeCompare(b.name, undefined, { numeric: true });
  });
}

/** The band: All, then the series as the server lists them, then the folders, biggest first. */
export function pillsWithSeries(
  series: { id: string; name: string }[],
  folders: { id: string; title: string }[],
  allWord: string,
): { id: string; title: string }[] {
  return [
    { id: ALL, title: allWord },
    ...series.map((s) => ({ id: seriesPill(s.id), title: s.name })),
    ...folders.map((f) => ({ id: f.id, title: f.title })),
  ];
}

/** Everything the search reads about a film: its clean name, its series' name and the title of every file of it. A
 *  plain file from an older server has nothing else, which is all the search read before. */
export function haystack(film: Film): string {
  const group = film as Group;
  const words = [film.title, group.name, group.series?.name, ...(group.editions ?? []).map((f) => f.title)];
  return words.filter((w): w is string => typeof w === "string" && w.length > 0).join(" · ").toLowerCase();
}

/** The film the page opens with: the most recently watched unfinished one, else the newest film, else none.
 *  `watched` is the started-and-unfinished list, newest first (state/media.ts `continueItems`). */
export function heroOf(watched: Film[], library: Film[]): Film | null {
  return watched[0] ?? byAdded(library)[0] ?? null;
}

/** The "Recently added" shelf: the 12 newest, and only when the library has more than 12. */
export function recentlyOf(library: Film[], limit = RECENT_LIMIT): Film[] {
  return library.length > limit ? byAdded(library).slice(0, limit) : [];
}

/** "Continue watching": what is started besides the film the hero already shows. */
export function continueShelf(watched: Film[], hero: Film | null): Film[] {
  return hero ? watched.filter((f) => f.id !== hero.id) : watched;
}

/** The pills: All first, then one per folder as the server names it. Only the two fields a pill needs are read, so the
 *  server's own album list is enough — the films are not asked for to name a folder. */
export function pillsOf<T extends { id: string; title: string }>(folders: T[], allWord: string): { id: string; title: string }[] {
  return [{ id: ALL, title: allWord }, ...folders.map((f) => ({ id: f.id, title: f.title }))];
}

/** The folders the page shows: the pill's own when one is chosen, then the search over their films. */
export function shownFolders<T extends Film>(folders: Folder<T>[], query: string, pill: string): Folder<T>[] {
  const picked = pill === ALL ? folders : folders.filter((f) => f.id === pill);
  const q = query.trim().toLowerCase();
  if (!q) return picked;
  return picked
    .map((f) => ({ ...f, films: f.films.filter((film) => haystack(film).includes(q)) }))
    .filter((f) => f.films.length > 0);
}

/** The series the page shows: the pill's own when one names a series, every one under All and none under a folder,
 *  and the search narrowed the same way a folder's films are (the series' own server name counts too). */
export function shownSeries(series: Series[], query: string, pill: string): Series[] {
  const picked = isSeriesPill(pill)
    ? series.filter((s) => s.id === seriesIdOf(pill))
    : pill === ALL
      ? series
      : [];
  const q = query.trim().toLowerCase();
  if (!q) return picked;
  return picked
    .map((s) => ({
      ...s,
      films: s.name.toLowerCase().includes(q) ? s.films : s.films.filter((film) => haystack(film).includes(q)),
    }))
    .filter((s) => s.films.length > 0);
}

/** Folders without any film a series shelf is already showing: during a search on All, every film is found once. */
export function omitShown<T extends Film>(folders: Folder<T>[], series: Series[]): Folder<T>[] {
  const shown = new Set<string>();
  for (const s of series) for (const f of s.films) shown.add(f.key);
  if (!shown.size) return folders;
  return folders
    .map((folder) => ({
      ...folder,
      films: folder.films.filter((f) => !shown.has(asGroup(f).key)),
    }))
    .filter((folder) => folder.films.length > 0);
}

/** What a folder's read leaves on the page: its films when it answered, and what was already there when it did not —
 *  a read that failed on a refresh is not the shelf going away. `null` is the failure. */
export function lands<T>(next: T[] | null, had: T[] | undefined): T[] {
  return next ?? had ?? [];
}

/**
 * How a shelf or a band is moved by hand: gliding, or landing where it is told (Reduce Motion). The page's own moves
 * are written in JS, so the CSS answer to the setting cannot reach them — this reads the same setting.
 */
export function calmScroll(): ScrollBehavior {
  try {
    return window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth";
  } catch {
    return "smooth";
  }
}
