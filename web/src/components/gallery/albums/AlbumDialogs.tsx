import { Sheet } from "../../page";
import { createSignal, For, Show } from "solid-js";
import { createAlbum, deleteAlbum, renameAlbum, type AlbumCard } from "../../../api/gallery";
import { t } from "../../../i18n";
import { Modal } from "../Modal";

/** Runs `work`, keeping the dialog busy meanwhile, and shows one error line when it throws. */
function useAction() {
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const run = async (work: () => Promise<void>) => {
    if (busy()) return;
    setBusy(true);
    setError(null);
    try {
      await work();
    } catch {
      setError(t("galleryAlbums.actionFailed"));
      setBusy(false);
    }
  };
  return { busy, error, run };
}

function Errors(props: { message: string | null }) {
  return (
    <Show when={props.message}>
      {(message) => (
        <p class="gv-error" role="alert">
          {message()}
        </p>
      )}
    </Show>
  );
}

/** A name for an album or a section: used to make one and to rename one. */
function NameDialog(props: { wide?: boolean; id: string; heading: string; submit: string; initial: string; placeholder?: string; /** Names to choose from while typing. */ known?: string[]; /** No name is an answer too. */ optional?: boolean; onSave: (title: string) => Promise<void>; onCancel: () => void }) {
  const [title, setTitle] = createSignal(props.initial);
  const { busy, error, run } = useAction();
  const form = () => (
      <form id={`${props.id}-form`}
        onSubmit={(e) => { e.preventDefault(); const name = title().trim(); if (name || props.optional) void run(() => props.onSave(name)); }}>
        <Show when={!props.wide}><h2 id={`${props.id}-title`} class="gv-dialog-title">{props.heading}</h2></Show>
        <div class={props.wide ? "pg-field" : "gv-dialog-body"}>
          <label class={props.wide ? "pg-field-label" : "field-label"} for={`${props.id}-name`}>{t("galleryAlbums.nameLabel")}</label>
          <input id={`${props.id}-name`} class={props.wide ? "pg-input" : "text-input"} type="text" maxLength={props.known ? 80 : 120} list={props.known?.length ? `${props.id}-known` : undefined} placeholder={props.placeholder ?? t("galleryAlbums.namePlaceholder")} value={title()} disabled={busy()} onInput={(e) => setTitle(e.currentTarget.value)} />
          <Show when={props.known?.length}><datalist id={`${props.id}-known`}><For each={props.known}>{(name) => <option value={name} />}</For></datalist></Show>
          <Errors message={error()} />
        </div>
        <Show when={!props.wide}><div class="gv-dialog-actions">{actions()}</div></Show>
      </form>
  );
  const actions = () => <><button type="button" class={props.wide ? "pg-btn" : "btn"} disabled={busy()} onClick={() => props.onCancel()}>{t("common.cancel")}</button><button type="submit" form={`${props.id}-form`} class={props.wide ? "pg-cta" : "btn btn--primary"} disabled={busy() || (!props.optional && !title().trim())}>{busy() ? t("common.saving") : props.submit}</button></>;
  return (
    <Show when={props.wide} fallback={<Modal labelledBy={`${props.id}-title`} busy={busy()} onClose={props.onCancel}>{form()}</Modal>}>
      <Sheet open title={props.heading} onClose={() => { if (!busy()) props.onCancel(); }} footer={actions()}>{form()}</Sheet>
    </Show>
  );
}

export function NewAlbumDialog(props: { wide?: boolean; onCreated: (album: { id: string; title: string }) => void; onCancel: () => void }) {
  return (
    <NameDialog
      wide={props.wide}
      id="al-new"
      heading={t("galleryAlbums.newTitle")}
      submit={t("galleryAlbums.create")}
      initial=""
      onSave={async (title) => props.onCreated(await createAlbum(title))}
      onCancel={props.onCancel}
    />
  );
}

export function RenameAlbumDialog(props: { album: AlbumCard; onRenamed: (album: AlbumCard) => void; onCancel: () => void }) {
  return (
    <NameDialog
      id="al-rename"
      heading={t("galleryAlbums.renameTitle")}
      submit={t("common.save")}
      initial={props.album.title}
      onSave={async (title) => props.onRenamed(await renameAlbum(props.album.id, title))}
      onCancel={props.onCancel}
    />
  );
}

/** The section the chosen pictures go into; an empty name takes them out of theirs. */
export function SectionDialog(props: { initial: string; known: string[]; onSave: (section: string | null) => Promise<void>; onCancel: () => void }) {
  return (
    <NameDialog
      id="al-section"
      heading={t("galleryAlbums.section")}
      submit={t("common.save")}
      initial={props.initial}
      placeholder={t("galleryAlbums.noSection")}
      known={props.known}
      optional
      onSave={(name) => props.onSave(name || null)}
      onCancel={props.onCancel}
    />
  );
}

/** Deleting an album never deletes its photos. */
export function DeleteAlbumDialog(props: { album: AlbumCard; onDeleted: () => void; onCancel: () => void }) {
  const { busy, error, run } = useAction();
  return (
    <Modal labelledBy="al-delete-title" busy={busy()} onClose={props.onCancel}>
      <h2 id="al-delete-title" class="gv-dialog-title">
        {t("galleryAlbums.deleteTitle", { title: props.album.title || t("galleryAlbums.untitled") })}
      </h2>
      <div class="gv-dialog-body">
        <p>{t("galleryAlbums.deleteBody")}</p>
        <Errors message={error()} />
      </div>
      <div class="gv-dialog-actions">
        <button type="button" class="btn" disabled={busy()} onClick={() => props.onCancel()}>
          {t("common.cancel")}
        </button>
        <button
          type="button"
          class="btn btn--danger"
          disabled={busy()}
          onClick={() =>
            void run(async () => {
              await deleteAlbum(props.album.id);
              props.onDeleted();
            })
          }
        >
          {t("galleryAlbums.deleteConfirm")}
        </button>
      </div>
    </Modal>
  );
}
