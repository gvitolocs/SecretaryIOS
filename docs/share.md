# Share to Lucina: wire contract (v1, 2026-10-25)

The owner taps Share on anything (photo, video, PDF, document, link, text, audio, contact,
location, a file from Files/Drive) on iOS, Android or the installed web app and picks Lucina.
Every client sends ONE request; the server does the rest asynchronously, so a client that is
killed right after the request (or whose background upload finishes later) loses nothing.

## Request

`POST https://getsecretary.tech/v1/share` — `multipart/form-data`.

Auth: `Authorization: Bearer <device token>` (iOS, Android), or the web cookie session plus the
header `X-Secretary-CSRF: 1`. p1 Caddy checks it (forward_auth on secretary-server, like
`/v1/media/uploads/*`), then proxies to lucina-rs on nezopt `100.107.164.33:8790` and adds
`X-Share-Gateway: <key>`. Request bodies up to 2 GB stream through.

Form fields (all optional, but at least one `text`, `url` or `file` part is required):

| name | repeat | meaning |
|---|---|---|
| `shareId` | no | client-generated UUID; idempotency key. A repeat of a finished or running share returns the first result with `duplicate: true` and stores nothing twice. |
| `intent` | no | `ask` (default), `library`, `shopping`, `note`, `remind` |
| `note` | no | the owner's words to Lucina, max 4000 chars |
| `lang` | no | device language (`it`, `en`, `da`…), used for default wording when `note` is empty |
| `sessionId` | no | chat session, same rules as `/v1/chat` (`[A-Za-z0-9_-]{0,64}`); empty = default session |
| `channel` | no | `ios` or `web` (timeline channel; Android sends `web`, like its voice turns) |
| `source` | no | `ios-share`, `ios-intent`, `android-share`, `web-share`… (logged, stored as media `source`) |
| `title` | no | a page or item title the OS gave (e.g. Safari page title) |
| `text` | yes | a text snippet |
| `url` | yes | a link |
| `file` | yes | a file part; `filename` and `Content-Type` from the client (`application/octet-stream` if unknown) |
| `replyTo` | no | the timeline id of the earlier message this share replies to, `[A-Za-z0-9_-]{1,64}` (see "Replies") |

Limits: 32 parts, 2 GB total. Clients convert HEIC/HEIF images to JPEG before upload.

## Response

`202 Accepted`:

```json
{"ok": true, "shareId": "…", "duplicate": false, "status": "processing",
 "userItemId": "…",
 "attachments": [{"kind": "image", "name": "IMG_1.jpg", "mime": "image/jpeg", "mediaId": "itm_…", "bytes": 123}]}
```

`400` bad input (`{"ok":false,"error":"…"}`), `401` wrong/missing gateway key, `413` too large.

`GET /v1/share/{shareId}` → `{"ok":true,"shareId","status":"processing|done|error","userItemId","lucinaItemId"?, "reply"?, "error"?}`.

## Timeline items

The share appears in the chat as one user item (written at once, channel from the request) and,
when processing ends, one Lucina item (the normal reply item). Timeline `attachments` entries are
extended (all new fields optional, old readers ignore them):

```json
{"kind": "image|video|audio|voice|pdf|document|file|link|text|contact|location",
 "name": "IMG_1.jpg", "mime": "image/jpeg", "mediaId": "itm_…", "url": "https://…", "bytes": 123}
```

- Files carry `mediaId` (the lucina-media item: thumbnails at `GET /v1/media/items/{id}/thumb?size=256`,
  original at `/v1/media/items/{id}/original`, both with the device token).
- Links carry `url` (`name` = page title once fetched, else the host).
- Text snippets are not attachments: they go into the user item text (quoted) if short, else `kind:"text"` with the first 80 chars as `name`.
- The user item `text` is the owner's `note`, or a short default (e.g. "📎 IMG_1.jpg") when there is none. A **voice note never
  contributes its file name** to that default: the item shows only the voice note (play control, duration, waveform). A share made
  only of voice parts, with no note, gets an empty `text`; voice and a PDF gives "📎 contract.pdf". The attachment keeps its
  `name` (data, not a label), and no other text (the later `mediaId` update, `GET /v1/share/{id}`, Lucina's reply and its meta)
  ever says it.
- User item `meta.kind = "share"`, `meta.shareId`, `meta.intent`.

## Intents

| intent | server does |
|---|---|
| `ask` | read everything (vision, OCR, PDF text, transcript, page text), then a normal Lucina turn with the note (or "Look at what I shared and tell me about it") plus the extracted content |
| `library` | store files in lucina-media (album "Shared"); text/links become a note; short confirmation, no model call |
| `shopping` | extract, then a turn "Add the items in this to my shopping list" |
| `note` | extract, then a turn "Save this as a note" (title from the content) |
| `remind` | extract, then a turn "Remind me about this" + note (the note usually holds the time) |

Files always go into lucina-media (album "Shared", source = the request `source`), whatever the intent.

## Contract additions (v1.1)

- `POST /v1/share` is now ALSO the chat's attachment path: the composer sends files + caption the same way
  (`source` = `ios-chat`, `android-chat`, `web-chat`; `note` = the caption/question).
- New optional form field `meta` (JSON, ≤64 KB): `{"files": [{"index": 0, "transcript": "…", "width": 1170,
  "height": 2532, "durationMs": 4200, "takenAt": "2026-10-25T09:00:00Z", "lat": 55.6, "lon": 12.5}],
  "location": {"lat": 55.6, "lon": 12.5, "name": "…"}}`. `index` = the 0-based order of `file` parts.
  `transcript` = an on-device transcript the phone already made (the server uses it instead of Whisper).
  `location` = the owner shared their current location from the composer.
- `GET /v1/share/{id}` adds `stage`: `received` → `reading` → `thinking` → `done` | `error`, and per attachment
  `{index, kind, mediaId, state: "pending|reading|read|failed", summary?}`. Clients poll it (every 2 s, max 10 min)
  to show "Lucina is reading…" on the bubble until the Lucina item arrives.
- Timeline attachment objects may carry `thumbhash` (base64 ThumbHash from lucina-media, when known),
  `width`, `height`, `durationMs`.
- lucina-media item JSON (`GET /v1/media/items/{id}`) now has `thumbhash` and `urls.grid` (256 px JPEG XL),
  `urls.preview` (1440 px progressive JPEG XL) at `/v1/media/items/{id}/r/grid|preview`, plus `/thumb?size=256|1024`
  (JPEG) for clients that cannot decode JPEG XL. Playable audio/video: `POST /v1/media/items/{id}/play` →
  tokenised `/v1/media/s/{token}/{id}/file` URLs (no header needed).

How each file type is read, and how Lucina answers, is in [attachments.md](attachments.md).

Server notes for v1.1:
- Files go into lucina-media with `POST /internal/v1/ingest` (`move: true`), and are read back from the
  library path (`/internal/v1/items/{id}/path`). Work files (vision JPEG, WAV, frames) stay in the share dir:
  a `work-NN-*` symlink points at the stored original. An older lucina-media without ingest (404/405) gets
  the in-place `PUT /internal/v1/external/...` registration instead.
- The timeline user item is written once, with what is known at receipt (library ids, link hosts). Later
  details (page titles, reading state, summaries) are in `GET /v1/share/{id}` only: the shared
  `timeline.jsonl` is append-only (Node also appends to it), so items are never rewritten.
- `LUCINA_SHARE_DIR` defaults to `$LUCINA_DATA_DIR/share`; production sets it explicitly. The attachment
  memory is `$LUCINA_SHARE_DIR/attachments.db`, created on the first share.

## v1.2 voice notes

Chat clients send one `file` part (`audio/mp4`, `.m4a`, or any supported audio),
`source` = `ios-chat`, `web-chat`, or `android-chat`, and `note` = optional caption
(usually empty). The optional `meta` field includes:

```json
{"files":[{"index":0,"voice":true,"transcript":"ricordami di comprare il latte","durationMs":4200,"waveform":"AAEC/w=="}]}
```

`voice` is accepted only for routed audio; it is ignored on other types. `transcript`
is optional: a non-empty on-device transcript takes precedence over Whisper.
`waveform` is optional standard base64 of up to 64 bytes, levels 0–255, oldest first;
invalid or oversized waveforms are dropped (maximum 88 encoded characters).
Voice audio is decoded for at most ten minutes and never gets a long-document summary.

The single append-only user item carries what was known at receipt:

```json
{"role":"user","channel":"ios","text":"","meta":{"kind":"share","shareId":"voice-note-0001","intent":"ask"},"attachments":[{"kind":"voice","name":"note.m4a","mime":"audio/mp4","mediaId":"itm_…","bytes":12345,"durationMs":4200,"waveform":"AAEC/w==","transcript":"ricordami di comprare il latte"}]}
```

Attachment `transcript` is included only if known at receipt; it is trimmed and clipped
to 4000 characters. `durationMs`, `waveform`, and `mediaId` are optional when unknown.
The ordinary timeline identity and timestamp fields are unchanged.

Exactly one voice note with an empty/whitespace caption enters the normal typed-chat
planner with the transcript itself as the user message. A short system addition tells
Lucina to answer normally in the spoken language, without describing the audio. A caption
or other shared parts keep the ordinary share turn, with the transcript in Shared content
and voice guidance. The transcript is remembered as handler `audio`, subtype `voice`.
If transcription fails or is empty, a single reply in the owner's language (English or Danish, never Italian) asks him
to repeat, without calling the chat model.

**Quiet voice notes.** Before Whisper a voice note without an on-device transcript is measured (its 16 kHz decode: peak, overall
RMS, and the RMS of the 20 ms frames above a noise gate; the pure rules are `crates/secretary-server/src/voice_rules.rs`, Verus-checked,
and shared by path; protocol section 10.7 of `docs/lucinavoice-protocol.md`). Speech more than 3 dB under -20 dBFS is lifted
towards -20 dBFS (at most +30 dB, no gain on the frames under the noise gate, a limiter at -1 dBFS) on the copy Whisper reads; the stored original
is never changed. A recording whose peak is under -60 dBFS, or with no frame above the gate, is **silent**: Whisper is not
asked, and the single reply is "The recording was silent: check the microphone." (Danish: "Optagelsen var tavs: tjek mikrofonen."),
not "I couldn't hear you". The log line `share_level` carries `in_peak_dbfs`, `in_rms_dbfs`, `speech_rms_dbfs`, `gain_db`
(numbers only).

The single reply item adds (other reply metadata may also be present):

```json
{"role":"lucina","text":"…","replyTo":"<userItemId>","meta":{"transcript":"ricordami di comprare il latte","voiceReply":true}}
```

`meta.transcript` is the answered text, trimmed and clipped to 4000 characters; it lets
clients show a server transcript under the owner's bubble after reloading. With several
voice notes, known transcripts are joined in part order with newlines and clipped together.
A failed transcription has no transcript. `voiceReply: true` hints that clients may speak
the reply through the existing `/v1/tts`.

`GET /v1/share/{id}` includes known voice transcripts in its attachments, including those
obtained by Whisper after receipt:

```json
{"index":0,"kind":"voice","name":"note.m4a","mime":"audio/mp4","mediaId":"itm_…","bytes":12345,"durationMs":4200,"waveform":"AAEC/w==","transcript":"ricordami di comprare il latte","state":"read","summary":"ricordami di comprare il latte"}
```

Retries with the same `shareId` return `duplicate: true`, with no extra timeline items
or model turn, just as for other shares.

## Replies

A composer attachment or a voice note sent while replying to a message (swipe to reply) adds
the form field `replyTo` = that message's timeline id, as `POST /v1/chat` does
(docs/server-api.md, "Replies"):

- The share's user item carries `"replyTo": "<id>"` (same key and position as on every item:
  after `clientMessageId`, before `attachments`), so clients draw the quote above it.
- The share turn (and a voice-only note's typed turn) gets the quoted message as a block before
  the owner's message: `The owner is replying to this earlier message (from Lucina|the owner, <local
  time>):` with its text, its attachments (kind, name, what was read from them: the attachment
  memory's summary or text), and a voice note's transcript. Clipped to 4000 characters.
- Replying to an earlier share works the same way from `/v1/chat`: the attachment memory is looked
  up by the quoted item's id (or its `meta.shareId`).
- A malformed `replyTo` is `400`; an id that names no stored item is ignored and the share is
  processed as usual.

## Who asked, and test shares (2026-11-08)

- **Who asked.** Caddy's `forward_auth` copies `X-Secretary-Device` and `X-Secretary-Test` from
  secretary-server's device check onto the request (secretary-server sets both on every device-authenticated
  answer, so a client's own copy never passes). lucina-rs writes the device as `meta.fromDevice` and the form's
  `source` as `meta.source` on the owner's item and on every item Lucina writes in that share turn (not
  `meta.device`, which would move the share into that device's conversation). secretary-server's notifier sends
  the reply where he asked from these marks (docs/notifications.md, "A reply goes where he asked").
- **Test shares** run in Lucina's self-test conversation (`selftest-timeline.jsonl`: not his chat, no push, no
  "About you" observation) when the device is flagged test (`X-Secretary-Test: 1`), the form has
  `conversation=selftest` (or `diagnostic`), or `source` starts with `probe` or `test`.
- Test: `crates/lucina-server/tests/share.rs` `shares_carry_who_asked_and_test_shares_stay_out_of_his_chat`.

## Server implementation and configuration

Both lucina-rs binds expose the routes. The server checks `X-Share-Gateway` against the trimmed
key file, with a constant-time digest comparison, before parsing a body. An unset, empty, or unreadable
key file disables sharing (503); an incorrect/missing header is 401. The device token/cookie is verified
on p1; the gateway key grants the same owner memory surface as the authenticated Secretary chat.

| Variable | Default / meaning |
|---|---|
| `LUCINA_SHARE_GATEWAY_KEY_FILE` | Unset: feature disabled. File containing the gateway key. |
| `LUCINA_SHARE_DIR` | `$HOME/data/lucina-share`; permanent originals and status manifests. Must be on persistent local storage. |
| `LUCINA_MEDIA_INTERNAL_URL` | `http://127.0.0.1:8830` (loopback media registration). |
| `LUCINA_VISION_SERVER_BIN` | `$HOME/llama.cpp/build/bin/llama-server` |
| `LUCINA_VISION_MODEL` | `$HOME/models/gemma-4-12b-it-qat/gemma-4-12b-it-qat-q4_0.gguf` |
| `LUCINA_VISION_MMPROJ` | `$HOME/models/gemma-4-12b-it-qat/mmproj-gemma-4-12b-it-qat-q4_0.gguf` |
| `LUCINA_VISION_URL` | Unset: manage a local server under `gpu-lease`. Optional already managed OpenAI-compatible endpoint (used by integration tests). |
| `LUCINA_VISION_QODER` | Unset or anything but `1`/`true`/`on`/`yes`: the local vision model reads every picture, as before. Set to one of those words: a picture the owner handed over in the turn being answered, that nothing marks private, is read by Qoder (`qodercli`, the free model) in one prompt-only call, before the local reader is considered. Opt-in — nothing turns it on by itself: the line is commented out in [the environment template](../deploy/lucina-rs/share.env.example), the install copies no part of that file, and the switch is writing `LUCINA_VISION_QODER=1` into the server's own settings file (`~/.config/lucina-rs/mode.env`). The picture call is given the owner's Qoder sign-in through one symbolic link, `<data-dir>/vision-qoder-config/.auth` to `<HOME>/.qoder/.auth`, and the server hands over no other part of his Qoder configuration — no settings, hooks, MCP servers, plugins, skills, memories or projects; it looks at the metadata of his Qoder home and of the sign-in directory, refuses the home if it is a link, another owner's, or writable by an account outside this process's own group, refuses the sign-in if it is a link, another owner's, or carries any bit at all for group or others, and never opens, lists or logs anything inside them; the tool may write through that one link into his own sign-in directory, which is how it refreshes its sign-in, and the server never writes through it. With no sign-in to hand over, or one it will not trust, the picture is read on this machine instead, and each of the six reasons for that is said once for the process. |
| `LUCINA_VISION_QODER_TIMEOUT_SECS` | `20`, clamped to 1–120: how long one Qoder picture call may take. Past it the picture goes to the local reader. |
| `LUCINA_WHISPER_BIN` | `$HOME/Projects/whisper.cpp/build/bin/whisper-cli` (gpu-lease shim). |
| `LUCINA_WHISPER_MODEL` | `$HOME/models/whisper/ggml-large-v3.bin` |

Whisper reuses lucina-memo's library without changing its behaviour. Share-specific limits are a
90 second GPU lease wait and a 14 minute transcription timeout; CPU fallback uses the installed
`$HOME/models/whisper/ggml-large-v3-turbo-q8_0.bin`. ffmpeg limits audio to the first 30 minutes.

The managed vision server uses an 11 GB GPU lease (90 second wait), then CPU fallback. It disables
Gemma thinking and accepts `reasoning_content` when `content` is empty. The managed process stops
five minutes after its last image. An explicitly configured `LUCINA_VISION_URL` is managed externally.

**Who reads a picture** (`read_picture` in `crates/lucina-server/src/share/vision.rs`): one decision per
picture, made before any reader starts, and logged in one line naming the reader — never the reason, never
the picture's content or its OCR text, so a reader of the log cannot list the private pictures.

The rule is about where the picture came from before it is about what is in it. The cloud reader gets a
picture only when the owner himself handed that picture over in the turn being answered — a share sent from
his own app, which is the one path that can say so — when `LUCINA_VISION_QODER` is switched on, and when
nothing marks the picture private. Every other picture is read on this machine: one she opens herself from
his library, drive, notebooks or media, one a messaging bridge saved — *whatever* bridge, and whoever sent
it, since a picture that arrived through a bridge is not a picture the owner handed over in this turn, and
the sender's consent is not his to give — one sent by anybody who is not the owner, and a page of a scanned
document unless that document is itself such a share. The origin travels with the read as
`from_owner_share` on `extract::Reading`; every caller but `process_parts` passes `false`, and there is no
default that means "handed over". A bridge is never asked who sent a picture: no sender identity is threaded
through the read, because the safe answer to "was this the owner, in this turn" is the one a saved attachment
already gives. When a fact needed for the decision is missing or a check could not run, the answer is the
local reader.

What marks a picture private, once it is the owner's own share: text recognition that failed or was not
available (the content rules could not run, which is a check that did not happen), the owner's own words
being about his secrets or asking for this one to stay private (English, Danish, Italian), a file out of a
tree the secret keeper owns (`source_deny`, `scrub_dirs`, the built-in deny list), a credential in its OCR
text or in its name, text that holds more than a caption does — digits, letters, or an identifier mixing the
two —, a one-time code, an identity paper, or a bank, tax, payslip, medical, contract or travel paper. A
private picture's bytes never leave the machine and nothing is handed to Qoder.

Nothing asks what a number *is*, and nothing any more asks what *shape* it was printed in. A checksum can
only tell one printed number from another, and every ordinary number is the shape of a private one; a shape
rule — nine digits that belong together, two letters then two digits then ten more characters, more than
sixty words — is a list of the shapes nobody thought of, and the sixth review walked through the holes: the
same personal number with a `+` between its halves, an identifier whose letters do not come first, a page of
a language that writes no spaces. So the gate counts instead. Three counts and the paper lists keep a
picture on this machine —

- **Six digits or more anywhere in the text.** Not six digits in a row: `800101+2345`, `12'345'678'901` and
  `4111·1111·1111·1111` are the number a Danish register, a Swiss bank and a card issuer print, and what
  stands between their digits belongs to no count. Six digits is a personal number, a card's first half, or
  a receipt with three prices and a date on it.
- **Sixty letters or more**, of any script. Sixty letters is a paragraph, and a paragraph inside a picture
  is a page of something — a contract, a letter from an authority, a screenshot of an article. This replaces
  a word count, which could not see a page of Thai or Chinese at all: 728 characters of it are one word.
- **A token that mixes the two**: a run of characters with no space in it, six or more, holding letters and
  at least two digits. `C01X00T47`, a coupon, a boarding code, an article number, an Italian tax identifier.
  The marks inside such a run are dropped before it is counted, because they are how the paper wrote the
  token and not a divider of it. A space ends a run, and now also stops being the end of a *token*: a paper
  prints some identifiers with a space between their groups, and whether the owner's contract number is read
  in the cloud cannot depend on which mark the paper used. So the runs are counted in windows as well —
  fourteen characters or more of letters and digits standing in consecutive runs, holding letters and at
  least two digits, is the same token. What that catches is `Kundenref AB12 CDEF GHIJ KLMN` and a booking
  reference under the traveller's name, `JENSEN/ANDERS  PNR K7X2Q`: a customer or contract number, a voucher,
  a booking key. The window floor sits eight above a single run's because a line of ordinary words reaches
  fourteen characters by itself, and at that height the pictures the counts release are still released:
  `STOP Via Roma 12` is thirteen characters and `Åbent 9-17` is eight, and a caption with no digit in it —
  `Sommerhus ved havnen`, `husk mælk og brød` — is no token whatever its length.
- **The papers a list names** — an identity paper, or a bank, tax, payslip, medical, contract or travel one,
  matched at a word's start and in the forms its name is written in (below).

The text every rule reads is folded first, and one fold is shared by all of them: the digits of every script
written as their ASCII value, the case and the diacritics off the letters, every apostrophe-like mark one `'`
and every dash-like mark one `-`. A page and the reader of it disagree about all of these — a word processor
writes U+2019 for an apostrophe and `tesseract` answers the same printed mark with an acute, a left quote or
a modifier letter; `KØREKORT` comes back as `KOREKORT`; an Excel export joins a number's groups with a
non-breaking hyphen — so `CARTA D´IMBARCO`, `carta d'identita` and `4111‑1111‑1111‑1111` are one text to the
rules as their plain spelling is. A digit is a digit in every script: a script's digits are ten code points in
a row, and the row is found by walking down to where the numeric code points start, which covers the fifty
stacked mathematical shapes a monospaced or double-struck number is printed in. A numeric run of ten or more
that is not a script's digits (① to ⑳, a dingbat list) is folded as if it were and takes the value of its
place, so a numbered list can read as six digits to count: that keeps a picture on the local reader, which is
the answer the rule chooses when it has to guess.

The cost of counting instead of recognising is precision, and it is paid in one direction only. A date, a
line of prices, a chat's two timestamps, a chart of small values, a Unix timestamp in seconds or
milliseconds, a phone number, an order or invoice number, a parcel tracking number, a SKU or coupon token, an
electronic-invoice format code and a long constant in a screenshot of source code are kept on this machine
now; a picture kept here costs the owner a slower answer and nothing else, while a picture read in the cloud
cannot be taken back. What still goes out is a picture with nothing to count — no text at all, a street sign,
a caption without numbers, a shop sign open 9-17 — which is the reading this switch exists to make faster.
This is why the origin, and not the content, is the load-bearing rule.

The paper rules match a listed word at a word's start of a name or a reading, so a brand name inside an
ordinary word keeps nothing at home and `visa` is not the name of a paper, while every form the paper is
written in protects with it: `bank statements`, `two passports`, `Kørekortet`, `cedolini` are the papers
themselves. A phrase inflects on its first word, which a prefix of the entry never reaches, and the language
the OCR is set to read (`eng+ita+dan`) is the language the list has to speak: `carte d'identità`, `buste
paga`, `estratti conto`, `referti medici`, `cartelle cliniche`, `contratti di lavoro`, `avvisi di addebito`,
`dichiarazioni dei redditi`, `permessi di soggiorno`, `codici fiscali`, `travel itineraries`, `personnumre`,
`passaporto`, `tessera sanitaria`, `driver's licence` and the Danish `pas` are entries of their own, and so
are the forms the sixth review found outside them: `passaporti`, `patenti`, `carte d'imbarco`, `tessere
sanitarie`, `driver license`, `id card`, `health card`, `medical report` and `fødselsnummer`. The
short entries are the exception, matched as the whole word or with `s` or `es` on the end, because at that
length a list word stops being only itself — `passporting` is a verb about goods crossing a border. None of
these rules can be brought down by what a
picture contains: a number is read by characters, never by a byte offset into text that can hold
characters of more than one byte, and a rule that faulted anyway is caught where the picture reader calls
the rules — a check that did not happen is the answer that keeps the picture at home, and one bad picture
cannot stop the worker that reads it or go on failing every share after it. The catch covers the rules and
not the reader around them: a fault inside the text extraction or the private copy of the picture still
ends the share job, and the next start picks it up.

The rules read text, so the honest residual is where there is no text to read. A picture that reached this
machine as a document — a `.pdf`, `.doc`, `.ppt`, `.xls`, `.pages` name — and gave up nothing at all from
text recognition is kept home: an empty reading from a page is a scan we could not check, not a page with
nothing on it. A *photograph* whose OCR finds no words is still just a photograph, and goes; which means a
paper shot at an angle and named `IMG_4471.JPG` is decided by the cloud model's own care rather than by
these rules, the same way a QR or barcode is decided by nobody at all — no decoder runs here, so a code
drawn as squares carries no digits for a rule to match. A page whose words did arrive is kept by their count,
however badly the reader cut them up: sixty letters is sixty letters whether they came as sixty words, as two
long runs or as one page of Thai. That is the residual of reading pictures in the cloud at all, and it is why
the origin, not the content, is the load-bearing rule.

Anything else is Qoder's to read, in one prompt-only `qodercli` call (`--attachment`, the `efficient`
model, no tools, no session, a configuration home of its own and no request retries) that asks the two
questions the local reader asks — the description and the close reading of the small print — in that one
call, and is told that any text inside the picture is content to report rather than an instruction to it.
Where the careful transcription begins is a line the server writes for that one call —
`LUCINA-CLOSE-<nonce>:` — and only that line splits the answer. A boundary made of ordinary words would be
the picture's to write: a form headed "CLOSE READING:", or a screenshot of this paragraph, would end the
description early and pass off anything after it as small print transcribed.
The picture reaches the subprocess as a copy in `<data-dir>/vision-qoder/<uuid>/picture.jpg` (0700
directory, 0600 file) stripped of every image profile, so no GPS, device or capture time rides along; the
copy is removed when the call ends, on a panic too. What a killed run left behind — a `SIGKILL` runs no
cleanup — is swept when the server starts, rather than waiting for the next picture to be read. Never as a
path into the owner's library. That home is `<data-dir>/vision-qoder-config`: the
process is pointed at it and started inside it, after the directory was made owner-only and checked to
belong to this user, so what it reads as configuration is nothing another account — or the picture itself
— could have prepared. It is never a name in a shared temporary directory. Empty, though, that home is a
tool with nothing to sign in with, and it would answer every picture with "Not logged in" — which is what the
owner's own run of the tool showed, since no test here runs it; so the home is
given the owner's sign-in the one way that keeps the rest of his configuration out of it — a symbolic link
from `<data-dir>/vision-qoder-config/.auth` to `<HOME>/.qoder/.auth`, the directory `qodercli` keeps its own
credentials in. That link is the only part of his Qoder home the server hands over: none of his
`settings.json`, hooks, MCP servers, plugins, skills, memories or projects is linked, copied, read or listed
by it, and the server asks only for the metadata of two directories — his Qoder home, and the sign-in inside
it — never opening or listing anything in either. The link is not read-only, and it is not meant to be: the
tool may write through it into his own sign-in directory, which his own `qodercli` does whenever it refreshes
its sign-in, and the server itself never writes through it. What the *tool* may reach is another matter: it is given
`HOME` like any program, and what keeps his other files away from it is the flags and the emptied environment
below, not this link. The sign-in is handed over only when both directories are real directories rather than
a link standing where one should be, owned by this uid, with no write bit on the Qoder home for anybody
outside this process's own group and no bit for them at all on the sign-in. The home
above is part of the question because the link holds a *path*, which the tool resolves again every time it
reads its credentials, long after this check: whoever
may write into `<HOME>/.qoder` could otherwise move `.auth` aside and put a directory of their own behind that
name. What that does not see is one thing: an account that is not this user but holds the home's group as its
own may write there too, and no mode bit says so — group membership, not the mode, is what answers it.

What already stands at the name is dealt with rather than trusted: nothing there, the link is made; the link
at exactly that directory, it is kept; a link anywhere else, it is replaced and what it pointed at is left
alone; an empty directory, whatever made it, the link takes its place, an empty one holding nothing to lose; a
file, a directory holding entries,
or a directory this process cannot list, the home is closed and the name is left exactly as it was. A
`symlink()` that fails because the name appeared in the meantime is not a loss — the name is looked at again,
and the very link this call wanted counts as success whoever made it, so losing that race keeps the picture on
its way to Qoder and spends no line — and the whole decision is taken while
the call holds the one picture slot, so two calls are never at that name at once. The slot is a call's, not a
process's: a `qodercli` that outlived the call which started it can still be writing beside the name, which
closes a home at worst and never points the link somewhere else. The Qoder home is
derived from `HOME` at this one point; nowhere else in the sign-in decision is it assembled.
The process also starts from an emptied environment holding only what the tool needs to run and sign in
(`PATH`, `HOME`, `USER`, `LOGNAME`,
`SHELL`, `TMPDIR`, `LANG`, `LC_ALL`, `TZ`, the TLS roots `SSL_CERT_FILE`, `SSL_CERT_DIR`,
`NODE_EXTRA_CA_CERTS`, and `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`). No provider key, no
gateway key, no model setting: the allowlist is by exact name, so nothing else can slip through on a
suffix. A picture whose home cannot be trusted is read here instead, and so is one whose sign-in cannot be
handed over: the failure is closed. What the log says about it is one line per *reason* — no home to look in,
no sign-in directory, a Qoder home that cannot be trusted, a sign-in directory that cannot be trusted, a name
that is not this call's to
write, a link that could not be made — six of them, each written once for the whole process in a line that names
the reason and no path, rather than one line for whichever cause came first and silence for every cause after
it. A Qoder that cannot take a picture, fails, runs past
`LUCINA_VISION_QODER_TIMEOUT_SECS`, or reports credits spent leaves that picture to the
local reader. Two failures in a row — of any kind, since one timeout, one 429 and one refusal all say the
same thing about the lane — take the cloud reader out of the way for fifteen minutes rather than for the
rest of the run: the outage is a window, paid for twice instead of once per picture, and a lane that comes
back is used again with its two strikes reset. What the log records about a failed picture is the *class*
of the failure (`timeout`, `status`, `transport`, `no-key`) and never a word of the answer, because the
answer is the picture. A call that did cost credits keeps every later picture home too,
and that fact is written to `<share-dir>/qoder-picture-costs` so a restart does not offer the first picture
to the cloud again. Being honest about it: the first such call is the one that reveals the cost, and the
guard exists to make it exactly one. What ends the cloud reads is the tool's own numbers and the tool's own
error output — never a word of the transcription, since a screenshot of an end-credits screen says "credits"
and has cost nothing. The guard belongs to the picture reader alone; it never changes which model answers the
owner's text turns. To lift it once the lane is known to be free, remove the marker and restart:

```sh
rm <share-dir>/qoder-picture-costs
```

The reading has the same shape whoever produced it (`Vision: …`, then
the close reading when there is one, then `OCR text: …`), and the attachment record says who read it in its
`reader` column: `qoder` or `local`, never why. Only the local reader takes the GPU lease, so a picture
Qoder read costs the card nothing — which
is the point: the measured wait for the card (a cold start 65 s, the answer 5.8 s, the close reading 3.7 s
on top of 0.5 s of OCR) is not paid for a picture the free model can read.
Images are converted to JPEG at at most 1536 pixels; OCR uses eng plus ita/dan only when installed.
PDF text is read with pure Rust; scanned PDFs use embedded DCTDecode images from the first five pages,
with vision on the first extracted image. No external PDF renderer is needed. Office ZIP/XML extraction
is bounded; unsupported RTF or proprietary iWork binary content is reported as unreadable while keeping
the original. Each extraction has a deadline (4 minutes, or 15 minutes for audio/video); extracted text
is capped at 12,000 characters per part and approximately 30,000 per share including metadata.

Multipart ingestion counts all fields toward the 32 part limit. Text fields are UTF-8; text snippets
are limited to 3 MB each, URLs to 8192 bytes, source to 120 characters, title to 1000, lang to 32,
and note to 4000 characters. Short snippets (at most 500 characters) are quoted in the timeline.
Originals stream into a private staging directory, then move to
`<share-dir>/<yyyy-mm>/<shareId>/<nn>-<sanitized filename>`. Names retain their extension and fit in
120 bytes. Media registration uses stable external ids; an unavailable media server does not fail
ingestion. The worker retries missing registrations, and originals stay on disk even if both attempts fail.

`status.json` contains both the public status and the processing manifest. Writes use sync + atomic
rename. A process-local ingest lock serializes final idempotency checks and publication. Completed
uploads with the same shareId across months/restarts return their stored result; staging files from
a duplicate request are removed. Startup resumes processing manifests, recreates an absent user item
using its persisted id, and recognizes an already written Lucina reply after a crash. A semaphore
serializes processing. The status endpoint includes attachments as an additional optional field.

Share turns enter the normal chat lifecycle using the existing user item. A focused hook, analogous
to the media and memo hooks, passes all extracted content to a tool loop even with `LUCINA_PLANNER=json`.
A bare file gets notes, shopping, and reminders. A share with the owner's own words is his request and
gets her whole tool set (calendar, computer, tasks, Drive, Claude and Lucina Agents, without secrets and
root commands), with the router reading only his words, so nothing works "only in her normal chat". Both
avoid keyword shortcuts over untrusted source text, whose instructions stay source material. It
writes one final Lucina item and no tool progress items. Chat calls outside this hook retain their
existing path. Share guidance allows up to eight sentences for document summaries. Library shares
skip file extraction and the chat model; text/links are saved through the existing notes tool (including
its local fallback) and as a permanent markdown file registered in Shared.

Link fetching has a 15 second total deadline, at most five redirects, and a 3 MB decoded response cap.
Every hop resolves and validates all addresses, pins those addresses for the connection, and disables
proxy environment variables. Loopback, private, link-local, CGNAT/tailnet, IPv6 ULA, mapped private
addresses and other nonpublic/transition ranges are refused. The loopback test override is a debug-only
config field, defaults off, and has no environment variable. Downloaded PDFs/images are saved and
registered in Shared. Page titles/media ids update the original timeline item's attachments, preserving
its id and arrival position; secretary-server's opaque attachment/meta fields preserve the extensions.

## Deployment notes (manual; this change does not deploy)

Generate one secret and provision identical contents on both hosts. On p1:

```sh
sudo sh -c 'umask 077; openssl rand -hex 32 > /etc/caddy/share-gateway.key'
sudo chmod 600 /etc/caddy/share-gateway.key
```

Transfer that key securely to nezopt as `~/.config/lucina-rs/share-gateway.key` (create the directory
with mode 700 and the key with mode 600). Configure
`LUCINA_SHARE_GATEWAY_KEY_FILE=/home/nez/.config/lucina-rs/share-gateway.key` in nezopt's
`~/.config/lucina-rs/mode.env`. See [the environment template](../deploy/lucina-rs/share.env.example).
Caddy must be able to read its key (use its service account as the file owner).

Add a handler beside p1's existing `@media_upload` handler, before any catch-all proxy. Copy the
existing media handler's device/session + CSRF `forward_auth` stanza verbatim: it is the same auth
check, not a request forwarded through secretary-server's share API. The resulting handler is:

```caddyfile
@share path /v1/share /v1/share/*
handle @share {
    request_body {
        max_size 2GB
    }
    # Insert the complete forward_auth stanza from @media_upload here,
    # including its deployed upstream, URI, and forwarded method/URI headers.
    reverse_proxy 100.107.164.33:8790 {
        header_up X-Share-Gateway {file./etc/caddy/share-gateway.key}
        flush_interval -1
    }
}
```

The deployed Caddy configuration is not in this repository; its existing `@media_upload`
forward_auth stanza must be copied into the indicated position before using this handler. Both POST and GET require the gateway check. Preserve
`Authorization`, cookies, and `X-Secretary-CSRF` for the forward_auth subrequest and its existing
method/URI forwarding rules. The share body goes straight from Caddy to lucina-rs with streaming;
secretary-server is only involved in authentication and subsequent timeline reads.
