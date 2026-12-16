import { createRoot, createSignal } from "solid-js";
import { describe, expect, it } from "vitest";
import { deferred } from "../test/fetch";
import { pageCache } from "./pageCache";
import { createCached } from "./swr";

const flush = () => new Promise((r) => setTimeout(r, 0));

describe("createCached", () => {
  it("shows the stored copy before the server answers, then the answer, which it stores", async () => {
    await pageCache.put("notebooks:detail:nb1", "notebooks", { name: "Old" });
    const answer = deferred<{ name: string }>();
    await createRoot(async (dispose) => {
      const c = createCached("notebooks", () => "notebooks:detail:nb1", () => answer.promise);
      expect(c.value()).toEqual({ name: "Old" });
      await flush();
      expect(c.updating()).toBe(true);
      expect(c.loading()).toBe(false);
      answer.resolve({ name: "New" });
      await flush();
      expect(c.value()).toEqual({ name: "New" });
      expect(c.updating()).toBe(false);
      expect(pageCache.peek("notebooks:detail:nb1")?.value).toEqual({ name: "New" });
      dispose();
    });
  });

  it("keeps the copy when a refresh fails; reports the error only with nothing to show", async () => {
    await pageCache.put("notebooks:list:exclude", "notebooks", ["a"]);
    await createRoot(async (dispose) => {
      const kept = createCached("notebooks", () => "notebooks:list:exclude", () => Promise.reject(new Error("offline")));
      const empty = createCached("notebooks", () => "notebooks:list:all", () => Promise.reject(new Error("offline")));
      await flush();
      await flush();
      expect(kept.value()).toEqual(["a"]);
      expect(kept.error()).toBeNull();
      expect(empty.value()).toBeUndefined();
      expect(empty.error()).toBeInstanceOf(Error);
      dispose();
    });
  });

  it("refreshing the same key keeps the value on screen even after its copy was cleared; a new key starts from its own", async () => {
    await pageCache.put("notebooks:detail:nb1", "notebooks", { name: "One" });
    const [id, setId] = createSignal("nb1");
    const later = deferred<{ name: string }>();
    await createRoot(async (dispose) => {
      let calls = 0;
      const c = createCached("notebooks", () => `notebooks:detail:${id()}`, () => (++calls === 1 ? Promise.resolve({ name: "One" }) : later.promise));
      await flush();
      await pageCache.clear("notebooks");
      void c.refresh();
      expect(c.value()).toEqual({ name: "One" });
      setId("nb2");
      await flush();
      expect(c.value()).toBeUndefined();
      expect(c.loading()).toBe(true);
      later.resolve({ name: "Two" });
      await flush();
      expect(c.value()).toEqual({ name: "Two" });
      dispose();
    });
  });

  it("rejects a poll write whose generation a newer refresh superseded (IGW-03)", async () => {
    await pageCache.put("swr:ig3", "notebooks", { name: "Old" });
    let calls = 0;
    await createRoot(async (dispose) => {
      const c = createCached<{ name: string }>("notebooks", () => "swr:ig3", () => Promise.resolve({ name: calls++ === 0 ? "Fetched" : "Fetched again" }));
      await flush();
      expect(c.value()).toEqual({ name: "Fetched" });
      // A poll captures the store's generation, then a refresh (or account switch) raises it.
      const pollGen = c.generation();
      await c.refresh();
      expect(c.generation()).toBeGreaterThan(pollGen);
      // The late poll answer must not overwrite the newer bundle, in UI state or in the cache.
      c.setIfCurrent(pollGen, { name: "Stale poll" });
      expect(c.value()).not.toEqual({ name: "Stale poll" });
      expect(c.value()).toEqual({ name: "Fetched again" });
      // The current generation's write does land in both.
      c.setIfCurrent(c.generation(), { name: "Current" });
      expect(c.value()).toEqual({ name: "Current" });
      await flush();
      expect(pageCache.peek("swr:ig3")?.value).toEqual({ name: "Current" });
      dispose();
    });
  });

  it("does not resurrect the cache when a poll lands after its scope was cleared (IGW-07)", async () => {
    await pageCache.put("swr:ig7", "notebooks", { name: "One" });
    await createRoot(async (dispose) => {
      const c = createCached<{ name: string }>("notebooks", () => "swr:ig7", () => Promise.resolve({ name: "Two" }));
      await flush();
      expect(pageCache.peek("swr:ig7")?.value).toEqual({ name: "Two" });
      // A Disconnect clears the scope after the poll's fetch began; the write it carries is now stale.
      await pageCache.clear("notebooks");
      c.setIfCurrent(c.generation(), { name: "Late poll" }); // its cacheRevision predates the clear: dropped
      expect(c.value()).toEqual({ name: "Two" }); // the stale poll never reaches UI state either
      await flush();
      expect(pageCache.peek("swr:ig7")).toBeUndefined(); // nothing written back
      dispose();
    });
  });
});
