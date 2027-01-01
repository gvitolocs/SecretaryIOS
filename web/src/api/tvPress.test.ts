import { createRoot } from "solid-js";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { stubFetch } from "../test/fetch";
import {
  listScreens,
  resetScreens,
  tvPressOf,
  usePlayOnTv,
  type PlayRequest,
  type Screen,
} from "./screens";

// TC-C072: the button the owner can always find in the Theater and the film player. What one press does is the pure
// `tvPressOf`, and the hook around it answers with the list as it stands — including the case the older rule had no
// answer for: a house with nothing to name.

const LIVING: Screen = { id: "plug_chromecast", name: "Living Room TV", icon: null, plays: ["video", "photo"], online: true };
const KITCHEN: Screen = { id: "plug_kitchen", name: "Kitchen", icon: null, plays: ["video"], online: false };
const BEDROOM: Screen = { id: "plug_bedroom", name: "Bedroom TV", icon: null, plays: ["video"], online: true };

const REQ: PlayRequest = { kind: "video", item: "itm_up", scope: "films", album: "alb_dansk" };

/** Routes of the contract, faked: the list the app reads and the answer a press gets. */
function serve(screens: Screen[], answer: { status?: number; body?: unknown } = { body: { ok: true, state: "playing", item: "itm_up" } }) {
  return stubFetch((call) => {
    if (call.method === "GET" && call.url === "/v1/screens") return { body: { screens } };
    if (call.method === "POST" && call.url.startsWith("/v1/screens/")) return answer;
    return { status: 404, body: {} };
  });
}

function castFor(req: () => PlayRequest | null, always: boolean | (() => boolean) = true) {
  let out!: ReturnType<typeof usePlayOnTv>;
  createRoot(() => {
    out = usePlayOnTv(req, undefined, undefined, { always });
  });
  return out;
}

const screen = (name: string, online: boolean): Screen => ({ id: `plug_${name}`, name, icon: null, plays: ["video"], online });

beforeEach(() => resetScreens());

describe("the rule behind a press", () => {
  it("plays at once on the only screen that is awake", () => {
    expect(tvPressOf([LIVING])).toBe("play");
  });

  it("opens the list when there is more than one name, awake or not", () => {
    expect(tvPressOf([LIVING, BEDROOM])).toBe("pick");
    expect(tvPressOf([LIVING, KITCHEN])).toBe("pick");
    // Every screen asleep is still a list the owner can read — the names are there, marked as they are.
    expect(tvPressOf([KITCHEN])).toBe("pick");
    expect(tvPressOf([KITCHEN, screen("Garage", false)])).toBe("pick");
  });

  it("says the TV is missing when there is nothing to name", () => {
    expect(tvPressOf([])).toBe("setup");
  });
});

describe("the button where it is always findable", () => {
  it("shows with no screen listed, and does not without the page asking for it", async () => {
    serve([]);
    const always = castFor(() => REQ);
    await listScreens();
    expect(always.shown()).toBe(true);
    expect(always.available()).toBe(false);
    expect(always.disabled()).toBe(false);
    expect(always.action()).toBe("setup");

    const gallery = castFor(() => REQ, false);
    expect(gallery.shown()).toBe(false);
    expect(gallery.disabled()).toBe(true);

    // Nothing to cast for is nothing to press, however the page reads.
    expect(castFor(() => null).shown()).toBe(false);
  });

  it("opens the sheet of what is missing, and closes it again", async () => {
    serve([]);
    const cast = castFor(() => REQ);
    await listScreens();
    cast.press(null, "sheet", "Up");
    expect(cast.setup()).toEqual({ x: 0, y: 4, mode: "sheet", title: undefined });
    expect(cast.menu()).toBeNull();
    cast.press(null, "sheet");
    expect(cast.setup()).toBeNull();
    cast.close();
  });

  it("reads the list again on *Check again*, and takes the next press from the answer", async () => {
    let listed: Screen[] = [];
    const calls = stubFetch((call) =>
      call.method === "GET"
        ? { body: { screens: listed } }
        : { body: { ok: true, state: "playing", item: "itm_up" } },
    );
    const cast = castFor(() => REQ);
    await listScreens();
    expect(cast.action()).toBe("setup");
    cast.press(null, "sheet");

    // The TV came home while the sheet was open, and *Check again* is the asking that finds it.
    listed = [LIVING];
    cast.recheck();
    expect(cast.setup()).toBeNull();
    await vi.waitFor(() => expect(cast.action()).toBe("play"));
    expect(calls.filter((c) => c.url === "/v1/screens")).toHaveLength(2);

    cast.press(null, "sheet");
    expect(cast.setup()).toBeNull();
    await vi.waitFor(() => expect(cast.notice()).toEqual({ key: "screens.playing", params: { name: "Living Room TV" } }));
    expect(calls.some((c) => c.url === "/v1/screens/plug_chromecast/play")).toBe(true);
  });

  it("waits for the house's first answer rather than naming a television that is not there", async () => {
    const calls = serve([LIVING]);
    const cast = castFor(() => REQ);
    // The press is made while the read of the screens is still on its way, so the answer it gets is the one that comes.
    cast.press(null, "sheet", "Up");
    expect(cast.setup()).toBeNull();
    expect(cast.menu()).toBeNull();
    await vi.waitFor(() => expect(cast.notice()).toEqual({ key: "screens.playing", params: { name: "Living Room TV" } }));
    expect(calls.some((c) => c.url === "/v1/screens/plug_chromecast/play")).toBe(true);
  });

  it("names the missing television once the house answered, and never before the page asked it to", async () => {
    serve([]);
    const cast = castFor(() => REQ);
    cast.press(null, "sheet");
    expect(cast.setup()).toBeNull();
    await vi.waitFor(() => expect(cast.setup()).not.toBeNull());

    // A page that did not ask for the always-findable button keeps the silence it had.
    const gallery = castFor(() => REQ, false);
    gallery.press(null, "sheet");
    expect(gallery.setup()).toBeNull();
    expect(gallery.menu()).toBeNull();
  });

  it("opens the list of names, asleep ones included, and never a sheet beside it", async () => {
    serve([LIVING, KITCHEN]);
    const cast = castFor(() => REQ);
    await listScreens();
    expect(cast.action()).toBe("pick");
    cast.press(null, "popover", "Up");
    expect(cast.menu()).toEqual({ x: 0, y: 4, mode: "popover", title: "Up" });
    expect(cast.setup()).toBeNull();
    expect(cast.rows("Offline").map((r) => [r.label, r.disabled])).toEqual([
      ["Living Room TV", false],
      ["Kitchen · Offline", true],
    ]);
  });

  it("will not press for a screen that is asleep, and will for one that is not", async () => {
    serve([KITCHEN]);
    const cast = castFor(() => REQ);
    await listScreens();
    // One name, asleep: the list is what the owner needs to see, so a press opens it.
    expect(cast.action()).toBe("pick");
    cast.press(null, "sheet");
    expect(cast.setup()).toBeNull();
    expect(cast.menu()).not.toBeNull();
    await cast.playOn(KITCHEN);
    expect(cast.notice()).toBeNull();
  });

  it("follows the page it is on, which is the player's own answer for a library", async () => {
    serve([]);
    let films = false;
    const cast = castFor(() => REQ, () => films);
    await listScreens();
    expect(cast.shown()).toBe(false);
    films = true;
    expect(cast.shown()).toBe(true);
    expect(cast.disabled()).toBe(false);
  });
});

describe("the mark that a screen has the film", () => {
  it("comes with the screen's answer and goes with the next one", async () => {
    let answer: { status?: number; body?: unknown } = { body: { ok: true, state: "playing", item: "itm_up" } };
    stubFetch((call) =>
      call.method === "GET"
        ? { body: { screens: [LIVING, BEDROOM] } }
        : answer,
    );
    const cast = castFor(() => REQ);
    await listScreens();
    expect(cast.onAir()).toBe(false);
    await cast.playOn(BEDROOM);
    expect(cast.onAir()).toBe(true);

    // The owner asks the other screen and it refuses: the mark belongs to the answer, not to the last hope.
    answer = { status: 409, body: { ok: false, error: "busy", message: "a call is on screen" } };
    await cast.playOn(LIVING);
    expect(cast.onAir()).toBe(false);

    answer = { body: { ok: true, state: "opening", item: "itm_up" } };
    await cast.playOn(LIVING);
    expect(cast.onAir()).toBe(true);
  });

  it("marks the film it was cast, not the one next to it", async () => {
    serve([LIVING]);
    await listScreens();
    const cast = castFor(() => REQ);
    await cast.playOn(LIVING);
    expect(cast.onAir()).toBe(true);

    let asked: PlayRequest = REQ;
    const other = castFor(() => asked);
    expect(other.onAir()).toBe(true);
    asked = { ...REQ, item: "itm_cars" };
    expect(other.onAir()).toBe(false);
  });

  it("leaves after ten minutes of nothing", async () => {
    vi.useFakeTimers();
    try {
      serve([LIVING]);
      await listScreens();
      const cast = castFor(() => REQ);
      await cast.playOn(LIVING);
      expect(cast.onAir()).toBe(true);
      vi.advanceTimersByTime(600_000 - 1);
      expect(cast.onAir()).toBe(true);
      vi.advanceTimersByTime(1);
      expect(cast.onAir()).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("is not there for a film nobody is casting", () => {
    serve([LIVING]);
    expect(castFor(() => null).onAir()).toBe(false);
  });
});
