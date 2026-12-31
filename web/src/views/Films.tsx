import { A, useNavigate, useParams } from "@solidjs/router";
import { createEffect, createMemo, createResource, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { mediaApi, type MediaAlbum } from "../api/player";
import { BackIcon, SearchIcon } from "../components/Icons";
import { useWide } from "../components/page";
import { playFilm } from "../components/theater/FilmCard";
import { ShelfRow, FilmRowSkeletons } from "../components/theater/ShelfRow";
import { TheaterHero } from "../components/theater/TheaterHero";
import { TheaterPills, chosenPill, choosePill } from "../components/theater/TheaterPills";
import {
  ALL,
  CONTINUE,
  RECENT,
  byCountDesc,
  byTitle,
  continueShelf,
  heroOf,
  lands,
  pillsOf,
  recentlyOf,
  shownFolders,
  type Film,
  type Folder,
  type Shelf,
} from "../components/theater/theaterRules";
import { t } from "../i18n";
import { continueItems, media, ready, syncProgress } from "../state/media";
import { MiniPlayer, Player, Poster } from "./Media";
import "../styles/films.css";

// The Theater (/films, a Plugins card; owner, 2026-10-26; the look and the always findable "Play on TV" of TC-C072):
// the film folders on the server (`scope=films`), apart from the Gallery (phone backups) and the Drive (the archive).
// One page for a phone and a wide window: the film to go on with at the top, the folders as pills under it, and the
// shelves in the order the folders are named — biggest first — each one appearing as its films come in. The rules of
// which film and which shelves live in components/theater/theaterRules.ts; the pieces in components/theater/*.
// The iPhone's screen is ios/Secretary/Features/Media/FilmsView.swift.

export { splitTitle } from "../components/theater/theaterRules";

export default function FilmsView() {
  const measured = useWide();
  const wide = measured.wide;
  const [query, setQuery] = createSignal("");
  const [albums, { refetch }] = createResource(() => mediaApi.filmFolders());
  // Every folder is read at the same time, and each shelf is filled when its own answer comes in.
  const [files, setFiles] = createSignal<Record<string, Film[]>>({});
  const [read, setRead] = createSignal(false);
  // A shelf's "See all" is this page with that folder's pill chosen and its films in a grid.
  const [grid, setGrid] = createSignal(false);
  onMount(() => {
    void ready();
    void syncProgress();
    // The app coming back to the front reads the library again — the same moment `api/screens.ts` re-reads the screens.
    const onWake = () => {
      if (document.visibilityState === "visible") void refetch();
    };
    document.addEventListener("visibilitychange", onWake);
    onCleanup(() => document.removeEventListener("visibilitychange", onWake));
  });

  const ordered = createMemo(() => byCountDesc(albums() ?? []));
  const pill = createMemo(() => (chosenPill() === ALL || ordered().some((a) => a.id === chosenPill()) ? chosenPill() : ALL));

  async function readFolders(list: MediaAlbum[]): Promise<void> {
    let left = list.length;
    const settle = () => {
      if (--left === 0) setRead(true);
    };
    await Promise.all(
      list.map(async (album) => {
        try {
          const films = (await mediaApi.filmsIn(album.id)) as Film[];
          setFiles((prev) => ({ ...prev, [album.id]: byTitle(films) }));
        } catch {
          setFiles((prev) => ({ ...prev, [album.id]: lands(null, prev[album.id]) }));
        } finally {
          settle();
        }
      }),
    );
  }

  createEffect(() => {
    const list = ordered();
    if (albums.error) return setRead(true);
    if (!list.length) {
      if (!albums.loading) setRead(true);
      return;
    }
    void readFolders(list);
  });

  const library = createMemo<Folder[]>(() => ordered().map((a) => ({ id: a.id, title: a.title, films: files()[a.id] ?? [] })));
  const allFilms = createMemo(() => {
    const seen = new Set<string>();
    return library().flatMap((f) => f.films).filter((film) => !seen.has(film.id) && !!seen.add(film.id));
  });
  /** The folder a film is in: the album a screen should stay inside when it plays it. */
  const albumOf = createMemo(() => {
    const byId = new Map<string, string>();
    for (const folder of library()) for (const film of folder.films) if (!byId.has(film.id)) byId.set(film.id, folder.id);
    return byId;
  });

  const searching = () => query().trim().length > 0;
  const started = createMemo(() => (searching() ? [] : continueItems(allFilms())));
  const hero = createMemo(() => heroOf(started(), allFilms()));
  const recent = createMemo(() => (searching() ? [] : recentlyOf(allFilms())));
  const goOn = createMemo(() => continueShelf(started(), hero()));
  /** A folder keeps its id when another one's films land, so the ids are what the rows are built from. */
  const folderShelves = createMemo<Shelf[]>(() =>
    shownFolders(library(), query(), pill())
      .filter((f) => f.films.length > 0 || files()[f.id] === undefined)
      .map((f) => ({
        ...f,
        pending: files()[f.id] === undefined,
        layout: grid() && pill() === f.id ? "grid" : "row",
        // A shelf of its own has no way to widen to: a searched page is narrowed already, and a folder that has not
        // answered has nothing to see all of.
        action:
          files()[f.id] === undefined || searching()
            ? null
            : { label: t("films.seeAll"), run: () => seeAll(f.id) },
      })),
  );
  /** The rows of the page, in their order: what to go on with, what came in, then the folders. */
  const shelves = createMemo<Shelf[]>(() => [
    ...(goOn().length ? [{ id: CONTINUE, title: t("films.continue"), films: goOn(), pending: false, layout: "row" as const }] : []),
    ...(recent().length ? [{ id: RECENT, title: t("films.recently"), films: recent(), pending: false, layout: "row" as const }] : []),
    ...folderShelves(),
  ]);
  const shelfIds = createMemo(() => shelves().map((s) => s.id));
  const shelfOf = (id: string) => shelves().find((s) => s.id === id);
  const loading = () => !read();
  const empty = () => read() && !allFilms().length;
  /** The library the player may name a cast for, which is this page's and not the queue's: a Drive file or a phone
   *  backup playing here is not a film, so the player is handed no folder to name and shows no wrong one. */
  const playedFilm = createMemo(() => albumOf().get(media.current()?.id ?? ""));
  const filmCount = () => allFilms().length;

  /** The chosen pill filters the page and leaves the grid again; *See all* puts the page back on that folder. */
  const seeAll = (id: string) => {
    choosePill(id);
    setGrid(true);
  };

  // `/films/play/<id>` (a film Lucina found): play it once the folders are in, then stay on /films.
  const params = useParams<{ id?: string }>();
  const navigate = useNavigate();
  createEffect(() => {
    const id = params.id;
    if (!id || loading()) return;
    navigate("/films", { replace: true });
    const film = allFilms().find((f) => f.id === id);
    if (film) playFilm(film);
  });

  const searchField = () => (
    <label class="media-search films-search">
      <SearchIcon />
      <input
        type="search"
        class={wide() ? "pg-input" : undefined}
        placeholder={t("films.search")}
        aria-label={t("films.search")}
        value={query()}
        onInput={(e) => setQuery(e.currentTarget.value)}
      />
    </label>
  );

  return (
    <div ref={measured.track} class={wide() ? "tv tv--wide" : "tv"} aria-busy={loading()}>
      {/* Behind the page's top, the hero's own picture again, blurred and dark. */}
      <Show when={hero()}>{(film) => (
        <span class="tv-glow" aria-hidden="true">
          <Poster url={film().poster_url} kind="video" class="tv-glow__img" />
        </span>
      )}</Show>

      <header class="tv-head">
        <A href="/plugins" class="media-back">
          <BackIcon /> {t("media.back")}
        </A>
        {/* The phone title carries the id the desktop app's own rule steps aside (styles/embedded.css); a wide page is
            named by its own header, as every wide page is, so it keeps its title there too. */}
        <h1 id={wide() ? undefined : "films-title"} class="tv-title">
          {t("films.title")}
        </h1>
        <Show when={filmCount() > 0}>
          <p class="tv-count">{t("films.count", { count: filmCount() })}</p>
        </Show>
        {searchField()}
      </header>

      <Show when={albums.error}>
        <p class="tv-error" role="alert">
          {String(albums.error?.message ?? albums.error)}
          <button type="button" class="tv-pill" onClick={() => void refetch()}>
            {t("common.tryAgain")}
          </button>
        </p>
      </Show>

      <Show when={hero()} fallback={<Show when={loading()}><div class="tv-hero-skeleton" aria-hidden="true" /></Show>}>
        {(film) => <TheaterHero film={film()} album={albumOf().get(film().id)} />}
      </Show>

      {/* The pills and the shelves are one box: a sticky band needs room to slide in, which a row of its own in the
          page's grid does not give it. */}
      <div class="tv-body">
        {/* The folders are named as soon as the album list is in, so the band is there before its films are. */}
        <Show when={ordered().length > 0}>
          <TheaterPills pills={pillsOf(ordered(), t("films.all"))} label={t("films.filter")} onPick={() => setGrid(false)} />
        </Show>

        <Show when={empty() && !albums.error}>
          <div class="tv-empty">
            <p class="tv-empty__title">{t("films.empty")}</p>
            <p class="media-muted">{t("films.emptyDetail")}</p>
          </div>
        </Show>

        {/* Every folder has its row as soon as it is named, so a shelf arriving is a row filling in — not a page that
            jumps. A `For` keeps a row by the item it was built from, so the rows are held by the shelf ids: those are
            what stay the same when a folder's films land. The row reads its shelf inside itself, so it is never built
            again under the owner's finger. */}
        <Show when={ordered().length > 0} fallback={<Show when={loading()}><FilmRowSkeletons count={wide() ? 6 : 2} /></Show>}>
          <For each={shelfIds()}>{(id) => (
            <ShelfRow
              shelf={() => shelfOf(id)}
              wide={wide}
              albumOf={id === CONTINUE || id === RECENT ? (film) => albumOf().get(film.id) : undefined}
              remaining={id === CONTINUE}
            />
          )}</For>
        </Show>
      </div>

      <MiniPlayer />
      <Show when={media.open() && media.current()}>
        <Player album={playedFilm()} scope={playedFilm() ? "films" : undefined} />
      </Show>
    </div>
  );
}
