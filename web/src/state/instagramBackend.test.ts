import { afterEach, describe, expect, it, vi } from "vitest";
import { deferred, stubFetch } from "../test/fetch";
import { instagramBackend, noteInstagramBackend, refreshInstagramBackend, resetInstagramBackend, startInstagramBackend } from "./instagramBackend";

describe("Instagram backend state", () => {
  afterEach(() => {
    resetInstagramBackend();
    vi.useRealTimers();
  });

  it("keeps the state the route reports, and no banner when it is ok", async () => {
    stubFetch(() => ({ body: { ok: true, data: { state: "session_expired", since: 1_764_000_000 } } }));
    await refreshInstagramBackend();
    expect(instagramBackend()).toEqual({ state: "session_expired", since: 1_764_000_000 });
    stubFetch(() => ({ body: { ok: true, data: { state: "ok", since: 1_764_000_000 } } }));
    await refreshInstagramBackend();
    expect(instagramBackend()).toBeNull();
  });

  it("reads the state off an answer, and an answer without one says nothing", async () => {
    noteInstagramBackend({ state: "needs_account_check", since: 1_764_000_000 });
    expect(instagramBackend()?.state).toBe("needs_account_check");
    noteInstagramBackend(undefined);
    expect(instagramBackend()?.state).toBe("needs_account_check");
    noteInstagramBackend({ state: "ok", since: 1_764_000_000 });
    expect(instagramBackend()).toBeNull();
  });

  it("a failed ask keeps the last state: a blip does not blink the banner off", async () => {
    stubFetch(() => ({ body: { ok: true, data: { state: "throttled", since: 1 } } }));
    await refreshInstagramBackend();
    stubFetch(() => ({ status: 404, body: {} }));
    await refreshInstagramBackend();
    expect(instagramBackend()?.state).toBe("throttled");
  });

  it("polls every minute until stopped, and a reset clears the banner", async () => {
    vi.useFakeTimers();
    const calls = stubFetch(() => ({ body: { ok: true, data: { state: "no_session", since: 7 } } }));
    const stop = startInstagramBackend();
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(calls).toHaveLength(2);
    stop();
    await vi.advanceTimersByTimeAsync(120_000);
    expect(calls).toHaveLength(2);
    resetInstagramBackend();
    expect(instagramBackend()).toBeNull();
  });

  it("an answer of a superseded poll does not bring the banner back", async () => {
    const held = deferred<{ body: unknown }>();
    let first = true;
    stubFetch(() => {
      if (first) {
        first = false;
        return held.promise;
      }
      return { body: { ok: true, data: { state: "ok", since: 1 } } };
    });
    const inFlight = refreshInstagramBackend();
    noteInstagramBackend({ state: "session_expired", since: 9 }); // newer news, and it supersedes the poll
    held.resolve({ body: { ok: true, data: { state: "ok", since: 1 } } });
    await inFlight;
    expect(instagramBackend()?.state).toBe("session_expired");
  });
});
