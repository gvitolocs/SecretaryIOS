import { createEffect, onCleanup, Show } from "solid-js";
import { Portal } from "solid-js/web";
import type { ScreenMenu } from "../../api/screens";
import { t } from "../../i18n";
import "../../styles/films.css";

// The sheet a press opens when no screen is set up for films (TC-C072). The button is always there now, so the press
// answers with what is missing and how to fix it, instead of nothing at all. A sheet on a phone, a small popover
// beside the button on a wide page — the same two lines and the one action either way.

export function TvSetupSheet(props: { request: ScreenMenu | null; onCheck: () => void; onClose: () => void }) {
  let panel!: HTMLDivElement;
  let opener: HTMLElement | null = null;

  createEffect(() => {
    if (!props.request) return;
    opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const frame = requestAnimationFrame(() => panel?.querySelector<HTMLElement>("[data-check]")?.focus({ preventScroll: true }));
    const outside = (e: PointerEvent) => {
      if (!panel.contains(e.target as Node)) props.onClose();
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && props.onClose();
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("keydown", onKey);
    onCleanup(() => {
      cancelAnimationFrame(frame);
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("keydown", onKey);
      if (opener?.isConnected) opener.focus({ preventScroll: true });
      opener = null;
    });
  });

  const body = () => (
    <>
      <p class="tv-setup__title">{t("screens.noTv")}</p>
      <p class="tv-setup__line">{t("screens.noTvDetail")}</p>
      <button type="button" class="tv-pill" data-check onClick={() => props.onCheck()}>
        {t("screens.checkAgain")}
      </button>
    </>
  );

  return (
    <Show when={props.request}>
      {(request) => (
        <Portal>
          <Show
            when={request().mode === "sheet"}
            fallback={
              <div
                ref={panel}
                class="tv-setup"
                role="dialog"
                aria-label={t("screens.cast")}
                style={{ left: `${request().x}px`, top: `${request().y}px` }}
              >
                {body()}
              </div>
            }
          >
            <div class="tv-setup__scrim">
              <div ref={panel} class="tv-setup tv-setup--sheet" role="dialog" aria-label={t("screens.cast")}>
                {body()}
              </div>
            </div>
          </Show>
        </Portal>
      )}
    </Show>
  );
}
