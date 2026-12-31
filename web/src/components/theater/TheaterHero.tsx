import { Show } from "solid-js";
import { formatTime } from "../../api/player";
import { usePlayOnTv } from "../../api/screens";
import { RepeatIcon } from "../Icons";
import { t } from "../../i18n";
import { isFinished, progressOf } from "../../state/media";
import { Poster } from "../../views/Media";
import { playFilm } from "./FilmCard";
import { splitTitle, type Film } from "./theaterRules";
import { TvButton, TvNotice, TvOnAir } from "./TvButton";
import "../../styles/films.css";

// The film the page opens with (TC-C072): its picture, the one line that says what is left of it, and the three
// things that can be done with it. The bar is glass because it is a control; the words on the picture are not.

export function TheaterHero(props: { film: Film; album?: string }) {
  const name = () => splitTitle(props.film.title);
  const progress = () => progressOf(props.film);
  const started = () => progress() !== null;
  // The same question the card asks for the same film, so the mark and the answers agree (TC-C072).
  const cast = usePlayOnTv(
    () => ({ kind: "video", item: props.film.id, scope: "films", album: props.album }),
    undefined,
    undefined,
    { always: true },
  );
  const line = () => {
    const parts: string[] = [];
    const seconds = (props.film.duration_ms ?? 0) / 1000;
    const p = progress();
    if (started() && seconds > 0) parts.push(t("films.left", { time: formatTime(seconds * (1 - (p ?? 0))) }));
    else if (seconds > 0) parts.push(formatTime(seconds));
    const edition = name().edition;
    if (edition) parts.push(edition);
    return parts.join(" · ");
  };
  const titleId = "tv-hero-title";

  return (
    <section class="tv-hero" aria-labelledby={titleId}>
      <span class="tv-hero__media">
        <Poster url={props.film.poster_url} kind="video" class="tv-hero__img" />
        <span class="tv-hero__veil" aria-hidden="true" />
      </span>
      <div class="tv-hero__over">
        <p class="tv-hero__title" id={titleId}>{name().name}</p>
        <Show when={line()}>{(text) => <p class="tv-hero__line">{text()}</p>}</Show>
        <div class="tv-hero__bar glass">
          <button type="button" class="tv-pill tv-pill--accent" onClick={() => playFilm(props.film, false)}>
            {started() && !isFinished(props.film) ? t("films.resume") : t("films.play")}
          </button>
          <TvButton cast={cast} title={name().name} class="tv-pill" />
          <Show when={started()}>
            <button
              type="button"
              class="tv-round"
              aria-label={`${t("films.fromStart")}: ${props.film.title}`}
              title={t("films.fromStart")}
              onClick={() => playFilm(props.film, true)}
            >
              <RepeatIcon />
            </button>
          </Show>
          <TvOnAir cast={cast} />
        </div>
        <TvNotice cast={cast} />
      </div>
    </section>
  );
}
