import { createResource, createSignal, For, Show } from "solid-js";
import { decideGuestUploads, listGuestUploads, type GuestUpload } from "../../../api/gallery";
import { t, type MessageKey } from "../../../i18n";
import { CheckIcon, ClockIcon, CloseIcon } from "../../Icons";
import { Modal } from "../Modal";
import { TrashIcon } from "../ViewerIcons";
import { RoundButton } from "./RoundButton";
import "../../../styles/gallery-share.css";

export interface GuestUploadsProps {
  /** Something was approved: the album's count changed. */
  onApproved?: () => void;
}

/** How long a decided picture takes to leave (gallery-share.css, `.gu-item--yes` and `--no`). */
const LEAVE_MS = 260;

/** The change, with the pictures that stay gliding to their new places where the browser can do that. */
function glide(change: () => void) {
  const doc = document as Document & { startViewTransition?: (cb: () => void) => unknown };
  if (doc.startViewTransition && !window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) doc.startViewTransition(change);
  else change();
}

/**
 * Pictures that people with a link added and that wait for the owner. Each has ✓ and ✕; a tap on the picture opens
 * it large with the same two buttons, and a decision there brings up the next one. Nothing is drawn while none wait.
 */
export function GuestUploads(props: GuestUploadsProps) {
  const [uploads, { mutate, refetch }] = createResource(listGuestUploads);
  const [leaving, setLeaving] = createSignal<Record<string, "yes" | "no">>({});
  const [asking, setAsking] = createSignal(false);
  const [viewing, setViewing] = createSignal<string | null>(null);
  const [message, setMessage] = createSignal<{ key: MessageKey; count?: number; error: boolean } | null>(null);

  // Reading a failed resource throws.
  const list = () => (uploads.error ? [] : (uploads() ?? []));
  const open = () => list().find((u) => u.id === viewing());
  const busy = () => Object.keys(leaving()).length > 0;

  const decide = async (which: GuestUpload[], approve: boolean) => {
    if (busy() || !which.length) return;
    const ids = which.map((u) => u.id);
    // The large view goes on with the picture after this one, or the one before the last.
    const at = list().findIndex((u) => u.id === viewing());
    const rest = list().filter((u) => !ids.includes(u.id));
    const next = at < 0 ? null : (rest[Math.min(at, rest.length - 1)]?.id ?? null);
    setAsking(false);
    setMessage(null);
    setLeaving(Object.fromEntries(ids.map((id) => [id, approve ? "yes" : "no"])));
    try {
      const [done] = await Promise.all([
        decideGuestUploads(approve ? { approve: ids } : { reject: ids }),
        new Promise((resolve) => window.setTimeout(resolve, LEAVE_MS)),
      ]);
      glide(() => {
        mutate((old) => old?.filter((u) => !done.decided.includes(u.id)));
        setViewing(next);
        setLeaving({});
      });
      if (done.failed > 0) {
        setMessage({ key: "galleryShare.guestFailed", error: true });
        void refetch();
      } else {
        setMessage({ key: approve ? "galleryShare.guestApproved" : "galleryShare.guestRejected", count: done.decided.length, error: false });
      }
      if (approve && done.decided.length) props.onApproved?.();
    } catch {
      setLeaving({});
      setMessage({ key: "galleryShare.guestFailed", error: true });
    }
  };

  const from = (u: GuestUpload) => t("galleryShare.guestFrom", { name: u.guest || t("galleryShare.guestSomeone"), title: u.title });
  const buttons = (u: GuestUpload) => (
    <div class="gu-actions">
      <RoundButton tone="danger" label={`${t("galleryShare.guestReject")}: ${from(u)}`} disabled={busy()} onClick={() => void decide([u], false)}>
        <CloseIcon />
      </RoundButton>
      <RoundButton tone="good" label={`${t("galleryShare.guestApprove")}: ${from(u)}`} disabled={busy()} onClick={() => void decide([u], true)}>
        <CheckIcon />
      </RoundButton>
    </div>
  );
  const failed = () => (
    <Show when={message()?.error && message()}>
      {(m) => (
        <p class="gv-error" role="alert">
          {t(m().key)}
        </p>
      )}
    </Show>
  );

  return (
    <>
      <Show when={list().length > 0}>
        <section class="gu" aria-labelledby="gu-title">
          <div class="gu-head">
            <h2 id="gu-title" class="gu-title" title={t("galleryShare.guestTitle", { count: list().length })}>
              <ClockIcon />
              <b aria-hidden="true">{list().length}</b>
              <span class="gs-sr">{t("galleryShare.guestTitle", { count: list().length })}</span>
            </h2>
            <Show when={list().length > 1}>
              <Show
                when={!asking()}
                fallback={
                  <div class="gu-all">
                    <span class="sl-ask">{t("galleryShare.guestRejectAsk", { count: list().length })}</span>
                    <RoundButton label={t("common.cancel")} onClick={() => setAsking(false)}>
                      <CloseIcon />
                    </RoundButton>
                    <RoundButton tone="danger" label={t("galleryShare.guestRejectYes")} onClick={() => void decide(list(), false)}>
                      <TrashIcon />
                    </RoundButton>
                  </div>
                }
              >
                <div class="gu-all">
                  <RoundButton label={t("galleryShare.guestRejectAll")} disabled={busy()} onClick={() => setAsking(true)}>
                    <TrashIcon />
                  </RoundButton>
                  <RoundButton tone="good" label={t("galleryShare.guestApproveAll")} disabled={busy()} onClick={() => void decide(list(), true)}>
                    <CheckIcon />
                  </RoundButton>
                </div>
              </Show>
            </Show>
          </div>
          <ul class="gu-grid">
            <For each={list()}>
              {(u, i) => (
                <li
                  class={`gu-item${leaving()[u.id] ? ` gu-item--${leaving()[u.id]}` : ""}`}
                  style={{ "--i": Math.min(i(), 12), "view-transition-name": viewing() ? "none" : `gu-${u.id}` }}
                >
                  <button type="button" class="gu-pic" aria-label={t("galleryShare.guestOpen", { name: from(u) })} onClick={() => setViewing(u.id)}>
                    <img src={u.preview} alt="" loading="lazy" draggable={false} />
                  </button>
                  <span class="gu-name" title={u.title}>
                    {u.guest || t("galleryShare.guestSomeone")}
                  </span>
                  {buttons(u)}
                </li>
              )}
            </For>
          </ul>
        </section>
      </Show>
      <Show when={open()}>
        {(u) => (
          <Modal class="gu-view" labelledBy="gu-view-title" busy={busy()} onClose={() => setViewing(null)}>
            <img classList={{ [`gu-item--${leaving()[u().id]}`]: !!leaving()[u().id] }} src={u().preview} alt="" draggable={false} />
            <p id="gu-view-title" class="gu-view-title">
              <b>{u().guest || t("galleryShare.guestSomeone")}</b> {u().title}
            </p>
            {buttons(u())}
            {failed()}
            <div class="gu-view-close">
              <RoundButton label={t("common.close")} onClick={() => setViewing(null)}>
                <CloseIcon />
              </RoundButton>
            </div>
          </Modal>
        )}
      </Show>
      <Show when={!viewing()}>{failed()}</Show>
      <p class="gs-sr" role="status">
        <Show when={message() && !message()!.error && message()}>{(m) => t(m().key, { count: m().count ?? 0 })}</Show>
      </p>
    </>
  );
}
