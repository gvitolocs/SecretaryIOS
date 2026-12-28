# JEV routing

Jev (crate `lucina_jev`) picks an intent for each turn, and since TC-C038 the turn's tier with the same
answer. Two switches in `~/.config/lucina-rs/mode.env` decide how far that answer goes:

| Switch | Meaning |
|---|---|
| `LUCINA_JEV_INTENT_MIN` | Below this (default 0.6) the intent is checked with DeepSeek. |
| `LUCINA_JEV_FIRST` | `1` / `true` / `on` / `yes`: Jev routes the turn before the tier-0 rules. |
| `LUCINA_JEV_FIRST_MIN` | JEV-first trusts Jev from this confidence up (default 0.75). |
| `LUCINA_JEV_FIRST_INTENT_MIN` | Per-intent overrides, `cursor_task=0.95,chat=0.7`. |
| `LUCINA_JEV_DIFFICULTY` | The turn's tier question (`standard`/`hard`), one entry of the intent request: `off` stops asking it and every turn runs the plain free model (TC-C038, `docs/design/qoder-provider.md`). |
| `LUCINA_JEV_HARD_MIN` | A `hard` answer raises the tier from this confidence up (default 0.7); below it the turn stays plain. |
| `LUCINA_VOICE_FAST_MIN` | A spoken turn takes a fast intent from this confidence up (default 0.85). |
| `LUCINA_VOICE_JEV_CAP_MS` | How long a spoken turn waits for Jev's route, and each later layer's call (default 400). |
| `LUCINA_VOICE_LAYERS` | `false`/`off` turns the `slots`, `confirm` and `vocab` layers off (the `intent` layer stays). |
| `LUCINA_VOICE_CONFIRM_MIN` | P(yes) of the `confirm` question from which a risky spoken action is held for a "sei sicuro?" (default 0.6). |
| `LUCINA_VOICE_SLOTS_MIN` | How sure the `slots` layer must be to change a quick command (default 0.7). |
| `LUCINA_VOICE_VOCAB_MIN` | How sure the `vocab` layer must be to apply its pick (default 0.8). |

## JEV-first

When `LUCINA_JEV_FIRST` is on, a turn Jev answers at or above its threshold is routed as that
intent. A deterministic route still wins (`computer_task`, `browser`, `email.list`, `email.read`, `email.send`, `grocery.*`, `lucina_log_inspect`,
`study_focus_reminders`): those parse their own arguments. A side-effect intent that no rule agreed
with does not run directly (an MCP turn becomes chat; otherwise the planner).

Jev is the only classifier (owner, 2026-11-01). A turn below the threshold, `unknown`, or with no Jev
answer runs a deterministic route if it has one and is plain chat otherwise: no other tier-0 rule and
no DeepSeek intent call picks an intent. `should_use_full_plan` can still send a clearly actionable
chat turn to the planner. With `LUCINA_JEV_FIRST` off, the older path (tier-0 rules, then DeepSeek)
still applies; that is the way back.

Every such decision is one journal line on `lucina-rs.service` (the unit runs under the broker,
so filter `-u lucina-rs`, not by process name):

```
INFO lucina_jev::route: jev_first event="jev_first" used=true intent=chat confidence=0.91 tier0=Some("chat") guard=""
INFO lucina_jev::route: jev_first fallback event="jev_first" used=false reason="below_threshold" intent=Some("computer_task") confidence=Some(0.62) tier0=None
```

`used=false` names the reason: `below_threshold`, `deterministic_rule`, `jev_unknown`,
`jev_unavailable`.

## Spoken turns: the fast path (`chat/voice_fast.rs`)

A turn with `"voice": true` (the owner's own, on the JSON planner) starts one Jev intent call as the very
first thing of the turn (`run_turn_scoped`), in a task of its own, while the context is built. The state is
facts only, one template: `{channel: "voice", local_time, weekday, time_zone, message}`; the questions are
the intent questions above (`jev_route::intent_questions`). The call is capped at `LUCINA_VOICE_JEV_CAP_MS`
(400); a slower, failed or unavailable Jev leaves the turn on today's path. The context building runs next to
the call but holds its tier-1 model call (`voice::hold`, in `context::classify`) until the route is known, so
a fast turn makes no model call at all.

A verdict of at least `LUCINA_VOICE_FAST_MIN` (0.85) is a fast turn when the intent is one of:

| Intent | Taken when | Answer |
|---|---|---|
| `temporal_query` | the whole sentence is a plain "what time / day / date is it" (`clock_question`); tier 0 says nothing else but chat | the time or the date, in the owner's time zone |
| `list_reminders` | reminders on, tier 0 agrees (or has no rule), it or en | today's or the upcoming reminders from the store, at most 3 read out |
| `grocery.shopping_list.query` | grocery DB on, tier 0 says nothing else but chat | the needed items from the store (it/en/da), at most 8 read out |
| `grocery.shopping_list.add` / `.remove` | `parse_grocery_intent` returns the same intent with a product | `grocery_turn::process`, the code of the normal path |
| `schedule_reminder` | tier 0 agrees (or has no rule), and `parse_reminder_message` + `resolve_reminder` give a text and a due time without the planner | `create_turn_reminder`, the writer of the normal path |

Never fast: MCP, guest, share and tools-planner turns, a compound question over several data sources,
a notes request, a transcript in Danish for the intents with it/en templates, and anything a tier-0 rule
routes elsewhere. A fast turn skips the rich composer (no model call), writes the timeline and the recent
turns like any turn, and answers `reply` with `replaces: true` (nothing was streamed) and `done`.

SSE (docs/lucinavoice-protocol.md section 6; with no Jev client configured the stream is the plain one, with
neither event): `route` `{intent, confidence, jev_ms, fast, source}` once, as
soon as the route is decided; `source` is `jev` (Jev's verdict decided, fast or not), `tier0` (Jev gave no
verdict and a tier-0 rule names the intent) or `fallback` (neither: `unknown`, confidence 0). `ack`
`{text}` at most once, right after `route` for the slow intents (`web_crawl`, `computer_task`,
`explicit_memory_recall`, `calendar_event`, `agent_message`, `generate_image`, `graph_task`,
`spreadsheet_update`, `cursor_task`) and when the JSON planner's plan call starts (`Planner::plan_response`);
never for a fast turn, never once words were streamed. Every spoken turn that was routed logs one line:

```
INFO lucina_voice::route: voice route event="voice_route" intent=temporal_query confidence=0.97 jev_ms=212 fast=true source="jev" jev="ok" reason=""
```

`jev="failed"` carries `reason` (`unavailable`, `timeout`, `error`); `jev_ms` is 0 when Jev was not called.

## Layered Jev decisions of a spoken turn (docs/lucinavoice-protocol.md section 9)

Code: `chat/voice_fast.rs` (intent, slots, confirm), `voice_learn.rs` (vocab), `voice.rs` (`Trace`, `Layer`).
Every layer has its own fixed facts-only state, the 400 ms cap, a record `{layer, verdict, confidence, ms, used}`
and a fail-open rule. A spoken turn makes at most three Jev calls (`voice::MAX_JEV_CALLS`, taken from the turn's
`Trace`; a fourth is refused and the layer fails open with verdict `budget`).

| Layer | When | State (facts only) | Question | Verdict / what `used` means | Fail open |
|---|---|---|---|---|---|
| `vocab` | the request has `voiceMeta.ambiguous` (STT spans close to several vocabulary entries), before the turn | `{channel, sentence, spans:[{heard, candidates}]}` | one choice per span (at most 3 in one call, 300 ms): `none` first, then `c1…` | `c<n>` or `none`; used = a pick of at least 0.8 replaced the span in the sentence | the sentence stays as the STT wrote it |
| `intent` | every routed spoken turn | `{channel, local_time, weekday, time_zone, message}` | the intent questions, and since TC-C038 the turn's tier in the same call (`difficulty`: `standard`/`hard`, `docs/design/qoder-provider.md`) — the turn asks Jev once, so the tier's wait is this layer's wait and `LUCINA_VOICE_JEV_CAP_MS` bounds both | the intent; used = the route took it (fast, or at least `LUCINA_JEV_INTENT_MIN`) | tier 0, then the planner; a tier with no answer is the plain free model, not a second call |
| `slots` | a fast `schedule_reminder` whose parse is unsure (no hour said, text over 10 words, nothing stripped), or a fast shopping add/remove whose product phrase has separators | `{channel, message, parsed:{…}}` | reminder: is the parse exactly what was asked (yes/no); shopping: `one` / `several` products | `ok` / `no`, `one` / `several`; used = the reminder went to the normal path, or the list was split into one grocery write per product | the quick command runs as parsed |
| `confirm` | a slow route whose intent is risky: `agent_message` (message), `social_post` (post), `computer_task`/`web_crawl` with a buy/order/pay word (purchase), a delete verb on an action intent (delete) | `{channel, message, intent, risk}` | must Lucina ask "are you sure?" first (yes/no) | `ask` / `act`, or `yes` / `no` / `dropped` on the turn that answers a held request; used = the turn asked | the action runs as before |

The confirm flow: the turn replies with a templated question ("Sei sicuro? Sto per … Dimmi sì per confermare."),
action `voice_confirm`, `route.fast = true` (no filler), and stores the request in `st.pending` (tool
`voice_confirm`, ten minutes, per session). The next spoken turn settles it with the existing strict
`classify_reply`: a yes runs the held request (the timeline shows the owner's "sì"; the turn processes the held
text, without asking again), a no answers "Va bene, non lo faccio.", anything else drops it and is read as itself.

Where the layers show: the `route` event's `layers` (those decided before the route, which is all of them), the
`done` body's `voice` (`{route, layers, jevCalls}`; left out when there are no layers, e.g. no Jev client), the
`voice_route` log line (`jev_calls`, `layers`) and the timeline items' `meta.voice.route`.

One intent call per turn: the route's call also answers `context::classify` (`voice::shared_intent`), so a slow
spoken turn no longer asks Jev twice. The verdict has no recent turns in its state, so a spoken follow-up
("e per la seconda parte?") is classified without them; tier 0 and the planner still see the recent turns.

Measured live (journal of lucina-rs, 2026-11-01, 5 fast turns): the `intent` call takes 150-323 ms
(`jev_ms`). The other layers ask one question instead of four, so the same service round trip is expected
(150-250 ms); they only fire on the cases above.

## `POST /api/secretary/jev/route`

Reads only. Body `{"text", "recent", "platform", "mcp"}`. The response is tier 0, Jev's intent
and confidence, whether JEV-first is on, and the intent the live router would pick. No turn, no
timeline write, no memory write. The same bearer token as the rest of `/api/secretary`.

## Samples

Each real turn of the owner's that Jev answered adds one line to `<data>/jev-cal/samples-YYYY-MM.jsonl`
(mode 0600), for a future local heuristic: message, intent, confidence, model, platform, tier-0 rule. It makes
no Jev call. MCP, guest and selftest turns and the drift replay are left out. `LUCINA_JEV_SAMPLES=off` stops it.

## Drift report

`lucina-rs jev drift-report [--days 7] [--labels-dir DIR] [--dry-run] [--recalibrate]` reads the
last N days of those log lines (turns, used vs fallback, reasons, intents, confidence buckets,
agreement with tier 0 where a rule fired) and, when the labelled set is present, replays it
through `/jev/route`.

The set is `cal-in.jsonl`, `labels.txt` (`<line> <intent>[|<intent>…]`; `skip` is left out) and
`extras.jsonl` (rows with their own `label`; an id already in `cal-in` is not replayed twice).
Default directory `/home/nez/Projects/Lucina/data/jev-cal`, or `LUCINA_JEV_CAL_DIR`. The files are
the owner's messages and stay 0600; the report never stores a turn's text. A missing directory
skips the replay and says so. The replay stops on the first error.

Scoring matches the calibration scorer: Jev's accuracy in `[0,0.5) [0.5,0.6) [0.6,0.75) [0.75,0.9) [0.9,1]`,
precision per intent at ≥ 0.75, and what JEV-first would get at 0.6 / 0.7 / 0.75 / 0.8 / 0.9
against the live router. A labelled turn with several intents counts as right on any of them.

Each run writes `<LUCINA_DATA_DIR>/jev-drift/<date>.json` (numbers and intent names only, mode 0600)
and one ops record: kind `status`, project `lucina`, dedup key `jev-drift-<date>`. Drift is an
accuracy drop of at least 5 points in a bucket that has at least 10 turns in both reports, or the
JEV-first used rate moving by at least 15 points. `--dry-run` prints the record and writes nothing.

`--recalibrate` adds a suggestion: for each intent Jev picked at least 10 times, the lowest
threshold on a 0.05 grid that keeps precision ≥ 0.9 (and still has at least 5 answers above it),
as `LUCINA_JEV_FIRST_INTENT_MIN`. It does not edit `mode.env`. That run's dedup key is
`jev-recal-<date>`, so it is not dropped as a duplicate of the weekly record. The timer for it is
one-shot.

Units (not installed here): `deploy/lucina-rs/lucina-jev-drift.timer` (Wednesday 08:00
Europe/Copenhagen) and `lucina-jev-recal.timer` (2026-11-04 09:00 Europe/Copenhagen).

## Yes/no questions (`crate::jev_yesno`)

The owner's closed questions ("Ho palestra oggi?", "Is milk on my shopping list?", "Har jeg en
forelæsning i morgen?") are answered by Jev on the JSON planner path, after decisions, YouTube,
shares, her computer, the ops record and AU Find, before every other shortcut. His own turns only
(app, Telegram, Discord, Alexa); MCP turns and other senders keep the normal path.

1. **Screen** (no call): a `?`, or an English/Danish yes/no lead word without one. Open questions
   (what, cosa, hvad, …) and Italian without a `?` are skipped.
2. **Gate** (`purpose=yesno_gate`): P(closed yes/no question) ≥ `LUCINA_JEV_YESNO_GATE_MIN` (0.75),
   the kind (personal / general / opinion / live / about_lucina) and medical, legal or financial
   (≥ `LUCINA_JEV_YESNO_SENSITIVE_MIN`, 0.75).
3. **State:** the calendar for the next 7 days (plus a day he names outside them, with a line saying
   which days are shown), the shopping list, pending reminders, the gym week
   and body weight as numbered facts (sources in parallel, 2.5 s each, a failed source says so),
   then her memory context and the recent turns as background. General knowledge gets no personal data.
4. **Answer** (`purpose=yesno`): P(yes), `grounded` (the facts settle it) and `evidence` (which fact).
   P(yes) ≥ `LUCINA_JEV_YESNO_MIN` (0.75) → yes, ≤ 0.25 → no; a personal or live question also needs
   grounded ≥ `LUCINA_JEV_YESNO_GROUNDED_MIN` (0.6); when her facts do not settle it (his email, say)
   the normal path answers alone, with no "not sure" first.
5. **Reply:** "Sì / Ja / Yes" or "No / Nej" with the percentage and a confidence word, then one
   sentence of reason written by her text model (thinking off, 90 tokens) from the evidence fact and
   its source only; if the model fails, the fact itself. For general knowledge the model may answer
   DISAGREE, which makes the answer unsure. The bubble's `meta.jev` carries the badge
   (`feature`, `answer`, `p`, `ms`, `totalMs`, `model`); the web shows "Jev · 93% · 412 ms".
6. **Otherwise:** a question about Lucina herself or the conversation ("sei sicura?", "are you
   online?", "can you access Gmail?") goes to her normal path alone; between the bars she says she is
   not sure, then her normal answer; a medical, legal
   or financial question gets a hedge line, then the normal answer; a live question her data does not
   settle, Jev failing (quota, breaker, timeout) or `LUCINA_JEV_YESNO=off` → the normal path alone.

It only answers: the action is `yesno`, with no job, tool or decision. Each turn logs one
`event="jev_yesno"` line; the drift report counts them (answered / unsure / hedged, kinds, why the
normal path answered alone, gate buckets, mean Jev latency) and flags a move of ≥ 15 points in the
share Jev answered itself. `POST /api/secretary/jev/yesno {"text", "recent"?, "lang"?, "gateOnly"?}`
replays a text (no turn), also while `LUCINA_JEV_YESNO=off`; `gateOnly` stops after the gate (for
old questions about "today").
