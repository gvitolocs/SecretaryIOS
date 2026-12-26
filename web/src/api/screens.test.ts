import { createRoot, createSignal } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { setLocale, t } from "../i18n";
import { stubFetch } from "../test/fetch";
import {
  listScreens,
  noticeFor,
  playOnScreen,
  resetScreens,
  screensFor,
  usePlayOnTv,
  type PlayError,
  type PlayRequest,
  type PlayResult,
  type Screen,
} from "./screens";

// The gateway's two routes, faked here: the screens are store plugins, and the other half of TC-C049 builds
// them on the server at the same time.

const LIVING = { id: "plug_chromecast", name: "Living Room TV", icon: null, plays: ["video", "photo"], online: true };
const KITCHEN = { id: "plug_kitchen", name: "Kitchen", icon: null, plays: ["video"], online: false };
const FRAME = { id: "plug_frame", name: "Hall frame", icon: "tv", plays: ["photo"], online: true };

/** Every route the client is allowed to call, with the screen's answer for `POST …/play`. */
function gateway(answer: unknown, status = 200) {
  return stubFetch((call) => {
    if (call.method === "GET" && call.url === "/v1/screens") return { body: { screens: [LIVING, KITCHEN, FRAME] } };
    if (call.method === "POST" && call.url.startsWith("/v1/screens/")) return { status, body: answer };
    return { status: 404, body: {} };
  });
}

const REQ: PlayRequest = { kind: "video", item: "itm_up", scope: "films", album: "alb_dansk", positionMs: 42_000 };

/** How a screen list looks to the app. */
function serveScreens(...screens: unknown[]) {
  stubFetch((call) => {
    if (call.method === "GET") return { body: { screens } };
    return { body: { ok: true, state: "playing", item: "itm_up" } };
  });
}

function showVisibility(on: boolean): void {
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => (on ? "visible" : "hidden") });
}

beforeEach(() => {
  resetScreens();
  setLocale("en");
});

afterEach(() => {
  Reflect.deleteProperty(document, "visibilityState");
});

describe("the screen list", () => {
  it("comes from GET /v1/screens, typed as the contract gives it", async () => {
    const calls = gateway({});
    const list = await listScreens();
    expect(calls).toEqual([expect.objectContaining({ method: "GET", url: "/v1/screens", credentials: "same-origin" })]);
    expect(list).toEqual([
      { id: "plug_chromecast", name: "Living Room TV", icon: null, plays: ["video", "photo"], online: true },
      { id: "plug_kitchen", name: "Kitchen", icon: null, plays: ["video"], online: false },
      { id: "plug_frame", name: "Hall frame", icon: "tv", plays: ["photo"], online: true },
    ]);
  });

  it("is read once for the session", async () => {
    const calls = gateway({});
    await listScreens();
    await listScreens();
    await Promise.all([listScreens(), listScreens()]);
    expect(calls).toHaveLength(1);
  });

  it("comes again when the app returns to the front", async () => {
    const calls = gateway({});
    await listScreens();
    showVisibility(false);
    document.dispatchEvent(new Event("visibilitychange"));
    expect(calls).toHaveLength(1);
    showVisibility(true);
    document.dispatchEvent(new Event("visibilitychange"));
    await vi.waitFor(() => expect(calls).toHaveLength(2));
  });

  it("keeps the screens it knew when the gateway stops answering, and remembers a failed read for a short window", async () => {
    gateway({});
    await listScreens();
    stubFetch(() => ({ status: 500, body: {} }));
    // A refresh that cannot be made keeps the last known list rather than replacing it with the failure.
    expect((await listScreens(true)).map((s) => s.name)).toEqual(["Living Room TV", "Kitchen", "Hall frame"]);

    resetScreens();
    stubFetch(() => ({ status: 503, body: {} }));
    // Nothing was known and the read failed: an empty answer, and the failure is now remembered.
    expect(await listScreens()).toEqual([]);
    const calls = gateway({});
    // A house with no screen is not asked again on every mount: the remembered failure answers within its window.
    expect(await listScreens()).toEqual([]);
    expect(calls).toHaveLength(0);
    // Coming back to the front (a refresh) asks again, and a success clears the memory.
    expect((await listScreens(true)).map((s) => s.id)).toContain("plug_chromecast");
    expect(calls).toHaveLength(1);
  });

  // The window of a failed read has an end (FAILURE_TTL_MS, 45 s): past it the app asks the gateway again without
  // waiting for a refresh, so a house whose gateway was briefly down does not stay buttonless forever.
  it("asks again once the window of a failed read has passed", async () => {
    vi.useFakeTimers();
    try {
      stubFetch(() => ({ status: 503, body: {} }));
      expect(await listScreens()).toEqual([]);
      const calls = gateway({});
      expect(await listScreens()).toEqual([]);
      expect(calls).toHaveLength(0);
      vi.setSystemTime(Date.now() + 46_000);
      expect((await listScreens()).map((s) => s.id)).toContain("plug_chromecast");
      expect(calls).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("is empty for a body that is not a list of screens", async () => {
    serveScreens(null, { name: "no id" }, { id: "x", plays: "video" });
    expect(await listScreens()).toEqual([{ id: "x", name: "x", icon: null, plays: [], online: false }]);
  });

  it("sorts the awake screens first, and by kind", async () => {
    gateway({});
    await listScreens();
    expect(screensFor("photo").map((s) => s.name)).toEqual(["Living Room TV", "Hall frame"]);
    expect(screensFor("video").map((s) => s.name)).toEqual(["Living Room TV", "Kitchen"]);
  });
});

describe("asking a screen to play", () => {
  it("sends the contract's body to the screen's route", async () => {
    const calls = gateway({ ok: true, state: "playing", item: "itm_up" });
    await listScreens();
    expect(await playOnScreen("plug_chromecast", REQ)).toEqual({ ok: true, state: "playing", item: "itm_up" });
    expect(calls.at(-1)).toEqual(
      expect.objectContaining({
        method: "POST",
        url: "/v1/screens/plug_chromecast/play",
        body: { kind: "video", item: "itm_up", scope: "films", album: "alb_dansk", positionMs: 42000 },
      }),
    );
    expect(calls.at(-1)!.headers["x-secretary-csrf"]).toBe("1");
  });

  it("leaves out what the owner did not give, and encodes the screen's id", async () => {
    const calls = gateway({ ok: true, state: "opening", item: "itm_up" });
    await playOnScreen("plug/1", { kind: "photo", item: "img_9", scope: "gallery" });
    expect(calls.at(-1)!.url).toBe("/v1/screens/plug%2F1/play");
    expect(calls.at(-1)!.body).toEqual({ kind: "photo", item: "img_9", scope: "gallery" });
    expect(await playOnScreen("plug_kitchen", REQ)).toEqual({ ok: true, state: "opening", item: "itm_up" });
  });

  it("reads a state we did not expect as playing", async () => {
    gateway({ ok: true, item: "itm_up" });
    expect(await playOnScreen("plug_chromecast", REQ)).toEqual({ ok: true, state: "playing", item: "itm_up" });
  });

  for (const [status, body, error] of [
    [400, { ok: false, error: "bad_request", message: "kind must be video or photo" }, "bad_request"],
    [404, { ok: false, error: "not_found", message: "no such item" }, "not_found"],
    [409, { ok: false, error: "busy", message: "a call is on screen" }, "busy"],
    [415, { ok: false, error: "unsupported", message: "no HEIC here" }, "unsupported"],
    [502, { ok: false, error: "screen_unreachable", message: "connection refused" }, "screen_unreachable"],
    // An id that is not a screen: the gateway's own 404, which names `not_a_screen`. The screen is gone, not the film.
    [404, { ok: false, error: "not_a_screen", message: "no such plugin" }, "not_a_screen"],
    // …and the same answer from a gateway that names nothing at all: still not the screen's own "the film is missing".
    [404, { ok: false, message: "Not found." }, "screen_unreachable"],
    // A 200 that never said `ok: true` — an empty body, or a proxy's page, with nothing of the contract in it.
    [200, {}, "screen_unreachable"],
  ] as const) {
    it(`keeps the contract's ${error} for a ${status}`, async () => {
      gateway(body, status);
      expect(await playOnScreen("plug_chromecast", REQ)).toMatchObject({ ok: false, error });
    });
  }

  // The two 404s of the contract are different questions (finding 6, pinned from both sides by N3): the gateway names
  // its `not_a_screen`, and only the screen's own `not_found` may say the item is missing. The words around the code
  // are asked nothing — the same message in both answers must not move the line the owner reads.
  it("tells the gateway's not_a_screen from the screen's own not_found", async () => {
    const line = (n: ReturnType<typeof noticeFor>) => t(n.key, n.params);
    gateway({ ok: false, error: "not_a_screen", message: "no such item" }, 404);
    const gone = await playOnScreen("plug_chromecast", REQ);
    expect(gone).toMatchObject({ ok: false, error: "not_a_screen" });
    expect(line(noticeFor(gone, "Living Room TV"))).toBe("The screen did not answer.");
    gateway({ ok: false, error: "not_found", message: "no such item" }, 404);
    const missing = await playOnScreen("plug_chromecast", REQ);
    expect(missing).toMatchObject({ ok: false, error: "not_found" });
    expect(line(noticeFor(missing, "Living Room TV"))).toBe("The screen can't find it.");
  });

  it("is unreachable when nothing answers at all", async () => {
    stubFetch(() => {
      throw new TypeError("Failed to fetch");
    });
    expect(await playOnScreen("plug_chromecast", REQ)).toMatchObject({ ok: false, error: "screen_unreachable" });
  });

  it("reads a 200 whose body says it failed as that failure, never as a success", async () => {
    gateway({ ok: false, error: "busy", message: "a call is on screen" }, 200);
    expect(await playOnScreen("plug_chromecast", REQ)).toMatchObject({ ok: false, error: "busy" });
    // A 200 that failed without naming a reason is the screen itself being gone, not the film.
    gateway({ ok: false, message: "no plugin" }, 200);
    expect(await playOnScreen("plug_chromecast", REQ)).toMatchObject({ ok: false, error: "screen_unreachable" });
  });
});

describe("the line the owner reads", () => {
  const line = (n: ReturnType<typeof noticeFor>) => t(n.key, n.params);
  const refused = (error: PlayError): PlayResult => ({ ok: false, error, message: "kind must be video or photo" });

  it("has one for every answer of the contract, and never a raw error", () => {
    expect(line(noticeFor({ ok: true, state: "playing", item: "i" }, "Living Room TV"))).toBe("Playing on Living Room TV.");
    expect(line(noticeFor({ ok: true, state: "opening", item: "i" }, "Kitchen"))).toBe("Opening on Kitchen.");
    expect(line(noticeFor(refused("screen_unreachable"), "Kitchen"))).toBe("The screen did not answer.");
    expect(line(noticeFor(refused("unsupported"), "Kitchen"))).toBe("It can't play this.");
    expect(line(noticeFor(refused("busy"), "Kitchen"))).toBe("The screen is busy.");
    expect(line(noticeFor(refused("not_found"), "Kitchen"))).toBe("The screen can't find it.");
    expect(line(noticeFor(refused("bad_request"), "Kitchen"))).toBe("The screen did not take that.");
  });

  it("comes in every language the app has", () => {
    const notice = noticeFor({ ok: false, error: "busy", message: "a call is on screen" }, "Kitchen");
    setLocale("it");
    expect(t(notice.key, notice.params)).toBe("Lo schermo è occupato.");
    setLocale("da");
    expect(t(notice.key, notice.params)).toBe("Skærmen er optaget.");
  });
});

describe("the button's state", () => {
  /** The controller as a component's setup would use it. */
  function controller(req: () => PlayRequest | null, onCast?: (state: "playing" | "opening") => void) {
    let out!: ReturnType<typeof usePlayOnTv>;
    createRoot(() => {
      out = usePlayOnTv(req, onCast);
    });
    return out;
  }

  it("waits for a screen that plays this kind", async () => {
    gateway({});
    const cast = controller(() => REQ);
    expect(cast.available()).toBe(false);
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    expect(cast.screens().map((s) => s.id)).toEqual(["plug_chromecast", "plug_kitchen"]);
    const photo = controller(() => ({ ...REQ, kind: "photo" }));
    await vi.waitFor(() => expect(photo.screens().map((s) => s.name)).toEqual(["Living Room TV", "Hall frame"]));
    expect(controller(() => null).available()).toBe(false);
  });

  it("plays at once on the only screen", async () => {
    serveScreens(LIVING);
    const cast = controller(() => REQ);
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    cast.press(null, "popover");
    expect(cast.menu()).toBeNull();
    await vi.waitFor(() => expect(cast.notice()).toEqual({ key: "screens.playing", params: { name: "Living Room TV" } }));
  });

  it("opens the list of names when there are several, and plays on the one picked", async () => {
    const calls = gateway({ ok: true, state: "opening", item: "itm_up" });
    const cast = controller(() => REQ);
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    cast.press(null, "popover", "Up");
    expect(cast.menu()).toEqual({ x: 0, y: 4, mode: "popover", title: "Up" });
    cast.close();
    expect(cast.menu()).toBeNull();
    await cast.playOn(cast.screens()[0]!);
    expect(calls.at(-1)!.url).toBe("/v1/screens/plug_chromecast/play");
    await vi.waitFor(() => expect(cast.notice()).toEqual({ key: "screens.opening", params: { name: "Living Room TV" } }));
  });

  it("sends where the player is and pauses only once the screen has taken it", async () => {
    gateway({ ok: true, state: "playing", item: "itm_up" });
    const pauses = vi.fn();
    const cast = controller(() => REQ, pauses);
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    await cast.playOn(cast.screens()[0]!);
    expect(pauses).toHaveBeenCalledTimes(1);
  });

  it("does not pause, and says so, when the screen refuses", async () => {
    gateway({ ok: false, error: "busy", message: "a call is on screen" }, 409);
    const pauses = vi.fn();
    const cast = controller(() => REQ, pauses);
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    await cast.playOn(cast.screens()[0]!);
    expect(cast.notice()).toEqual({ key: "screens.busy" });
    expect(cast.busy()).toBe(false);
    expect(pauses).not.toHaveBeenCalled();
  });

  it("does not pause for a 200 whose body says it failed", async () => {
    gateway({ ok: false, error: "busy", message: "a call is on screen" }, 200);
    const pauses = vi.fn();
    const cast = controller(() => REQ, pauses);
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    await cast.playOn(cast.screens()[0]!);
    expect(cast.notice()).toEqual({ key: "screens.busy" });
    expect(pauses).not.toHaveBeenCalled();
  });

  // The silent 200: a body that never said `ok: true` (an empty answer, a proxy's page) promised nothing, so it is a
  // failure and the film here keeps playing.
  it("does not pause for a 200 that never said it worked", async () => {
    gateway({}, 200);
    const pauses = vi.fn();
    const cast = controller(() => REQ, pauses);
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    await cast.playOn(cast.screens()[0]!);
    expect(cast.notice()).toEqual({ key: "screens.unreachable" });
    expect(pauses).not.toHaveBeenCalled();
  });

  it("keeps an offline screen in the list and never plays on it", async () => {
    gateway({});
    const cast = controller(() => REQ);
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    const asleep = cast.screens().find((s) => !s.online) as Screen;
    expect(asleep.name).toBe("Kitchen");
    await cast.playOn(asleep);
    expect(cast.notice()).toBeNull();

    resetScreens();
    serveScreens(KITCHEN);
    const alone = controller(() => REQ);
    await vi.waitFor(() => expect(alone.available()).toBe(true));
    expect(alone.disabled()).toBe(true);
    alone.press(null, "popover");
    expect(alone.menu()).toBeNull();
  });

  // A screen the owner uninstalled keeps its row in the remembered list until something reads the list again. The
  // answer that proves it gone is the one that does it, and the line the owner reads is unchanged.
  it("reads the list again when the gateway says that id is not a screen, so the row of a removed one goes", async () => {
    let awake = [LIVING, KITCHEN];
    stubFetch((call) =>
      call.method === "GET"
        ? { body: { screens: awake } }
        : { status: 404, body: { ok: false, error: "not_a_screen", message: "no such plugin" } },
    );
    const cast = controller(() => REQ);
    await vi.waitFor(() => expect(cast.screens().map((s) => s.id)).toEqual(["plug_chromecast", "plug_kitchen"]));
    // The owner disables the Chromecast plugin while this page is open: nothing else has asked the gateway since, so
    // the row is still there and still pickable — until a press is answered `not_a_screen`.
    awake = [KITCHEN];
    await cast.playOn(cast.screens()[0]!);
    expect(cast.notice()).toEqual({ key: "screens.unreachable" });
    await vi.waitFor(() => expect(cast.screens().map((s) => s.id)).toEqual(["plug_kitchen"]));
  });

  it("names its rows the same way wherever the list is opened", async () => {
    gateway({});
    const cast = controller(() => REQ);
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    expect(cast.rows("Offline").map((r) => [r.label, r.disabled])).toEqual([
      ["Living Room TV", false],
      ["Kitchen · Offline", true],
    ]);
    expect(cast.rows("Offline")[0]!.id).toBe("plug_chromecast");
  });

  it("gives every row of the list its own icon", async () => {
    gateway({});
    const cast = controller(() => REQ);
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    let made = 0;
    const icon = () => {
      made++;
      return document.createElementNS("http://www.w3.org/2000/svg", "svg");
    };
    const rows = cast.rows("Offline", icon);
    expect(rows).toHaveLength(2);
    // A DOM node lives in one place: handing one element to every row would leave all but the last iconless.
    expect(rows[0]!.icon).toBeInstanceOf(SVGElement);
    expect(rows[0]!.icon).not.toBe(rows[1]!.icon);
    expect(made).toBe(2);
  });

  it("forgets the last answer when the item changes, as it does in a viewer that pages", async () => {
    gateway({ ok: true, state: "playing", item: "itm_up" });
    let cast!: ReturnType<typeof usePlayOnTv>;
    const [req, setReq] = createSignal<PlayRequest>(REQ);
    createRoot(() => {
      cast = usePlayOnTv(() => req());
    });
    await vi.waitFor(() => expect(cast.available()).toBe(true));
    await cast.playOn(cast.screens()[0]!);
    expect(cast.notice()).not.toBeNull();
    setReq({ ...REQ, item: "itm_cars" });
    await vi.waitFor(() => expect(cast.notice()).toBeNull());
  });
});
