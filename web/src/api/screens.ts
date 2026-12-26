// Play on TV (TC-C049, PLAY-ON-TV-CONTRACT.md): a cast by reference. The app never sends the film or the photo
// anywhere — it names one item of the media library and the screen fetches it from the media server itself, with
// its own session, exactly as its own Film and Gallery apps do. So this module carries ids only.
//
// GET  /v1/screens              -> {screens: [{id, name, icon, plays, online}]}
// POST /v1/screens/{id}/play    -> the screen's answer, passed through with its status; 502 when it does not answer,
//                                  404 named not_a_screen for an id that is not a screen.
//
// The list is read once and kept for the session: a page with thirty films asks once. Coming back to the app
// refreshes it, so a TV that woke up or went away shows as it is before the owner presses anything, and so does a
// press the gateway answers `not_a_screen` — that answer says the list it was read from is out of date.

import { createEffect, createSignal, type JSX } from "solid-js";
import type { MessageKey, Params } from "../i18n";
import { request, toApiError } from "./client";

export type ScreenKind = "video" | "photo";
/** Which library the item is in; the screen finds it there. */
export type PlayScope = "films" | "gallery";

/** One screen that declared `play-media` in its manifest. */
export interface Screen {
  id: string;
  name: string;
  icon: string | null;
  plays: ScreenKind[];
  online: boolean;
}

export interface PlayRequest {
  kind: ScreenKind;
  /** The media item's id, as the library gives it. Never bytes, never a token. */
  item: string;
  scope: PlayScope;
  /** The album the owner is in, so next and previous stay inside it. */
  album?: string;
  /** Where to start a video; absent means the screen's own saved position, else the start. */
  positionMs?: number;
}

/** What can go wrong: the contract's answers, plus ours when nothing answered at all. `not_a_screen` is the gateway's
 *  "that id is not a screen" — it reads to the owner exactly as `screen_unreachable` does, and is kept apart because it
 *  also says the remembered list of screens is out of date. */
export type PlayError = "bad_request" | "not_found" | "busy" | "unsupported" | "screen_unreachable" | "not_a_screen";

/** The code the gateway names for an id that is not a screen (`POST /v1/screens/{id}/play`, PLAY-ON-TV-CONTRACT.md).
 *  That answer is read from this code and from nothing else in the body: an unnamed 404, or a code that is not one of
 *  the contract's, is never the screen's own "the item is not there". */
const NOT_A_SCREEN = "not_a_screen";

export type PlayResult =
  | { ok: true; state: "playing" | "opening"; item: string }
  | { ok: false; error: PlayError; message: string };

/** The line near the button after a press: a key and its words, so the language may change under it. */
export interface Notice {
  key: MessageKey;
  params?: Params;
}

/** Where a press opens the list of screens (`mode` is the app's own menu rule, from the caller). */
export interface ScreenMenu {
  x: number;
  y: number;
  mode: "popover" | "sheet";
  title?: string;
}

/** One row of that list, shaped for the app's `ContextMenu`. */
export interface ScreenRow {
  id: string;
  label: string;
  disabled: boolean;
  icon?: JSX.Element;
  run: () => void | Promise<void>;
}

const [screenList, setScreenList] = createSignal<Screen[]>([]);
let cached: Screen[] | null = null;
let inflight: Promise<Screen[]> | null = null;
let failedAt = 0;
let watchingWake = false;

/** How long a read that could not be made is remembered, so a house with no screen does not ask on every mount. */
const FAILURE_TTL_MS = 45_000;

function normalizeScreen(raw: unknown): Screen | null {
  if (!raw || typeof raw !== "object") return null;
  const s = raw as Record<string, unknown>;
  if (typeof s.id !== "string" || !s.id) return null;
  const plays = Array.isArray(s.plays) ? s.plays.filter((k): k is ScreenKind => k === "video" || k === "photo") : [];
  return {
    id: s.id,
    name: typeof s.name === "string" && s.name ? s.name : s.id,
    icon: typeof s.icon === "string" ? s.icon : null,
    plays,
    online: s.online === true,
  };
}

/** The screens that can play `kind`: the awake ones first, an offline one still where its name can be read. */
export function screensFor(kind: ScreenKind): Screen[] {
  const matching = screenList().filter((s) => s.plays.includes(kind));
  return [...matching.filter((s) => s.online), ...matching.filter((s) => !s.online)];
}

function onWake(): void {
  if (document.visibilityState === "visible") void listScreens(true);
}

/** The screens, from the cache when it has one; `refresh` reads the gateway again. */
export function listScreens(refresh = false): Promise<Screen[]> {
  if (!watchingWake && typeof document !== "undefined") {
    watchingWake = true;
    document.addEventListener("visibilitychange", onWake);
  }
  if (cached && !refresh) return Promise.resolve(cached);
  // A read that recently failed is remembered for a short window: mounting another card asks again, and a house with
  // no screen would otherwise carry a request that cannot succeed into every render batch. A refresh (the app
  // coming back to the front) still re-reads, so a TV that woke up is found.
  if (!refresh && failedAt && Date.now() - failedAt < FAILURE_TTL_MS) return Promise.resolve(cached ?? []);
  if (inflight) return inflight;
  inflight = (async () => {
    let list: Screen[];
    try {
      const page = await request<{ screens?: unknown }>("GET", "/v1/screens");
      list = (Array.isArray(page?.screens) ? page.screens : []).map(normalizeScreen).filter((s): s is Screen => !!s);
      cached = list;
      failedAt = 0;
    } catch {
      // No route yet, or no way to it: keep what we knew, and remember for a short window that we could not read.
      failedAt = Date.now();
      list = cached ?? [];
    }
    setScreenList(list);
    return list;
  })().finally(() => {
    inflight = null;
  });
  return inflight;
}

/** Ask a screen to play an item. A refusal comes back as a result, never as a thrown error to show. */
export async function playOnScreen(id: string, req: PlayRequest): Promise<PlayResult> {
  const body: Record<string, unknown> = { kind: req.kind, item: req.item, scope: req.scope };
  if (req.album) body.album = req.album;
  if (typeof req.positionMs === "number") body.positionMs = Math.max(0, Math.round(req.positionMs));
  try {
    const answer = await request<{ ok?: unknown; error?: unknown; message?: unknown; code?: unknown; state?: unknown; item?: unknown }>(
      "POST", `/v1/screens/${encodeURIComponent(id)}/play`, { body },
    );
    // Success is the contract's own word, and only that word: an answer that does not say `ok: true` is not a cast,
    // whether it says it failed (a pass-through that lost its status) or says nothing at all (an empty body, a
    // proxy's HTML page, a plugin that quoted `"false"`). The player must not go quiet, and the owner must not be
    // told it is playing, when nothing was cast.
    const said = answer && typeof answer === "object" ? answer : null;
    if (!said || said.ok !== true) {
      const message = typeof said?.message === "string" ? said.message : "";
      const code = typeof said?.code === "string" && said.code ? said.code : "";
      return { ok: false, ...failureOf({ body: said, code, status: 200 }), message };
    }
    return {
      ok: true,
      state: said.state === "opening" ? "opening" : "playing",
      item: typeof said.item === "string" ? said.item : req.item,
    };
  } catch (e) {
    const err = toApiError(e);
    return { ok: false, ...failureOf(err), message: err.message };
  }
}

/** The shape `failureOf` reads: an `ApiError`, or a resolved body the gateway let through with a failure inside. */
interface FailureSource {
  body: unknown;
  code: string;
  status: number;
}

/** The contract's answer, or the gateway's own, or no answer at all: the one word the caller asks for. */
function failureOf(err: FailureSource): { error: PlayError } {
  const named = (err.body as { error?: unknown } | undefined)?.error;
  const code = typeof named === "string" && named ? named : err.code;
  if (code === "bad_request") return { error: "bad_request" };
  // The gateway's "that id is not a screen" answers 404 with this code of the contract: the screen itself is gone, so
  // it reads as one that did not answer. This word, and not a sentence of the body, is what tells the two 404s apart.
  // It is kept as its own answer because it also says our list of screens was wrong: `playOn` reads the list again.
  if (code === NOT_A_SCREEN) return { error: NOT_A_SCREEN };
  // Only the screen's own `not_found` may say the item is missing; a 404 naming no code of the contract is not an
  // answer from a screen at all, so it gets the same neutral line as the one above.
  if (code === "not_found") return { error: "not_found" };
  if (code === "busy" || err.status === 409) return { error: "busy" };
  if (code === "unsupported" || err.status === 415) return { error: "unsupported" };
  return { error: "screen_unreachable" };
}

/** What the owner reads after pressing: one short line per answer of the contract. */
export function noticeFor(result: PlayResult, name: string): Notice {
  if (result.ok) {
    return result.state === "opening"
      ? { key: "screens.opening", params: { name } }
      : { key: "screens.playing", params: { name } };
  }
  switch (result.error) {
    case "bad_request":
      return { key: "screens.badRequest" };
    case "not_found":
      return { key: "screens.notFound" };
    case "busy":
      return { key: "screens.busy" };
    case "unsupported":
      return { key: "screens.unsupported" };
    // A screen the gateway no longer knows reads as one that did not answer; nothing here changed for the owner.
    case "not_a_screen":
    default:
      return { key: "screens.unreachable" };
  }
}

export interface PlayOnTv {
  /** The screens that play this item's kind. */
  screens: () => Screen[];
  /** Whether to show the button at all. */
  available: () => boolean;
  /** Nothing to press: no screen of this kind is awake. */
  disabled: () => boolean;
  busy: () => boolean;
  picking: () => boolean;
  notice: () => Notice | null;
  /** The list of names, while it is open. */
  menu: () => ScreenMenu | null;
  /** Its rows: an offline screen keeps its name with the word for it, and cannot be picked. `offline` is that word,
   *  `icon` a factory called once per row so each row carries its own node — a DOM node lives in one place, so one
   *  element handed to every row would show only on the last. The names and the picking are here so every screen's
   *  list reads the same. */
  rows: (offline: string, icon?: () => JSX.Element) => ScreenRow[];
  /** The press itself: one screen plays at once, several open the list. `from` is the button. */
  press: (from: HTMLElement | null | undefined, mode: "popover" | "sheet", title?: string) => void;
  playOn: (screen: Screen) => Promise<void>;
  close: () => void;
}

/**
 * The button's state for one item: `item()` names what would be sent (null while there is nothing to cast) and must
 * read only stable state, so an open list of screens is not torn down on every tick; `onCast` runs once the screen
 * has taken it (the player uses it to pause itself); `positionMs` is read only when a request is built, at press
 * time — the player hands its fast-changing minute here so it never reaches the reactive getter.
 */
export function usePlayOnTv(
  item: () => PlayRequest | null,
  onCast?: (state: "playing" | "opening") => void,
  positionMs?: () => number | undefined,
): PlayOnTv {
  const [notice, setNotice] = createSignal<Notice | null>(null);
  const [menu, setMenu] = createSignal<ScreenMenu | null>(null);
  const [busy, setBusy] = createSignal(false);
  createEffect(() => void listScreens());
  // Another item is another question: its answer is not the last one's. The getter may read more than the id (the
  // player reads its position), so this only speaks when the id itself changes.
  let asked: string | null | undefined;
  createEffect(() => {
    const id = item()?.item ?? null;
    if (asked !== undefined && id !== asked) setNotice(null);
    asked = id;
  });

  const mine = () => screensFor(item()?.kind ?? "video");

  const playOn = async (screen: Screen): Promise<void> => {
    const base = item();
    if (!base || !screen.online || busy()) return;
    // The minute is read here, at press time, never in the reactive getter — so an open list does not depend on it.
    const pos = positionMs?.();
    const req: PlayRequest = pos === undefined ? base : { ...base, positionMs: pos };
    setMenu(null);
    setBusy(true);
    setNotice(null);
    try {
      const result = await playOnScreen(screen.id, req);
      setNotice(noticeFor(result, screen.name));
      // The gateway says that id is not a screen: our list is a lie, so it is dropped and read again — the row of a
      // screen the owner uninstalled goes away by itself instead of waiting for the app to come back to the front.
      if (!result.ok && result.error === NOT_A_SCREEN) void listScreens(true);
      if (result.ok) onCast?.(result.state);
    } finally {
      setBusy(false);
    }
  };

  return {
    screens: mine,
    available: () => !!item() && mine().length > 0,
    disabled: () => !mine().some((s) => s.online),
    busy,
    picking: () => !!menu(),
    notice,
    menu,
    press: (from, mode, title) => {
      const list = mine();
      if (!list.some((s) => s.online)) return;
      if (list.length === 1) return void playOn(list[0]!);
      if (menu()) return setMenu(null);
      const box = from?.getBoundingClientRect();
      setMenu({ x: box?.left ?? 0, y: (box?.bottom ?? 0) + 4, mode, title });
    },
    playOn,
    rows: (offline, icon) =>
      mine().map((s) => ({
        id: s.id,
        label: s.online ? s.name : `${s.name} · ${offline}`,
        disabled: !s.online,
        icon: icon?.(),
        run: () => playOn(s),
      })),
    close: () => setMenu(null),
  };
}

/** Tests: forget the cached list, so each one starts where the app does. */
export function resetScreens(): void {
  cached = null;
  inflight = null;
  failedAt = 0;
  setScreenList([]);
}
