import type { MediaItem } from "../../api/player";

// The Theater's rules (views/Films.tsx, components/theater/*) as pure functions over what the server answered: which
// film the page opens with, which shelves exist and in what order, which films a pill and the search leave standing.
// Words and pixels live in the components, so these read without a DOM — except `calmScroll`, which asks the device.

/** A film as the media server answers it: the player's fields plus the one "Recently added" reads. */
export interface Film extends MediaItem {
  /** RFC 3339, the day the file came in (the server's `added_at`); absent when the answer does not say. */
  created_at?: string;
}

/** One film folder as the server names it, with its films. */
export interface Folder {
  id: string;
  title: string;
  films: Film[];
}

/** One row of the page: a shelf's name, the films in it, and what its own *See all* does. */
export interface Shelf {
  id: string;
  title: string;
  films: Film[];
  /** The films are still on their way: the row shows the shapes of its cards. */
  pending: boolean;
  /** A row that runs sideways, or the same films read as a grid — what a *See all* opens. */
  layout: "row" | "grid";
  /** *See all*, and where it leads. A shelf that has nothing to widen to has none. */
  action?: { label: string; run: () => void } | null;
}

/** The pill that shows every folder. */
export const ALL = "all";

/** The ids of the two shelves the page has for the films themselves, not for a folder. */
export const CONTINUE = "continue";
export const RECENT = "recent";

/** How many films the "Recently added" shelf holds, and the least the library must have to earn the shelf. */
export const RECENT_LIMIT = 12;

/** "Up - Dansk dub + Dansk subs" → the title and the edition. The name is what a card and a screen list show; the
 *  edition is the one quiet fact the line can carry. */
export function splitTitle(title: string): { name: string; edition: string | null } {
  const at = title.indexOf(" - ");
  return at < 0 ? { name: title, edition: null } : { name: title.slice(0, at), edition: title.slice(at + 3) };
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

/** The film to open with: the most recently watched unfinished one, else the newest film, else none.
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

/** The folders the page shows: the pill's own when one is chosen, then the search over their titles. */
export function shownFolders(folders: Folder[], query: string, pill: string): Folder[] {
  const picked = pill === ALL ? folders : folders.filter((f) => f.id === pill);
  const q = query.trim().toLowerCase();
  if (!q) return picked;
  return picked
    .map((f) => ({ ...f, films: f.films.filter((film) => film.title.toLowerCase().includes(q)) }))
    .filter((f) => f.films.length > 0);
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
