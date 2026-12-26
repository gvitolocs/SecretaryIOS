# LucinaDrive storage and imports

Verified against the running service on nezopt on 2026-12-04. The implementation and API are described in [media-library.md](media-library.md#the-drive-2026-10-26).

LucinaDrive is the Drive view of the owner's `lucina-media` service. Files stay in ordinary directories on nezopt and are indexed in place. There is no single required directory named `LucinaDrive`. To locate a folder, read its configured label and path rather than looking for a directory with the product's name.

## Configuration and storage

The user service is `lucina-media.service`; its configuration is `~/.config/lucina-media/env`. `LUCINA_MEDIA_FOLDERS` contains semicolon-separated `label=absolute-path` entries. Every configured folder except the labels in `LUCINA_MEDIA_FILM_FOLDERS` belongs to Drive. The default film labels are `Film` and `Dansk film`. Device backups belong to Gallery.

Where the films themselves live, and how one gets in, is ["Films and Theater"](media-library.md#films-and-theater): a film is always on the bulk disk, and a film folder's configured path may be a link to it there.

| Drive label | Configured path on nezopt |
| --- | --- |
| Lezioni | `/home/nez/mnt/mybook/Data/Lectures` |
| Tracer | `/home/nez/mnt/mybook/Data/Tracer` |
| CraftIT | `/home/nez/Projects/Work/CraftIT/admin` |
| Games | `/home/nez/mnt/mybook/Games` |
| Lyd | `/home/nez/data/media-stream/library/lyd` |
| Video | `/home/nez/data/media-stream/library/video` |
| Nhk | `/home/nez/mnt/mybook/Data/Nhk` |

These are a dated configuration snapshot; consult the live configuration before changing or moving files. Display only the relevant non-secret settings when inspecting it.

The catalog is `/home/nez/data/lucina-media/catalog.db`. Uploaded originals have a separate content-addressed store at `/home/nez/mnt/mybook/lucina-media/objects`. Adding a Drive root does not copy its files into that store.

## Indexing and visibility

The service scans configured roots every 30 minutes. `lucina-media index-folder LABEL PATH`, run with the existing service configuration, performs an immediate scan. It records BLAKE3, size, modification time, type and relative path for regular files. Hidden files, symlinks and configured ignore patterns are skipped by default. A failed walk or an unmounted source must not empty the catalog.

After changing `LUCINA_MEDIA_FOLDERS`, restart the user service so its running configuration contains the new label. An index command alone does not update the configuration held by the already-running API process. Check `GET /v1/media/drive` for the label, count and byte total; `GET /v1/media/drive/browse` exposes its contents. Use the existing authenticated API route and keep credentials out of logs.

## Moving a folder from removable storage

1. Copy the complete directory to a durable data location, preserving its name and hierarchy. Do not overwrite an existing destination without inspecting it.
2. Verify each file against a SHA-256 manifest made from the source. Check the complete file set as well as the counts; matching counts alone do not verify contents. Keep the manifest and verification result.
3. If this is a new top-level collection, add its label and path to `LUCINA_MEDIA_FOLDERS`, preserving the other roots and backing up the configuration.
4. Index the destination with the service configuration, reload that configuration in the service, and verify the folder through the live Drive API.
5. Remove the exact source directory only after those checks pass. A copy awaiting verification is not a completed move.

## Nhk move receipt

On 2026-12-04, `/Volumes/NO NAME/Nhk` on `mac-home` was moved to the `Nhk` root above: 24 files totaling 1,995,825,894 bytes. All source SHA-256 checks passed against the destination; both file counts were 24. The index reported 24 added and zero errors, and the live API returned the same count and byte total. The SD source was then removed.

The source manifest and destination check log are under `/home/nez/Projects/Lucina/startim/`: `nhk-source-sha256.txt` and `nhk-destination-check.log`. The previous media configuration is `~/.config/lucina-media/env.bak-20261204-nhk`.

The operating explanation is saved in Honcho workspace `hermes-peer1`, observer `hermes`, owner `giuseppe`, and in Lucina's `Lucina/Projects/lucina-drive.md` and daily log. Ops records: `ad1bc31c890ca5a3` (storage/indexing explanation) and `17c9667d90c2b39d` (verified move).
