import { createSignal, Show } from "solid-js";
import type { GalleryShare } from "../../../api/gallery";
import { locale, t } from "../../../i18n";
import { expiryState, shareUrl } from "../../../lib/galleryShare";
import { CheckIcon, ClockIcon, CloseIcon, DownloadIcon, ExternalIcon, EyeIcon, LinkIcon } from "../../Icons";
import { LinkOffIcon, PictureAddIcon, PicturesIcon } from "../ViewerIcons";
import { RoundButton, Stat } from "./RoundButton";

export interface SharedLinkRowProps {
  share: GalleryShare;
  /** Copies the link; resolves true when it was copied. */
  onCopy: (share: GalleryShare) => Promise<boolean>;
  /** Turns the link off; rejects when the server refuses. */
  onRevoke: (share: GalleryShare) => Promise<void>;
  /** Lets people with the link add pictures, or stops it; rejects when the server refuses. */
  onUploads: (share: GalleryShare, allow: boolean) => Promise<void>;
}

function when(iso: string | null, lang: string): string {
  if (!iso) return "";
  const at = Date.parse(iso);
  return Number.isNaN(at) ? "" : new Intl.DateTimeFormat(lang, { year: "numeric", month: "short", day: "numeric" }).format(at);
}

/** One link as a card: its picture and name, how it is doing as icons, and Copy / Open / Add pictures / Turn off. */
export function SharedLinkRow(props: SharedLinkRowProps) {
  const [confirming, setConfirming] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [copied, setCopied] = createSignal(false);
  const [failed, setFailed] = createSignal(false);
  const share = () => props.share;
  const name = () => share().title || t("galleryShare.untitled");
  const state = () => expiryState(share(), Date.now());

  const life = () => {
    const s = state();
    if (s.kind === "off") return t("galleryShare.stateOff", { date: when(share().revokedAt, locale()) });
    if (s.kind === "expired") return t("galleryShare.stateExpired", { date: when(share().expiresAt, locale()) });
    if (s.kind === "never") return t("galleryShare.neverExpires");
    return t("galleryShare.expiresIn", { count: s.days });
  };
  const lifeShort = () => {
    const s = state();
    if (s.kind === "days") return new Intl.NumberFormat(locale(), { style: "unit", unit: "day", unitDisplay: "narrow" }).format(s.days);
    return s.kind === "never" ? "∞" : when(share().revokedAt ?? share().expiresAt, locale());
  };
  const seen = () =>
    share().views === 0
      ? t("galleryShare.noViews")
      : `${t("galleryShare.views", { count: share().views })}${share().lastViewAt ? ` · ${t("galleryShare.lastView", { date: when(share().lastViewAt, locale()) })}` : ""}`;

  const copy = async () => {
    setFailed(false);
    const ok = await props.onCopy(share());
    setCopied(ok);
    setFailed(!ok);
    if (ok) window.setTimeout(() => setCopied(false), 2000);
  };
  const run = async (change: () => Promise<void>) => {
    if (busy()) return;
    setBusy(true);
    setFailed(false);
    try {
      await change();
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
      setConfirming(false);
    }
  };
  const uploadsLabel = () => (share().allowUpload ? t("galleryShare.uploadsStop") : t("galleryShare.uploadsStart"));

  return (
    <li class="sl-card" classList={{ "sl-card--over": !share().live }}>
      <div class="sl-cover" aria-hidden="true">
        <Show when={share().coverThumb}>{(src) => <img src={src()} alt="" loading="lazy" draggable={false} />}</Show>
      </div>
      <div class="sl-info">
        <p class="sl-name">{name()}</p>
        <span class="gs-sr">{share().kind === "album" ? t("galleryShare.kindAlbum") : t("galleryShare.kindPhotos")}</span>
        <div class="sl-stats">
          <Stat icon={<PicturesIcon />} short={share().count} text={t("galleryShare.itemCount", { count: share().count })} />
          <Stat icon={<EyeIcon />} short={share().views} text={seen()} />
          <Stat icon={<ClockIcon />} short={lifeShort()} text={life()} />
          <Show when={share().allowOriginal} fallback={<span class="gs-sr">{t("galleryShare.originalsNot")}</span>}>
            <Stat icon={<DownloadIcon />} text={t("galleryShare.originalsAllowed")} />
          </Show>
          <Show when={share().live && share().allowUpload}>
            <span class="gs-sr">{t("galleryShare.uploadsOn")}</span>
          </Show>
        </div>
      </div>
      <Show when={share().live}>
        <div class="sl-actions">
          <Show
            when={!confirming()}
            fallback={
              <>
                <span class="sl-ask">{t("galleryShare.turnOffAsk")}</span>
                <RoundButton label={t("common.cancel")} disabled={busy()} onClick={() => setConfirming(false)}>
                  <CloseIcon />
                </RoundButton>
                <RoundButton tone="danger" label={t("galleryShare.turnOffYes")} disabled={busy()} onClick={() => void run(() => props.onRevoke(share()))}>
                  <LinkOffIcon />
                </RoundButton>
              </>
            }
          >
            <RoundButton tone={copied() ? "good" : "accent"} label={`${t("galleryShare.copy")}: ${name()}`} onClick={() => void copy()}>
              <Show when={copied()} fallback={<LinkIcon />}>
                <CheckIcon />
              </Show>
            </RoundButton>
            <RoundButton label={t("galleryShare.open")} href={shareUrl(share(), window.location)}>
              <ExternalIcon />
            </RoundButton>
            <RoundButton label={`${uploadsLabel()}: ${name()}`} on={share().allowUpload} disabled={busy()} onClick={() => void run(() => props.onUploads(share(), !share().allowUpload))}>
              <PictureAddIcon />
            </RoundButton>
            <RoundButton label={`${t("galleryShare.turnOff")}: ${name()}`} onClick={() => setConfirming(true)}>
              <LinkOffIcon />
            </RoundButton>
          </Show>
          <span class="gs-sr" role="status">
            {copied() ? t("galleryShare.copiedShort") : ""}
          </span>
        </div>
      </Show>
      <Show when={failed()}>
        <p class="gv-error" role="alert">
          {t("galleryShare.rowFailed")}
        </p>
      </Show>
    </li>
  );
}
