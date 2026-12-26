import type { JSX } from "solid-js";
import { BookIcon, ChartUpIcon, FilmIcon, GamepadIcon, MusicNoteIcon, PlugIcon, RemoteIcon, TelevisionIcon } from "./Icons";

// A store plugin says which picture it wants with one short word — the same word iOS reads as an SF
// Symbol name (ios/Secretary/Features/Plugins/PluginsView.swift, Plugin.glyph(for:)). Here the word
// is a key into the fixed table below and nothing else: it never reaches markup, a class, an
// address or a style, so a manifest that answers "<img src=x onerror=…>" or "../../a.png" simply
// gets the plug.

const TABLE = new Map<string, () => JSX.Element>([
  // The TV remote (vesta-remote) and anything else that steers a screen.
  ["av.remote", RemoteIcon],
  ["remote", RemoteIcon],
  ["tv", TelevisionIcon],
  // LucinaTrading, however its record spells the chart.
  ["chart", ChartUpIcon],
  ["chart.line.uptrend.xyaxis", ChartUpIcon],
  ["film", FilmIcon],
  ["music.note", MusicNoteIcon],
  ["gamecontroller", GamepadIcon],
  ["book", BookIcon],
  ["puzzlepiece.extension", PlugIcon],
]);

/** The icon of a store plugin: the set's own picture its word names, the plug when it names none. */
export function storePluginIcon(icon: string | null | undefined): JSX.Element {
  const drawn = icon ? TABLE.get(icon) : undefined;
  return (drawn ?? PlugIcon)();
}
