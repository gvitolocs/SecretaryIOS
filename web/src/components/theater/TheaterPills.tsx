import { For, createSignal } from "solid-js";
import { ALL } from "./theaterRules";
import "../../styles/films.css";

// The row of pills under the hero (TC-C072): `All`, then one per folder as the server names it, biggest first. One of
// them filters the page, and which one it was is kept for as long as the app is open — leave for another page and come
// back to the same shelves. The row is glass because it is a control, and it runs sideways so a house with twenty
// folders still fits a phone.

/** The chosen pill, kept outside the component: the page is built again on every visit, the choice is not. */
const [pillChoice, setPillChoice] = createSignal<string>(ALL);

/** What the page filters by. */
export const chosenPill = pillChoice;

/** A pill picked from anywhere on the page — a shelf's *See all* names its folder here. */
export function choosePill(id: string): void {
  setPillChoice(id);
}

export function TheaterPills(props: { pills: { id: string; title: string }[]; label: string; active?: string; onPick?: () => void }) {
  let row!: HTMLDivElement;
  const current = () => props.active ?? pillChoice();

  return (
    <div class="tv-pills glass" role="group" aria-label={props.label}>
      <div
        ref={(el) => (row = el)}
        class="tv-pills__row"
        onWheel={(e) => {
          if (Math.abs(e.deltaY) <= Math.abs(e.deltaX) || !row) return;
          const max = row.scrollWidth - row.clientWidth;
          if (max <= 0 || (e.deltaY < 0 && row.scrollLeft <= 0) || (e.deltaY > 0 && row.scrollLeft >= max)) return;
          e.preventDefault();
          row.scrollLeft += e.deltaY;
        }}
      >
        {/* `pills` is built from the album list, which is read once, so the buttons are made once too: a pill that was
            rebuilt under the owner's finger is a press that never lands. */}
        <For each={props.pills}>
          {(pill) => (
            <button
              type="button"
              class="tv-pill tv-pills__pill"
              aria-pressed={pill.id === current()}
              onClick={(e) => {
                choosePill(pill.id);
                props.onPick?.();
                // The chosen pill is shown where the row is: from its far end, a long row is otherwise filtered blind.
                // Only along the row — the page must not jump.
                e.currentTarget.scrollIntoView?.({ block: "nearest", inline: "center" });
              }}
            >
              {pill.title}
            </button>
          )}
        </For>
      </div>
    </div>
  );
}
