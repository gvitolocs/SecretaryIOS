import { createEffect, createMemo, createResource, createSignal, Match, on, onCleanup, onMount, Show, Switch } from "solid-js";
import { Portal } from "solid-js/web";
import { batch, patchItem, previewUrl, type GalleryItem, type ItemEdit, type Stack } from "../../api/gallery";
import { usePlayOnTv } from "../../api/screens";
import { t } from "../../i18n";
import { nextRotation } from "../../lib/galleryInfo";
import { isLive } from "../../lib/galleryLive";
import { supportsJxl } from "../../lib/jxl";
import { ContextMenu, menuMode, type MenuAction, type MenuRequest } from "../ContextMenu";
import { TvIcon } from "../Icons";
import { PhotoViewer, type ViewerItem } from "../PhotoViewer";
import "../../styles/gallery-viewer.css";
import { AlbumPicker } from "./AlbumPicker";
import { DeleteDialog, type DeleteResult } from "./DeleteDialog";
import { LabIcon } from "./lab/LabIcons";
import { LabSheet } from "./lab/LabSheet";
import { PhotoInfo } from "./PhotoInfo";
import { EditIcon } from "./editor/EditorIcons";
import { PhotoEditor } from "./editor/PhotoEditor";
import { RenameDialog } from "./RenameDialog";
import { ArchiveIcon, UnarchiveIcon } from "./browse/BrowseIcons";
import { GalleryVideo } from "./browse/GalleryVideo";
import { createLive, trackHold } from "./live/liveController";
import { LiveIcon } from "./live/LiveIcons";
import { LiveVideo } from "./live/LiveVideo";
import { SimilarIcon } from "./smart/SmartIcons";
import { createViewerFaces } from "./faces/viewerFaces";
import { ShareSheet } from "./share/ShareSheet";
import { StackStrip } from "./stacks/StackStrip";
import { AlbumIcon, DownloadIcon, HeartIcon, InfoIcon, RenameIcon, RestoreIcon, RotateIcon, TrashIcon } from "./ViewerIcons";

export interface GalleryViewerProps {
  items: GalleryItem[];
  index: number;
  onIndex: (index: number) => void;
  onClose: () => void;
  /** An edit was saved (favorite, rotation, caption, title, albums): the item as the server has it now. */
  onChanged: (item: GalleryItem) => void;
  /** The item left this list (moved to the Trash, deleted for good, or restored out of the Trash). */
  onRemoved: (id: string) => void;
  /** The list is the Trash: Restore and Delete forever instead of the edit actions. */
  trash?: boolean;
  /** The list is the Archive: Unarchive instead of Archive. */
  archive?: boolean;
  /** Show "Similar photos" (smart search is on): called with the photo to look for pictures like it. */
  onSimilar?: (item: GalleryItem) => void;
  /**
   * A photo of a stack changed the stack (made primary, unstacked, or the primary or a member was deleted): the list
   * has to be loaded again. Without it a stacked photo still shows its strip, but the list is not refreshed.
   */
  onStackChanged?: (change: "primary" | "unstack" | "member") => void;
  /** A person in the info panel was chosen: open their page. */
  onPerson?: (id: string) => void;
  /** A face was assigned or unassigned (a person's photo count may have changed). */
  onPeopleChanged?: () => void;
  /** The page's context menu for the photo shown (a right-click on the picture); none without it. */
  contextActions?: (item: GalleryItem) => MenuAction[];
  /** The album the owner is in (`/gallery/album/:id`): a screen that plays the photo stays inside it. */
  castAlbum?: string;
}

type Dialog = "delete" | "album" | "rename" | "share" | "lab" | null;

const INFO_KEY = "gallery.infoOpen";

function storedInfoOpen(): boolean {
  try {
    return localStorage.getItem(INFO_KEY) === "1" && (typeof window.matchMedia !== "function" || window.matchMedia("(min-width: 701px)").matches);
  } catch {
    return false;
  }
}

function rememberInfoOpen(open: boolean): void {
  try {
    localStorage.setItem(INFO_KEY, open ? "1" : "0");
  } catch {
    // Private window or blocked storage: the panel just starts closed next time.
  }
}

/** True for keys typed into a field: the viewer's shortcuts must not take them. */
function typing(target: EventTarget | null): boolean {
  return target instanceof Element && !!target.closest("input, textarea, select, [contenteditable]:not([contenteditable='false'])");
}

/**
 * The Gallery's photos in the shared PhotoViewer, with the info panel (I) and the actions: favorite (F), rotate (R),
 * rename, add to album, download, share and delete (Delete / Backspace). Edits show at once and roll back with an
 * error when the server refuses; every saved change goes out through `onChanged` / `onRemoved`.
 */
function ViewerBody(props: GalleryViewerProps & { onStackPick?: (stack: Stack, id: string) => void }) {
  const [jxl] = createResource(supportsJxl);
  const [infoOpen, setInfoOpen] = createSignal(storedInfoOpen());
  const [dialog, setDialog] = createSignal<Dialog>(null);
  const [error, setError] = createSignal<string | null>(null);
  const [editing, setEditing] = createSignal(false);
  const live = createLive();

  // ---- optimistic edits ------------------------------------------------------------------------------------------
  // `base` is the list's item the edit started from: once the list holds another object for that id (the parent applied
  // `onChanged`), the override steps aside. `base: null` is an edit still on its way: always shown.
  interface Override {
    item: GalleryItem;
    base: GalleryItem | null;
  }
  const [overrides, setOverrides] = createSignal<Record<string, Override>>({});
  const pending = new Map<string, number>();
  const queues = new Map<string, Promise<void>>();

  const listed = (id: string) => props.items.find((i) => i.id === id);
  const view = (item: GalleryItem): GalleryItem => {
    const o = overrides()[item.id];
    return o && (o.base === null || o.base === item) ? o.item : item;
  };
  const put = (item: GalleryItem, pinned: boolean) =>
    setOverrides((all) => ({ ...all, [item.id]: { item, base: pinned ? null : (listed(item.id) ?? null) } }));

  // The context menu over the picture (a right-click), when the page offers one.
  const [menuAt, setMenuAt] = createSignal<MenuRequest | null>(null);
  const current = createMemo(() => {
    const item = props.items[props.index];
    return item ? view(item) : undefined;
  });

  /** Apply `patch` now, save `request`, and undo just those fields if the server says no. */
  function edit(id: string, patch: Partial<GalleryItem>, request: ItemEdit): Promise<void> {
    const listedItem = listed(id);
    if (!listedItem) return Promise.resolve();
    const before = view(listedItem);
    const keys = Object.keys(patch) as (keyof GalleryItem)[];
    put({ ...before, ...patch }, true);
    pending.set(id, (pending.get(id) ?? 0) + 1);
    setError(null);

    const settle = (): number => {
      const left = (pending.get(id) ?? 1) - 1;
      if (left > 0) pending.set(id, left);
      else pending.delete(id);
      return left;
    };

    const run = async () => {
      try {
        const saved = (await patchItem(id, request)) ?? { ...before, ...patch };
        // While more edits of this item are on their way the optimistic state stays; the last answer settles it.
        if (settle() === 0) put(saved, false);
        props.onChanged(saved);
      } catch (err) {
        const left = settle();
        const now = overrides()[id]?.item ?? before;
        const undone = { ...now } as Record<string, unknown>;
        // Only the fields this edit set, and only while they still hold its value (a later edit may own them now).
        for (const key of keys) if (now[key] === patch[key]) undone[key] = before[key];
        put(undone as unknown as GalleryItem, left > 0);
        setError(t("galleryInfo.actionFailed"));
        throw err;
      }
    };
    // Requests for one item go one at a time, in the order they were made; the first starts at once.
    const prior = queues.get(id);
    const task = prior ? prior.then(run) : run();
    queues.set(id, task.catch(() => undefined));
    return task;
  }

  const faces = createViewerFaces(() => current()?.id, { onPeopleChanged: () => props.onPeopleChanged?.(), onError: setError });

  // "Play on TV" (TC-C049): the id of the photo or video on screen, in the album being browsed. The bytes never
  // come through here — the screen fetches the item from the media server with its own session.
  const cast = usePlayOnTv(() => {
    const item = current();
    if (!item) return null;
    return { kind: item.kind === "video" ? "video" : "photo", item: item.id, scope: "gallery", album: props.castAlbum };
  });

  const favorite = () => {
    const item = current();
    if (!item || props.trash) return;
    void edit(item.id, { favorite: !item.favorite }, { favorite: !item.favorite }).catch(() => undefined);
  };

  const rotate = () => {
    const item = current();
    if (!item || props.trash || item.kind === "video") return;
    const rotation = nextRotation(item.rotation);
    void edit(item.id, { rotation }, { rotation }).catch(() => undefined);
  };

  const saveCaption = (caption: string) => {
    const item = current();
    if (!item) return Promise.resolve();
    return edit(item.id, { caption: caption || null }, { caption });
  };

  const saveRename = async (next: { title: string; caption: string }) => {
    const item = current();
    if (!item) return;
    await edit(item.id, { title: next.title, caption: next.caption || null }, { title: next.title, caption: next.caption });
    setDialog(null);
  };

  // Archive / Unarchive: the item leaves this list (the main Gallery or the Archive) and lives in the other.
  const archiveToggle = async () => {
    const item = current();
    if (!item || props.trash) return;
    setError(null);
    try {
      const result = await batch(props.archive ? "unarchive" : "archive", [item.id]);
      if (!result.done.includes(item.id)) throw new Error(result.failed[0]?.error ?? "failed");
      props.onRemoved(item.id);
    } catch {
      setError(t("browse.archiveFailed"));
    }
  };

  const restore = async () => {
    const item = current();
    if (!item) return;
    setError(null);
    try {
      const result = await batch("restore", [item.id]);
      if (!result.done.includes(item.id)) throw new Error(result.failed[0]?.error ?? "failed");
      props.onRemoved(item.id);
    } catch {
      setError(t("galleryInfo.restoreFailed"));
    }
  };

  const deleted = (result: DeleteResult) => {
    setDialog(null);
    for (const id of [...result.trashed, ...result.purged]) props.onRemoved(id);
    if (result.failed.length) setError(t("galleryInfo.deletePartial", { count: result.failed.length }));
  };

  const addedToAlbum = (albumId: string) => {
    setDialog(null);
    const item = current();
    if (!item) return;
    const updated = { ...item, albums: item.albums.includes(albumId) ? item.albums : [...item.albums, albumId] };
    put(updated, false);
    props.onChanged(updated);
  };

  /** The editor saved or reverted: the item as the server has it now (new rendition URLs, `edited`, its size). */
  const edited = (updated: GalleryItem) => {
    setEditing(false);
    put(updated, false);
    props.onChanged(updated);
  };

  const toggleInfo = () => {
    const open = !infoOpen();
    setInfoOpen(open);
    rememberInfoOpen(open);
  };

  // ---- Live Photos: the motion plays on the LIVE button, a hold on the picture, or the L key ---------------------------

  const liveOf = (id: string | undefined) => {
    const item = id ? listed(id) : undefined;
    return isLive(item) ? item.livePair : null;
  };
  createEffect(on(() => current()?.id, () => live.dispatch({ type: "reset" }), { defer: true }));
  onMount(() => {
    const release = (e: KeyboardEvent) => {
      if (e.key === "l" || e.key === "L") live.release("key");
    };
    window.addEventListener("keyup", release);
    const stopHold = trackHold(document, {
      enabled: () => isLive(current()) && !editing() && !dialog(),
      onHold: () => live.press("hold"),
      onRelease: () => live.release("hold"),
    });
    onCleanup(() => {
      window.removeEventListener("keyup", release);
      stopHold();
    });
  });

  // A list that lost its current item (deleted, restored): stay on the one that moved up, close when none is left.
  createEffect(
    on(
      () => props.items.length,
      (length) => {
        if (length === 0) props.onClose();
        else if (props.index >= length) props.onIndex(length - 1);
      },
      { defer: true },
    ),
  );

  // ---- keys ------------------------------------------------------------------------------------------------------

  const onKeyDown = (e: KeyboardEvent): boolean => {
    if (moreOpen() && (e.key === "Escape" || e.key === "ArrowDown" || e.key === "ArrowUp")) {
      e.preventDefault();
      if (e.key === "Escape") closeMore();
      else {
        const rows = menuRows();
        const i = rows.indexOf(document.activeElement as HTMLElement);
        rows[(i + (e.key === "ArrowDown" ? 1 : rows.length - 1)) % rows.length]?.focus();
      }
      return true;
    }
    // A dialog owns the keyboard; so does a text field, and the editor over the viewer.
    if (editing() || dialog() || faces.picking() || typing(e.target)) return true;
    if (e.metaKey || e.ctrlKey || e.altKey) return false;
    // On a focused video the arrows seek; they must not also page.
    if ((e.key === "ArrowLeft" || e.key === "ArrowRight") && e.target instanceof HTMLVideoElement) return true;
    switch (e.key) {
      case "A":
        if (!e.shiftKey || props.trash) return false;
        e.preventDefault();
        void archiveToggle();
        return true;
      case "i":
      case "I":
        e.preventDefault();
        toggleInfo();
        return true;
      case "p":
      case "P":
        if (!faces.available() || current()?.kind !== "photo") return false;
        e.preventDefault();
        faces.toggle();
        return true;
      case "f":
      case "F":
        e.preventDefault();
        favorite();
        return true;
      case "r":
      case "R":
        e.preventDefault();
        rotate();
        return true;
      case "l":
      case "L":
        if (!isLive(current())) return false;
        e.preventDefault();
        if (!e.repeat) live.press("key");
        return true;
      case "e":
      case "E":
        e.preventDefault();
        if (current()?.kind === "photo" && !props.trash) setEditing(true);
        return true;
      case "Delete":
      case "Backspace":
        e.preventDefault();
        if (current()) setDialog("delete");
        return true;
      default:
        return false;
    }
  };

  // ---- what the shared viewer shows ------------------------------------------------------------------------------

  const items = createMemo<ViewerItem[]>(() =>
    props.items.map((raw) => {
      const item = view(raw);
      return {
        src: previewUrl(item, jxl() ?? false),
        // Zooming past the preview loads the full-size picture: the edit's derivative when there is one.
        original: item.urls.edited ?? item.urls.original,
        name: item.title || item.origin.filename || "",
        mime: item.mime,
        kind: item.kind,
        rotation: item.rotation,
        id: item.id,
        poster: item.urls.poster ?? item.urls.large ?? item.urls.thumb ?? null,
      };
    }),
  );

  const [moreOpen, setMoreOpen] = createSignal(false);
  let moreButton: HTMLButtonElement | undefined;
  let moreWrap: HTMLDivElement | undefined;
  const closeMore = () => {
    if (!moreOpen()) return;
    setMoreOpen(false);
    moreButton?.focus();
  };
  const menuRows = () => [...(moreWrap?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? [])];
  const openMore = (last = false) => {
    setMoreOpen(true);
    queueMicrotask(() => (last ? menuRows().at(-1) : menuRows()[0])?.focus());
  };
  createEffect(on(() => current()?.id, closeMore, { defer: true }));
  onMount(() => {
    const outside = (e: PointerEvent) => {
      if (!moreWrap?.contains(e.target as Node)) closeMore();
    };
    document.addEventListener("pointerdown", outside);
    onCleanup(() => document.removeEventListener("pointerdown", outside));
  });

  const Toolbar = () => (
    <Show when={current()}>{(item) => <>
      <Show when={!props.trash && isLive(item())}>
        <button type="button" class="pv-btn gl-btn" classList={{ "gl-btn--on": live.state().phase !== "idle" }}
          aria-label={t("galleryLive.play")} aria-pressed={live.state().phase === "playing"} title={t("galleryLive.playHint")}
          onClick={() => live.press("button")}
          onPointerEnter={(e) => e.pointerType === "mouse" && live.press("hover")}
          onPointerLeave={(e) => e.pointerType === "mouse" && live.release("hover")}><LiveIcon /></button>
      </Show>
      <button type="button" class="pv-btn" classList={{ "pv-btn--active": infoOpen() }} aria-label={t("galleryInfo.info")} aria-pressed={infoOpen()} onClick={toggleInfo}><InfoIcon /></button>
      <Show when={cast.available()}>
        <button
          type="button"
          class="pv-btn"
          aria-label={t("screens.cast")}
          title={t("screens.cast")}
          disabled={cast.disabled() || cast.busy()}
          aria-haspopup={cast.screens().length > 1 ? "menu" : undefined}
          aria-expanded={cast.screens().length > 1 ? cast.picking() : undefined}
          onClick={(e) => cast.press(e.currentTarget, menuMode(), item().title || item().origin.filename || undefined)}
        >
          <TvIcon />
        </button>
        <ContextMenu request={cast.menu()} actions={cast.rows(t("screens.offline"), TvIcon)} label={t("screens.choose")} onClose={cast.close} />
      </Show>
      {/* Outside the guard above: a `not_a_screen` press re-reads the list, and the line must outlive the button it answers. */}
      <Show when={cast.notice()}>{(notice) => <span class="pv-count">{t(notice().key, notice().params)}</span>}</Show>
      <Show when={!props.trash}>
        <button type="button" class="pv-btn" classList={{ "pv-btn--on": item().favorite }} aria-label={item().favorite ? t("galleryInfo.unfavorite") : t("galleryInfo.favorite")} aria-pressed={item().favorite} onClick={favorite}><HeartIcon filled={item().favorite} /></button>
        <Show when={item().kind === "photo"}><button type="button" class="pv-btn" aria-label={item().edited ? t("editor.editEdited") : t("editor.edit")} onClick={() => setEditing(true)}><EditIcon /></button></Show>
      </Show>
      <Show when={props.trash}><button type="button" class="pv-btn" aria-label={t("galleryInfo.restore")} onClick={() => void restore()}><RestoreIcon /></button></Show>
      <button type="button" class="pv-btn pv-btn--danger" aria-label={props.trash ? t("galleryInfo.deleteForever") : t("galleryInfo.delete")} onClick={() => setDialog("delete")}><TrashIcon /></button>
      <div class="gv-more" ref={moreWrap}>
        <button type="button" class="pv-btn" ref={moreButton} aria-label={t("viewer.more")} aria-haspopup="menu" aria-expanded={moreOpen()}
          onClick={() => moreOpen() ? closeMore() : openMore()}
          onKeyDown={(e) => { if (e.key === "ArrowDown" || e.key === "ArrowUp") { e.preventDefault(); openMore(e.key === "ArrowUp"); } }}>⋮</button>
        <Show when={moreOpen()}>
          <div class="gv-menu" role="menu" aria-label={t("viewer.more")} onClick={closeMore}>
            <Show when={!props.trash}>
              <Show when={item().kind === "photo"}><button role="menuitem" onClick={rotate}><RotateIcon />{t("galleryInfo.rotate")}</button></Show>
              <button role="menuitem" onClick={() => setDialog("rename")}><RenameIcon />{t("galleryInfo.rename")}</button>
              <Show when={item().kind === "photo"}><button role="menuitem" onClick={() => setDialog("lab")}><LabIcon />{t("lab.editWithLucina")}</button></Show>
              <button role="menuitem" onClick={() => setDialog("album")}><AlbumIcon />{t("galleryInfo.addToAlbum")}</button>
              <button role="menuitem" onClick={() => void archiveToggle()}>{props.archive ? <UnarchiveIcon /> : <ArchiveIcon />}{props.archive ? t("browse.unarchive") : t("browse.archive")}</button>
            </Show>
            <Show when={item().urls.download ?? item().urls.original}>{(href) => <a role="menuitem" href={href()} download={item().origin.filename ?? item().title ?? ""}><DownloadIcon />{t("galleryInfo.download")}</a>}</Show>
            <Show when={!props.trash && item().urls.downloadEdited}>{(href) => <a role="menuitem" href={href()} download=""><DownloadIcon />{t("editor.downloadEdited")}</a>}</Show>
            <Show when={!props.trash && props.onSimilar && item().kind === "photo"}><button role="menuitem" onClick={() => props.onSimilar?.(item())}><SimilarIcon />{t("gallerySmart.similar")}</button></Show>
            <Show when={!props.trash && item().kind === "photo"}>{faces.button(true)}</Show>
          </div>
        </Show>
      </div>
    </>}</Show>
  );

  const Panel = () => (
    <Show when={current()}>
      {(item) => <PhotoInfo item={item()} trash={props.trash} onClose={toggleInfo} onCaption={saveCaption} onPerson={props.onPerson} peopleKey={faces.revision()} />}
    </Show>
  );

  return (
    <>
      <PhotoViewer
        items={items()}
        index={props.index}
        onIndex={props.onIndex}
        onClose={props.onClose}
        actions={props.trash ? undefined : { share: () => void setDialog("share") }}
        toolbar={<Toolbar />}
        panel={infoOpen() ? <Panel /> : undefined}
        onKeyDown={onKeyDown}
        onContextMenu={props.contextActions ? (_index, at) => setMenuAt({ ...at, mode: menuMode("mouse") }) : undefined}
        renderOverlay={({ item, current: here, style, placed }) => (
          <>
            <Show when={here() && liveOf(item()?.id)}>{(pair) => <LiveVideo pairId={pair()} live={live} style={style} placed={placed} />}</Show>
            {faces.layer({ current: here, style, placed })}
          </>
        )}
        renderVideo={({ item, current }) => (
          <GalleryVideo id={item.id ?? ""} poster={item.poster} durationMs={listed(item.id ?? "")?.durationMs} active={current} />
        )}
      />
      <ContextMenu
        request={menuAt()}
        actions={(() => {
          const item = current();
          return menuAt() && item && props.contextActions ? props.contextActions(item) : [];
        })()}
        label={t("gallery.menuLabel")}
        onClose={() => setMenuAt(null)}
      />
      <Show when={error()}>
        {(message) => (
          <Portal>
            <div class="gv-toast" classList={{ "gv-toast--panel": infoOpen() }} role="alert">
              <span>{message()}</span>
              <button type="button" onClick={() => setError(null)}>
                {t("galleryInfo.dismissError")}
              </button>
            </div>
          </Portal>
        )}
      </Show>
      <Show when={current()?.stack}>
        {(ref) => (
          <Portal>
            <div class="st-strip-wrap" classList={{ "st-strip-wrap--panel": infoOpen() }}>
              <StackStrip
                stackId={ref().id}
                currentId={current()!.id}
                jxl={jxl() ?? false}
                onPick={(stack, id) => props.onStackPick?.(stack, id)}
                onChanged={(change) => props.onStackChanged?.(change)}
              />
            </div>
          </Portal>
        )}
      </Show>
      {faces.picker()}
      <Show when={editing() && current()}>{(item) => <PhotoEditor item={item()} onClose={() => setEditing(false)} onSaved={edited} />}</Show>
      <Show when={current()}>
        {(item) => (
          <Switch>
            <Match when={dialog() === "delete"}>
              <DeleteDialog items={[item()]} purge={props.trash} onDone={deleted} onCancel={() => setDialog(null)} />
            </Match>
            <Match when={dialog() === "album"}>
              <AlbumPicker itemIds={[item().id]} onDone={addedToAlbum} onCancel={() => setDialog(null)} />
            </Match>
            <Match when={dialog() === "share"}>
              <ShareSheet target={{ kind: "items", items: [item()] }} onClose={() => setDialog(null)} />
            </Match>
            <Match when={dialog() === "lab"}>
              <LabSheet item={item()} onClose={() => setDialog(null)} />
            </Match>
            <Match when={dialog() === "rename"}>
              <RenameDialog item={item()} onSave={saveRename} onCancel={() => setDialog(null)} />
            </Match>
          </Switch>
        )}
      </Show>
    </>
  );
}

/**
 * The Gallery's viewer. A stacked photo shows its stack's strip; the stack's other photos are not in the list (only the
 * primary is), so picking one opens the stack's own list in the same viewer until it is closed.
 */
export function GalleryViewer(props: GalleryViewerProps) {
  const [inStack, setInStack] = createSignal<{ items: GalleryItem[]; index: number } | null>(null);

  const pick = (stack: Stack, id: string) => {
    const listed = inStack() ? -1 : props.items.findIndex((i) => i.id === id);
    if (listed >= 0) {
      props.onIndex(listed);
      return;
    }
    const index = stack.items.findIndex((i) => i.id === id);
    if (index >= 0) setInStack({ items: stack.items, index });
  };

  const changed = (item: GalleryItem) => {
    setInStack((s) => (s ? { ...s, items: s.items.map((i) => (i.id === item.id ? item : i)) } : s));
    props.onChanged(item);
  };

  const removed = (id: string) => {
    const stacked = (inStack()?.items ?? props.items).some((i) => i.id === id && i.stack);
    setInStack((s) => (s ? { items: s.items.filter((i) => i.id !== id), index: Math.max(0, Math.min(s.index, s.items.length - 2)) } : s));
    props.onRemoved(id);
    if (stacked) props.onStackChanged?.("member");
  };

  // One viewer throughout: the list and the index are the stack's while a member outside the list is shown.
  return (
    <ViewerBody
      {...props}
      items={inStack()?.items ?? props.items}
      index={inStack()?.index ?? props.index}
      onIndex={(index) => {
        const s = inStack();
        if (s) setInStack({ ...s, index });
        else props.onIndex(index);
      }}
      onChanged={changed}
      onRemoved={removed}
      onStackPick={pick}
    />
  );
}
