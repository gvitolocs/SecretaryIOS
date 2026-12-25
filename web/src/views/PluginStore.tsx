import { useNavigate } from "@solidjs/router";
import { createResource, createSignal, For, Show, type JSX } from "solid-js";
import { toApiError } from "../api/client";
import { installPlugin, listPlugins, type CatalogPlugin, type InstalledPlugin, type InstallRequest, type PluginsList } from "../api/plugins";
import { ContextMenu, menuMode, type MenuRequest } from "../components/ContextMenu";
import { BackIcon, CodeIcon, LinkIcon, PlusIcon } from "../components/Icons";
import { storePluginIcon } from "../components/pluginIcons";
import { Button, Card, Page, PageGrid, PageHeader, Sheet } from "../components/page";
import { t } from "../i18n";
import { PluginRemoveMenu, pressGestures, removeRequest, visiblePlugins } from "./Plugins";
import "../styles/pluginstore.css";

// The store as one more app (owner, 2026-12-11): it opens from its tile in the Plugins grid and
// shows one list of every app — Lucina's own, the offers on her machine, the plugins installed
// here. A row is an icon, a name and one button; a URL or a bundle is tucked into the "+" menu.

type Row = {
  id: string;
  name: string;
  icon: () => JSX.Element;
  /** "Installed" for an app already here, "Open" for one this visit brought, "Get" for an offer. */
  label: () => string;
  run: () => void;
  /** The installed plugin behind the row — the only row that can be removed. */
  plugin: InstalledPlugin | null;
};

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

export default function PluginStoreView() {
  const navigate = useNavigate();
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
  const [installing, setInstalling] = createSignal("");
  const [brought, setBrought] = createSignal<Set<string>>(new Set());
  const [addMenu, setAddMenu] = createSignal<MenuRequest | null>(null);
  const [form, setForm] = createSignal<"url" | "bundle" | null>(null);

  const broughtNow = (id: string) => {
    setBrought((prev) => new Set(prev).add(id));
    setNotice("");
    void refetch();
  };

  const getFromLucina = async (offer: CatalogPlugin) => {
    setInstalling(offer.id);
    setNotice("");
    try {
      const { plugin } = await installPlugin({ lucinaId: offer.id });
      broughtNow(plugin.id);
    } catch (e) {
      setNotice(toApiError(e).message);
    } finally {
      setInstalling("");
    }
  };

  const rows = (): Row[] => [
    ...visiblePlugins().map((plugin) => ({
      id: plugin.id,
      name: plugin.title(),
      icon: plugin.icon,
      label: () => t("plugins.installed"),
      run: () => (plugin.href ? navigate(plugin.href) : plugin.run?.(navigate)),
      plugin: null,
    })),
    ...installed()
      .filter((p) => !visiblePlugins().some((b) => b.id === p.id))
      .map((p) => ({
        id: p.id,
        name: p.name,
        icon: () => storePluginIcon(p.icon),
        label: () => (brought().has(p.id) ? t("plugins.open") : t("plugins.installed")),
        run: () => navigate(`/plugins/${p.id}`),
        plugin: p,
      })),
    ...catalog()
      .filter((c) => !c.installed && !installed().some((p) => p.id === c.id) && !visiblePlugins().some((b) => b.id === c.id))
      .map((c) => ({
        id: c.id,
        name: c.name,
        icon: () => storePluginIcon(c.icon),
        label: () => t("plugins.get"),
        run: () => void getFromLucina(c),
        plugin: null,
      })),
  ];

  const storeRow = (row: Row) => {
    const gestures = row.plugin ? pressGestures((at, pointerType) => setMenu(removeRequest(row.plugin!, at, pointerType))) : null;
    return (
      <li class="pg-row pluginstore-row" {...(gestures?.handlers ?? {})}>
        <span class="pluginstore-icon" aria-hidden="true">{row.icon()}</span>
        <p class="pg-row-title pluginstore-name">{row.name}</p>
        <Button onClick={() => row.run()} disabled={installing() === row.id}>{row.label()}</Button>
      </li>
    );
  };

  return (
    <Page class="pluginstore">
      <PageHeader
        title={t("plugins.store")}
        action={
          <>
            <a class="pg-link pg-back" href="/plugins"><BackIcon /> {t("plugins.title")}</a>
            <Button
              class="pluginstore-add"
              aria-label={t("plugins.addPlugin")}
              onClick={(e) => {
                const r = e.currentTarget.getBoundingClientRect();
                setAddMenu({ x: r.left, y: r.bottom, mode: menuMode("mouse") });
              }}
            >
              <PlusIcon />
            </Button>
          </>
        }
      />
      <PageGrid layout="single">
        <Card list label={t("plugins.store")}>
          <ul class="pg-rows" aria-label={t("plugins.store")}>
            <For each={rows()}>{storeRow}</For>
          </ul>
          <Show when={notice()}>
            <p class="plugins-notice" role="status">{notice()}</p>
          </Show>
        </Card>
      </PageGrid>
      <ContextMenu
        request={addMenu()}
        label={t("plugins.addPlugin")}
        actions={[
          { id: "url", label: t("plugins.tabUrl"), icon: <LinkIcon />, run: () => { setForm("url"); } },
          { id: "bundle", label: t("plugins.tabBundle"), icon: <CodeIcon />, run: () => { setForm("bundle"); } },
        ]}
        onClose={() => setAddMenu(null)}
      />
      <PluginRemoveMenu target={menu()} onClose={() => setMenu(null)} onDone={(error) => { setNotice(error); if (!error) void refetch(); }} />
      <Show when={form()}>{(kind) => <InstallSheet kind={kind()} onClose={() => setForm(null)} onInstalled={broughtNow} />}</Show>
    </Page>
  );
}

/** The two manual ways in, one at a time: a manifest URL, or an HTML bundle typed or picked here. */
function InstallSheet(props: { kind: "url" | "bundle"; onClose: () => void; onInstalled: (id: string) => void }) {
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const [url, setUrl] = createSignal("");
  const [name, setName] = createSignal("");
  const [version, setVersion] = createSignal("1.0");
  const [html, setHtml] = createSignal("");

  const run = async (req: InstallRequest) => {
    setBusy(true);
    setError("");
    try {
      const { plugin } = await installPlugin(req);
      props.onInstalled(plugin.id);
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
    <Sheet open onClose={props.onClose} title={t("plugins.addTitle")}>
      <Show when={error()}>
        <p class="plugins-install-error" role="alert">{error()}</p>
      </Show>
      <Show
        when={props.kind === "url"}
        fallback={
          <>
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
          </>
        }
      >
        <label class="pg-field">{t("plugins.urlLabel")}
          <input class="pg-input" type="url" inputmode="url" placeholder="https://example.com/plugin.json" value={url()} onInput={(e) => setUrl(e.currentTarget.value)} />
        </label>
        <Button class="plugins-install-go" disabled={busy() || !url().trim()} onClick={() => void run({ sourceUrl: url().trim() })}>{t("plugins.install")}</Button>
      </Show>
    </Sheet>
  );
}
