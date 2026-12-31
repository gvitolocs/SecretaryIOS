import { A, useNavigate, useParams } from "@solidjs/router";
import { createEffect, createMemo, createResource, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { mediaApi, type MediaAlbum } from "../api/player";
import { BackIcon, SearchIcon } from "../components/Icons";
import { useWide } from "../components/page";
import { playFilm } from "../components/theater/FilmCard";
import { FilmRowSkeletons, ShelfRow } from "../components/theater/ShelfRow";
import { TheaterHero } from "../components/theater/TheaterHero";
import { TheaterPills, chosenPill, choosePill } from "../components/theater/TheaterPills";
import {
  ALL,
  CONTINUE,
  RECENT,
  byCountDesc,
  byTitle,
  continueShelf,
  groupFilms,
  groupFolders,
  groupOf,
  heroOf,
  isSeriesPill,
  lands,
  omitShown,
  pillsWithSeries,
  recentlyOf,
  seriesIdOf,
  seriesPill,
  seriesShelves,
  shownFolders,
  shownSeries,
  stableGroups,
  type Film,
  type Folder,
  type Group,
  type Series,
  type Shelf,
} from "../components/theater/theaterRules";
import { t } from "../i18n";
import { continueItems, media, ready, syncProgress, watchedAt } from "../state/media";
import { MiniPlayer, Player, Poster } from "./Media";
import "../styles/films.css";

// The Theater (/films, a Plugins card; owner, 2026-10-26; the look and the always findable "Play on TV" of TC-C072):
// the film folders on the server (`scope=films`), apart from the Gallery (phone backups) and the Drive (the archive).
// One page for a phone and a wide window: the film to go on with at the top, the folders as pills under it, and the
// shelves in the order the folders are named — biggest first — each one appearing as its films come in. The rules of
// which film and which shelves live in components/theater/theaterRules.ts; the pieces in components/theater/*.
// TC-C087: a card is a film and not a file — the server's `film.key` tells which files are one film — and a series
// gets its own shelf on All, its own pill, and its own address at /films/series/<id>.
// The iPhone's screen is ios/Secretary/Features/Media/FilmsView.swift.

export { splitTitle } from "../components/theater/theaterRules";

export default function FilmsView() {
  const measured = useWide();
  const wide = measured.wide;
  // `/films/series/<id>` is this page with one series open, as `/films/play/<id>` is this page playing one film.
  const params = useParams<{ id?: string; series?: string }>();
  const navigate = useNavigate();
  const openSeries = () => params.series ?? null;
  const [query, setQuery] = createSignal("");
  const [albums, { refetch }] = createResource(() => mediaApi.filmFolders());
  // The series, from their own route: a server that has none answers with nothing, and the page is the page it was.
  const [series, { refetch: refetchSeries }] = createResource(() => mediaApi.filmSeries());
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
      if (document.visibilityState === "visible") {
        void refetch();
        void refetchSeries();
      }
    };
    document.addEventListener("visibilitychange", onWake);
    onCleanup(() => document.removeEventListener("visibilitychange", onWake));
  });

  const ordered = createMemo(() => byCountDesc(albums() ?? []));
  const searching = () => query().trim().length > 0;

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
  const allFiles = createMemo(() => {
    const seen = new Set<string>();
    return library().flatMap((f) => f.films).filter((film) => !seen.has(film.id) && !!seen.add(film.id));
  });
  /** The films the library holds: every file that shares a `film.key` read as one card, playing the file it would
   *  play. A film keeps the object it had while nothing of its own changed, so a tick of the progress does not build
   *  its card again. */
  const groups = createMemo<Group[]>(
    (previous) => stableGroups(previous ?? [], groupFilms(allFiles(), watchedAt)),
    [],
  );
  /** The folders as the page shows them: their films, not their files. */
  const cards = createMemo(() => groupFolders(library(), groups()));
  /** The folder a film is in: the album a screen should stay inside when it plays it. Every file of a film is named,
   *  so an edition the card does not play still knows where the page found it. */
  const albumOf = createMemo(() => {
    const byId = new Map<string, string>();
    for (const folder of library()) for (const film of folder.films) if (!byId.has(film.id)) byId.set(film.id, folder.id);
    return byId;
  });

  const started = createMemo(() => (searching() ? [] : groupOf(continueItems(allFiles()), groups())));
  const hero = createMemo(() => heroOf(started(), groups()));
  /** The series the library holds, in the order the server lists them; a pill names one of these. */
  const shelves = createMemo<Series[]>(() => seriesShelves(groups(), series() ?? []));
  const listed = createMemo<{ id: string; name: string }[]>(() =>
    read() ? shelves() : (series() ?? []).length ? series()! : shelves(),
  );
  /** What the page filters by: the series the address names, else the pill the owner last chose. */
  const pill = createMemo(() => {
    const open = openSeries();
    if (open) return seriesPill(open);
    const chosen = chosenPill();
    if (chosen === ALL) return ALL;
    if (isSeriesPill(chosen)) return shelves().some((s) => s.id === seriesIdOf(chosen)) ? chosen : ALL;
    return ordered().some((a) => a.id === chosen) ? chosen : ALL;
  });
  const recent = createMemo(() => (searching() || pill() !== ALL ? [] : recentlyOf(groups())));
  const goOn = createMemo(() => (pill() !== ALL ? [] : continueShelf(started(), hero())));
  const matchingSeries = createMemo<Series[]>(() => shownSeries(shelves(), query(), pill()));
  /** A series opened at its own address is a grid with each film's place on it, as a folder's *See all* is. */
  const seriesRows = createMemo<Shelf[]>(() =>
    matchingSeries().map((s) => ({
      id: `series-${s.id}`,
      title: s.name,
      films: s.films,
      pending: false,
      kind: "series" as const,
      layout: openSeries() ? ("grid" as const) : ("row" as const),
      places: !!openSeries(),
      countLabel: openSeries() ? t("films.count", { count: s.films.length }) : undefined,
      action: openSeries() || searching() ? null : { label: t("films.seeAll"), run: () => navigate(`/films/series/${encodeURIComponent(s.id)}`) },
    })),
  );
  /** A folder keeps its id when another one's films land, so the ids are what the rows are built from. During a search
   *  on All, films already shown in a matching series shelf are not repeated in their folder, so a film is found once. */
  const folderRows = createMemo<Shelf[]>(() => {
    const picked = shownFolders(cards(), query(), pill());
    const visible = searching() ? omitShown(picked, matchingSeries()) : picked;
    return visible
      .filter((f) => f.films.length > 0 || files()[f.id] === undefined)
      .map((f) => ({
        ...f,
        kind: "folder" as const,
        pending: files()[f.id] === undefined,
        layout: grid() && pill() === f.id ? "grid" : "row",
        // A shelf of its own has no way to widen to: a searched page is narrowed already, and a folder that has not
        // answered has nothing to see all of.
        action:
          files()[f.id] === undefined || searching()
            ? null
            : { label: t("films.seeAll"), run: () => seeAll(f.id) },
      }));
  });
  /** The rows of the page, in their order: what to go on with, what came in, the series, then the folders. */
  const rows = createMemo<Shelf[]>(() => [
    ...(goOn().length ? [{ id: CONTINUE, title: t("films.continue"), films: goOn(), pending: false, layout: "row" as const, kind: "goon" as const }] : []),
    ...(recent().length ? [{ id: RECENT, title: t("films.recently"), films: recent(), pending: false, layout: "row" as const, kind: "recent" as const }] : []),
    ...seriesRows(),
    ...folderRows(),
  ]);
  const shelfIds = createMemo(() => rows().map((s) => s.id));
  const shelfOf = (id: string) => rows().find((s) => s.id === id);
  const loading = () => !read();
  const empty = () => read() && !groups().length;
  /** The library the player may name a cast for, which is this page's and not the queue's: a Drive file or a phone
   *  backup playing here is not a film, so the player is handed no folder to name and shows no wrong one. */
  const playedFilm = createMemo(() => albumOf().get(media.current()?.id ?? ""));
  const filmCount = () => groups().length;

  /** The chosen pill filters the page and leaves the grid and any series' address; *See all* puts the page back on
   *  that folder. */
  const seeAll = (id: string) => {
    choosePill(id);
    setGrid(true);
  };
  /** A pill pressed is the page's filter again, so the series address goes with it. */
  const leaveSeries = () => {
    setGrid(false);
    if (openSeries()) navigate("/films");
  };

  // `/films/play/<id>` (a film Lucina found): play it once the folders are in, then stay on /films. An edition that
  // is not the one the card plays is still the same film, and plays the file the card would.
  createEffect(() => {
    const id = params.id;
    if (!id || loading()) return;
    navigate("/films", { replace: true });
    const group = groups().find((g) => g.id === id || g.editions.some((f) => f.id === id));
    if (group) playFilm(group.file);
  });

  // An address that names no series of this library is no page: back to the shelves it came from.
  createEffect(() => {
    const open = openSeries();
    if (!open || loading()) return;
    if (!shelves().some((s) => s.id === open)) navigate("/films", { replace: true });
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
      <Show when={!openSeries() && hero()}>{(film) => (
        <span class="tv-glow" aria-hidden="true">
          <Poster url={film().poster_url} kind="video" class="tv-glow__img" />
        </span>
      )}</Show>

      <header class="tv-head">
        <Show
          when={openSeries()}
          fallback={
            <A href="/plugins" class="media-back">
              <BackIcon /> {t("media.back")}
            </A>
          }
        >
          <A href="/films" class="media-back">
            <BackIcon /> {t("films.title")}
          </A>
        </Show>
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

      <Show when={!openSeries()}>
        <Show when={hero()} fallback={<Show when={loading()}><div class="tv-hero-skeleton" aria-hidden="true" /></Show>}>
          {(film) => <TheaterHero film={film()} album={albumOf().get(film().id)} />}
        </Show>
      </Show>

      {/* The pills and the shelves are one box: a sticky band needs room to slide in, which a row of its own in the
          page's grid does not give it. */}
      <div class="tv-body">
        {/* The folders are named as soon as the album list is in, so the band is there before its films are. */}
        <Show when={ordered().length > 0}>
          <TheaterPills
            pills={pillsWithSeries(listed(), ordered(), t("films.all"))}
            label={t("films.filter")}
            active={pill()}
            onPick={leaveSeries}
          />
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
            again under the owner's finger. A folder's row names its own folder; rows across folders ask `albumOf`. */}
        <Show when={ordered().length > 0} fallback={<Show when={loading()}><FilmRowSkeletons count={wide() ? 6 : 2} /></Show>}>
          <For each={shelfIds()}>{(id) => (
            <ShelfRow
              shelf={() => shelfOf(id)}
              wide={wide}
              albumOf={(film) => albumOf().get(film.id)}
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
