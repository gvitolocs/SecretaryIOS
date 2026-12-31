import { createSignal, Show } from "solid-js";
import { formatTime } from "../../api/player";
import { usePlayOnTv } from "../../api/screens";
import { ContextMenu, menuMode, type MenuRequest } from "../ContextMenu";
import { RepeatIcon } from "../Icons";
import { t } from "../../i18n";
import { isFinished, progressOf } from "../../state/media";
import { Poster } from "../../views/Media";
import { playFilm, versionRows } from "./FilmCard";
import { asGroup, splitTitle, type Film } from "./theaterRules";
import { TvButton, TvNotice, TvOnAir } from "./TvButton";
import "../../styles/films.css";

// The film the page opens with (TC-C072): its picture, the one line that says what is left of it, and the things that
// can be done with it. The bar is glass because it is a control; the words on the picture are not. TC-C087: the hero
// is a film and not a file, so it is named by the server, and where the film has editions the bar offers *Version*.

export function TheaterHero(props: { film: Film; album?: string }) {
  const group = () => asGroup(props.film);
  /** The file the hero plays: the one watched last, else the edition with subtitles, else the first by name. */
  const file = () => group().file;
  const name = () => (group().plain ? splitTitle(file().title).name : group().name);
  const progress = () => progressOf(file());
  const started = () => progress() !== null;
  // The same question the card asks for the same film, so the mark and the answers agree (TC-C072).
  const cast = usePlayOnTv(
    () => ({ kind: "video", item: file().id, scope: "films", album: props.album }),
    undefined,
    undefined,
    { always: true },
  );
  const line = () => {
    const parts: string[] = [];
    // The year the server gives comes first: the film's own fact, and not one a file name has to be read for.
    if (!group().plain && group().year !== null) parts.push(String(group().year));
    const seconds = (file().duration_ms ?? 0) / 1000;
    const p = progress();
    if (started() && seconds > 0) parts.push(t("films.left", { time: formatTime(seconds * (1 - (p ?? 0))) }));
    else if (seconds > 0) parts.push(formatTime(seconds));
    if (group().plain) {
      const edition = splitTitle(file().title).edition;
      if (edition) parts.push(edition);
    }
    return parts.join(" · ");
  };

  // The editions, from the bar: the same rows the card's menu carries, opened where the pill is.
  const [menu, setMenu] = createSignal<MenuRequest | null>(null);
  let versions: HTMLElement | null = null;
  const atVersions = (): MenuRequest => {
    const box = versions?.getBoundingClientRect();
    return { x: box?.left ?? 0, y: (box?.bottom ?? 0) + 4, mode: menuMode(), title: name() };
  };
  const titleId = "tv-hero-title";

  return (
    <section class="tv-hero" aria-labelledby={titleId}>
      <span class="tv-hero__media">
        <Poster url={file().poster_url} kind="video" class="tv-hero__img" />
        <span class="tv-hero__veil" aria-hidden="true" />
      </span>
      <div class="tv-hero__over">
        <p class="tv-hero__title" id={titleId}>{name()}</p>
        <Show when={line()}>{(text) => <p class="tv-hero__line">{text()}</p>}</Show>
        <div class="tv-hero__bar glass">
          <button type="button" class="tv-pill tv-pill--accent" onClick={() => playFilm(file(), false)}>
            {started() && !isFinished(file()) ? t("films.resume") : t("films.play")}
          </button>
          <TvButton cast={cast} title={name()} class="tv-pill" />
          <Show when={group().editions.length > 1}>
            <button
              type="button"
              ref={(el) => (versions = el)}
              class="tv-pill"
              aria-haspopup="menu"
              aria-expanded={menu() ? "true" : "false"}
              onClick={() => setMenu(menu() ? null : atVersions())}
            >
              {t("films.version")}
            </button>
          </Show>
          <Show when={started()}>
            <button
              type="button"
              class="tv-round"
              aria-label={`${t("films.fromStart")}: ${file().title}`}
              title={t("films.fromStart")}
              onClick={() => playFilm(file(), true)}
            >
              <RepeatIcon />
            </button>
          </Show>
          <TvOnAir cast={cast} />
        </div>
        <ContextMenu
          request={menu()}
          actions={versionRows(group(), playFilm)}
          label={`${t("films.version")}: ${name()}`}
          onClose={() => setMenu(null)}
        />
        <TvNotice cast={cast} />
      </div>
    </section>
  );
}
