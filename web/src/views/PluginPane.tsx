import { useNavigate, useParams } from "@solidjs/router";
import { onCleanup, onMount, Show } from "solid-js";
import { Button, Page, PageHeader } from "../components/page";
import { t } from "../i18n";
import { handleBridgeMessage } from "../lib/pluginBridge";

// The plugin pane (LT-C007): `/plugins/:id` frames the server's sandboxed UI proxy
// (`/v1/plugins/{id}/ui/`) and is the parent side of the fetch bridge.
//
// `sandbox="allow-scripts allow-forms"` — deliberately NOT allow-same-origin: the page runs at an
// opaque origin, so it can neither touch this app's cookies and storage nor reach /v1 itself. The
// only way it gets to its own API is the bridge, and the only messages we honour are the ones whose
// `event.source` is this very frame. Everything is gated to this plugin's `/api/` prefix.

export default function PluginPaneView() {
  const params = useParams();
  const navigate = useNavigate();
  const id = params.id ?? "";
  const relayPrefix = `/v1/plugins/${id}/api/`;
  let frame: HTMLIFrameElement | undefined;

  onMount(() => {
    const onMessage = (event: MessageEvent) => {
      void handleBridgeMessage(
        { source: event.source, data: event.data },
        frame?.contentWindow ?? null,
        relayPrefix,
        (reply) => frame?.contentWindow?.postMessage(reply, "*"),
      );
    };
    window.addEventListener("message", onMessage);
    onCleanup(() => window.removeEventListener("message", onMessage));
  });

  return (
    <div class="plugin-pane">
      <Page label={t("plugins.paneLabel")}>
        <PageHeader
          title={t("plugins.paneTitle")}
          context={id}
          action={<Button variant="ghost" onClick={() => navigate(-1)}>{t("plugins.paneBack")}</Button>}
        />
        <Show when={id}>
          <iframe
            class="plugin-pane-frame"
            title={t("plugins.paneFrameTitle", { name: id })}
            src={`/v1/plugins/${id}/ui/`}
            sandbox="allow-scripts allow-forms"
            ref={(el) => { frame = el; }}
          />
        </Show>
      </Page>
    </div>
  );
}
