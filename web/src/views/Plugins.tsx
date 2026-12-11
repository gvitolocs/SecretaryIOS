import { useNavigate } from "@solidjs/router";
import { createResource, createSignal, For, Show, type JSX } from "solid-js";
import { toApiError } from "../api/client";
import { installPlugin, listPlugins, removePlugin, type CatalogPlugin, type InstalledPlugin, type InstallRequest, type PluginsList } from "../api/plugins";
import { AgentsIcon, BookIcon, BulbIcon, BubbleIcon, CheckCircleIcon, CodeIcon, ComputerIcon, DriveIcon, FilmIcon, GamepadIcon, GridIcon, HangerIcon, InstagramIcon, LinkIcon, ListIcon, LockIcon, MicIcon, NoteIcon, NotebookIcon, PagesIcon, ParcelIcon, PhoneIcon, PixivIcon, PulseIcon, QrIcon, SpeakerIcon } from "../components/Icons";
import { Button, EmptyState, Page, PageGrid, PageHeader, PrimaryAction, SectionNav, Sheet, useWide } from "../components/page";
import { t } from "../i18n";
import { desktopShell } from "../lib/desktopShell";
import { setShowAdult, showAdult } from "../lib/adult";
import { instagramBadges } from "../state/instagramBadge";
import { openWardrobe } from "../state/wardrobe";

// The Plugins page (owner, 2026-10-24): every feature that is not Chat, Shopping or
// Training + Weight is a card here instead of a tab. A new feature adds one entry to PLUGINS.
// /media (audio and photos) has no card while the web Drive does not exist; Films replaced it.

export type Plugin = {
  id: string;
  icon: () => JSX.Element;
  title: () => string;
  detail?: () => string;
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

/** The cards this device shows. */
export function visiblePlugins(): Plugin[] {
  return PLUGINS.filter((plugin) => (plugin.visible?.() ?? true) && (!plugin.adult || showAdult()));
}

/** The Android Secretary app's WebView adds "SecretaryAndroid/<version>" to its user agent. */
export function inAndroidApp(): boolean {
  return typeof navigator !== "undefined" && /\bSecretaryAndroid\//.test(navigator.userAgent);
}

export const PLUGINS: Plugin[] = [
  { id: "approvals", icon: CheckCircleIcon, title: () => t("approvals.title"), href: "/approvals" },
  { id: "decisions", icon: CheckCircleIcon, title: () => t("decisions.title"), detail: () => t("decisions.listSub"), href: "/decisions" },
  { id: "about", icon: CheckCircleIcon, title: () => t("about.title"), detail: () => t("about.sub"), href: "/about" },
  { id: "chats", icon: BubbleIcon, title: () => t("chats.title"), detail: () => t("chats.detail"), href: "/chats" },
  {
    id: "code",
    icon: CodeIcon,
    title: () => t("plugins.code"),
    detail: () => t("plugins.codeDetail"),
    // Secretary Code on the Mac shows its coding sessions over the web app (lib/desktopShell).
    visible: () => !!desktopShell(),
    run: () => desktopShell()?.showCode(),
  },
  // Lucina Agents: coding agents on nezopt (views/Agents.tsx).
  { id: "agents", icon: AgentsIcon, title: () => t("agents.title"), detail: () => t("agents.detail"), href: "/agents" },
  { id: "desk", icon: CheckCircleIcon, title: () => "My desk", href: "/desk" },
  // Approve a QR sign-in on another screen (views/ScanQr.tsx).
  { id: "scan", icon: QrIcon, title: () => t("login.scanOpen"), detail: () => t("login.scanOpenHint"), href: "/scan" },
  { id: "memos", icon: MicIcon, title: () => t("plugins.memos"), detail: () => t("plugins.memosDetail"), href: "/memos" },
  // Lucina Prompter: talking points crossed out live (views/Prompter.tsx).
  { id: "prompter", icon: ListIcon, title: () => t("prompter.title"), detail: () => t("prompter.detail"), href: "/prompter" },
  { id: "films", icon: FilmIcon, title: () => t("plugins.films"), detail: () => t("plugins.filmsDetail"), href: "/films" },
  { id: "drive", icon: DriveIcon, title: () => t("plugins.drive"), detail: () => t("plugins.driveDetail"), href: "/drive" },
  { id: "library", icon: BookIcon, title: () => t("plugins.library"), detail: () => t("plugins.libraryDetail"), href: "/library" },
  // Notebooks: sources, linked Keep notes and a cited chat, from Open Notebook (views/Notebooks.tsx).
  { id: "notebooks", icon: NotebookIcon, title: () => t("notebooks.title"), detail: () => t("notebooks.detail"), href: "/notebooks" },
  { id: "notes", icon: NoteIcon, title: () => t("plugins.notes"), detail: () => t("plugins.notesDetail"), href: "/notes" },
  // LucinaSecrets: names and locations only, never values (views/Secrets.tsx).
  { id: "secrets", icon: LockIcon, title: () => t("plugins.secrets"), detail: () => t("plugins.secretsDetail"), href: "/secrets" },
  // Adult, owner-only (secretary-nclient's child-safety filter is on the server): hidden when "Show adult plugins" is off.
  { id: "nclient", icon: PagesIcon, title: () => t("nclient.title"), detail: () => t("nclient.detail"), href: "/nclient", adult: true },
  { id: "keep", icon: BulbIcon, title: () => t("keep.title"), detail: () => t("keep.detail"), href: "/keep" },
  { id: "tasks", icon: CheckCircleIcon, title: () => t("plugins.tasks"), detail: () => t("plugins.tasksDetail"), href: "/tasks" },
  // Parcels Lucina tracks: status, schedule and history (views/Parcels.tsx).
  { id: "parcels", icon: ParcelIcon, title: () => t("parcels.title"), detail: () => t("parcels.detail"), href: "/parcels" },
  { id: "links", icon: LinkIcon, title: () => t("plugins.links"), detail: () => t("plugins.linksDetail"), href: "/links" },
  {
    id: "pokemon",
    icon: GamepadIcon,
    title: () => t("plugins.pokemon"),
    detail: () => t("plugins.pokemonDetail"),
    href: "/pokemon",
  },
  { id: "computer", icon: ComputerIcon, title: () => t("computer.title"), detail: () => t("computer.detail"), href: "/computer" },
  { id: "lucinaPhone", icon: PhoneIcon, title: () => t("computer.phoneTitle"), detail: () => t("computer.phoneDetail"), href: "/phone" },
  { id: "wardrobe", icon: HangerIcon, title: () => t("plugins.wardrobe"), detail: () => t("plugins.wardrobeDetail"), run: () => openWardrobe() },
  {
    id: "phone",
    icon: PhoneIcon,
    title: () => t("plugins.phone"),
    detail: () => t("plugins.phoneDetail"),
    visible: inAndroidApp,
    // The app handles secretary://calls and opens its native Calls screen.
    run: () => {
      window.location.href = "secretary://calls";
    },
  },
  { id: "server", icon: PulseIcon, title: () => t("plugins.server"), detail: () => t("plugins.serverDetail"), href: "/server-health" },
  // The LucinaVoice ESP32 speaker: status, latency, power (views/Voice.tsx).
  { id: "voice", icon: SpeakerIcon, title: () => t("voice.title"), detail: () => t("voice.detail"), href: "/voice" },
  { id: "instagram", icon: InstagramIcon, title: () => t("instagram.title"), detail: () => t("instagram.detail"), href: "/instagram", badge: () => instagramBadges().total },
  { id: "models", icon: GridIcon, title: () => t("plugins.models"), detail: () => t("plugins.modelsDetail"), href: "/models" },
  { id: "pixiv", icon: PixivIcon, title: () => t("pixiv.title"), detail: () => t("pixiv.detail"), href: "/pixiv" },
];

export default function PluginsView() {
  const navigate = useNavigate();
  const { wide, track } = useWide();
  // The installed-plugin store (LT-C007). A load failure is invisible here: the built-in
  // cards below are the page, and a store that cannot be read simply shows nothing extra —
  // so the fetcher answers an empty list instead of rejecting (an unhandled rejection would
  // fail every mount of this view, tests with a stubbed fetch included).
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
  const [adding, setAdding] = createSignal(false);
  const [notice, setNotice] = createSignal("");

  const removeInstalled = async (plugin: InstalledPlugin) => {
    if (!window.confirm(t("plugins.removeConfirm", { name: plugin.name }))) return;
    try {
      await removePlugin(plugin.id);
      setNotice("");
      void refetch();
    } catch (e) {
      setNotice(toApiError(e).message);
    }
  };

  const tiles = () => <>
        <For each={visiblePlugins()}>
          {(plugin) => (
            <button
              type="button"
              class={wide() ? "pg-card plugins-desk-tile" : "plugin-card"}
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
              <span class="plugin-detail">{plugin.detail?.() ?? ""}</span>
            </button>
          )}
        </For>
  </>;
  const adultToggle = () => <div class="plugins-adult-settings"><label class={wide() ? "plugins-desk-adult" : "plugins-adult"}>
    <input type="checkbox" checked={showAdult()} onChange={(e) => setShowAdult(e.currentTarget.checked)} />
    <span>{t("plugins.showAdult")}</span>
  </label><a class="pg-link" href="/account?section=plugins">{t("plugins.settings")}</a></div>;
  const addPluginButton = (label = t("plugins.addPlugin")) => (
    <PrimaryAction onClick={() => setAdding(true)}>{label}</PrimaryAction>
  );
  const installedSection = () => (
    <Show when={installed().length > 0}>
      <section class="plugins-installed" aria-label={t("plugins.installed")}>
        <h2 class="plugins-section-title">{t("plugins.installed")}</h2>
        <Show when={notice()}>
          <p class="plugins-notice" role="status">{notice()}</p>
        </Show>
        <For each={installed()}>
          {(plugin) => (
            <div class="plugins-installed-row" data-plugin-id={plugin.id}>
              <span class="plugins-installed-main">
                <span class="plugins-installed-name">{plugin.name}</span>
                <span class="plugins-installed-meta">{sourceKindLabel(plugin.sourceKind)} · {onlineLabel(plugin, catalog())}</span>
              </span>
              <span class="plugins-installed-actions">
                <Button variant="ghost" onClick={() => navigate(`/plugins/${plugin.id}`)}>{t("plugins.open")}</Button>
                <Button variant="danger" onClick={() => void removeInstalled(plugin)}>{t("plugins.remove")}</Button>
              </span>
            </div>
          )}
        </For>
      </section>
    </Show>
  );
  return (
    <div ref={track}><Show when={wide()} fallback={<section class="plugins-page" aria-labelledby="plugins-title">
      <div class="plugins-title-row"><h1 id="plugins-title">{t("plugins.title")}</h1>{addPluginButton()}</div>
      {installedSection()}
      <div class="plugins-grid">
        {tiles()}
      </div>
      {adultToggle()}
    </section>}><Page>
      <PageHeader title={t("plugins.title")} context={t("plugins.count", { count: visiblePlugins().length })} action={addPluginButton()} />
      {installedSection()}
      <PageGrid layout="full">
        <Show when={visiblePlugins().length} fallback={<EmptyState text={t("plugins.empty")} />}>
          <div class="plugins-desk-grid" role="region" aria-label={t("plugins.title")}>{tiles()}</div>
        </Show>
        {adultToggle()}
      </PageGrid>
    </Page></Show>
    <AddPluginSheet
      open={adding()}
      catalog={catalog()}
      onClose={() => setAdding(false)}
      onInstalled={() => { setNotice(""); void refetch(); }}
    />
    </div>
  );
}

/** A bundle's name into a server-legal plugin id (`[a-z0-9][a-z0-9-]{0,63}`). */
function slugify(raw: string): string {
  const s = raw
    .toLowerCase()
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "")
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);
  return s || "plugin";
}

function sourceKindLabel(kind: string): string {
  if (kind === "lucina") return t("plugins.kindLucina");
  if (kind === "manifest_url") return t("plugins.kindUrl");
  if (kind === "bundle") return t("plugins.kindBundle");
  return kind;
}

/** Liveness only means something for a service on Lucina; a stored page is simply "here". */
function onlineLabel(plugin: InstalledPlugin, catalog: CatalogPlugin[]): string {
  if (plugin.sourceKind !== "lucina") return t("plugins.stored");
  const entry = catalog.find((c) => c.id === plugin.id);
  return entry?.online ? t("plugins.online") : t("plugins.offline");
}

function AddPluginSheet(props: { open: boolean; catalog: CatalogPlugin[]; onClose: () => void; onInstalled: () => void }) {
  const [tab, setTab] = createSignal<"lucina" | "url" | "bundle">("lucina");
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const [url, setUrl] = createSignal("");
  const [name, setName] = createSignal("");
  const [version, setVersion] = createSignal("1.0");
  const [html, setHtml] = createSignal("");
  const pending = () => props.catalog.filter((c) => !c.installed);

  const pickTab = (next: "lucina" | "url" | "bundle") => { setTab(next); setError(""); };

  const run = async (req: InstallRequest) => {
    setBusy(true);
    setError("");
    try {
      await installPlugin(req);
      props.onInstalled();
      props.onClose();
    } catch (e) {
      setError(toApiError(e).message);
    } finally {
      setBusy(false);
    }
  };

  const installBundle = () => {
    const nm = name().trim();
    const doc = html().trim();
    if (!nm) { setError(t("plugins.bundleNameRequired")); return; }
    if (!doc) { setError(t("plugins.bundleHtmlRequired")); return; }
    void run({ bundle: { id: slugify(nm), name: nm, version: version().trim() || "1.0", html: doc } });
  };

  const pickFile = (file?: File) => {
    if (!file) return;
    void file.text().then(setHtml, () => setError(t("plugins.bundleHtmlRequired")));
  };

  return (
    <Sheet
      open={props.open}
      onClose={props.onClose}
      title={t("plugins.addTitle")}
      tools={
        <SectionNav
          label={t("plugins.addTitle")}
          items={[
            { label: t("plugins.tabLucina"), onSelect: () => pickTab("lucina"), current: tab() === "lucina" },
            { label: t("plugins.tabUrl"), onSelect: () => pickTab("url"), current: tab() === "url" },
            { label: t("plugins.tabBundle"), onSelect: () => pickTab("bundle"), current: tab() === "bundle" },
          ]}
        />
      }
    >
      <Show when={error()}>
        <p class="plugins-install-error" role="alert">{error()}</p>
      </Show>
      <Show when={tab() === "lucina"}>
        <Show when={pending().length} fallback={<p class="pg-muted">{t("plugins.onLucinaEmpty")}</p>}>
          <For each={pending()}>
            {(c) => (
              <div class="plugins-installed-row" data-catalog-id={c.id}>
                <span class="plugins-installed-main">
                  <span class="plugins-installed-name">{c.name}</span>
                  <span class="plugins-installed-meta">{c.online ? t("plugins.online") : t("plugins.offline")}</span>
                </span>
                <Button variant="ghost" disabled={busy()} onClick={() => void run({ lucinaId: c.id })}>{t("plugins.install")}</Button>
              </div>
            )}
          </For>
        </Show>
      </Show>
      <Show when={tab() === "url"}>
        <label class="pg-field">{t("plugins.urlLabel")}
          <input class="pg-input" type="url" inputmode="url" placeholder="https://example.com/plugin.json" value={url()} onInput={(e) => setUrl(e.currentTarget.value)} />
        </label>
        <Button class="plugins-install-go" disabled={busy() || !url().trim()} onClick={() => void run({ sourceUrl: url().trim() })}>{t("plugins.install")}</Button>
      </Show>
      <Show when={tab() === "bundle"}>
        <label class="pg-field">{t("plugins.bundleName")}
          <input class="pg-input" value={name()} onInput={(e) => setName(e.currentTarget.value)} />
        </label>
        <label class="pg-field">{t("plugins.bundleVersion")}
          <input class="pg-input" value={version()} onInput={(e) => setVersion(e.currentTarget.value)} />
        </label>
        <label class="pg-field">{t("plugins.bundleFile")}
          <input class="pg-input" type="file" accept=".html,text/html" onChange={(e) => pickFile(e.currentTarget.files?.[0])} />
        </label>
        <label class="pg-field">{t("plugins.bundleHtml")}
          <textarea class="pg-input" rows={6} value={html()} onInput={(e) => setHtml(e.currentTarget.value)} />
        </label>
        <Button class="plugins-install-go" disabled={busy()} onClick={installBundle}>{t("plugins.install")}</Button>
      </Show>
    </Sheet>
  );
}
