import { Show } from "solid-js";
import type { PlayOnTv, TvPress } from "../../api/screens";
import { t } from "../../i18n";
import { ContextMenu, menuMode } from "../ContextMenu";
import { TvIcon } from "../Icons";
import { TvSetupSheet } from "./TvSetupSheet";
import "../../styles/films.css";

// The television button (TC-C072): always there in the Theater and in the film player, whatever the screen list says.
// One press does one of three things — the rule is `tvPressOf` in api/screens.ts, and the same here for every film,
// every card and the player, so the function is found the same way from all of them.

/** What the button announces it opens, so a screen reader is told before it is pressed. */
export function haspopupOf(action: TvPress): "menu" | "dialog" | undefined {
  return action === "pick" ? "menu" : action === "setup" ? "dialog" : undefined;
}

export function TvButton(props: { cast: PlayOnTv; title?: string; class: string; withWord?: boolean }) {
  const action = () => props.cast.action();
  const common = () => ({
    type: "button" as const,
    class: props.class,
    disabled: props.cast.busy(),
    "aria-haspopup": haspopupOf(action()),
    "aria-expanded": action() === "pick" ? props.cast.picking() : undefined,
    onClick: (e: MouseEvent) => props.cast.press(e.currentTarget as HTMLElement, menuMode(), props.title),
  });
  return (
    <>
      <Show
        when={props.withWord === false}
        fallback={
          <button {...common()} title={t("screens.cast")}>
            <TvIcon /> {t("screens.cast")}
          </button>
        }
      >
        {/* Icon only, on a picture's corner: the word it carries is its label, not its content. */}
        <button {...common()} aria-label={t("screens.cast")} title={t("screens.cast")}>
          <TvIcon />
        </button>
      </Show>
      <ContextMenu request={props.cast.menu()} actions={props.cast.rows(t("screens.offline"), TvIcon)} label={t("screens.choose")} onClose={props.cast.close} />
      <TvSetupSheet request={props.cast.setup()} onCheck={props.cast.recheck} onClose={props.cast.close} />
    </>
  );
}

/** The line a screen's answer leaves under the button; it outlives the row it answered. */
export function TvNotice(props: { cast: PlayOnTv; class?: string }) {
  return (
    <Show when={props.cast.notice()}>
      {(notice) => (
        <p class={props.class ?? "media-muted"} role="status">
          {t(notice().key, notice().params)}
        </p>
      )}
    </Show>
  );
}

/** The small mark while a screen is showing this film. */
export function TvOnAir(props: { cast: PlayOnTv }) {
  return (
    <Show when={props.cast.onAir()}>
      <span class="tv-onair">{t("screens.onAir")}</span>
    </Show>
  );
}
