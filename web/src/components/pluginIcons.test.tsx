import { describe, expect, it } from "vitest";
import { BookIcon, ChartUpIcon, FilmIcon, GamepadIcon, MusicNoteIcon, PlugIcon, RemoteIcon, TelevisionIcon } from "./Icons";
import { storePluginIcon } from "./pluginIcons";

// The word a store record carries picks one of this app's own icons (TC-C047). The words are the ones
// iOS reads for the same pictures, and everything it does not know is the plug — never the word.

const drawn = (icon: string | null | undefined) => (storePluginIcon(icon) as Element).outerHTML;
const svg = (Icon: () => unknown) => (Icon() as Element).outerHTML;

describe("a store plugin's icon word", () => {
  it.each([
    ["av.remote", RemoteIcon],
    ["remote", RemoteIcon],
    ["tv", TelevisionIcon],
    ["chart", ChartUpIcon],
    ["chart.line.uptrend.xyaxis", ChartUpIcon],
    ["film", FilmIcon],
    ["music.note", MusicNoteIcon],
    ["gamecontroller", GamepadIcon],
    ["book", BookIcon],
    ["puzzlepiece.extension", PlugIcon],
  ] as const)("draws the plugin of icon %s as %s", (word, Icon) => {
    expect(drawn(word)).toBe(svg(Icon));
  });

  it("falls back to the plug for a word the table does not know", () => {
    for (const word of ["rocket", "TV", "remote ", "av-remote", "__proto__", "constructor", "toString"]) {
      expect(drawn(word), word).toBe(svg(PlugIcon));
    }
  });

  it("falls back to the plug for an empty or missing word", () => {
    for (const word of ["", " ", null, undefined]) {
      expect(drawn(word), String(word)).toBe(svg(PlugIcon));
    }
  });

  it("falls back to the plug for a word that is an address, a name or markup", () => {
    for (const word of [
      "icons/remote.png",
      "a\\remote",
      "https://example.com/remote.svg",
      "https://example.com/x",
      "icon:remote",
      "data:image/svg+xml;base64,AAAA",
      "av remote",
      "<img src=x onerror=alert(1)>",
      '"><svg class="icon-evil"><script>alert(1)</script>',
      "red; background: url(//x)",
      "remote\u0000",
      "x".repeat(4096),
    ]) {
      expect(drawn(word), word.slice(0, 40)).toBe(svg(PlugIcon));
    }
  });

  it("keeps the whole word out of the icon: no text, no attribute, only the set's own svg", () => {
    const word = 'remote" aria-label="spied class="evil';
    const el = storePluginIcon(word) as Element;
    expect(el.outerHTML).toBe(svg(PlugIcon));
    expect(el.textContent).toBe("");
    expect(el.classList.contains("icon")).toBe(true);
  });
});
