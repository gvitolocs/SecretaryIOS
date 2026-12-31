import { createSignal, onCleanup, Show, type JSX } from "solid-js";
import { BackIcon } from "../Icons";
import { t } from "../../i18n";
import { calmScroll } from "./theaterRules";
import "../../styles/films.css";

// A shelf: its name with a count, and the films beside it in one row that runs sideways (TC-C072). The row answers a
// swipe, a wheel and the arrow keys, and on a wide page it gets an arrow at each end that has somewhere left to go.
// `layout="grid"` is the same shelf read as a grid — that is what a shelf's "See all" opens.

/** How far one arrow, or one pair of arrow keys, moves the row. */
const STEP_RATIO = 0.8;

export function TheaterShelf(props: {
  /** The region is named by the shelf's title alone; the count rides inside the heading, the action beside it. */
  id: string;
  title: string;
  count: number;
  countLabel?: string;
  wide: boolean;
  layout?: "row" | "grid";
  action?: { label: string; run: () => void };
  children: JSX.Element;
}) {
  let row!: HTMLDivElement;
  const grid = () => props.layout === "grid";
  const headId = `tv-${props.id}`;

  // An arrow that has nothing to scroll is not there to press.
  const [more, setMore] = createSignal({ start: false, end: false });
  const measure = () => {
    const max = row.scrollWidth - row.clientWidth;
    setMore({ start: row.scrollLeft > 2, end: max > 2 && row.scrollLeft < max - 2 });
  };
  const track = (el: HTMLDivElement) => {
    row = el;
    queueMicrotask(measure);
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    onCleanup(() => ro.disconnect());
  };

  const by = (dir: 1 | -1) => row?.scrollBy({ left: dir * row.clientWidth * STEP_RATIO, behavior: calmScroll() });

  return (
    <section class="tv-shelf" aria-label={props.title}>
      <div class="tv-shelf__head">
        <h2 class="tv-shelf__title" id={headId}>
          {props.title}
          <span class="tv-shelf__count">{props.countLabel ?? props.count}</span>
        </h2>
        <Show when={props.action}>
          {(action) => (
            <button type="button" class="tv-pill tv-shelf__all" onClick={() => action().run()}>
              {action().label}
            </button>
          )}
        </Show>
      </div>
      <div class="tv-shelf__band">
        <Show when={props.wide && !grid()}>
          <button
            type="button"
            class="tv-round glass tv-shelf__arrow"
            aria-label={t("films.back")}
            title={t("films.back")}
            disabled={!more().start}
            onClick={() => by(-1)}
          >
            <BackIcon />
          </button>
        </Show>
        <div
          ref={track}
          class={grid() ? "tv-shelf__grid" : "tv-shelf__row"}
          role={grid() ? undefined : "group"}
          aria-label={grid() ? undefined : props.title}
          tabIndex={grid() ? undefined : 0}
          onWheel={(e) => {
            if (grid() || Math.abs(e.deltaY) <= Math.abs(e.deltaX) || !row) return;
            const max = row.scrollWidth - row.clientWidth;
            // At either end the wheel belongs to the page again, so the shelf never traps the scroll.
            if (max <= 0 || (e.deltaY < 0 && row.scrollLeft <= 0) || (e.deltaY > 0 && row.scrollLeft >= max)) return;
            e.preventDefault();
            row.scrollLeft += e.deltaY;
          }}
          onKeyDown={(e) => {
            if (grid() || e.target !== row) return;
            if (e.key === "ArrowRight") by(1);
            else if (e.key === "ArrowLeft") by(-1);
            else if (e.key === "Home") row.scrollTo({ left: 0, behavior: calmScroll() });
            else if (e.key === "End") row.scrollTo({ left: row.scrollWidth, behavior: calmScroll() });
            else return;
            e.preventDefault();
          }}
          onScroll={measure}
        >
          {props.children}
        </div>
        <Show when={props.wide && !grid()}>
          <button
            type="button"
            class="tv-round glass tv-shelf__arrow tv-shelf__arrow--next"
            aria-label={t("films.forward")}
            title={t("films.forward")}
            disabled={!more().end}
            onClick={() => by(1)}
          >
            <BackIcon />
          </button>
        </Show>
      </div>
    </section>
  );
}
