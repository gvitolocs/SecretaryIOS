import { createEffect, createSignal, on, onCleanup, type Accessor } from "solid-js";
import { instagramApi, type IgItem } from "../api/instagram";

// Instagram media comes as signed links that live about an hour (/v1/instagram/s/<expiry>/<sig>/<token>, /a/ for saved
// items), while a page opens on its copy of up to 7 days ago (lib/pageCache). Asking for an expired link is a 403 and a
// broken tile: that was every first open of the page (2026-11-01, 116 of them in a day). So an expired link is re-signed
// before it is shown, all the images that ask at once in one request (POST /v1/instagram/resign, which takes only links
// the service itself signed). A picture that fails to load is asked again, with a clear state on the tile meanwhile.

/** Unix seconds a signed link expires at; null for anything else (real expiries are 10-digit timestamps). */
export function signedExpiry(url: string): number | null {
  const m = /^\/v1\/instagram\/[sa]\/(\d{10,})\//.exec(url);
  return m ? Number(m[1]) : null;
}

/** The link has expired, or will within `marginSecs`. */
export function isExpired(url: string, nowSecs = Date.now() / 1000, marginSecs = 120): boolean {
  const exp = signedExpiry(url);
  return exp !== null && exp - marginSecs <= nowSecs;
}

const BATCH_MS = 25;
const BATCH_SIZE = 400;
/** The batches are asked in parallel, so one slow or stalled chunk can't starve the pictures queued after it. */
let queued = new Map<string, ((result: { ok: boolean; url: string }) => void)[]>();
let timer: ReturnType<typeof setTimeout> | undefined;

async function flush(): Promise<void> {
  const batch = queued;
  queued = new Map();
  timer = undefined;
  const urls = [...batch.keys()];
  const fresh: Record<string, string> = {};
  let failed = false;
  const chunks: string[][] = [];
  for (let i = 0; i < urls.length; i += BATCH_SIZE) chunks.push(urls.slice(i, i + BATCH_SIZE));
  const results = await Promise.allSettled(chunks.map((chunk) => instagramApi.resign(chunk)));
  for (const r of results) {
    if (r.status === "fulfilled") Object.assign(fresh, r.value);
    // Resign refused or the request failed: hand that back to the callers instead of looping on the same dead link.
    else failed = true;
  }
  for (const [url, waiting] of batch) {
    const ok = url in fresh || !failed;
    for (const done of waiting) done({ ok, url: fresh[url] ?? url });
  }
}

/** A link that loads: `url` itself while it is valid (unless `force`), else a freshly signed one; `url` on failure. */
export function freshResult(url: string, force = false): Promise<{ ok: boolean; url: string }> {
  if (signedExpiry(url) === null || (!force && !isExpired(url))) return Promise.resolve({ ok: true, url });
  return new Promise((resolve) => {
    const waiting = queued.get(url) ?? [];
    waiting.push(resolve);
    queued.set(url, waiting);
    timer ??= setTimeout(() => void flush(), BATCH_MS);
  });
}

export function freshUrl(url: string, force = false): Promise<string> {
  return freshResult(url, force).then((r) => r.url);
}

/**
 * The signed media path without its changing expiry and signature, so a link re-signed for the same picture keeps
 * its identity (and its attempt count) instead of looking like brand-new media.
 */
function mediaKey(url: string): string {
  return url.replace(/\/v1\/instagram\/([sa])\/\d+\/[0-9a-f]+\//, "/v1/instagram/$1/");
}

/** How long after each failure a picture is asked again (bounded; the last value repeats while it is on screen). */
const RETRY_MS = [0, 3_000, 15_000, 30_000, 60_000];
const MAX_ATTEMPTS = 6;
/** A small spread so a whole grid that failed at once does not re-ask in lockstep. */
function backoffMs(attempts: number): number {
  const base = RETRY_MS[Math.min(Math.max(attempts - 1, 0), RETRY_MS.length - 1)] ?? 60_000;
  return base + Math.floor(Math.random() * 400);
}

export interface FreshSrc {
  src: Accessor<string>;
  /** The picture failed and is being asked again: hide the browser's broken image. */
  retrying: Accessor<boolean>;
  /** Still failing after `MAX_ATTEMPTS`: it has given up, until `retry()` is asked. */
  failed: Accessor<boolean>;
  onLoad: () => void;
  onError: () => void;
  /** Start over from a terminal `failed` state (the tile's Try again). */
  retry: () => void;
}

/**
 * The `src` to show for a signed link. An expired one is re-signed before it is shown; one that fails (a rejected
 * resign or an image that won't load) is counted as an attempt, asked again with a bounded backoff, and after
 * `MAX_ATTEMPTS` gives up: it stops scheduling timers until `retry()`. Attempts are kept across re-signings of the
 * same media and only start over on a genuinely different picture or an explicit retry.
 */
export function createFreshSrc(raw: Accessor<string>, onGiveUp?: () => void): FreshSrc {
  const [src, setSrc] = createSignal(isExpired(raw()) ? "" : raw());
  const [retrying, setRetrying] = createSignal(false);
  const [failed, setFailed] = createSignal(false);
  let attempts = 0;
  let gaveUp = false;
  let lastKey = raw() ? mediaKey(raw()) : "";
  let retry: ReturnType<typeof setTimeout> | undefined;
  onCleanup(() => clearTimeout(retry));

  function stop() {
    setRetrying(false);
    setFailed(true);
    if (!gaveUp) {
      gaveUp = true;
      onGiveUp?.();
    }
  }

  /** Ask for a working link once; a rejected resign (or a later load failure) counts as an attempt and reschedules. */
  function resignShow(url: string, force: boolean) {
    void freshResult(url, force).then((r) => {
      if (raw() !== url) return;
      if (!r.ok) return fail(url);
      setSrc(force ? `${r.url}${r.url.includes("?") ? "&" : "?"}r=${attempts}` : r.url);
    }, () => raw() === url && fail(url));
  }

  function fail(url: string) {
    attempts += 1;
    setRetrying(true);
    if (attempts >= MAX_ATTEMPTS) return stop();
    clearTimeout(retry);
    // A link that failed is re-signed (force), so a genuinely dead signature is replaced, not just re-tried.
    retry = setTimeout(() => raw() === url && resignShow(url, true), backoffMs(attempts));
  }

  function start() {
    const url = raw();
    clearTimeout(retry);
    if (!url) return setSrc("");
    if (isExpired(url)) {
      setSrc("");
      resignShow(url, false);
    } else {
      setSrc(url);
    }
  }

  createEffect(
    on(raw, (url) => {
      const key = url ? mediaKey(url) : "";
      // A re-signing of the same media keeps the attempt count; a genuinely different picture starts over.
      if (key !== lastKey) {
        lastKey = key;
        attempts = 0;
        gaveUp = false;
        setFailed(false);
      }
      setRetrying(attempts > 0 && !failed());
      start();
    }),
  );

  return {
    src,
    retrying,
    failed,
    onLoad() {
      clearTimeout(retry);
      attempts = 0;
      gaveUp = false;
      setRetrying(false);
      setFailed(false);
    },
    onError() {
      const url = raw();
      if (!url) return;
      fail(url);
    },
    retry() {
      attempts = 0;
      gaveUp = false;
      setFailed(false);
      setRetrying(false);
      start();
    },
  };
}

function withoutSignatures(item: IgItem): string {
  return JSON.stringify(item).replace(/\/v1\/instagram\/([sa])\/\d+\/[0-9a-f]+\//g, "/$1/");
}

/**
 * A refreshed list over the one on screen: an item that differs only in its signatures keeps its old object while those
 * are good for a while, so its tile is not rebuilt and the picture does not load again.
 */
export function keepSigned(old: IgItem[], fresh: IgItem[]): IgItem[] {
  const byId = new Map(old.map((item) => [item.id, item]));
  return fresh.map((item) => {
    const previous = byId.get(item.id);
    if (!previous || isExpired(previous.url, Date.now() / 1000, 600)) return item;
    return withoutSignatures(previous) === withoutSignatures(item) ? previous : item;
  });
}
