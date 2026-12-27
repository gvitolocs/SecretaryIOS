import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "../../api/gallery";
import type { GalleryItem } from "../../api/gallery";
import { resetScreens } from "../../api/screens";
import { setLocale } from "../../i18n";
import { setImageCoreForTests } from "../../lib/imageCore";
import { details, galleryItem } from "../../test/galleryFixtures";
import { stubFetch, type Call } from "../../test/fetch";
import { GalleryViewer } from "./GalleryViewer";
import { resetPhotoInfoCaches } from "./PhotoInfo";

// "in the film app or in the gallery I should have the button to play them on TV" (owner, TC-C049). The viewer's
// controls carry it for a photo and for a video; the gateway's screen routes are faked here.

vi.mock("../../api/gallery", async (original) => ({
  ...(await original<typeof import("../../api/gallery")>()),
  getDetails: vi.fn(),
  patchItem: vi.fn(),
  batch: vi.fn(),
  listAlbums: vi.fn(),
  listSources: vi.fn(),
  createAlbum: vi.fn(),
}));
vi.mock("../../lib/jxl", () => ({ supportsJxl: () => Promise.resolve(false) }));

const { getDetails, listAlbums, listSources } = vi.mocked(api);

beforeAll(() => setImageCoreForTests(null));

const LIVING = { id: "plug_chromecast", name: "Living Room TV", icon: null, plays: ["video", "photo"], online: true };
const KITCHEN = { id: "plug_kitchen", name: "Kitchen", icon: null, plays: ["video", "photo"], online: false };
const PHONE = { id: "plug_phone", name: "Phone in the rack", icon: null, plays: ["photo"], online: true };

/** `gone` is what the list reads as from the second read on: a press the gateway answers `not_a_screen` reads it
 *  again, and the screen it no longer knows is not in what comes back. */
function serveCast(screens: unknown[], answer: { status?: number; body?: unknown } = { body: { ok: true, state: "playing", item: "a" } }, gone: unknown[] = screens) {
  let reads = 0;
  return stubFetch((call) => {
    if (call.url === "/v1/screens") { reads++; return { body: { screens: reads === 1 ? screens : gone } }; }
    if (call.url.startsWith("/v1/screens/")) return answer;
    return { status: 404, body: {} };
  });
}

function open(items: GalleryItem[], castAlbum?: string) {
  const [index, setIndex] = createSignal(0);
  render(() => (
    <GalleryViewer
      items={items}
      index={index()}
      onIndex={setIndex}
      onClose={() => {}}
      onChanged={() => {}}
      onRemoved={() => {}}
      castAlbum={castAlbum}
    />
  ));
}

const toolbar = () => screen.getByRole("toolbar", { name: "Photo actions" });

/** The viewer's cast button, once the screens are known. */
async function castButton() {
  const bar = toolbar();
  return within(bar).findByRole("button", { name: /Play on TV/ });
}

const playedOn = (calls: Call[]) => calls.find((c) => c.url.startsWith("/v1/screens/"))!;

beforeEach(() => {
  setLocale("en");
  resetScreens();
  resetPhotoInfoCaches();
  getDetails.mockImplementation(async (id) => details(galleryItem(id)));
  listAlbums.mockResolvedValue([]);
  listSources.mockResolvedValue({ sources: [], all: { photos: 0, videos: 0 } });
});

afterEach(() => resetScreens());

describe("the viewer's Play on TV", () => {
  it("is not in the controls while no screen can play", async () => {
    const calls = serveCast([]);
    open([galleryItem("a")]);
    await waitFor(() => expect(toolbar()).toBeInTheDocument());
    // The empty answer is the gateway's: the app asked it and got nothing, rather than settling for a read that
    // failed before it — which would hide the button for the wrong reason.
    await waitFor(() => expect(calls.some((c) => c.url === "/v1/screens")).toBe(true));
    expect(await castButton().catch(() => null)).toBeNull();
    expect(within(toolbar()).getByRole("button", { name: "Info" })).toBeInTheDocument();
  });

  it("sends the photo by id, in the album the owner is in", async () => {
    const calls = serveCast([LIVING]);
    open([galleryItem("a"), galleryItem("b")], "alb_1");
    fireEvent.click(await castButton());
    await waitFor(() => expect(calls.some((c) => c.url.startsWith("/v1/screens/"))).toBe(true));
    expect(playedOn(calls).url).toBe("/v1/screens/plug_chromecast/play");
    expect(playedOn(calls).body).toEqual({ kind: "photo", item: "a", scope: "gallery", album: "alb_1" });
    expect(await screen.findByText("Playing on Living Room TV.")).toBeInTheDocument();
  });

  it("names a video as a video, and needs no album when the owner is not in one", async () => {
    const calls = serveCast([LIVING]);
    open([galleryItem("v", { kind: "video", mime: "video/mp4" })]);
    fireEvent.click(await castButton());
    await waitFor(() => expect(calls.some((c) => c.url.startsWith("/v1/screens/"))).toBe(true));
    expect(playedOn(calls).body).toEqual({ kind: "video", item: "v", scope: "gallery" });
  });

  it("only shows for a screen that plays this kind", async () => {
    serveCast([PHONE]);
    open([galleryItem("v", { kind: "video", mime: "video/mp4" })]);
    await waitFor(() => expect(toolbar()).toBeInTheDocument());
    await new Promise((r) => setTimeout(r, 0));
    expect(within(toolbar()).queryByRole("button", { name: /Play on TV/ })).toBeNull();
  });

  it("asks which screen when there are several, and will not pick a sleeping one", async () => {
    const calls = serveCast([LIVING, KITCHEN, PHONE]);
    open([galleryItem("a")], "alb_1");
    const button = await castButton();
    expect(button).toHaveAttribute("aria-haspopup", "menu");
    fireEvent.click(button);
    const menu = await screen.findByRole("menu", { name: "Choose a screen" });
    expect(within(menu).getByRole("menuitem", { name: "Living Room TV" })).not.toBeDisabled();
    const asleep = within(menu).getByRole("menuitem", { name: "Kitchen · Offline" });
    expect(asleep).toBeDisabled();
    fireEvent.click(asleep);
    expect(screen.queryByText("Playing on Kitchen.")).toBeNull();
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Living Room TV" }));
    expect(await screen.findByText("Playing on Living Room TV.")).toBeInTheDocument();
    expect(playedOn(calls).body).toEqual({ kind: "photo", item: "a", scope: "gallery", album: "alb_1" });
  });

  // One line per answer of the contract (PLAY-ON-TV-CONTRACT.md), never the raw error.
  for (const [answer, line] of [
    [{ body: { ok: true, state: "opening", item: "a" } }, "Opening on Living Room TV."],
    [{ status: 502, body: { ok: false, error: "screen_unreachable", message: "connection refused" } }, "The screen did not answer."],
    [{ status: 415, body: { ok: false, error: "unsupported", message: "no such codec" } }, "It can't play this."],
    [{ status: 409, body: { ok: false, error: "busy", message: "a call is on screen" } }, "The screen is busy."],
    [{ status: 404, body: { ok: false, error: "not_found", message: "no such item" } }, "The screen can't find it."],
    [{ status: 400, body: { ok: false, error: "bad_request", message: "kind must be video or photo" } }, "The screen did not take that."],
  ] as const) {
    it(`says "${line}" when the screen answers that`, async () => {
      serveCast([LIVING], answer);
      open([galleryItem("a")]);
      fireEvent.click(await castButton());
      expect(await screen.findByText(line)).toBeInTheDocument();
    });
  }

  // The refresh that drops a screen the gateway no longer knows must not drop the line that answered the press: the
  // toolbar keeps saying what the press did after the button it came from is gone.
  it("answers the press after the press took the screen's row away", async () => {
    const calls = serveCast([LIVING], { status: 404, body: { ok: false, error: "not_a_screen", message: "no such plugin" } }, []);
    open([galleryItem("a")]);
    fireEvent.click(await castButton());
    // The list came back without the plugin: the toolbar has nothing left to press.
    await waitFor(() => expect(within(toolbar()).queryByRole("button", { name: /Play on TV/ })).toBeNull());
    expect(calls.filter((c) => c.url === "/v1/screens")).toHaveLength(2);
    expect(screen.getByText("The screen did not answer.")).toBeInTheDocument();
  });
});
