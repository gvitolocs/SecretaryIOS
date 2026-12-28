import { createSignal } from "solid-js";
import { instagramApi, type IgBackend } from "../api/instagram";

// What the Instagram backend said about itself last (TC-C052): why it returns 503 instead of refreshing, so the
// Instagram screens can say so instead of quietly showing saved pages. GET /v1/instagram/backend on its own, and the
// `backend` field of a page or profile answer that came while the state was not `ok` — either one is news.

const POLL_MS = 60_000;

const [backend, setBackend] = createSignal<IgBackend | null>(null);
/** The backend's state while it is not `ok`; null when it refreshes normally or is not known. */
export { backend as instagramBackend };

// A late answer of a superseded request must not overwrite a newer one; a reset (sign-out, Disconnect) invalidates
// whatever is in flight, so an old state can't bring the banner back.
let seq = 0;

/** Read the state off an answer (a page or a profile bundle); only an explicit one counts. */
export function noteInstagramBackend(next?: IgBackend | null): void {
  if (!next?.state) return;
  seq += 1;
  setBackend(next.state === "ok" ? null : next);
}

export async function refreshInstagramBackend(): Promise<void> {
  const mine = ++seq;
  try {
    const next = await instagramApi.backendState();
    if (mine === seq) setBackend(next.state === "ok" ? null : next);
  } catch {
    // Not the owner, the service is off or offline: say nothing new and keep what the last answer said.
  }
}

export function resetInstagramBackend(): void {
  seq += 1;
  setBackend(null);
}

/** Ask on start and every minute while the Instagram screens are up; returns the stop function. */
export function startInstagramBackend(): () => void {
  void refreshInstagramBackend();
  const timer = setInterval(() => void refreshInstagramBackend(), POLL_MS);
  return () => clearInterval(timer);
}
