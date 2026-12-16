import { createRoot, createSignal } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { IgItem } from "../api/instagram";
import { createFreshSrc, freshUrl, isExpired, keepSigned, signedExpiry } from "./instagramImages";

const NOW = 1_800_000_000;
const link = (exp: number, name = "abc") => `/v1/instagram/s/${exp}/deadbeef/${name}`;

function stubResign(answer: (urls: string[]) => Record<string, string>) {
  const calls: string[][] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      expect(url).toBe("/v1/instagram/resign");
      const urls = (JSON.parse(String(init?.body)) as { urls: string[] }).urls;
      calls.push(urls);
      return new Response(JSON.stringify({ ok: true, data: { urls: answer(urls) } }), { status: 200, headers: { "content-type": "application/json" } });
    }),
  );
  return calls;
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(NOW * 1000);
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("signed links", () => {
  it("reads the expiry of media and archive links only", () => {
    expect(signedExpiry(link(NOW))).toBe(NOW);
    expect(signedExpiry(`/v1/instagram/a/${NOW}/deadbeef/itm_1`)).toBe(NOW);
    expect(signedExpiry("/v1/instagram/s/9/x/fixture")).toBeNull();
    expect(signedExpiry("/v1/media/items/1/thumb")).toBeNull();
  });

  it("counts a link about to expire as expired", () => {
    expect(isExpired(link(NOW - 1), NOW)).toBe(true);
    expect(isExpired(link(NOW + 60), NOW)).toBe(true);
    expect(isExpired(link(NOW + 3600), NOW)).toBe(false);
    expect(isExpired("/v1/instagram/s/9/x/fixture", NOW)).toBe(false);
  });

  it("re-signs everything that asks at once in one request, and keeps a link it gets no answer for", async () => {
    const calls = stubResign(() => ({ [link(NOW - 5, "a")]: link(NOW + 3600, "a") }));
    const a = freshUrl(link(NOW - 5, "a"));
    const b = freshUrl(link(NOW - 5, "b"));
    await vi.advanceTimersByTimeAsync(30);
    expect(await a).toBe(link(NOW + 3600, "a"));
    expect(await b).toBe(link(NOW - 5, "b"));
    expect(calls).toEqual([[link(NOW - 5, "a"), link(NOW - 5, "b")]]);
    // A valid link asks nobody, unless it is known to have failed.
    expect(await freshUrl(link(NOW + 3600))).toBe(link(NOW + 3600));
    expect(calls).toHaveLength(1);
  });

  it("splits a batch past the request cap so one slow chunk can't starve the pictures queued after it", async () => {
    const calls = stubResign(() => ({}));
    const urls = Array.from({ length: 401 }, (_, i) => link(NOW - 5, `k${i}`));
    const results = urls.map((u) => freshUrl(u));
    await vi.advanceTimersByTimeAsync(30);
    await Promise.all(results);
    // 401 links: two parallel chunks (the cap, then the rest) rather than one huge request that stalls the grid.
    expect(calls.length).toBe(2);
    expect(calls[0]).toHaveLength(400);
    expect(calls[1]).toHaveLength(1);
  });
});

describe("createFreshSrc", () => {
  it("never shows an expired link: nothing, then the fresh one", async () => {
    const calls = stubResign(() => ({ [link(NOW - 5)]: link(NOW + 3600) }));
    await createRoot(async (dispose) => {
      const fresh = createFreshSrc(() => link(NOW - 5));
      expect(fresh.src()).toBe("");
      await vi.advanceTimersByTimeAsync(30);
      expect(fresh.src()).toBe(link(NOW + 3600));
      expect(calls).toHaveLength(1);
      dispose();
    });
  });

  it("re-asks a failing picture with a bounded backoff, then gives up and stops asking (IGW-05)", async () => {
    vi.spyOn(Math, "random").mockReturnValue(0);
    const calls = stubResign((urls) => Object.fromEntries(urls.map((u) => [u, link(NOW + 3600)])));
    const giveUp = vi.fn();
    await createRoot(async (dispose) => {
      const fresh = createFreshSrc(() => link(NOW + 3600), giveUp);
      expect(fresh.src()).toBe(link(NOW + 3600));
      expect(fresh.failed()).toBe(false);
      await vi.advanceTimersByTimeAsync(0);
      // Five failures each re-sign with a longer wait (0, 3, 15, 30, 60 s) and a fresh `?r=` so the tile reloads.
      for (let i = 1; i <= 5; i += 1) {
        fresh.onError();
        expect(fresh.retrying()).toBe(true);
        expect(fresh.failed()).toBe(false);
        await vi.advanceTimersByTimeAsync(60_100);
        expect(fresh.src()).toBe(`${link(NOW + 3600)}?r=${i}`);
      }
      // The sixth gives up for good: it says so once and schedules nothing more.
      fresh.onError();
      expect(fresh.failed()).toBe(true);
      expect(giveUp).toHaveBeenCalledTimes(1);
      const asked = calls.length;
      await vi.advanceTimersByTimeAsync(600_000);
      expect(calls.length).toBe(asked); // no retry storm: nothing left scheduled once failed
      expect(giveUp).toHaveBeenCalledTimes(1);
      // The tile's "Try again" starts the attempts over and asks once more.
      fresh.retry();
      expect(fresh.failed()).toBe(false);
      fresh.onError();
      await vi.advanceTimersByTimeAsync(60_100);
      expect(fresh.src()).toBe(`${link(NOW + 3600)}?r=1`);
      expect(calls.length).toBe(asked + 1);
      dispose();
    });
  });

  it("counts a rejected resign as a failure and reaches a terminal state without a storm (IGW-05)", async () => {
    vi.spyOn(Math, "random").mockReturnValue(0);
    let asked = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo | URL) => {
        expect(String(url)).toBe("/v1/instagram/resign");
        asked += 1;
        return new Response(JSON.stringify({ ok: false, error: "nope" }), { status: 403, headers: { "content-type": "application/json" } });
      }),
    );
    const giveUp = vi.fn();
    await createRoot(async (dispose) => {
      const fresh = createFreshSrc(() => link(NOW - 5), giveUp); // expired: it resigns before showing
      expect(fresh.src()).toBe("");
      await vi.advanceTimersByTimeAsync(60_000_000); // run out the whole bounded schedule
      expect(fresh.failed()).toBe(true);
      expect(giveUp).toHaveBeenCalledTimes(1);
      const settled = asked;
      expect(settled).toBeLessThanOrEqual(7); // at most MAX_ATTEMPTS, never an unbounded loop
      await vi.advanceTimersByTimeAsync(600_000);
      expect(asked).toBe(settled); // terminal: nothing left scheduled
      dispose();
    });
  });

  it("keeps its attempt count across a re-signing of the same picture, and starts over on a different one (IGW-05)", async () => {
    vi.spyOn(Math, "random").mockReturnValue(0);
    stubResign((urls) => Object.fromEntries(urls.map((u) => [u, u]))); // resign hands the same link back
    await createRoot(async (dispose) => {
      const [url, setUrl] = createSignal(link(NOW + 3600, "abc"));
      const fresh = createFreshSrc(url);
      await vi.advanceTimersByTimeAsync(0);
      fresh.onError(); // attempt 1
      await vi.advanceTimersByTimeAsync(60_100);
      expect(fresh.src()).toBe(`${link(NOW + 3600, "abc")}?r=1`);
      // The page hands a freshly signed copy of the SAME picture (same media key): not a new attempt.
      setUrl(link(NOW + 4000, "abc"));
      await vi.advanceTimersByTimeAsync(0);
      // The count survived, so this is attempt 2 (`?r=2`), not a silent restart at 1.
      fresh.onError();
      await vi.advanceTimersByTimeAsync(60_100);
      expect(fresh.src()).toBe(`${link(NOW + 4000, "abc")}?r=2`);
      dispose();
    });
  });

  it("a picture that loads clears the retry state", async () => {
    stubResign((urls) => Object.fromEntries(urls.map((u) => [u, u])));
    await createRoot(async (dispose) => {
      const fresh = createFreshSrc(() => link(NOW + 3600));
      await vi.advanceTimersByTimeAsync(0);
      fresh.onError();
      expect(fresh.retrying()).toBe(true);
      fresh.onLoad();
      expect(fresh.retrying()).toBe(false);
      expect(fresh.failed()).toBe(false);
      dispose();
    });
  });
});

describe("keepSigned", () => {
  const item = (exp: number, caption = "c"): IgItem => ({ id: "a", kind: "image", url: link(exp), thumbUrl: link(exp, "t"), caption });

  it("keeps the object when only good signatures changed, so its tile does not reload", () => {
    const old = item(NOW + 3600);
    expect(keepSigned([old], [item(NOW + 4500)])[0]).toBe(old);
  });

  it("takes the new one when anything else changed, or the old link is about to expire", () => {
    const changed = item(NOW + 4500, "new caption");
    expect(keepSigned([item(NOW + 3600)], [changed])[0]).toBe(changed);
    const fresh = item(NOW + 4500);
    expect(keepSigned([item(NOW + 300)], [fresh])[0]).toBe(fresh);
  });
});
