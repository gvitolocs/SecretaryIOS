import { For, Show } from "solid-js";
import { FilmCard } from "./FilmCard";
import { TheaterShelf } from "./TheaterShelf";
import { SHELF_PLACEHOLDERS, type Film, type Shelf } from "./theaterRules";
import "../../styles/films.css";

// One shelf of the Theater page (views/Films.tsx): its name with a count, its films, and the shapes of the cards whose
// folder has not answered yet (TC-C072). The shelf is read inside the row — the page hands a getter, not a value — so
// the answer of any other folder is a count that changes and a row that fills in, never a row built again under the
// owner's finger, with its scroll, its open menu and the line that answers a press to the TV.

export function ShelfRow(props: {
  /** The shelf as the page has it now, and nothing while it is not on the page at all. */
  shelf: () => Shelf | undefined;
  wide: () => boolean;
  /** Which library a card plays from: a folder's row names the folder, and a row of films from every folder asks the
   *  page where the film it would play came from. */
  albumOf?: (film: Film) => string | undefined;
  /** Whether a card shows what is left of the film rather than its length. */
  remaining?: boolean;
}) {
  return (
    <Show when={props.shelf()}>{(row) => (
      <TheaterShelf
        id={row().id}
        title={row().title}
        count={row().films.length}
        countLabel={row().countLabel}
        wide={props.wide()}
        layout={row().layout}
        action={row().action ?? undefined}
      >
        <Show
          when={row().pending}
          fallback={
            <For each={row().films}>
              {(film) => (
                <FilmCard
                  film={film}
                  album={row().kind === "folder" ? row().id : (props.albumOf?.(film) ?? row().id)}
                  remaining={props.remaining}
                  places={row().places}
                />
              )}
            </For>
          }
        >
          <FilmSkeletons count={SHELF_PLACEHOLDERS} />
        </Show>
      </TheaterShelf>
    )}</Show>
  );
}

/** The placeholders, in the place of the cards that will come: the page is never shorter or taller for loading. */
export function FilmSkeletons(props: { count: number }) {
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

/** The shape of the shelves while the first folder is still on its way: never a page that jumps when it lands. */
export function FilmRowSkeletons(props: { count: number }) {
  return (
    <div class="tv-shelf" aria-hidden="true">
      <span class="tv-shelf__line" />
      <div class="tv-shelf__row">
        <FilmSkeletons count={props.count} />
      </div>
    </div>
  );
}
