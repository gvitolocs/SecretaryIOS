import { useNavigate } from "@solidjs/router";
import { createResource, createSignal, For, onCleanup, Show, type JSX } from "solid-js";
import { toApiError } from "../api/client";
import { listPlugins, removePlugin, type CatalogPlugin, type InstalledPlugin, type PluginsList } from "../api/plugins";
import { AgentsIcon, BookIcon, BulbIcon, BubbleIcon, CheckCircleIcon, CodeIcon, ComputerIcon, DotsIcon, DriveIcon, FilmIcon, GamepadIcon, GridIcon, HangerIcon, InstagramIcon, LinkIcon, ListIcon, LockIcon, MicIcon, NoteIcon, NotebookIcon, PagesIcon, ParcelIcon, PhoneIcon, PixivIcon, PulseIcon, QrIcon, SpeakerIcon, StoreIcon, TrashIcon } from "../components/Icons";
import { storePluginIcon } from "../components/pluginIcons";
import { ContextMenu, menuMode, type MenuRequest } from "../components/ContextMenu";
import { EmptyState, Page, PageGrid, PageHeader, useWide } from "../components/page";
import { t } from "../i18n";
import { desktopShell } from "../lib/desktopShell";
import { setShowAdult, showAdult } from "../lib/adult";
import { instagramBadges } from "../state/instagramBadge";
import { openWardrobe } from "../state/wardrobe";

// The Plugins screen is a home screen (owner, 2026-12-11): every app is one tile with its icon
// and its name, the apps built into Lucina and the plugins installed through the store alike, and
// the store itself last. A tile says nothing else — a live state is a badge or a dot, never a
// sentence. Nothing here runs a plugin: that is /plugins/<id> (views/PluginPane.tsx).

export type Plugin = {
  id: string;
  icon: () => JSX.Element;
  title: () => string;
  /** A route to open, or an action. */
  href?: string;
  run?: (navigate: (to: string) => void) => void;
  /** Hidden where the plugin can't run (the native phone screens exist only in the Android app). */
  visible?: () => boolean;
  /** Adult content: owner-only on the server, hidden here when "Show adult plugins" is off. */
  adult?: boolean;
  /** A count shown as a red dot on the card (0 or undefined: none). */
  badge?: () => number;
};

/** The apps this device shows, built-ins only: installed plugins and the store come after them. */
export function visiblePlugins(): Plugin[] {
  return PLUGINS.filter((plugin) => (plugin.visible?.() ?? true) && (!plugin.adult || showAdult()));
}

/** The Android Secretary app's WebView adds "SecretaryAndroid/<version>" to its user agent. */
export function inAndroidApp(): boolean {
  return typeof navigator !== "undefined" && /\bSecretaryAndroid\//.test(navigator.userAgent);
}

export const PLUGINS: Plugin[] = [
  { id: "approvals", icon: CheckCircleIcon, title: () => t("approvals.title"), href: "/approvals" },
  { id: "decisions", icon: CheckCircleIcon, title: () => t("decisions.title"), href: "/decisions" },
  { id: "about", icon: CheckCircleIcon, title: () => t("about.title"), href: "/about" },
  { id: "chats", icon: BubbleIcon, title: () => t("chats.title"), href: "/chats" },
  {
    id: "code",
    icon: CodeIcon,
    title: () => t("plugins.code"),
    // Secretary Code on the Mac shows its coding sessions over the web app (lib/desktopShell).
    visible: () => !!desktopShell(),
    run: () => desktopShell()?.showCode(),
  },
  // Lucina Agents: coding agents on nezopt (views/Agents.tsx).
  { id: "agents", icon: AgentsIcon, title: () => t("agents.title"), href: "/agents" },
  { id: "desk", icon: CheckCircleIcon, title: () => "My desk", href: "/desk" },
  // Approve a QR sign-in on another screen (views/ScanQr.tsx).
  { id: "scan", icon: QrIcon, title: () => t("login.scanOpen"), href: "/scan" },
  { id: "memos", icon: MicIcon, title: () => t("plugins.memos"), href: "/memos" },
  // Lucina Prompter: talking points crossed out live (views/Prompter.tsx).
  { id: "prompter", icon: ListIcon, title: () => t("prompter.title"), href: "/prompter" },
  { id: "films", icon: FilmIcon, title: () => t("plugins.films"), href: "/films" },
  { id: "drive", icon: DriveIcon, title: () => t("plugins.drive"), href: "/drive" },
  { id: "library", icon: BookIcon, title: () => t("plugins.library"), href: "/library" },
  // Notebooks: sources, linked Keep notes and a cited chat, from Open Notebook (views/Notebooks.tsx).
  { id: "notebooks", icon: NotebookIcon, title: () => t("notebooks.title"), href: "/notebooks" },
  { id: "notes", icon: NoteIcon, title: () => t("plugins.notes"), href: "/notes" },
  // LucinaSecrets: names and locations only, never values (views/Secrets.tsx).
  { id: "secrets", icon: LockIcon, title: () => t("plugins.secrets"), href: "/secrets" },
  // Adult, owner-only (secretary-nclient's child-safety filter is on the server): hidden when "Show adult plugins" is off.
  { id: "nclient", icon: PagesIcon, title: () => t("nclient.title"), href: "/nclient", adult: true },
  { id: "keep", icon: BulbIcon, title: () => t("keep.title"), href: "/keep" },
  { id: "tasks", icon: CheckCircleIcon, title: () => t("plugins.tasks"), href: "/tasks" },
  // Parcels Lucina tracks: status, schedule and history (views/Parcels.tsx).
  { id: "parcels", icon: ParcelIcon, title: () => t("parcels.title"), href: "/parcels" },
  { id: "links", icon: LinkIcon, title: () => t("plugins.links"), href: "/links" },
  { id: "pokemon", icon: GamepadIcon, title: () => t("plugins.pokemon"), href: "/pokemon" },
  { id: "computer", icon: ComputerIcon, title: () => t("computer.title"), href: "/computer" },
  { id: "lucinaPhone", icon: PhoneIcon, title: () => t("computer.phoneTitle"), href: "/phone" },
  { id: "wardrobe", icon: HangerIcon, title: () => t("plugins.wardrobe"), run: () => openWardrobe() },
  {
    id: "phone",
    icon: PhoneIcon,
    title: () => t("plugins.phone"),
    visible: inAndroidApp,
    // The app handles secretary://calls and opens its native Calls screen.
    run: () => {
      window.location.href = "secretary://calls";
    },
  },
  { id: "server", icon: PulseIcon, title: () => t("plugins.server"), href: "/server-health" },
  { id: "pokoin", icon: StoreIcon, title: () => t("plugins.pokoin"), href: "/pokoin" },
  // The LucinaVoice ESP32 speaker: status, latency, power (views/Voice.tsx).
  { id: "voice", icon: SpeakerIcon, title: () => t("voice.title"), href: "/voice" },
  { id: "instagram", icon: InstagramIcon, title: () => t("instagram.title"), href: "/instagram", badge: () => instagramBadges().total },
  { id: "models", icon: GridIcon, title: () => t("plugins.models"), href: "/models" },
  { id: "pixiv", icon: PixivIcon, title: () => t("pixiv.title"), href: "/pixiv" },
];

/** A service on Lucina that is not answering: its tile carries a grey dot instead of a word. */
export function pluginOffline(plugin: InstalledPlugin, catalog: CatalogPlugin[]): boolean {
  if (plugin.sourceKind !== "lucina") return false;
  return !catalog.find((c) => c.id === plugin.id)?.online;
}

/**
 * The two gestures that open a tile's menu — a right-click (or the context-menu key) and a long
 * press. `held` is true once on the click that ends a long press, which must not also open the app.
 */
export function pressGestures(open: (at: { x: number; y: number }, pointerType: string) => void) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let held = false;
  let touched = false;
  let startX = 0;
  let startY = 0;
  const cancel = () => clearTimeout(timer);
  onCleanup(cancel);
  return {
    held: () => {
      const was = held;
      held = false;
      return was;
    },
    handlers: {
      onPointerDown: (e: PointerEvent) => {
        cancel();
        held = false;
        touched = e.pointerType !== "mouse";
        if (!touched) return;
        startX = e.clientX;
        startY = e.clientY;
        const { clientX: x, clientY: y, pointerType } = e;
        timer = setTimeout(() => {
          held = true;
          open({ x, y }, pointerType);
        }, 480);
      },
      onPointerMove: (e: PointerEvent) => {
        if (Math.hypot(e.clientX - startX, e.clientY - startY) > 8) cancel();
      },
      onPointerUp: cancel,
      onPointerCancel: cancel,
      onPointerLeave: cancel,
      onContextMenu: (e: MouseEvent) => {
        e.preventDefault();
        if (touched || held) return;
        // The context-menu key has no pointer: the menu opens over the middle of the tile.
        const box = (e.currentTarget as HTMLElement | null)?.getBoundingClientRect();
        const at = { x: e.clientX, y: e.clientY };
        const keyboard = !at.x && !at.y;
        open(keyboard ? { x: (box?.left ?? 0) + (box?.width ?? 0) / 2, y: (box?.top ?? 0) + (box?.height ?? 0) / 2 } : at, keyboard ? "keyboard" : "mouse");
      },
    },
  };
}

/** The menu of an installed plugin, wherever it was opened from, and the removal it asks for. */
export function PluginRemoveMenu(props: {
  target: { plugin: InstalledPlugin; request: MenuRequest } | null;
  onClose: () => void;
  onDone: (error: string) => void;
}) {
  const [busy, setBusy] = createSignal(false);
  const remove = async (plugin: InstalledPlugin) => {
    if (!window.confirm(t("plugins.removeConfirm", { name: plugin.name }))) return;
    setBusy(true);
    try {
      await removePlugin(plugin.id);
      props.onDone("");
    } catch (e) {
      props.onDone(toApiError(e).message);
    } finally {
      setBusy(false);
    }
  };
  const target = () => props.target;
  return (
    <ContextMenu
      request={target()?.request ?? null}
      label={t("plugins.pluginActions", { name: target()?.plugin.name ?? "" })}
      onClose={props.onClose}
      actions={(() => {
        const t2 = target();
        return t2
          ? [{ id: "remove", label: t("plugins.remove"), icon: <TrashIcon />, danger: true, disabled: busy(), run: () => void remove(t2.plugin) }]
          : [];
      })()}
    />
  );
}

/** Where a gesture opens a plugin's menu: at the pointer, as a sheet where the screen is narrow. */
export function removeRequest(plugin: InstalledPlugin, at: { x: number; y: number }, pointerType: string): { plugin: InstalledPlugin; request: MenuRequest } {
  const mode = menuMode(pointerType);
  return { plugin, request: { ...at, mode, title: mode === "sheet" ? plugin.name : undefined } };
}

export default function PluginsView() {
  const navigate = useNavigate();
  const { wide, track } = useWide();
  // The plugins installed through the store (LT-C007). A store that cannot be read simply adds no
  // tile: the built-ins are the page, so the fetcher answers an empty list instead of rejecting.
  const [store, { refetch }] = createResource(
    () => true,
    async (): Promise<PluginsList> => {
      try {
        return await listPlugins();
      } catch {
        return { ok: true, plugins: [], catalog: [] };
      }
    },
  );
  const installed = () => store()?.plugins ?? [];
  const catalog = () => store()?.catalog ?? [];
  const [notice, setNotice] = createSignal("");
  const [menu, setMenu] = createSignal<{ plugin: InstalledPlugin; request: MenuRequest } | null>(null);

  const tileClass = () => (wide() ? "pg-card plugins-desk-tile" : "plugin-card");
  const openMenu = (plugin: InstalledPlugin, at: { x: number; y: number }, pointerType: string) =>
    setMenu(removeRequest(plugin, at, pointerType));

  const builtInTile = (plugin: Plugin) => (
    <button
      type="button"
      class={tileClass()}
      data-plugin={plugin.id}
      onClick={() => (plugin.href ? navigate(plugin.href) : plugin.run?.(navigate))}
    >
      <span class="plugin-icon">{plugin.icon()}</span>
      <Show when={(plugin.badge?.() ?? 0) > 0}>
        <span class="plugin-badge" role="img" aria-label={t("instagram.newCount", { count: plugin.badge?.() ?? 0 })}>
          {plugin.badge?.()}
        </span>
      </Show>
      <span class="plugin-title">{plugin.title()}</span>
    </button>
  );

  const installedTile = (plugin: InstalledPlugin) => {
    const gestures = pressGestures((at, pointerType) => openMenu(plugin, at, pointerType));
    return (
      <div class="plugin-tile">
        <button
          type="button"
          class={tileClass()}
          data-plugin={plugin.id}
          {...gestures.handlers}
          onClick={() => !gestures.held() && navigate(`/plugins/${plugin.id}`)}
        >
          <span class="plugin-icon">
            {storePluginIcon(plugin.icon)}
            <Show when={pluginOffline(plugin, catalog())}>
              <span class="plugin-dot" role="img" aria-label={t("plugins.offline")} />
            </Show>
          </span>
          <span class="plugin-title">{plugin.name}</span>
        </button>
        <button
          type="button"
          class="plugin-tile-menu"
          aria-label={t("plugins.pluginActions", { name: plugin.name })}
          onClick={(e) => {
            const r = e.currentTarget.getBoundingClientRect();
            openMenu(plugin, { x: r.left, y: r.bottom }, "mouse");
          }}
        >
          <DotsIcon />
        </button>
      </div>
    );
  };

  const storeTile = () => (
    <button type="button" class={tileClass()} data-plugin="store" onClick={() => navigate("/plugins/store")}>
      <span class="plugin-icon"><StoreIcon /></span>
      <span class="plugin-title">{t("plugins.store")}</span>
    </button>
  );

  const tiles = () => (
    <>
      <For each={visiblePlugins()}>{builtInTile}</For>
      <For each={installed()}>{installedTile}</For>
      {storeTile()}
    </>
  );
  const adultToggle = () => <div class="plugins-adult-settings"><label class={wide() ? "plugins-desk-adult" : "plugins-adult"}>
    <input type="checkbox" checked={showAdult()} onChange={(e) => setShowAdult(e.currentTarget.checked)} />
    <span>{t("plugins.showAdult")}</span>
  </label><a class="pg-link" href="/account?section=plugins">{t("plugins.settings")}</a></div>;
  const removalError = () => (
    <Show when={notice()}>
      <p class="plugins-notice" role="status">{notice()}</p>
    </Show>
  );
  return (
    <div ref={track}><Show when={wide()} fallback={<section class="plugins-page" aria-labelledby="plugins-title">
      <h1 id="plugins-title">{t("plugins.title")}</h1>
      <div class="plugins-grid">
        {tiles()}
      </div>
      {removalError()}
      {adultToggle()}
    </section>}><Page>
      <PageHeader title={t("plugins.title")} context={t("plugins.count", { count: visiblePlugins().length })} />
      <PageGrid layout="full">
        <Show when={visiblePlugins().length} fallback={<EmptyState text={t("plugins.empty")} />}>
          <div class="plugins-desk-grid" role="region" aria-label={t("plugins.title")}>{tiles()}</div>
        </Show>
        {removalError()}
        {adultToggle()}
      </PageGrid>
    </Page></Show>
    <PluginRemoveMenu
      target={menu()}
      onClose={() => setMenu(null)}
      onDone={(error) => { setNotice(error); if (!error) void refetch(); }}
    />
    </div>
  );
}
