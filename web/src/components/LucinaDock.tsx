import { useLocation, useNavigate } from "@solidjs/router";
import { createMemo, Show } from "solid-js";
import { t } from "../i18n";
import { createMediaQuery, WIDE_QUERY } from "../lib/media";
import { lucinaOnPage } from "../lib/lucinaPages";
import { sending, sendMessage } from "../state/chat";
import { setStageHidden, stageHidden } from "../state/stage";
import { wardrobeOpen } from "../state/wardrobe";
import { LucinaPanel } from "./LucinaPanel";

/**
 * Where Lucina sits on her pages (lib/lucinaPages):
 * - "side":  desktop (>= 1024 px), a full-height column right of the page, full body.
 * - "strip": phones, a compact bust strip above the transcript.
 */
export type DockLayout = "side" | "strip";

/**
 * The one Lucina stage of the session. The shell mounts this once, so the
 * stage (and its WebGL context) survives navigation; only the layout changes.
 */
export function LucinaDock() {
  const location = useLocation();
  const navigate = useNavigate();
  const wide = createMediaQuery(WIDE_QUERY);
  const onChat = createMemo(() => location.pathname === "/");
  // Every other page gets the whole window. Hidden, not unmounted: the stage and its WebGL context survive.
  // The wardrobe needs her for the live preview, wherever it was opened.
  const offstage = createMemo(() => !wardrobeOpen() && !lucinaOnPage(location.pathname));
  const layout = createMemo<DockLayout>(() => (wide() ? "side" : "strip"));

  function typeInstead() {
    const focus = () => document.getElementById("composer-input")?.focus();
    if (onChat()) {
      focus();
      return;
    }
    navigate("/");
    requestAnimationFrame(focus);
  }

  return (
    <Show when={!stageHidden() || wardrobeOpen()}>
      <aside
        class="dock"
        classList={{
          "dock--side": layout() === "side",
          "dock--strip": layout() === "strip",
          "dock--wardrobe": wardrobeOpen(),
          "dock--offstage": offstage(),
        }}
        hidden={offstage()}
        data-layout={layout()}
        aria-label={t("shell.lucina")}
      >
        <div class="dock-stage">
          <LucinaPanel
            framing={layout() === "side" || wardrobeOpen() ? "full" : "bust"}
            thinking={sending()}
            onTranscript={(text) => void sendMessage(text)}
            onTypeInstead={typeInstead}
            onCollapse={() => setStageHidden(true)}
          />
        </div>
      </aside>
    </Show>
  );
}
