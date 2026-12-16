import { createMemo, createSignal, Show } from "solid-js";
import type { Slide } from "../lib/instagram";
import InstagramTiles from "./InstagramTiles";
import InstagramViewer from "./InstagramViewer";

// An opened highlight, story, post or Archive item: its tiles and the full-size viewer. A highlight opens on its tiles;
// a tile opens the viewer there, over the tiles, which stay mounted (and keep their scroll position) underneath. The
// viewer's grid button and G go back to the tiles (and G there back to the viewer). Once the tiles have been shown, Esc
// or a swipe down in the viewer goes back to them, on the slide the viewer was on; Esc on the tiles closes it all.
//
// IGW-06: the active slide is kept here by its stable key, not a numeric index. `props.slides` grows when a page is
// merged in (`mergeFirstPage` prepends) and could shrink; a frozen index would then point at the wrong picture. The
// index-based `InstagramTiles` bridge reads the current key back to an index (for its focus/scroll) and turns a tapped
// tile's index into its key, so a background prepend never moves what the viewer shows.

export default function InstagramOpened(props: {
  slides: Slide[];
  start: number;
  /** Open on the tiles (a highlight) instead of the viewer. */
  tiles?: boolean;
  username: string;
  title?: string;
  /** The highlight's cover, for the tiles' header. */
  cover?: string | null;
  archived?: boolean;
  /** Stories and highlights: the viewer opens full screen, with its info as an overlay. */
  story?: boolean;
  hasMore?: boolean;
  loading?: boolean;
  onClose: () => void;
  onNearEnd?: () => void;
}) {
  const [mode, setMode] = createSignal<"tiles" | "viewer">(props.tiles ? "tiles" : "viewer");
  // The slide shown, by key (falls back to the first slide; "" only when there are none, i.e. a removed/empty state).
  const [selectedKey, setSelectedKey] = createSignal(props.slides[props.start]?.key ?? props.slides[0]?.key ?? "");
  const [fromTiles, setFromTiles] = createSignal(!!props.tiles);
  const showTiles = () => {
    setFromTiles(true);
    setMode("tiles");
  };
  // The tiles want an index (their own DOM focus); map the current key back, defaulting to the top.
  const focusIndex = createMemo(() => {
    const i = props.slides.findIndex((s) => s.key === selectedKey());
    return i < 0 ? 0 : i;
  });

  return (
    <>
      <Show when={fromTiles()}>
        <InstagramTiles
          slides={props.slides}
          username={props.username}
          title={props.title}
          cover={props.cover}
          focus={focusIndex()}
          active={mode() === "tiles"}
          hasMore={props.hasMore}
          loading={props.loading}
          onOpen={(i) => {
            const slide = props.slides[i];
            if (slide) setSelectedKey(slide.key);
            setMode("viewer");
          }}
          onClose={() => props.onClose()}
          onNearEnd={props.onNearEnd}
        />
      </Show>
      <Show when={mode() === "viewer"}>
        <InstagramViewer
          slides={props.slides}
          selectedKey={selectedKey()}
          onKey={setSelectedKey}
          username={props.username}
          archived={props.archived}
          story={props.story}
          onGrid={props.slides.length > 1 || fromTiles() ? showTiles : undefined}
          onClose={() => (fromTiles() ? setMode("tiles") : props.onClose())}
          onNearEnd={props.onNearEnd}
        />
      </Show>
    </>
  );
}
