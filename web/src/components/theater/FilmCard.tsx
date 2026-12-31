import { createSignal, onCleanup, Show } from "solid-js";
import { formatTime } from "../../api/player";
import { usePlayOnTv } from "../../api/screens";
import { ContextMenu, menuMode, type MenuRequest } from "../ContextMenu";
import { CheckIcon, RepeatIcon, TvIcon } from "../Icons";
import { t } from "../../i18n";
import { isFinished, media, playQueue, progressOf } from "../../state/media";
import { Poster } from "../../views/Media";
import { splitTitle, type Film } from "./theaterRules";
import { TvButton, TvNotice, TvOnAir } from "./TvButton";
import "../../styles/films.css";

// One film: its picture, its progress line, its name and one quiet line (TC-C072). A round glass television button
// sits on the picture's corner and is pressed whatever the screen list says; a press and hold (a right click on the
// web) names the three things that can be done with the film.

/** A press held this long is the menu, not a play (the mark the shopping tiles use). */
const LONG_PRESS_MS = 480;
/** How far a finger may wander while holding before the move is a scroll again. */
const MOVE_SLOP_PX = 12;
/** The click that ends a long press belongs to the menu, not to the film. */
const SWALLOW_MS = 700;

/** One film at a time: the next file in a folder is another film, not a next episode. */
export function playFilm(film: Film, fromStart = false): void {
  void playQueue([film], 0, { fromStart });
  media.setOpen(true);
}

export function FilmCard(props: { film: Film; album?: string; remaining?: boolean }) {
  const progress = () => progressOf(props.film);
  const finished = () => isFinished(props.film);
  const name = () => splitTitle(props.film.title);
  // "Play on TV" (TC-C049): the film's id and its folder's id, never the file and never the album's title — a screen
  // keys its queue on this value, so every place the button lives must hand out the same one. TC-C072: the button is
  // always there, so the function reads as findable in a house where no screen has answered yet.
  const cast = usePlayOnTv(
    () => ({ kind: "video", item: props.film.id, scope: "films", album: props.album }),
    undefined,
    undefined,
    { always: true },
  );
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

  // The card's own menu. The screen list has a menu of its own, and both are portals, so only one is open at a time:
  // pressing "Play on TV" here closes this and hands the anchor to the television's rule.
  const [menu, setMenu] = createSignal<MenuRequest | null>(null);
  let tv: HTMLElement | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let start: { x: number; y: number } | null = null;
  let heldAt = 0;

  const openAt = (x: number, y: number) => setMenu({ x, y, mode: menuMode(), title: name().name });
  const cancel = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
    start = null;
  };
  onCleanup(cancel);

  const rows = () => [
    { id: "play", label: t("films.play"), run: () => playFilm(props.film) },
    { id: "restart", label: t("films.fromStart"), run: () => playFilm(props.film, true) },
    { id: "tv", label: t("screens.cast"), icon: <TvIcon />, run: () => cast.press(tv, menuMode(), name().name) },
  ];

  return (
    <div class="film-card" data-media-id={props.film.id}>
      <button
        type="button"
        class="film-card__play"
        onClick={() => {
          // The click that ends a long press belongs to the menu.
          if (Date.now() - heldAt < SWALLOW_MS) {
            heldAt = 0;
            return;
          }
          playFilm(props.film);
        }}
        onPointerDown={(e) => {
          if (e.pointerType !== "touch" || menu()) return;
          start = { x: e.clientX, y: e.clientY };
          timer = setTimeout(() => {
            timer = null;
            start = null;
            heldAt = Date.now();
            openAt(e.clientX, e.clientY);
          }, LONG_PRESS_MS);
        }}
        onPointerMove={(e) => {
          if (start && Math.hypot(e.clientX - start.x, e.clientY - start.y) > MOVE_SLOP_PX) cancel();
        }}
        onPointerUp={cancel}
        onPointerLeave={cancel}
        onPointerCancel={cancel}
        onContextMenu={(e) => {
          e.preventDefault();
          if (Date.now() - heldAt < SWALLOW_MS) return;
          heldAt = Date.now();
          openAt(e.clientX, e.clientY);
        }}
      >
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

      <span ref={(el) => (tv = el)} class="film-card__tv">
        <TvButton cast={cast} title={name().name} class="tv-round glass" withWord={false} />
      </span>
      <TvOnAir cast={cast} />
      <ContextMenu request={menu()} actions={rows()} label={`${t("films.play")}: ${props.film.title}`} onClose={() => setMenu(null)} />
      {/* Outside the button: a `not_a_screen` press re-reads the list, and the line must outlive the row it answers. */}
      <TvNotice cast={cast} />
    </div>
  );
}
