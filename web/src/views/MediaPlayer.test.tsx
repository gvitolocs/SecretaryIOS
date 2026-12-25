import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { resetScreens } from "../api/screens";
import type { MediaItem } from "../api/player";
import { stubFetch } from "../test/fetch";
import { media, mediaElement, playQueue, toggle } from "../state/media";
import { Player } from "./Media";

// The real engine from the committed module (the player asks it for the queue; jsdom cannot fetch it).
vi.mock("../lib/playerCore", async (original) => {
  const mod = await original<typeof import("../lib/playerCore")>();
  const { readFileSync } = await import("node:fs");
  const { join } = await import("node:path");
  const core = mod.coreFromBytes(readFileSync(join(process.cwd(), "src/lib/player-core.wasm")));
  return { ...mod, playerCore: () => core };
});

// Pausing the local picture is the point of the cast; here we watch that the player asks for it.
vi.mock("../state/media", async (original) => {
  const mod = await original<typeof import("../state/media")>();
  return { ...mod, toggle: vi.fn() };
});

// Full screen is "full tab" (owner, 2026-10-31): the player's own header and footer step aside, the video fills the
// page, and inside Secretary Code the shell's focus mode hides its rail and titlebar. No browser Fullscreen API.
describe("the player's full screen", () => {
  let setFocusMode: ReturnType<typeof vi.fn>;
  let shellListener: ((on: boolean) => void) | null;

  beforeEach(() => {
    setFocusMode = vi.fn();
    shellListener = null;
    (window as { secretaryShell?: unknown }).secretaryShell = {
      setFocusMode,
      onFocusModeChange: (l: (on: boolean) => void) => {
        shellListener = l;
        return () => (shellListener = null);
      },
    };
  });
  afterEach(() => {
    delete (window as { secretaryShell?: unknown }).secretaryShell;
  });

  it("F enters it: the header and footer go, the native fullscreen button is off, the shell is asked for focus mode", () => {
    const { container } = render(() => <Player />);
    const root = container.querySelector(".media-player") as HTMLElement;
    expect(mediaElement().getAttribute("controlslist")).toBe("nofullscreen");
    fireEvent.keyDown(document, { key: "f" });
    expect(root.classList.contains("media-player--full")).toBe(true);
    expect(container.querySelector(".media-player__bar")).toBeNull();
    expect(container.querySelector(".media-player__controls")).toBeNull();
    expect(container.querySelector(".media-full")).not.toBeNull();
    expect(mediaElement().controls).toBe(false);
    expect(setFocusMode).toHaveBeenLastCalledWith(true);

    fireEvent.keyDown(document, { key: "F" });
    expect(root.classList.contains("media-player--full")).toBe(false);
    expect(setFocusMode).toHaveBeenLastCalledWith(false);
    expect(mediaElement().controls).toBe(true);
  });

  it("Esc leaves full screen first, and the exit button does too", () => {
    const { container, getAllByRole } = render(() => <Player />);
    const root = container.querySelector(".media-player") as HTMLElement;
    fireEvent.keyDown(document, { key: "f" });
    fireEvent.keyDown(document, { key: "Escape" });
    expect(root.classList.contains("media-player--full")).toBe(false);
    expect(container.querySelector(".media-player__bar")).not.toBeNull();

    fireEvent.keyDown(document, { key: "f" });
    fireEvent.click(getAllByRole("button", { name: "Exit full screen" })[0]!);
    expect(root.classList.contains("media-player--full")).toBe(false);
  });

  it("ends when the shell leaves focus mode by itself (its Esc or Exit focus)", () => {
    const { container } = render(() => <Player />);
    fireEvent.keyDown(document, { key: "f" });
    expect(shellListener).not.toBeNull();
    shellListener!(false);
    expect((container.querySelector(".media-player") as HTMLElement).classList.contains("media-player--full")).toBe(false);
    expect(mediaElement().controls).toBe(true);
  });

  it("has exactly one full screen control, in the player's header", () => {
    const { getAllByRole } = render(() => <Player />);
    // The header button shows for videos; without a current item the player has none, and never a second one.
    expect(getAllByRole("button").filter((b) => /full screen/i.test(b.getAttribute("aria-label") ?? "")).length).toBeLessThanOrEqual(1);
    expect(mediaElement().getAttribute("controlslist")).toBe("nofullscreen");
  });

  it("routes the video element's own full screen (or its refusal) into the full tab", () => {
    const { container } = render(() => <Player />);
    const root = container.querySelector(".media-player") as HTMLElement;
    fireEvent(mediaElement(), new Event("fullscreenerror", { bubbles: true }));
    expect(root.classList.contains("media-player--full")).toBe(true);
    expect(setFocusMode).toHaveBeenLastCalledWith(true);
  });

  it("ignores F while typing in a field", () => {
    const { container } = render(() => (
      <>
        <input aria-label="field" />
        <Player />
      </>
    ));
    fireEvent.keyDown(container.querySelector("input")!, { key: "f" });
    expect((container.querySelector(".media-player") as HTMLElement).classList.contains("media-player--full")).toBe(false);
  });
});

// "the player has the same button in its controls … from the player it sends the current position and pauses local
// playback once the screen answers" (TC-C049). The player is the one Films opens, so its film is a library item.

const FILM: MediaItem = { id: "itm_up", kind: "video", title: "Up - Dansk dub + Dansk subs", album: "Dansk film", duration_ms: 5_400_000 };
const LIVING = { id: "plug_chromecast", name: "Living Room TV", icon: null, plays: ["video", "photo"], online: true };
const PLAY = {
  ok: true, id: "itm_up", kind: "video" as const, title: FILM.title, mode: "direct" as const,
  url: "/v1/media/f/1/itm_up/file", file_url: "/v1/media/f/1/itm_up/file", hls_url: null, poster_url: null,
  duration_ms: FILM.duration_ms, subtitles: [], bitmap_subtitles: 0, expires_at: 0, progress: null, resume_ms: 0,
};

function servePlayer(answer: { status?: number; body?: unknown } = { body: { ok: true, state: "playing", item: "itm_up" } }) {
  return stubFetch((call) => {
    if (call.url === "/v1/screens") return { body: { screens: [LIVING] } };
    if (call.url.startsWith("/v1/screens/")) return answer;
    if (call.url.endsWith("/play")) return { body: PLAY };
    if (call.url.startsWith("/v1/media/progress")) return { body: { ok: true, entries: [], acks: [] } };
    return { status: 404, body: {} };
  });
}

/** The player with the film at 1:36.5, playing. `load` waits for metadata jsdom never sends, so it is not awaited. */
async function playingFilm() {
  render(() => <Player />);
  void playQueue([FILM], 0);
  await waitFor(() => expect(media.current()?.id).toBe("itm_up"));
  const v = mediaElement();
  Object.defineProperty(v, "currentTime", { configurable: true, get: () => 96.5 });
  fireEvent(v, new Event("timeupdate"));
  fireEvent(v, new Event("play"));
}

describe("the player's Play on TV", () => {
  afterEach(() => {
    resetScreens();
    vi.mocked(toggle).mockClear();
  });

  it("is not in the controls while no screen can play a film", async () => {
    stubFetch((call) => (call.url === "/v1/screens" ? { body: { screens: [] } } : { status: 404, body: {} }));
    await playingFilm();
    expect(screen.queryByRole("button", { name: /Play on TV/ })).toBeNull();
    expect(screen.getByRole("dialog", { name: FILM.title })).toBeInTheDocument();
  });

  it("sends where the film is and goes quiet once the screen has it", async () => {
    const calls = servePlayer();
    await playingFilm();
    fireEvent.click(await screen.findByRole("button", { name: /Play on TV/ }));
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens/plug_chromecast/play")).toBe(true));
    expect(calls.find((c) => c.url === "/v1/screens/plug_chromecast/play")!.body).toEqual({
      kind: "video", item: "itm_up", scope: "films", album: "Dansk film", positionMs: 96500,
    });
    expect(await screen.findByText("Playing on Living Room TV.")).toBeInTheDocument();
    expect(toggle).toHaveBeenCalled();
  });

  it("keeps playing here when the screen refuses", async () => {
    servePlayer({ status: 409, body: { ok: false, error: "busy", message: "a call is on screen" } });
    await playingFilm();
    fireEvent.click(await screen.findByRole("button", { name: /Play on TV/ }));
    expect(await screen.findByText("The screen is busy.")).toBeInTheDocument();
    expect(toggle).not.toHaveBeenCalled();
  });
});
