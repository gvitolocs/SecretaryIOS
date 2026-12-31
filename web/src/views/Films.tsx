import { A, useNavigate, useParams } from "@solidjs/router";
import { createEffect, createMemo, createResource, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { mediaApi, type MediaAlbum } from "../api/player";
import { BackIcon, SearchIcon } from "../components/Icons";
import { useWide } from "../components/page";
import { FilmCard, playFilm } from "../components/theater/FilmCard";
import { TheaterHero } from "../components/theater/TheaterHero";
import { TheaterPills, chosenPill, choosePill } from "../components/theater/TheaterPills";
import { TheaterShelf } from "../components/theater/TheaterShelf";
import {
  ALL,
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

/** A shelf of the page: a folder's films, or the placeholders while they are still coming in. */
interface Shelf extends Folder {
  pending: boolean;
}

export { splitTitle } from "../components/theater/theaterRules";

function FilmSkeletons(props: { count: number }) {
  return (
    <For each={Array.from({ length: props.count }, (_, i) => i)}>
      {() => (
        <div class="film-card tv-skeleton" aria-hidden="true">
          <span class="tv-skeleton__poster" />
          <span class="tv-skeleton__line" />
          <span class="tv-skeleton__line tv-skeleton__line--short" />
        </div>
      )}
    </For>
  );
}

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
  const shelves = createMemo<Shelf[]>(() =>
    shownFolders(library(), query(), pill())
      .filter((f) => f.films.length > 0 || files()[f.id] === undefined)
      .map((f) => ({ ...f, pending: files()[f.id] === undefined })),
  );
  const loading = () => !read();
  /** A folder keeps its id when another one's films land, so the ids are what the rows are built from. */
  const shelfIds = createMemo(() => shelves().map((f) => f.id));
  const shelfOf = (id: string) => shelves().find((f) => f.id === id);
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
            jumps. A `For` keeps a row by the item it was built from, and a folder is a new object whenever another
            folder's films land, so the rows are held by the folder ids: those are what stay the same. */}
        <Show when={ordered().length > 0} fallback={<Show when={loading()}><FilmRowSkeletons count={wide() ? 6 : 2} /></Show>}>
          <Show when={goOn().length > 0}>
            <TheaterShelf id="continue" title={t("films.continue")} count={goOn().length} wide={wide()}>
              <For each={goOn()}>{(film) => <FilmCard film={film} album={albumOf().get(film.id)} remaining />}</For>
            </TheaterShelf>
          </Show>
          <Show when={recent().length > 0}>
            <TheaterShelf id="recent" title={t("films.recently")} count={recent().length} wide={wide()}>
              <For each={recent()}>{(film) => <FilmCard film={film} album={albumOf().get(film.id)} />}</For>
            </TheaterShelf>
          </Show>
          <For each={shelfIds()}>{(id) => (
            <Show when={shelfOf(id)}>{(folder) => (
              <TheaterShelf
                id={id}
                title={folder().title}
                count={folder().films.length}
                wide={wide()}
                layout={grid() && pill() === id ? "grid" : "row"}
                action={folder().pending || searching() ? undefined : { label: t("films.seeAll"), run: () => seeAll(id) }}
              >
                <Show when={folder().pending} fallback={<For each={folder().films}>{(film) => <FilmCard film={film} album={id} />}</For>}>
                  <FilmSkeletons count={6} />
                </Show>
              </TheaterShelf>
            )}</Show>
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

/** The shape of the shelves while the first folder is still on its way: never a page that jumps when it lands. */
function FilmRowSkeletons(props: { count: number }) {
  return (
    <div class="tv-shelf" aria-hidden="true">
      <span class="tv-shelf__line" />
      <div class="tv-shelf__row">
        <FilmSkeletons count={props.count} />
      </div>
    </div>
  );
}
