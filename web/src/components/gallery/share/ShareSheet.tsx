import { useNavigate } from "@solidjs/router";
import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { createAlbumShare, createSelectionShare, revokeShare, type GalleryItem, type GalleryShare } from "../../../api/gallery";
import { locale, t, type MessageKey } from "../../../i18n";
import {
  canShareFiles,
  canShareLinks,
  DEFAULT_EXPIRY,
  downloadEntries,
  downloadSequentially,
  EXPIRY_CHOICES,
  expiryDays,
  expiryState,
  fileNameOf,
  fitsAsFiles,
  shareable,
  shareUrl,
  startDownload,
  type ExpiryChoice,
} from "../../../lib/galleryShare";
import { CheckIcon, ClockIcon, CloseIcon, CopyIcon, DownloadIcon, FileIcon, LinkIcon, ListIcon, ShareIcon } from "../../Icons";
import { Modal } from "../Modal";
import { LinkOffIcon, PictureAddIcon } from "../ViewerIcons";
import { RoundButton, Stat } from "./RoundButton";
import "../../../styles/gallery-share.css";

/** What a sheet shares: chosen photos and videos, or one whole album. */
export type ShareTarget = { kind: "items"; items: GalleryItem[] } | { kind: "album"; id: string; title: string };

export interface ShareSheetProps {
  target: ShareTarget;
  onClose: () => void;
}

const wait = (ms: number) => new Promise<void>((resolve) => window.setTimeout(resolve, ms));

/** Copies text; true when it worked (the Clipboard API, else a selected field and the old command). */
async function copyText(text: string, field: HTMLInputElement | undefined): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Blocked (not secure, no permission): fall through to the field.
  }
  if (!field) return false;
  field.focus();
  field.select();
  try {
    return document.execCommand("copy");
  } catch {
    return false;
  }
}

/**
 * The Share sheet (Google Photos' Share): make a link with an expiry and an optional right to download originals,
 * copy it, pass it to the system share sheet, send the pictures themselves (files when the browser can, else the link),
 * or just download them. The links made here are managed in /gallery/shared.
 */
export function ShareSheet(props: ShareSheetProps) {
  const items = createMemo(() => (props.target.kind === "items" ? shareable(props.target.items) : []));
  const isAlbum = () => props.target.kind === "album";
  const [expiry, setExpiry] = createSignal<ExpiryChoice>(DEFAULT_EXPIRY);
  const [original, setOriginal] = createSignal(false);
  const [upload, setUpload] = createSignal(false);
  const [title, setTitle] = createSignal("");
  const [link, setLink] = createSignal<GalleryShare | null>(null);
  const [busy, setBusy] = createSignal<"link" | "off" | "files" | "download" | null>(null);
  const [message, setMessage] = createSignal<{ text: string; error: boolean } | null>(null);
  const [copied, setCopied] = createSignal(false);
  let field: HTMLInputElement | undefined;
  let closed = false;
  // The desktop shell's viewer lives outside the router: there the link is an ordinary page load.
  let go: ((to: string) => void) | undefined;
  try {
    go = useNavigate();
  } catch {
    go = undefined;
  }
  onCleanup(() => {
    closed = true;
  });

  const say = (key: MessageKey, error = false, values?: Record<string, string | number>) =>
    setMessage({ text: t(key, values), error });
  const address = () => {
    const l = link();
    return l ? shareUrl(l, window.location) : "";
  };
  const heading = () => {
    const target = props.target;
    if (target.kind === "album") return t("galleryShare.titleAlbum", { title: target.title });
    return t("galleryShare.titleItems", { count: items().length });
  };

  // ---- the link ----------------------------------------------------------------------------------------------------

  const create = async (): Promise<GalleryShare | null> => {
    const existing = link();
    if (existing?.live) return existing;
    const options = { expiresInDays: expiryDays(expiry()), allowOriginal: original(), title: title(), ...(upload() ? { allowUpload: true } : {}) };
    setBusy("link");
    setMessage(null);
    try {
      const target = props.target;
      const made =
        target.kind === "album"
          ? await createAlbumShare(target.id, options)
          : await createSelectionShare(
              items().map((i) => i.id),
              options,
            );
      if (closed) return made;
      setLink(made);
      return made;
    } catch {
      if (!closed) say("galleryShare.createFailed", true);
      return null;
    } finally {
      if (!closed) setBusy(null);
    }
  };

  const copy = async () => {
    const made = await create();
    if (!made) return;
    const ok = await copyText(shareUrl(made, window.location), field);
    say(ok ? "galleryShare.copied" : "galleryShare.copyFailed", !ok);
    setCopied(ok);
    if (ok) window.setTimeout(() => !closed && setCopied(false), 2000);
  };

  const shareLink = async () => {
    const made = await create();
    if (!made) return;
    try {
      await navigator.share({ title: made.title || heading(), url: shareUrl(made, window.location) });
    } catch {
      // Cancelled in the system sheet.
    }
  };

  const turnOff = async () => {
    const l = link();
    if (!l || busy()) return;
    setBusy("off");
    try {
      await revokeShare(l.token);
      if (closed) return;
      setLink(null);
      say("galleryShare.turnedOff");
    } catch {
      if (!closed) say("galleryShare.turnOffFailed", true);
    } finally {
      if (!closed) setBusy(null);
    }
  };

  // ---- the files ---------------------------------------------------------------------------------------------------

  /** The originals as files, fetched one by one (HEIC stays HEIC: the system share sheet takes it). */
  const fetchFiles = async (): Promise<File[]> => {
    const files: File[] = [];
    for (const item of items()) {
      const href = item.urls.download ?? item.urls.original;
      if (!href) continue;
      const response = await fetch(href, { credentials: "same-origin" });
      if (!response.ok) throw new Error(String(response.status));
      const blob = await response.blob();
      files.push(new File([blob], fileNameOf(item), { type: item.mime || blob.type }));
    }
    return files;
  };

  const sendFiles = async () => {
    if (busy()) return;
    setBusy("files");
    setMessage(null);
    try {
      if (fitsAsFiles(items())) {
        const files = await fetchFiles();
        if (canShareFiles(files)) {
          try {
            await navigator.share({ files, title: heading() });
          } catch {
            // Cancelled in the system sheet.
          }
          return;
        }
      }
      // The browser can't hand these over as files (or there are too many): share the link instead. (The button is
      // only there where `navigator.share` exists.)
      setBusy(null);
      await shareLink();
      say("galleryShare.sharedLinkInstead");
    } catch {
      if (!closed) say("galleryShare.filesFailed", true);
    } finally {
      if (!closed) setBusy(null);
    }
  };

  const download = async () => {
    const entries = downloadEntries(items());
    if (busy() || !entries.length) return;
    setBusy("download");
    setMessage(null);
    const started = await downloadSequentially(entries, (e) => startDownload(e), wait, 600, () => closed);
    if (closed) return;
    setBusy(null);
    say("galleryShare.downloading", false, { count: started });
  };

  const life = () => {
    const l = link();
    if (!l) return "";
    const state = expiryState(l, Date.now());
    if (state.kind === "never") return t("galleryShare.neverExpires");
    if (state.kind === "days") return t("galleryShare.expiresIn", { count: state.days });
    return "";
  };
  const lifeShort = () => {
    const state = link() ? expiryState(link()!, Date.now()) : null;
    return state?.kind === "days" ? new Intl.NumberFormat(locale(), { style: "unit", unit: "day", unitDisplay: "narrow" }).format(state.days) : "∞";
  };

  return (
    <Modal labelledBy="gs-title" busy={busy() === "link" || busy() === "off"} onClose={props.onClose}>
      <h2 id="gs-title" class="gv-dialog-title gs-title">
        {heading()}
      </h2>
      <div id="gs-body" class="gv-dialog-body gs-body">
        <Show
          when={link()}
          fallback={
            <>
              <Show when={!isAlbum() && items().length > 1}>
                <input
                  type="text"
                  class="text-input"
                  maxLength={200}
                  value={title()}
                  aria-label={t("galleryShare.nameLabel")}
                  placeholder={t("galleryShare.namePlaceholder")}
                  onInput={(e) => setTitle(e.currentTarget.value)}
                />
              </Show>
              <div class="gs-options">
                <label class="gs-option">
                  <ClockIcon />
                  <span class="gs-sr">{t("galleryShare.expiryLabel")}</span>
                  <select value={expiry()} onChange={(e) => setExpiry(e.currentTarget.value as ExpiryChoice)}>
                    <For each={EXPIRY_CHOICES}>
                      {(choice) => <option value={choice}>{t(`galleryShare.expiry_${choice}` as MessageKey)}</option>}
                    </For>
                  </select>
                </label>
                <label class="gs-option">
                  <DownloadIcon />
                  <span>{t("galleryShare.allowOriginal")}</span>
                  <input type="checkbox" class="gs-switch" checked={original()} onChange={(e) => setOriginal(e.currentTarget.checked)} />
                </label>
                <label class="gs-option">
                  <PictureAddIcon />
                  <span>{t("galleryShare.allowUpload")}</span>
                  <input type="checkbox" class="gs-switch" checked={upload()} onChange={(e) => setUpload(e.currentTarget.checked)} />
                </label>
              </div>
              <button type="button" class="btn btn--primary" disabled={busy() !== null || (!isAlbum() && items().length === 0)} onClick={() => void create()}>
                <LinkIcon />
                {busy() === "link" ? t("galleryShare.creating") : t("galleryShare.create")}
              </button>
            </>
          }
        >
          {(made) => (
            <div class="gs-made">
              <div class="gs-field">
                <input ref={field} type="text" class="text-input gs-link" aria-label={t("galleryShare.linkLabel")} readOnly value={address()} onFocus={(e) => e.currentTarget.select()} />
                <RoundButton tone={copied() ? "good" : "accent"} label={t("galleryShare.copy")} onClick={() => void copy()}>
                  <Show when={copied()} fallback={<CopyIcon />}>
                    <CheckIcon />
                  </Show>
                </RoundButton>
              </div>
              <div class="gs-row">
                <div class="sl-stats">
                  <Stat icon={<ClockIcon />} text={life()} short={lifeShort()} />
                  <Show when={made().allowOriginal} fallback={<span class="gs-sr">{t("galleryShare.originalsNot")}</span>}>
                    <Stat icon={<DownloadIcon />} text={t("galleryShare.originalsAllowed")} />
                  </Show>
                  <Show when={made().allowUpload}>
                    <Stat icon={<PictureAddIcon />} text={t("galleryShare.uploadsOn")} />
                  </Show>
                </div>
                <Show when={canShareLinks()}>
                  <RoundButton label={t("galleryShare.shareLink")} onClick={() => void shareLink()}>
                    <ShareIcon />
                  </RoundButton>
                </Show>
                <RoundButton label={t("galleryShare.turnOff")} disabled={busy() === "off"} onClick={() => void turnOff()}>
                  <LinkOffIcon />
                </RoundButton>
              </div>
            </div>
          )}
        </Show>
        <Show when={message()}>
          {(m) => (
            <p class={m().error ? "gv-error" : copied() ? "gs-sr" : "gs-status"} role={m().error ? "alert" : "status"}>
              {m().text}
            </p>
          )}
        </Show>
      </div>
      <div class="gs-actions">
        <a
          class="gb"
          href="/gallery/shared"
          aria-label={t("galleryShare.manage")}
          title={t("galleryShare.manage")}
          onClick={(e) => {
            if (!go || e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
            e.preventDefault();
            props.onClose();
            go("/gallery/shared");
          }}
        >
          <ListIcon />
        </a>
        <Show when={!isAlbum()}>
          <Show when={canShareLinks()}>
            <RoundButton label={busy() === "files" ? t("galleryShare.preparing") : t("galleryShare.sendFiles")} disabled={busy() !== null || items().length === 0} onClick={() => void sendFiles()}>
              <FileIcon />
            </RoundButton>
          </Show>
          <RoundButton
            label={busy() === "download" ? t("galleryShare.downloadingNow") : t("galleryShare.download", { count: items().length })}
            disabled={busy() !== null || downloadEntries(items()).length === 0}
            onClick={() => void download()}
          >
            <DownloadIcon />
          </RoundButton>
        </Show>
      </div>
      <div class="gs-close">
        <RoundButton label={t("galleryShare.done")} onClick={() => props.onClose()}>
          <CloseIcon />
        </RoundButton>
      </div>
    </Modal>
  );
}
