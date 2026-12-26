import { A, useNavigate, useParams } from "@solidjs/router";
import { createEffect, createMemo, createResource, createSignal, For, onMount, Show } from "solid-js";
import { formatTime, mediaApi, type MediaItem } from "../api/player";
import { usePlayOnTv } from "../api/screens";
import { ContextMenu, menuMode } from "../components/ContextMenu";
import { BackIcon, CheckIcon, RepeatIcon, SearchIcon, TvIcon } from "../components/Icons";
import { Card, EmptyState, ErrorState, LoadingState, Page, PageGrid, PageHeader, useWide } from "../components/page";
import { t } from "../i18n";
import { continueItems, isFinished, media, playQueue, progressOf, ready, syncProgress } from "../state/media";
import { MiniPlayer, Player, Poster } from "./Media";
import "../styles/films.css";

// Films (/films, a Plugins card; owner, 2026-10-26): the film folders on the server
// (`scope=films`, "Film" and "Dansk film"), apart from the Gallery (phone backups) and the
// Drive (the archive). Continue watching comes first; a click plays from the saved minute.
// The iPhone's screen is ios/Secretary/Features/Media/FilmsView.swift.

interface Folder {
  id: string;
  title: string;
  films: MediaItem[];
}

/** The folders, biggest first, each with its films in title order. */
async function loadFolders(): Promise<Folder[]> {
  const albums = (await mediaApi.filmFolders()).sort((a, b) => b.count - a.count);
  const folders = await Promise.all(
    albums.map(async (album) => ({
      id: album.id,
      title: album.title,
      films: (await mediaApi.filmsIn(album.id)).sort((a, b) => a.title.localeCompare(b.title, undefined, { numeric: true })),
    })),
  );
  return folders.filter((f) => f.films.length > 0);
}

/** "Up - Dansk dub + Dansk subs" → the title and the edition. */
export function splitTitle(title: string): { name: string; edition: string | null } {
  const at = title.indexOf(" - ");
  return at < 0 ? { name: title, edition: null } : { name: title.slice(0, at), edition: title.slice(at + 3) };
}

/** One film at a time: the next file in a folder is another film, not a next episode. */
function playFilm(film: MediaItem, fromStart = false): void {
  void playQueue([film], 0, { fromStart });
  media.setOpen(true);
}

function FilmCard(props: { film: MediaItem; album?: string; remaining?: boolean }) {
  const progress = () => progressOf(props.film);
  const finished = () => isFinished(props.film);
  const name = () => splitTitle(props.film.title);
  // "Play on TV" (TC-C049): the film's id and its folder's id, never the file and never the album's title — a screen
  // keys its queue on this value, so every place the button lives must hand out the same one.
  const cast = usePlayOnTv(() => ({ kind: "video", item: props.film.id, scope: "films", album: props.album }));
  const detail = () => {
    const parts: string[] = [];
    const seconds = (props.film.duration_ms ?? 0) / 1000;
    const p = progress();
    if (props.remaining && p !== null && seconds > 0) parts.push(t("films.left", { time: formatTime(seconds * (1 - p)) }));
    else if (seconds > 0) parts.push(formatTime(seconds));
    const edition = name().edition;
    if (edition) parts.push(edition);
    return parts.join(" · ");
  };
  return (
    <div class="film-card" data-media-id={props.film.id}>
      <button type="button" class="film-card__play" onClick={() => playFilm(props.film)}>
        <span class="film-card__poster">
          <Poster url={props.film.poster_url} kind="video" class="film-card__image" />
          <Show when={progress() !== null}>
            <span class="film-card__progress" aria-hidden="true">
              <span style={{ width: `${Math.round((progress() ?? 0) * 100)}%` }} />
            </span>
          </Show>
          <Show when={finished()}>
            <span class="film-card__badge" role="img" aria-label={t("media.watched")}>
              <CheckIcon />
            </span>
          </Show>
        </span>
        <span class="film-card__title">{name().name}</span>
        <span class="film-card__detail">{detail()}</span>
      </button>
      <Show when={progress() !== null || finished()}>
        <button
          type="button"
          class="film-card__restart"
          aria-label={`${t("films.fromStart")}: ${props.film.title}`}
          title={t("films.fromStart")}
          onClick={() => playFilm(props.film, true)}
        >
          <RepeatIcon />
        </button>
      </Show>
      <Show when={cast.available()}>
        <div class="media-tools">
          <button
            type="button"
            class="media-text-btn"
            disabled={cast.disabled() || cast.busy()}
            aria-haspopup={cast.screens().length > 1 ? "menu" : undefined}
            aria-expanded={cast.screens().length > 1 ? cast.picking() : undefined}
            onClick={(e) => cast.press(e.currentTarget, menuMode(), name().name)}
          >
            <TvIcon /> {t("screens.cast")}
          </button>
          <ContextMenu request={cast.menu()} actions={cast.rows(t("screens.offline"), TvIcon)} label={t("screens.choose")} onClose={cast.close} />
        </div>
      </Show>
      {/* Outside the guard above: a `not_a_screen` press re-reads the list, and the line must outlive the row it answers. */}
      <Show when={cast.notice()}>{(notice) => <p class="media-muted">{t(notice().key, notice().params)}</p>}</Show>
    </div>
  );
}

export default function FilmsView() {
  const measured = useWide();
  const wide = measured.wide;
  const [query, setQuery] = createSignal("");
  const [folders, { refetch }] = createResource(loadFolders);
  onMount(() => {
    void ready();
    void syncProgress();
  });

  const allFilms = createMemo(() => {
    const seen = new Set<string>();
    return (folders() ?? []).flatMap((f) => f.films).filter((film) => !seen.has(film.id) && !!seen.add(film.id));
  });
  const shown = createMemo(() => {
    const q = query().trim().toLowerCase();
    const all = folders() ?? [];
    if (!q) return all;
    return all.map((f) => ({ ...f, films: f.films.filter((film) => film.title.toLowerCase().includes(q)) })).filter((f) => f.films.length > 0);
  });
  const resume = () => (query().trim() ? [] : continueItems(allFilms()));
  /** The folder a film is in: the album a screen should stay inside when it plays it. */
  const albumOf = createMemo(() => {
    const byId = new Map<string, string>();
    for (const folder of folders() ?? []) for (const film of folder.films) if (!byId.has(film.id)) byId.set(film.id, folder.id);
    return byId;
  });

  /** The folder of the film the player is showing, when this page's library has it. The queue is the app's and not
   *  this page's: a Drive file or a phone backup playing here is not a film, so the player is handed no library to
   *  name and shows no Play on TV button rather than a wrong one. */
  const playedFilm = createMemo(() => albumOf().get(media.current()?.id ?? ""));

  // `/films/play/<id>` (a film Lucina found): play it once the folders are in, then stay on /films.
  const params = useParams<{ id?: string }>();
  const navigate = useNavigate();
  createEffect(() => {
    const id = params.id;
    if (!id || folders.loading) return;
    const film = allFilms().find((f) => f.id === id);
    navigate("/films", { replace: true });
    if (film) playFilm(film);
  });

  const filmCount = () => allFilms().length;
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

  const collections = () => (
    <>
      <Show when={resume().length > 0}>
        <section class="films-section" aria-labelledby="films-continue">
          <h2 id="films-continue" class="media-section">{t("films.continue")}</h2>
          <div class={wide() ? "films-grid" : "films-row"}>
            <For each={resume()}>{(film) => <FilmCard film={film} album={albumOf().get(film.id)} remaining />}</For>
          </div>
        </section>
      </Show>
      <For each={shown()}>
        {(folder) => (
          <section class="films-section" aria-labelledby={`films-${folder.id}`}>
            <h2 id={`films-${folder.id}`} class="media-section films-section__header">
              <span>{folder.title}</span>
              <span class="films-section__count">{folder.films.length}</span>
            </h2>
            <div class="films-grid">
              <For each={folder.films}>{(film) => <FilmCard film={film} album={folder.id} />}</For>
            </div>
          </section>
        )}
      </For>
    </>
  );

  return (
    <div ref={measured.track}>
      <Show
        when={wide()}
        fallback={
          <section class="films" aria-labelledby="films-title" aria-busy={folders.loading}>
            <A href="/plugins" class="media-back">
              <BackIcon /> {t("media.back")}
            </A>
            <h1 id="films-title">{t("films.title")}</h1>
            {searchField()}

            <Show when={folders.error}>
              <p class="media-muted" role="alert">{String(folders.error?.message ?? folders.error)}</p>
            </Show>
            <Show when={!folders.loading && !folders.error && (folders() ?? []).length === 0}>
              <div class="films-empty">
                <p class="films-empty__title">{t("films.empty")}</p>
                <p class="media-muted">{t("films.emptyDetail")}</p>
              </div>
            </Show>
            {collections()}
          </section>
        }
      >
        <Page class="films-desk">
          <PageHeader
            title={t("films.title")}
            context={filmCount() > 0 ? t("films.count", { count: filmCount() }) : undefined}
            action={searchField()}
          />
          <Show when={folders.error}>
            <ErrorState
              message={String(folders.error?.message ?? folders.error)}
              retryLabel={t("common.tryAgain")}
              onRetry={() => void refetch()}
            />
          </Show>
          <Show when={folders.loading && !folders() && !folders.error}>
            <LoadingState label={t("common.loading")} />
          </Show>
          <Show when={!folders.loading && !folders.error && (folders() ?? []).length === 0}>
            <EmptyState title={t("films.empty")} text={t("films.emptyDetail")} />
          </Show>
          <Show when={(folders() ?? []).length > 0}>
            <PageGrid layout="full">
              <Show when={resume().length > 0}>
                <Card title={t("films.continue")}>
                  <div class="films-grid">
                    <For each={resume()}>{(film) => <FilmCard film={film} album={albumOf().get(film.id)} remaining />}</For>
                  </div>
                </Card>
              </Show>
              <For each={shown()}>
                {(folder) => (
                  <Card title={folder.title} actions={folder.films.length}>
                    <div class="films-grid">
                      <For each={folder.films}>{(film) => <FilmCard film={film} album={folder.id} />}</For>
                    </div>
                  </Card>
                )}
              </For>
            </PageGrid>
          </Show>
        </Page>
      </Show>

      <MiniPlayer />
      <Show when={media.open() && media.current()}>
        <Player album={playedFilm()} scope={playedFilm() ? "films" : undefined} />
      </Show>
    </div>
  );
}
