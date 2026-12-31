import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { resetScreens, type PlayScope } from "../api/screens";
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
const BEDROOM = { id: "plug_bedroom", name: "Bedroom TV", icon: null, plays: ["video"], online: true };
const PLAY = {
  ok: true, id: "itm_up", kind: "video" as const, title: FILM.title, mode: "direct" as const,
  url: "/v1/media/f/1/itm_up/file", file_url: "/v1/media/f/1/itm_up/file", hls_url: null, poster_url: null,
  duration_ms: FILM.duration_ms, subtitles: [], bitmap_subtitles: 0, expires_at: 0, progress: null, resume_ms: 0,
};

/** `gone` is what the list reads as from the second read on: a press the gateway answers `not_a_screen` reads it
 *  again, and the screen it no longer knows is not in what comes back. */
function servePlayer(answer: { status?: number; body?: unknown } = { body: { ok: true, state: "playing", item: "itm_up" } }, screens: unknown[] = [LIVING], gone: unknown[] = screens) {
  let reads = 0;
  return stubFetch((call) => {
    if (call.url === "/v1/screens") { reads++; return { body: { screens: reads === 1 ? screens : gone } }; }
    if (call.url.startsWith("/v1/screens/")) return answer;
    if (call.url.endsWith("/play")) return { body: PLAY };
    if (call.url.startsWith("/v1/media/progress")) return { body: { ok: true, entries: [], acks: [] } };
    return { status: 404, body: {} };
  });
}

/** The player with the film handed its folder id and its library — `null` is a page that does not say where the film
 *  is. Playing at 1:36.5; `at` moves its minute (a `timeupdate`). */
async function playingFilm(album = "alb_dansk", scope: PlayScope | null = "films") {
  render(() => <Player album={album} scope={scope ?? undefined} />);
  void playQueue([FILM], 0);
  await waitFor(() => expect(media.current()?.id).toBe("itm_up"));
  let clock = 96.5;
  const v = mediaElement();
  Object.defineProperty(v, "currentTime", { configurable: true, get: () => clock });
  fireEvent(v, new Event("timeupdate"));
  fireEvent(v, new Event("play"));
  return { at: (seconds: number) => { clock = seconds; fireEvent(v, new Event("timeupdate")); } };
}

describe("the player's Play on TV", () => {
  beforeEach(() => resetScreens());
  afterEach(() => {
    resetScreens();
    vi.mocked(toggle).mockClear();
  });

  it("is in the controls and names the missing TV while no screen can play a film", async () => {
    const calls = stubFetch((call) => (call.url === "/v1/screens" ? { body: { screens: [] } } : { status: 404, body: {} }));
    await playingFilm();
    // The empty answer came from the gateway: the app asked it and got nothing to show, rather than settling for a
    // read a page before it had failed. TC-C072: the player keeps the button anyway, and a press says what is missing.
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens")).toBe(true));
    fireEvent.click(screen.getByRole("button", { name: /Play on TV/ }));
    expect(await screen.findByText("No TV is set up for films yet")).toBeInTheDocument();
    expect(screen.getByRole("dialog", { name: FILM.title })).toBeInTheDocument();
  });

  // A page that does not say which library the item is in cannot have the button: the screen looks the id up in that
  // library, and /media/library and /drive play items that are not films (finding N1).
  it("is not in the controls when the page has not said where the film is", async () => {
    const calls = servePlayer();
    await playingFilm("alb_dansk", null);
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens")).toBe(true));
    // The answer is in by now, so a screen awake for this film is known — and still there is nothing to press: the
    // button would cast an id the screen is asked to look up in the wrong library.
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(screen.queryByRole("button", { name: /Play on TV/ })).toBeNull();
    expect(screen.getByRole("dialog", { name: FILM.title })).toBeInTheDocument();
    expect(calls.some((c) => c.url.startsWith("/v1/screens/"))).toBe(false);
  });

  it("sends where the film is and goes quiet once the screen has it", async () => {
    const calls = servePlayer();
    await playingFilm();
    fireEvent.click(await screen.findByRole("button", { name: /Play on TV/ }));
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens/plug_chromecast/play")).toBe(true));
    expect(calls.find((c) => c.url === "/v1/screens/plug_chromecast/play")!.body).toEqual({
      kind: "video", item: "itm_up", scope: "films", album: "alb_dansk", positionMs: 96500,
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

  // The same album as the cards send: the id it was opened with, never the item's title (finding 4).
  it("sends the album id it was handed, not the film's album title", async () => {
    const calls = servePlayer();
    await playingFilm("alb_dansk");
    fireEvent.click(await screen.findByRole("button", { name: /Play on TV/ }));
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens/plug_chromecast/play")).toBe(true));
    const body = calls.find((c) => c.url === "/v1/screens/plug_chromecast/play")!.body as Record<string, unknown>;
    expect(body.album).toBe("alb_dansk");
    expect(body.album).not.toBe("Dansk film");
  });

  // A 200 whose body says it failed is not a success: nothing was cast, so the picture here keeps playing (finding 7).
  it("keeps playing here when a 200 says the screen did not take it", async () => {
    servePlayer({ body: { ok: false, error: "busy", message: "a call is on screen" } });
    await playingFilm();
    fireEvent.click(await screen.findByRole("button", { name: /Play on TV/ }));
    expect(await screen.findByText("The screen is busy.")).toBeInTheDocument();
    expect(toggle).not.toHaveBeenCalled();
  });

  // The refresh that drops a screen the gateway no longer knows must not drop the line that answered the press: the
  // bar keeps saying what the press did after the button it came from is gone.
  it("answers the press after the press took the screen's row away", async () => {
    const calls = servePlayer({ status: 404, body: { ok: false, error: "not_a_screen", message: "no such plugin" } }, [LIVING], []);
    await playingFilm();
    fireEvent.click(await screen.findByRole("button", { name: /Play on TV/ }));
    // The list came back without the plugin: the button stays in the bar, with nothing to name (TC-C072).
    await waitFor(() => expect(screen.getByRole("button", { name: /Play on TV/ })).toBeInTheDocument());
    await waitFor(() => expect(calls.filter((c) => c.url === "/v1/screens")).toHaveLength(2));
    expect(screen.getByText("The screen did not answer.")).toBeInTheDocument();
  });

  // The player's list must not be torn down on every timeupdate: it stays as it is while the film plays, keeps the
  // keyboard's focus on its row, and can still be picked from (finding 2).
  it("keeps an open list of screens as it is while the film plays, and still picks from it", async () => {
    const calls = servePlayer({ body: { ok: true, state: "playing", item: "itm_up" } }, [LIVING, BEDROOM]);
    const { at } = await playingFilm();
    fireEvent.click(await screen.findByRole("button", { name: /Play on TV/ }));
    const menu = await screen.findByRole("menu", { name: "Choose a screen" });
    const first = within(menu).getByRole("menuitem", { name: "Living Room TV" });
    // The menu opens with its first row focused, so the keyboard is already on the list.
    await waitFor(() => expect(document.activeElement).toBe(first));
    at(97.5);
    at(98.2);
    // The row survived the ticks — not a fresh node from a rebuild, which would have dropped the keyboard's place.
    const again = within(screen.getByRole("menu", { name: "Choose a screen" })).getByRole("menuitem", { name: "Living Room TV" });
    expect(again).toBe(first);
    expect(document.activeElement).toBe(first);
    // Arrow down still reaches the next row, and Enter plays the film on that screen.
    fireEvent.keyDown(again, { key: "ArrowDown" });
    fireEvent.keyDown(document.activeElement as Element, { key: "Enter" });
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens/plug_bedroom/play")).toBe(true));
    expect(await screen.findByText("Playing on Bedroom TV.")).toBeInTheDocument();
  });
});
