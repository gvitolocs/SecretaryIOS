# Delete a chat message everywhere (LA-R220 / LA-C098)

Status: design note only. Nothing is built, deployed or installed by this note. Base: main `025b781b`.

Owner's words (2026-12-05): "there is no delete option in the menu put also that that also delte the message from the server".

## How to read this note

- Every claim carries `path:line`, relative to the repo root. Lines were read at base `025b781b` and a sample was
  re-checked by hand; a few may be off by a few lines, so open the function, not just the line.
- **UNVERIFIED** marks anything not confirmed in code or in a repo doc (Honcho's own API, provider retention, Caddy on p1,
  production env files).
- No data directory, env file, key or database was opened. Everything about the real message
  (`01M91MM0Z9226DDMP221K3VNGY`, share `9DCF9E8E`) is derived from code, never from its data (section 6).
- "LANE-25" is used as the brief defines it (server, auth, storage deletion). The repo has no definition of it
  (`grep LANE-25` over `*.md` finds nothing).

## Scope (the coordinator's)

A Delete item in the chat message menu (iPhone first, then the Mac app and web, the same server call). One confirmation:
"Delete this message everywhere? This can't be undone." The server removes everything derived from the message and answers with
what it removed, by kind and count. Only the owner's authenticated session may delete his messages.

## Findings that shape the design

1. **No delete exists anywhere in the chat path.** The timeline store has `append`, `edit` and `scrub` only
   (`crates/lucina-store/src/timeline.rs:1280`, `:1531`, `:1462`). The share store, `attachments.db`, the notification inbox and
   the recent-turns store have no delete either (sections 1.2, 1.5).
2. **The timeline ids link well; Honcho and recent turns do not.** Links that exist today: `meta.shareId` on the user item
   (`docs/share.md:70`), `replyTo` on Lucina's reply (`crates/lucina-store/src/timeline.rs:382`), `userItem.id` and
   `lucinaItemId` in `status.json` (`crates/lucina-server/src/share/mod.rs:319-344`), `attachments.db.item_id`
   (`crates/lucina-server/src/share/mod.rs:1621`), `timelineItemId` in jobs (`crates/lucina-store/src/jobs.rs:62`), `timeline_id`
   in the notification inbox (`crates/secretary-server/src/notify/model.rs:132`). No link: Honcho messages (the id Honcho
   returns is dropped, `crates/lucina-memory/src/lib.rs:694-710`) and `recent-chat.json` (`crates/lucina-store/src/recent.rs:29-33`).
3. **A media item is shared by identical bytes.** Ingest dedups on the hash (`crates/lucina-media/src/ingest.rs:157-182`,
   `:282-300`), so "the media item of this message" may also be a camera-roll photo or another message's attachment. A delete must
   check other references before trashing and purging.
4. **A same-id republish does not reach open clients.** `scrub` and `edit` republish under the same id, but the SSE loop skips an
   id it already sent (`crates/lucina-server/src/api.rs:1873-1889`). Removing a row needs a separate tombstone signal.
5. **No client can drop a server item today.** iOS and web merge is upsert only (`crates/secretary-chat/src/merge.rs:1-17`,
   `ios/Secretary/Features/Chat/Timeline.swift:447-490`). The only removals are replacing `local-` bubbles and a 410 reset.
6. **"Owner session" is not one thing in the code.** The iPhone uses a device bearer token, the web a cookie
   (`crates/secretary-server/src/auth.rs:72-117`). The existing `require_owner` accepts the cookie only
   (`crates/secretary-server/src/voice_learn.rs:82-88`), which would lock the iPhone out. Section 3 gives the rule.

---

## 1. Where a message is stored or copied

Format per row: what, where (writer), key to the message, is the link stored today.

### 1.1 Timeline (server)

| Copy | Where | Key | Link stored? |
|---|---|---|---|
| Timeline JSONL: text, attachments (`mediaId`, `transcript` up to 4000 chars, `waveform`), `meta` (`shareId`, `transcript` on the reply) | `$LUCINA_DATA_DIR/timeline.jsonl` (`crates/lucina-server/src/config.rs:636`); writer `TimelineStore::append` (`crates/lucina-store/src/timeline.rs:1280`); item fields `:62-176` | 26-char ULID item id (`crates/lucina-store/src/ulid.rs:94-98`) | It is the source of truth |
| Rotated generations | `timeline.jsonl.1`, `.2` (`timeline.rs:45`, `:1078`; cap `config.rs:637`) | same id | Same; a delete must rewrite all three |
| Self-test timeline | separate file (`crates/lucina-server/src/lib.rs:310-314`) | same | Test turns only |
| Lucina's reply item(s) | same file; `replyTo` = user item id (`timeline.rs:382`, `chat.rs:3219`); `meta.transcript` for a voice note (`docs/share.md:160-170`) | `replyTo` | Yes |
| Card choices overlay | `card-choices.json` (`crates/lucina-server/src/card_state.rs:52`) | item id | Yes; no message text |

### 1.2 Share store

Root `LUCINA_SHARE_DIR`, default `$LUCINA_DATA_DIR/share` (`crates/lucina-server/src/share/mod.rs:126`; the owner's layout is
`/home/nez/data/lucina-share/<yyyy-mm>/<shareId>/`, `share/mod.rs:761-766`, `docs/share.md:221`).

| Copy | Where | Key | Link stored? | Existing delete |
|---|---|---|---|---|
| `status.json`: whole `userItem` (text, attachments), `parts[]` with `mediaId`, `transcript`, `summary` (300 chars), `reply` text, `lucinaItemId`, `note` | `share/mod.rs:319-343`, saved at `:375-382` | shareId | Yes both ways: user item `meta.shareId`; `status.json` holds item ids. **No index timeline id to share**: `find()` scans month dirs by share id (`share/mod.rs:385-396`). From a reply, go `replyTo` then user item `meta.shareId` | None |
| Original, as `work-NN-<name>` symlink or file | `share/mod.rs:787-792`, `:1340-1354` (original is moved to media, `:957-964`) | shareId dir | By directory | None |
| Work files: `*.share.wav` (first 600 s, 16 kHz), `*.whisper-work/`, `*.vision.jpg`, `*.page-N.jpg`, `*.scene-NN.jpg`, `fetched-*` | `crates/lucina-server/src/share/extract.rs:731-745`, `:765`, `:392`, `:609`, `:823-868`, `:1018` | shareId dir | By directory | Only `*.close.jpg` and `*.level.src` are removed (`extract.rs:340`, `:692`) |
| `attachments.db` (SQLite plus FTS5): full extracted text or transcript, summary, structured data | `share/memory.rs:56-72`, `:86-113`; written at `share/mod.rs:1616-1640` | `<shareId>-<i>`; columns `share_id`, `media_id`, `item_id` (= user item id, `share/mod.rs:1621`) | Yes (`Memory::for_item`, `memory.rs:130`) | None. Only an FTS-row delete before re-insert (`memory.rs:103-107`) |
| Staging `.ingest-*` | `share/mod.rs:520-523` | none | n/a | Removed on duplicate or failure (`docs/share.md`) |

Resurrection hazards the delete must stop first: `store_again` re-stores files for shares under 31 days every 5 minutes
(`share/mod.rs:1050-1105`), `recover` restarts processing shares at startup (`share/mod.rs:1233`), `ensure_user` re-creates an
absent user item from `status.json` (`docs/share.md`, "Startup resumes"), and a client retry with the same `shareId` goes through
`find()` and is re-ingested if the directory is gone (`share/mod.rs:737-753`). The iOS outbox does retry
(`ios/Secretary/Features/Chat/ChatShares.swift:238-300`).

Voice notes from the chat composer use this same path: `POST /v1/share` with `source=ios-chat`, `meta.voice=true`
(`docs/share.md:117-180`; `ios/Secretary/Features/Chat/ChatStore.swift:890-919`; streamed route
`crates/secretary-server/src/voice_note.rs:152-172`, `docs/lucinavoice-protocol.md:400-416`). They do not enter lucina-memo.

### 1.3 Media library (lucina-media)

Config: `data_dir` default `~/data/lucina-media`, `store_dir` default `~/mnt/mybook/lucina-media`
(`crates/lucina-media/src/config.rs:116-118`, `:189-191`).

| Copy | Where | Key | Link to the message stored? | Existing delete |
|---|---|---|---|---|
| `items` row (+ `blobs`, `album_items` "Shared", `items_fts`, `externals`, versions, uploads) | `catalog.db`, `crates/lucina-media/src/db.rs:12-157`; ingest `ingest.rs:354-410`; share posts `/internal/v1/ingest` (`share/mod.rs:957-964`) | `itm_<id>` | **No.** Media keeps `source`, `caption`, album only (`http.rs:2128-2149`). Only chat to media exists (`attachments[].mediaId`, `status.json`, `attachments.db.media_id`). Legacy fallback `externals(source, ext_id=<shareId>-<i>)` (`share/mod.rs:1015-1050`) | Soft: `DELETE /v1/media/items/{id}` sets `trashed_at` (`http.rs:511-527`; batch op `batch.rs:197-203`). Hard: `trash::purge_in` (`trash.rs:63-146`), only for already-trashed items |
| Original object | `<store_dir>/objects/ab/cd/<hash>.<ext>` or `<data>/spool/objects/...` (`store.rs:21-26`, `:98-111`) | content hash (shared) | n/a | `finish_purge` removes it only when no item or version holds the hash (`trash.rs:132-171`) |
| Thumbnails and renditions `s.jpg l.jpg g.jxl p.jxl poster.jpg preview.jpg`, edits, `text.txt`, `doc.pdf` | `<data>/thumbs/<shard>/<itm>/` (`thumbs.rs:31-39`, `renditions.rs:218-228`) | `itm` | n/a | `finish_purge` (`trash.rs:155-171`) |
| JXL archive and cache | `archive_jxl.rs:759-774` | hash | n/a | `archive_jxl.rs:1008-1014` via `trash.rs:160` |
| ML rows: embeddings, faces, categories (pets) | same `catalog.db` (`crates/lucina-media-ml/src/*_store.rs`) | `item_id` | n/a | `forget_item` at purge (`lucina-media-ml/src/lib.rs:45-50`); pets and face and pet crop files only by the hourly prune (`smart.rs:553-567`) |
| Waveform | **not in media.** It lives in the timeline attachment and `status.json` (`timeline.rs:80-82`) | | | Gone with those |
| HLS stream cache, album-share links, play tokens | `config.rs:170-172`, `share_http.rs` | | | UNVERIFIED whether purge clears them |

### 1.4 Transcripts

| Copy | Where | Key | Link? | Delete |
|---|---|---|---|---|
| Timeline attachment `transcript` and reply `meta.transcript` | 1.1 | item id | Yes | none (see 1.1) |
| `status.json` `parts[].attachment.transcript`, `reply` | 1.2 | shareId | Yes | none |
| `attachments.db.text` | 1.2 | `item_id` | Yes | none |
| lucina-memo memos, meetings (`<memo root>/memos/<mm_id>/transcript.json`; `<meetings>/<yyyy>/<name>/transcript.*`) | `crates/lucina-memo/src/store.rs:222-237`; `meetings/store.rs:1-6` | `mm_...`, `mtg_...` | **No link to chat, and chat voice notes do not create memos.** Share only calls `lucina_memo::transcribe` as a library (`share/mod.rs:68`, `extract.rs:765-770`). Out of scope for a chat delete | Memo `DELETE` only moves to `trash/` (`api.rs:427-439`, `store.rs:476-486`) |
| `voice_learn` | `crates/lucina-server/src/voice_learn.rs:229-243`: `/suggest {transcript, corrected}` is stateless and stores nothing; the vocab file holds words, not transcripts (`lucina-vocab/src/lib.rs:45-66`) | | none | n/a. A vocab entry could contain a word from the message, with no link |
| Honcho copy of the transcript | 1.6 | | No | 1.6 |

### 1.5 Chat turn records, recent turns, jobs, derived records

| Copy | Where | Key | Link stored? | Delete |
|---|---|---|---|---|
| Recent turns, 20 per session, 1000 chars each | `data/lucina-rs/recent-chat.json` (`crates/lucina-server/src/lib.rs:735`; `crates/lucina-store/src/recent.rs:20,82-105`); Telegram twin (`lib.rs:783`) | none (`role`, `at`, `text`) | **No** | `scrub`, `clear(chat_id)` (`recent.rs:112,137`) |
| Chat jobs (`result`, `error`, last 200) | `data/lucina-rs/secretary-jobs.json` (`crates/lucina-store/src/jobs.rs:2-3`) | `clientMessageId`, `timelineItemId` (`jobs.rs:51-62`, set at `chat.rs:3327,3364`) | Yes | none |
| Replay cache | in memory, `{session}:{clientMessageId}` (`chat.rs:405-480`) | cmid | memory only | TTL |
| About-you queue (masked message text, up to 72 h) and facts | `crates/lucina-server/src/about.rs:100-121`; `crates/lucina-store/src/about.rs:282` | fact `source.reference` = cmid, channel or share id (`chat.rs:385`, `:609`) | Partial | Facts: `retract` and `end` keep a `before` copy (`about.rs:92`, `:418`). No delete |
| Jev samples (up to 4000 chars of the owner's message, monthly files, 0600) | `crates/lucina-server/src/jev_samples.rs:4-44`; off with `LUCINA_JEV_SAMPLES=off` (`:13`) | none | **No** | none |
| Delegate jobs (task 160 chars, result up to 8000) | `crates/lucina-delegate/src/engine.rs:229-247` | `session_id` only | No | none (pruned by count, `engine.rs:236`) |
| Agentd jobs and FTS (`Lucina act: <60 chars of message>`) | `crates/lucina-server/src/act.rs:268-283`; `crates/lucina-agentd/src/manager/search.rs:24-44` | `job_id` | No | `Manager::delete` (`manager.rs:2082`) |
| Reminders | `chat.rs:2240-2264` (`dedupe_key: None`, `:2255`); `crates/lucina-store/src/reminders.rs:226` | none | **No** | `cancel` (`reminders.rs:298`) |
| Shopping, calendar, tasks (Todoist), parcels | `grocery_turn.rs`; `bridges.rs:634-700`, `:1163-1190`; `chat/parcel_turn.rs` | none found | **No** (shopping `metadata` UNVERIFIED) | per store; Todoist and Google are external |
| Notes created from a message (Keep) | `bridges.rs:316-322` posts `/v1/notes` | slug on the reply item `meta.slug` (`bridges.rs:151-155`) | Message to note: only via the reply. Note to message: **none** (`Note.source` is the writer name, `crates/secretary-server/src/notes/model.rs:84`) | `delete` to trash, `delete_forever` (`notes/store.rs:860`, `:898`); backups hold copies (`docs/design/secret-keep.md:84-85`) |
| Voice thread, context windows | read-only from recent and timeline (`voice_thread.rs:1-30`, `context.rs`) | | | Nothing stored |
| Logs | chat log has char counts only (`chat.rs:246`); `reply_to = %id` at debug (`chat/reply.rs:56,66,96`) | | | No content |

### 1.6 Honcho

- Self-hosted on nezopt at `127.0.0.1:8000` (`docs/lucina-secretary-inventory.md:16`; client default `crates/lucina-memory/src/lib.rs:96-105`).
  Its database and its model provider are not in the repo: **UNVERIFIED**. The only repo statement is that its chain "runs on cloud
  models" and that it "has no way to delete a message by content" (`docs/design/secret-keep.md:96`).
- Sync: once per turn, in the background, after the reply, two messages in one `POST /v3/workspaces/{ws}/sessions/{id}/messages`
  (`lib.rs:326-338`, `:651-711`; spawn sites `chat.rs:1746-1750`, `:1788-1792`, `:3442-3446`). Written only in read-write mode
  (`config.rs:487-492`); production mode UNVERIFIED (`deploy/lucina-rs/cutover.sh:13,46` says read-write).
- Content: text only, no audio. The user message is prefixed with a platform label; the assistant message holds the reply plus
  `[action:X]` and up to 3000 chars of `[result]` (`chat.rs:1759-1787`). Secrets are redacted on the way out (`lib.rs:270-275`).
  A voice note's transcript is the user text, but whether the share-turn path calls `remember_turn` is UNVERIFIED.
- Peers and sessions: workspace `hermes-peer1` (`lib.rs:98`), owner peer `giuseppe`, agent peer `hermes` (`lib.rs:99-100`,
  `config.rs:484-486`). App sessions `secretary_<sessionId>` (`lib.rs:749-764`), voice `secretary_lucinavoice` (`chat.rs:73`),
  Telegram `telegram_chat_<id>` (`telegram/mod.rs:415-426`), `mcp-<caller>` for MCP.
- **Link stored: no.** `remember` returns `Ok(())` and drops Honcho's message ids; metadata is only `{"role": ...}`
  (`lib.rs:675-680`, `:697-710`). The two messages of a turn are joined only by order.
- "ops: Honcho catch-up" is **not about chat messages.** It is the 10-minute loop `crates/lucina-server/src/ops.rs:327-345` calling
  `Ops::sync_pending` (`crates/lucina-ops/src/lib.rs:453-490`): it sends ops records with `honcho_synced == false`
  (`record.rs:226`) to session `lucina_ops`, 50 per round. It cannot re-create a deleted chat message. It would re-send an ops
  record whose flag is false.
- Derived data (summary, peer representation, conclusions) is read through `/context`, `/representation` and search
  (`lib.rs:161-194`, `:341-464`). How a conclusion links back to a message is UNVERIFIED.
- Deletion calls:

  | Call | Status |
  |---|---|
  | `DELETE /v3/workspaces/{ws}/conclusions/{id}` | **Confirmed in client code**, 404 treated as gone (`voice_learn.rs:460-466`; test `crates/lucina-server/tests/voice_learn.rs:464-478`). Needs a conclusion id, which only Voice Learn stores (`voice_learn.rs:469-480`) |
  | Delete one message | **UNVERIFIED.** No client or doc in the repo. I believe v3 has none (belief, not evidence) |
  | Delete a session | **UNVERIFIED** (believed to exist) |
  | Read a message by id | **UNVERIFIED**; the client only searches and reads context |

  Before slice 5 someone with the Honcho OpenAPI file (or a read of `/openapi.json` on nezopt by the owner's agent) must settle
  these four rows.

### 1.7 Ops record, notes, Keep, Notebooks, vault, embeddings, search

| Store | Writer | Can it hold the message? | Key | Link? | Delete |
|---|---|---|---|---|---|
| Ops `records.jsonl` + Obsidian + Honcho `lucina_ops` | `crates/lucina-ops/src/lib.rs:265-362`; tool `crates/lucina-tools/src/tools/ops.rs:60-109` | Only if the model copies message text into a record body (up to 20000 chars, `record.rs:11`) | record id | **No** | None (`store.rs:147,172` append and mark only) |
| Vault ingest | `crates/lucina-vault-ingest/src/lib.rs:580-600`; `docs/design/vault-ingest.md:60-70` | Sources are ops records, commits, reports; **not chat** | `ops:<id>` | n/a | no unqueue found |
| Notebooks (`chunks`, `chunks_fts`, `chunks.vec` embeddings by the `lucina-notebooks-embed` service) | `crates/lucina-notebooks/src/store.rs:21-125` | **Not chat messages.** Only a note added to a notebook, keyed by slug | chunk `owner` = source id or slug | Note to chunk: yes. Message to note: no | `delete_chunks`, `delete_source` (`store.rs:730`, `:588`) |
| lucina-media vectors and FTS | in 1.3 | the media item | `item_id` | see 1.3 | `forget_item` at purge |
| Attachment memory FTS | in 1.2 | extracted text | | | none |
| Agentd FTS | 1.5 | | | | on agent delete |

### 1.8 Model providers (what a turn sends, whether they keep it)

| Provider | What is sent | Retention or training setting |
|---|---|---|
| Qoder CLI (the free model her turns run on by default since TC-C038, `crates/lucina-llm/src/qoder.rs`), then Mistral and the tailnet model behind it (`lucina_llm::FreeChain`) | the same prompt, through `RedactingModel`, handed to `qodercli -p` with no tools (`--tools ""`), an empty MCP config under `--strict-mcp-config`, no settings sources at all (`--setting-sources ""`, with `--settings {"disableAllHooks":true}`) and no session persistence: nothing of the owner's agentd environment goes with it | **UNKNOWN.** No request flag and no repo doc on the CLI's retention; the lane is chosen because it costs no credits, not for a retention promise (`docs/design/qoder-provider.md`) |
| DeepSeek (`LUCINA_MODEL_PROVIDER=deepseek`; no longer the default), `crates/lucina-llm/src/lib.rs:28` | the planner prompt: message, recent turns, Honcho context, vocabulary, voice thread; through `RedactingModel` (`crates/lucina-server/src/lib.rs:286`) | **UNKNOWN.** No request flag in `lucina-llm`; no repo doc |
| Mistral (optional, `LUCINA_MODEL_PROVIDER=mistral`, `config.rs:686-687`) | same | Doc pointer only: "Private text goes to Mistral under its data terms: check the Privacy setting at admin.mistral.ai" (`docs/design/mistral-provider.md:47`). Report agent switch `LUCINA_REACH_MISTRAL=off` |
| Raffy (tailnet llama-server, `lucina-llm/src/lib.rs:33`) | same | Self-hosted, no third party |
| xAI Grok, OpenAI, Codex, Claude (delegate, `crates/lucina-delegate/src/config.rs:140`, `:176`; `agents/responses.rs:38`) | the delegated task text, only when delegation is on | **UNKNOWN**; the request body has no store or training field. Claude transport not read |
| Gemini STT fallback (`crates/secretary-server/src/calls.rs:134-165`, `gemini-3.5-transcribe`) | audio of a push-to-talk turn when local STT fails; call recordings | **UNKNOWN.** Chat voice notes use local whisper (`SECRETARY_VOICE_STT_URL`, `secretary-server/src/config.rs:19`; `LUCINA_WHISPER_*`); whether the share path ever falls back to Gemini is UNVERIFIED |
| Vision (local server in `share/vision.rs`; optional managed OpenAI-compatible endpoint) | images as base64 | Local by default; external option UNKNOWN |
| Jev router | routing text of owner turns (`chat.rs:3735`) | **UNKNOWN**; remote service not inspected |
| TTS Kokoro (`secretary-server/src/tts.rs:30`) | reply text | Self-hosted |

No code can recall what these already received. The delete says so in its answer (`unreachable` kinds, section 3). A grep of
`docs` and `crates` for training, retention, zero retention and opt-out found only the Mistral line above.

### 1.9 Debug events, diagnostics, push, logs

- **Debug events claim no content, and the check holds for chat.** Forbidden field names (text, message, content, note, reply,
  transcript, chat, title, summary, body, prompt, payload, url, email) are refused on the device and on the server
  (`ios/Secretary/Core/DebugEvents.swift:30-43`, `:201-225`; `crates/secretary-server/src/debug_events.rs:69`, `:169`, `:281`).
  Paths are templated so ULIDs and UUIDs become `{id}` (`DebugEvents.swift:136-151`). No chat, voice or share emitter writes text,
  filenames, item ids or share ids (emitters: `AttachmentBubbles.swift:678-697` `chat.file_open` with kind, outcome, bytes;
  `ShareViewController.swift:62-112` counts; `APNsAdapter.swift:135-203` kind and approval ids only). Gaps: `name`, `filename`,
  `share_id` are not on the forbidden list, `chat.file_open` is not in `docs/debug-events.md`, and `photo_upload` events store
  `error` via `String(describing:)` (`DebugEvents.swift:219-220`; not chat). Storage `debug-events.jsonl`, 50 MiB rotation, 3 files,
  no delete API, no field filter (`debug_events.rs:52-54`, `:361-373`). **A message delete needs nothing here**; the slice adds a
  test that no chat emitter field matches an item or share id.
- **Diagnostics** can hold chat text if a client logs it ("clients must still not put personal content", `docs/diagnostics.md`);
  minidumps are stored raw. 90-day age sweep only (`crates/lucina-diagnostics/src/main.rs:62`). No client in this repo sends them
  (grep of `ios`, `android`, `web`, `apps`, `packages` finds none); which apps do is UNVERIFIED. Not deletable per message.
- **Push and notifications.** A push carries the reply text by default: body is `clip(item.text, 240)`
  (`crates/secretary-server/src/notify/ingest.rs:44,177`), sent as plaintext alert when `previews` is true (default,
  `notify/settings.rs:174`; `push.rs:766-824`). The payload has the inbox id `n_...`, **not** the timeline id (`push.rs:808`).
  Only Lucina's items notify (`ingest.rs:167`). Apple and Web Push cannot be recalled. The inbox `notifications.json` (500 newest,
  0600) stores `body`, `title`, `timeline_id` (`notify/store.rs:57-170`, `notify/model.rs:116-145`); `Inbox::remove_key` exists
  (`store.rs:167`) but no route calls it for a delete. Reminders also go to Telegram as plain text
  (`reminder_delivery.rs:29`); Telegram has a `delete_message` call to copy (`telegram/mod.rs:800`).
- **Server logs** record route template, status and device, not content (`crates/secretary-server/src/lib.rs:315-345`).
  Error strings in a few logs may echo content: UNVERIFIED (`chat.rs:2088`, `telegram/mod.rs:808`, `voice.rs:521`).

### 1.10 Clients

**iPhone** (`ios/Secretary/Features/Chat`):

| Copy | Where | Key | Clear on delete |
|---|---|---|---|
| SQLite `chat.sqlite`, table `items(id, conv, json)` (full item JSON, 5000-row cap) | `ChatDatabase.swift:21-24`, `:47-62`, `:35` | item id | `ChatDatabase.write(_, removeIDs:)` already deletes by id (`:120-129`) |
| `state` table: cursors, `chatMetadata` (jobs by Lucina item id), `conversations` with `lastText` | `ChatDatabase.swift:60`, `:149-157`; `ChatStore.swift:~828-835` | conv key, item id | Fix `lastText` if the deleted item was last (`ChatConversation.swift:15-16`) |
| In-memory `items`, `persistedItems`, `derivedActions`, `jobs`, `choices`, `replyingTo`; All-chats `ConversationStore.items` | `ChatStore.swift:29-93`, `:49`; `ConversationStore.swift:7` | item id | New `ChatStore.remove(ids:)`; must hit `persistedItems` before the next persist or the row returns |
| UserDefaults `secretary.chat.choices.v1`, `...hidden.v1` | `ChatStore.swift:102,143`, `:93,1230` | item id | drop the id |
| Send queue (pending text) | `ChatSendQueue.swift`, `ChatStore.swift:~393` | `local-<clientId>` | `sendQueue.remove`; for a `local-` item Delete is a local cancel, no server call |
| Share outbox `Shares/Chat/<shareId>/outgoing.json` and files; background spool `Shares/<shareId>.body/.json/.result.json` | `ChatShares.swift:238-300`; `ShareUploads.swift:75-190` | shareId | `ChatShareOutbox.remove(shareId)`; cancel a running background task (UNVERIFIED how) |
| `Caches/ChatPreviews/<shareId>/` | `ChatShares.swift:304-340` | shareId | needs a new per-share `remove` (only `removeAll` today) |
| `Caches/ChatMedia/{items,grid,files}` | `ChatMedia.swift:75-165` | `mediaId` | new `evict(mediaId:)`; only when the server purged that media |
| `Caches/TTS/<itemId>.mp3` (spoken text of the message) | `ChatMessageActions.swift:482-560`, `remove(_:)` at `:536` | item id | `readAloud.cache.remove`, stop playback |
| Delivered notification | `LocalNotifier.swift:63-66,89-111`: local id `tl.<timelineId>`; `removeDelivered` at `:40-43`. APNs-delivered ones carry `userInfo["id"]` = inbox id (`push.rs:808`), found like `deliveredApprovals` (`LocalNotifier.swift:49-54`) | timeline id or inbox id | `removeDelivered`; iOS must map timeline id to inbox id from `GET /v1/notifications` (`NotificationModels.swift:67,101`) |
| Recorder files `Caches/ChatNotes` | `VoiceNotes.swift:31-57` | none | already deleted on send and after 24 h |
| Spotlight, widgets, Live Activity, Keychain | none hold chat content (no `CSSearchableItem`; `LucinaDonations` has `content: nil`) | | nothing |

Note: `ChatStore.clear()` does not clear `ChatMedia`, `TTSCache` or previews on sign-out (`ChatStore.swift:790-822`). Not this task, but a
test for the delete would expose it.

**Mac app.** It is "Secretary Code", which embeds the web app (`web/src/lib/desktopShell.ts:1-5`; `docs/repo-workflow.md:202`).
It is not Catalyst and not in this repo (`ios/project.yml` has iOS targets only). Its chat menu and cache are the web's, and it
only gets a new menu when re-bundled from a newer `deploy/web/*` tag. Any native copy it keeps is UNVERIFIED.

**Web** (`web/src`): no per-message menu exists today (`views/Chat.tsx:441-486`, click only toggles time). Cache: IndexedDB
`secretary-chat` store `items` plus `state` (`lib/chatdb.ts:23-70`, deleters only `resetScope` and `clearChatDB`, `:96`, `:117`),
a memory mirror, the Solid store `chat.messages` (`state/chat.ts`), and `localStorage secretary.chat.choices.v1`
(`state/chat.ts:175-204`). The service worker never caches `/v1/` (`web/public/sw.js:94-102`); Web Push notifications are shown
with a `tag` (`sw.js:31-45`, `:137`), closed by `getNotifications`: no code does that yet. The 410 path purges the open session on web
(`state/chat.ts:~385`); on iPhone it purges SQLite but not the in-memory list (`ChatStore.swift:322-336`).

**Android** has no chat view (`android/secretary/src`; grep of `timeline` and `/v1/chat` finds nothing): nothing to do. Share and
call activities hold their own spools, not chat.

---

## 2. Keys: what links each copy to the message, and what to record from now on

Rule: the **timeline item id is the root key**; every new link stores that id (and the share id where one exists), and no link
stores content.

| Copy | Key today | Stored? | Proposal |
|---|---|---|---|
| Timeline user item, Lucina reply | item id, `replyTo` | yes | none |
| Share dir, `status.json` | `meta.shareId` on the user item | yes | none. Add `deletedAt` and `deleted: true` to `status.json` (tombstone, stops resurrection) |
| `attachments.db` | `item_id`, `share_id` | yes | none |
| Media item | `mediaId` on the attachment | chat to media only | add `shareId` (and item id) to the ingest call, stored in a new `items.origin` column or in `externals`; today a media item cannot be traced back. Needed for the dedup check too |
| Jobs | `timelineItemId` | yes | none |
| Notification inbox | `timeline_id` | yes | none |
| Honcho messages | none | **no** | `remember` keeps the ids Honcho returns: append `{itemId, sessionId, honchoMessageIds, ts}` to a new `honcho-links.jsonl`. Old messages: cannot be found later, they stay and the answer reports `honcho_messages: unlinked` |
| Honcho conclusions | none | no | UNVERIFIED whether Honcho exposes the source message; if it does, store it with the link above |
| `recent-chat.json` | none | no | add `itemId` to `RecentTurn` (`recent.rs:29-33`); old entries: best-effort exact text match, reported as `recent_turn_heuristic` |
| About-you facts | `reference` = cmid, channel or share id | partial | always store the item id in `reference` |
| Reminders, shopping, calendar, tasks, parcels, Keep notes, delegate and agent jobs, ops records, Jev samples | none | no | add a `sourceItemId` field at the writers (`chat.rs:2255`, `bridges.rs:316`, `:700`, `:1190`, `delegate/engine.rs`, `jev_samples.rs`). Old rows cannot be found later. Deleting the message does **not** by default cancel a reminder the owner may want: the answer lists it under `kept` and the owner decides (open question 3) |
| Push alert already delivered | inbox id, not timeline id | no | include `timelineId` in the push payload (`push.rs:808`) so a device can find and remove it |

---

## 3. The server endpoint

### 3.1 Route

`DELETE /v1/timeline/{itemId}` on secretary-server, forwarded to lucina-server `DELETE /api/secretary/timeline/{itemId}`.

- It joins the `protected` router (`crates/secretary-server/src/lib.rs:355-389`) with a new guard `require_owner_delete`
  placed after `require_device` (`auth.rs:138`).
- Path id must satisfy `is_timeline_id` (`crates/lucina-store/src/ulid.rs:94-98`); anything else is `400`.
- Web sends `X-Secretary-CSRF: 1` (`web/src/api/client.ts:77`; `auth.rs:122-130`).

### 3.2 Who may call

Allowed: the owner's iPhone device token and the owner's web or Mac cookie session. Refused:

| Caller | Why refused | How |
|---|---|---|
| Service token `svc_...` (Lucina's tools) | not owner | already `401` on timeline routes (`auth.rs:53-63`, `:152-193`) |
| MCP and agent callers | they must not delete | refuse device ids in `SECRETARY_MCP_DEVICE_IDS` (`config.rs:384`, `agents.rs:259`) and any `X-Secretary-Caller` header (`agents.rs:206-213`). No MCP tool is added |
| Test devices (`devices.test`) | self-test timeline | `devices.rs:33-53` |
| Share-gateway key, media-upstream key | machine to machine | the route is not behind those gateways |
| Telegram, Discord bridges, Lucina in-process | no HTTP path | the store function takes an explicit `Caller::OwnerHttp` argument and nothing else constructs it |
| Cookie from a device-token login that is not the `web_login` device | `Via::Cookie` alone is not proof of the owner password (`auth.rs:423-448`; `web_login` is never checked, `devices.rs:218`) | accept a cookie only when `Device.web_login` |

The existing `require_owner` (cookie only, `voice_learn.rs:82-88`) is therefore **not** reused. The new rule is: bearer from a
non-MCP, non-test, non-revoked paired device, or cookie from the `web_login` device. Because lucina-server sees only the shared
`SECRETARY_API_TOKEN` (`api.rs:391-443`), secretary-server forwards the verdict and device id in headers, as `chat` already does
(`routes.rs:111-112`); lucina-server accepts the delete only with a verified `BearerVerified` marker (`surface.rs:17-27`) and the
owner flag. Whether the forward `Call` can carry the new header is UNVERIFIED. Face ID is optional: the approvals flow forbids a
device approving itself (`approvals.rs:1094-1100`), so a gate would be a local `LAContext` check in the iPhone app only
(`ApprovalSigner.swift:172-173` is the precedent). Left to the owner (open question 4).

### 3.3 Order of deletion

Copies first, row last, so a crash never leaves a copy that nothing points to.

0. **Resolve** (read only): from the item, collect `replyTo` children, `meta.shareId`, `attachments[].mediaId`, `status.json`,
   `attachments.db` rows, jobs, inbox entries, `honcho-links.jsonl`. If the item is a Lucina reply, only its own derivations go.
   Write a pending record `message-deletes.jsonl`: `{deleteId, itemId, ts, state:"started"}` (ids only). This is the resume handle.
1. **Stop resurrection**: set `status.json` `deleted: true` and keep it, remove the share's files in step 3. `recover`,
   `store_again`, `ensure_user` and `find()` skip deleted shares, and a client retry with the same `shareId` returns `410 deleted`.
2. **Copies that name an id**: `attachments.db` rows and FTS rows; Honcho messages when slice 5 is in; notification inbox entry
   and a `removed` push-side marker; jobs entry; card choice; `recent` entries by id (and best-effort text match, labelled).
3. **Files**: share dir contents except the tombstoned `status.json`; media item: check references first (below), then trash, then
   `purge_in` (`trash.rs:63`), then the thumbs, ML rows and crop files; archive JXL.
4. **Derived rows**: Lucina reply item(s) and their derivations (same steps), as a rule for a user message.
5. **Timeline last**: rewrite all three generations without the row, under the flock (`scrub`'s mechanism,
   `timeline.rs:1462-1522`, `scrub.rs`: temp file plus rename breaks hard links), then publish a tombstone (3.6).
6. Mark the pending record `done`, write the audit line.

**Media reference check**: the media item is trashed and purged only if no other timeline item, `status.json` or
`attachments.db` row names the same `mediaId`, it is in no album other than "Shared", and `source` is a chat source
(`ios-chat`, `ios-share`...). Otherwise it stays and is reported under `kept` with reason `shared`. Dedup means a camera-roll
photo can be the same item (`ingest.rs:157-182`); that photo is never removed by a chat delete.

### 3.4 Idempotent, partial failure

- The same `DELETE` repeated returns `200` with `removed: []` and `alreadyGone: true` when the row and the pending record are gone.
- If the row is gone but the pending record is `started`, the call resumes from the records, not from the row.
- Each step is retryable; a step that fails is reported and the later steps still run, **except** step 5: the row is removed only if
  no step 1-4 failed on a copy that is ours. Otherwise the row stays and the answer is `207`, so the owner can try again.
- A startup task finishes any `started` pending record.

### 3.5 Answer

```json
{"ok": true, "itemId": "01M91...", "deleteId": "...", "alreadyGone": false,
 "removed":   [{"kind": "timeline_item", "count": 2}, {"kind": "share_dir", "count": 1},
               {"kind": "media_item", "count": 1}, {"kind": "attachment_text", "count": 1},
               {"kind": "notification", "count": 1}, {"kind": "job", "count": 1}],
 "remaining": [{"kind": "honcho_messages", "count": null, "reason": "unlinked"},
               {"kind": "recent_turn", "count": 1, "reason": "heuristic_match_not_found"}],
 "kept":      [{"kind": "media_item", "count": 1, "reason": "shared"}],
 "unreachable": [{"kind": "model_provider", "reason": "already sent, cannot be recalled"},
                 {"kind": "delivered_push", "reason": "Apple and Web Push cannot be recalled"}]}
```

`kind` values: `timeline_item`, `share_dir`, `media_item`, `media_derived` (thumbs, ML rows, crops), `attachment_text`,
`notification`, `job`, `recent_turn`, `honcho_messages`, `honcho_conclusions`, `card_choice`. Status `200` all done, `207`
something remains, `403` caller refused, `404` unknown id and no pending record, `410` on a repeat share retry, `400` bad id.
Nothing in the answer is content.

### 3.6 Tombstone for clients

A tombstone cannot be a same-id republish (finding 4) and must not look like a normal item to old builds (iOS would upsert it,
`Timeline.swift:439`). Proposal:

- New file `timeline-removed.jsonl`, lines `{seq, itemId, ts}` (ids only).
- SSE: a new event `removed` with the ids. Old iOS ignores unknown event names (`ChatStore.swift` `handle`), web listens only to
  `item` and `cards` (`web/src/api/timeline.ts:~527-540`), so old builds are not broken.
- Catch-up: `GET /v1/timeline` gains a `removed` array when `after` is given and the cursor predates tombstones, plus
  `GET /v1/timeline/removed?since=<seq>`. A client offline longer than the tombstone retention (90 days) gets `410` and resets, which
  already purges disk on iPhone and web.
- Rust kernel: `secretary-chat` gets a `remove_ids` operation and the Verus rules change (`verification/verus/chat_merge.rs`;
  `crates/secretary-chat/src/merge.rs:1-17`, `sync.rs:1-31`). Web has its own JS merge to change (`state/chat.ts:~300-345`).

### 3.7 Audit record

Append-only `message-deletes-audit.jsonl`, 0600, same shape as `approvals-audit.jsonl` (`crates/secretary-server/src/approvals.rs:389-409`,
`{"ts","event",...}`; the `Audit` type is private there and must be generalized or copied). Fields: `ts`, `event`
(`delete_started`, `delete_done`, `delete_partial`), `deleteId`, `itemId`, `device`, `via`, and `removed`/`remaining` as
`[{kind,count}]`. Never content, names, transcripts or file names. Not sent to ops records, because those mirror to Obsidian and
Honcho (`lucina-ops/src/lib.rs:1-16`). Retention: none today for the approvals audit, UNVERIFIED; this one rotates at 10 MiB.

---

## 4. The clients

**iPhone.**
- The menu: `MessageAction` enum (`ChatMessageActions.swift:431-432`, `available(for:speech:)` at `:438`, `.hide` appended last at `:450`);
  labels in `MessageActionTitle` (`MessageActionViews.swift:372-385`); the long-press `.contextMenu` at `MessageActionViews.swift:297`,
  destructive styling already keyed on `.hide` at `:300` (also the demo menu, `:~757`); dispatch `ChatActions.perform`
  (`MessageActionViews.swift:86`, `case .hide:` at `:131-135`). Multi-select bar `ChatSelectionBar` (`:505`), hooked at `ChatView.swift:33`.
- Add `case delete` after `hide`, with symbol `trash`, destructive, offered for server items only (`!item.isLocal`); for a `local-`
  item it is a local cancel with no server call. Today **Hide is local only** (`ChatStore.swift:1226-1231`); keep it, Delete is the
  new second item.
- The confirmation lives in a View, not in `ChatActions` (an `@Observable` class): state `actions.pendingDelete: [TimelineItem]?`,
  a `.confirmationDialog` on `ChatView`, copying `ios/Secretary/Features/Shopping/ShoppingV2View.swift:657-662` (title, destructive
  button) and the message variant at `Settings/SettingsView.swift:243-248`.
- After the server answers: `ChatStore.remove(ids:)` clears every row in 1.10, then a toast. The toast says what stayed when
  `remaining` or `unreachable` is not empty.
- Strings go in `ios/Secretary/Resources/Localizable.xcstrings` through `ios/l10n/translations.json` (`"English": [it, da]`,
  e.g. `translations.json:1082`); the app also ships `it` (`ios/project.yml:60`), which the implementer must fill.

**Mac app and web** (the same web code). `views/Chat.tsx:441-486` has no per-message menu: add one with the existing
`components/ContextMenu.tsx` (`MenuAction` with `danger`, sheet mode on touch, `:11-50`) and confirm with a `Sheet` footer
(pattern `views/Calendar.tsx:~821-850`) or `components/gallery/DeleteDialog.tsx`. Call: `api.deleteMessage(id)` in
`web/src/api/secretary.ts` using `request("DELETE", ...)` with CSRF (`api/client.ts:42,77`). Cache removal: new
`chatdb.deleteIds` (memory mirror and IndexedDB), `commit()` in `state/chat.ts`, fix the `conversations` `lastText`, and close the
web notification by tag. Strings: `web/src/i18n/dict/chat.ts`, keys identical in `en`, `it`, `da` (`web/src/i18n/README.md`). The Mac
app picks it up when re-bundled from a new `deploy/web/*` tag.

**Confirmation text**

| | Title | Buttons |
|---|---|---|
| English | Delete this message everywhere? This can't be undone. | Delete / Cancel |
| Danish | Slet denne besked overalt? Det kan ikke fortrydes. | Slet / Annuller |

Result toast, English: "Message deleted" / "Message deleted. Some copies could not be removed." Danish: "Besked slettet" /
"Besked slettet. Nogle kopier kunne ikke fjernes."
Italian strings are required by the app catalogue and are written by the implementer.

---

## 5. Slices, smallest first

Each slice names its tests. A rule for all: for every derived copy there is a test that **creates** the copy through the real writer
and asserts it is **gone**, and one that asserts a neighbouring copy (another message, a shared media item) is **still there**.

**S0, links from now on** (small, no delete yet; LANE-25 for the store parts). `sourceItemId`/`shareId` stored by: `remember`
returning `honchoMessageIds` into `honcho-links.jsonl`, `RecentTurn.itemId`, media ingest origin, push payload `timelineId`,
about-you `reference`. Tests: each writer stores the id; old files still load.

**S1, server delete of everything that has a link** (the first slice, LANE-25). `TimelineStore::remove` (3 generations, flock,
republish-safe), share tombstone and cleanup, `attachments.db` delete, media reference check plus trash and purge, jobs, inbox,
recent by id, endpoint, auth guard, pending record and resume, audit, tombstone file and `removed` SSE event. Tests, one per copy:
- timeline: append a user and a reply item, delete, assert both gone from file, `.1`, `.2` and the cache; a neighbour survives;
- share: run a voice share through the test harness (`crates/lucina-server/tests/share.rs`), assert `share dir`, `attachments.db`
  and FTS rows are gone, `status.json` is a tombstone, a repeat `POST /v1/share` with the same `shareId` returns `410` and `recover`
  and `store_again` do not resurrect it;
- media: ingest the share's file, delete, assert the item, object, thumbs, `items_fts` and ML rows are gone; a second item with the
  same bytes (dedup) makes the delete report `kept: shared` and leaves the media;
- jobs, notification inbox, recent turn, card choice: create via the writers, assert gone;
- auth: owner device token and `web_login` cookie succeed; `svc_`, MCP device id, test device, revoked device, a non-`web_login`
  cookie, no auth each get `403/401` and delete nothing;
- idempotent: second call `200 alreadyGone`; crash between step 3 and 5 (fault injection), restart, resume completes;
- partial failure: make one copy fail, expect `207`, the timeline row still there, `remaining` lists it;
- audit: the file holds ids and kinds only (grep the audit file for the message text: not found);
- tombstone: an SSE client gets `removed`; `GET /v1/timeline?after=` returns the id in `removed`.

**S2, iPhone.** `MessageAction.delete`, confirmation, API call, `ChatStore.remove(ids:)`, caches in 1.10, reset of the in-memory
list on 410, `removed` handling in `ChatSync`/`handle`, `secretary-chat` `remove_ids` and its Verus update. Tests:
`ios/SecretaryTests` for menu availability (server item yes, `local-` item cancels locally), store removal from SQLite, memory,
choices, TTS cache, previews, outbox; a notification removal test; the Rust merge differential test
(`tests/verus_chat_merge.rs`).

**S3, web and Mac.** Menu, dialog, `chatdb.deleteIds`, SSE `removed`, i18n parity test, notification close. Tests: web unit tests
for `chatdb`, `state/chat.ts` removal and the persisted copy.

**S4, links for the rest** (`sourceItemId` on reminders, notes, calendar, tasks, parcels, delegate and agent jobs, ops, Jev
samples) and the delete steps for them with an owner choice on `kept`.

**S5, Honcho.** After the four UNVERIFIED API rows in 1.6 are settled: delete the linked messages, and the conclusions if the
source link exists, otherwise session-level handling is a separate owner decision. Test against a Honcho test instance: create a
turn, assert the message is gone from `/context`.

**Lane and review.** S0 and S1 (and the endpoint, auth guard, store deletion, audit, Honcho deletion in S5) are **LANE-25**:
written by Sonnet or Opus, read by a different model family before merge. S2 and S3 are client UI and cache code, written the
usual way; the Verus change in S2 follows the repo's proof rules.

**What needs a package before deploy and install**

| Slice | Runtime | Package and install (`docs/repo-workflow.md:192-200`) |
|---|---|---|
| S0, S1 | `lucina-rs` (nezopt), `secretary-server` (p1, musl), `lucina-media` only if a purge-by-id internal route is added | `lagent deploy <runtime> --note ...`; `deploy/lucina-rs/install.sh`; p1 per `deploy/README.md`. Caddy for `/v1/timeline/*` DELETE on p1 is not in the repo: UNVERIFIED, check that it passes `DELETE` |
| S2 | `ios` (built on the Mac, includes `crates/secretary-ffi`) | package the build, then `lagent device install iphone` (lease, from main's tip, `docs/repo-workflow.md:223-242`) |
| S3 | `web` (p1) | `deploy/README.md` section 4; the Mac app re-bundles the newest `deploy/web/*` tag |
| S5 | `lucina-rs` | as S1; needs the Honcho API check first |

Order: server (S1) deployed before any client that calls it; S1 alone is testable with `curl` and a device token and changes no
app. A client built before S1 is deployed must hide the item when the server answers `404/405`.

---

## 6. The existing message `01M91MM0Z9226DDMP221K3VNGY` (share `9DCF9E8E`)

Basis: code only. The data was not opened and the ids were not looked up. The coordinator's description (a 10-minute room recording
the app sent by itself) fits the iPhone path: a locked mic in the chat composer stops and sends by itself at
`VoiceNote.maxDuration = 10 * 60` (`ios/Secretary/Features/Chat/VoiceNotes.swift:27-28`, watchdog at
`VoiceNoteComposer.swift:313-326`, header `:11`). The repo has no always-on room recording feature (grep of ambient, room, auto-record
in `ios/` finds none). Its route is a share (`source=ios-chat`, `meta.voice=true`), so it touched: the timeline, the share store,
the media library, `attachments.db`, possibly the notification inbox, jobs, recent turns, and, if read-write is on, Honcho.
It did **not** touch lucina-memo. Over 120 s there is no server pre-transcript, so lucina-rs runs whisper large-v3 itself
(`docs/lucinavoice-protocol.md:405-408`; `extract.rs:725-768`); the WAV of the first 600 s stays in the share dir
(`extract.rs:731-745`), the largest leftover, about 19 MB (estimate from 16 kHz s16 mono for 600 s).

What **S1** would remove, if the item and its share are as the code says (each `kind` appears in the answer):

| Copy | Removed by S1? | Notes |
|---|---|---|
| Timeline user item `01M91MM0Z9226DDMP221K3VNGY` (voice attachment, waveform, transcript up to 4000 chars) in file, `.1`, `.2` | Yes | row last |
| Lucina's reply item (`replyTo` = that id; `meta.transcript` and `voiceReply`) | Yes | derived; counted as `timeline_item` |
| Share dir for `9DCF9E8E`: `status.json` becomes a tombstone, `*.share.wav`, `work-00-*` symlink, `*.whisper-work/` | Yes | the lookup is by `meta.shareId` on the item. If the item has no `meta.shareId`, the share is found by scanning `status.json` for `userItem.id` (slower, still works) |
| `attachments.db` rows `9DCF9E8E-<i>` and FTS rows (full transcript text) | Yes | keyed by `item_id` and `share_id` |
| Media item for the recording (original under `objects/...`, thumbs, `items_fts`, ML rows) | Yes, **unless** the same bytes belong to another item | dedup check; a recording is unlikely to be a duplicate, but the check decides, not this note |
| Chat job entry (`timelineItemId`) | Yes, if present (only the last 200 are kept) | |
| Notification inbox entry (`timeline_id`) for Lucina's reply, plus device removal of the delivered alert | Yes server-side; the alert already delivered to Apple cannot be recalled | iPhone removes the local copy by `tl.<id>` or by inbox id after S2 |
| Local copies on the iPhone and web | In S2 and S3 | 1.10 |
| `recent-chat.json` entry (transcript, up to 1000 chars) | **Only by heuristic** (exact text match) in S1 | no link; reported as `recent_turn` or `remaining` |
| Honcho messages and conclusions | **No** (S5) | no stored id, delete API UNVERIFIED; answer shows `honcho_messages: unlinked` |
| About-you facts, Jev samples, delegate and agent jobs, reminders, notes, tasks | **No** (S4) | no link; facts may have `reference` = share id (UNVERIFIED for this share) |
| DeepSeek and any other model provider that got the transcript or Lucina's reply | **No, cannot be recalled** | retention UNKNOWN (1.8) |
| Debug events, diagnostics | Nothing to remove | no chat emitter holds ids or text (1.9); diagnostics reports from the phone, if any exist, are UNVERIFIED |

After S1 the honest answer for this message is: the recording, its transcript, its share, its media, its timeline rows and its
search text are gone; a possible copy of the transcript remains in recent turns (if heuristic fails), in Honcho and in whatever a
model provider received. Until S5 the owner should be told that in the toast, which is why `remaining` and `unreachable` are
part of the answer.

---

## Open questions for the owner

1. Delete a user message together with Lucina's reply to it (the note says yes, since the reply often restates the content)?
2. Delete only the message, or also, as an option, "this whole conversation window"? (Not designed here.)
3. Reminders, notes or tasks that came from the message: delete them with it, or keep them (the note says keep, list under `kept`)?
4. Face ID before a delete on the iPhone, or the one confirmation only (the brief says one confirmation)?
5. Honcho: delete messages one by one, or accept session-level handling when the API cannot do it?
6. Tombstone retention (the note proposes 90 days).
