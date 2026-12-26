# Qoder answers first (2026-12-25, TC-C038)

Her turns run on the **free** models. The paid ones answer only when the owner names one.

`LUCINA_MODEL_PROVIDER` picks who answers, and its default is now `qoder`:

| Value | Who answers a turn | Behind it |
| --- | --- | --- |
| `qoder` (default) | the Qoder CLI's free lane (`crates/lucina-llm/src/qoder.rs`) | Mistral if configured, then the tailnet model if configured |
| `deepseek` | DeepSeek | the free chain above |
| `mistral` | Mistral, when it has a key | the free chain above |
| `raffy` | the free chain, with the tailnet llama-server as one of its legs (`docs/design/mistral-provider.md`, "Trying a provider") | the same legs: nothing costs |

An unrecognised value logs a warning and is treated as `qoder`: a typo is not permission to pay. With
`mistral` named but no key, the free chain answers — not DeepSeek, which the owner did not ask for.

Nothing free configured and no provider named means no turn model at all: the turn then says she has no
*free* model and names the free remedies — that the `qodercli` is not available, which is `LUCINA_QODER_BIN` or
`LUCINA_QODER_FALLBACK` rather than an install he has already done, and `MISTRAL_KEY_FILE` to set
(`LlmError::NoModel`). She does not send him to a paid key for
a failure that has nothing to do with one. `LUCINA_MODEL_PROVIDER=deepseek` also makes a turn model exist
again, and it costs money: name it only when paying is the point.

This is about *her turns*. The Notebooks pipeline is a different question, because it carries his documents and
not her small talk: with nothing set a notebook stays on this machine — its ask, and the source words that arrive
already written, go to the local model gateway and to nothing else, and when the gateway does not answer the call
fails saying so instead of falling back to the chain above (`crates/lucina-server/src/notebooks.rs`). Reading a
source that has no words is the exception this round did not close: a scan, an image or an audio file is read by
the extractor her shares use, and that one asks `st.model` and the vision model whatever the notebook's clients
say (`docs/design/notebooks-api.md`, "Models"). The only way a notebook reaches a
cloud route is `LUCINA_NOTEBOOKS_MODEL` naming one, and naming a route is what sends document text off the
machine (`docs/design/notebooks-api.md`, "Models"). `LUCINA_NOTEBOOKS` turns the pipeline on or off. The by-name
`POST /models/try` route answers for the providers this state really holds: naming one in a request body is not
the owner's setting, so a try cannot add a paid client the config refused to build
(`crates/lucina-server/src/model_try.rs`, finding N1).

The chain is `lucina_llm::FreeChain` (`crates/lucina-llm/src/chain.rs`): Qoder first, then the free
providers that exist, in that order. A paid provider is never a leg of it, so a turn that runs on the
chain cannot spend; a named paid primary is the *primary* of a `FallbackModel`, with the chain behind it.
The Qoder CLI runs with no tools (`--tools ""`), an empty MCP config under `--strict-mcp-config`, **no** settings
sources at all (`--setting-sources ""`, with `--settings {"disableAllHooks":true}`) and no session persistence, so
it cannot reach the owner's agentd environment. Nothing runs from its text either: a leg whose request carried tools
and whose answer is a vendor's tool markup — not this project's own `<lucina_tool_calls>` — fails as `Decode`, so no
call reaches the turn's registry and the next free leg answers (TC-C038, finding N9). `LUCINA_QODER_FALLBACK=off`
(or a test config) takes the CLI leg out — and since the CLI is the first leg, off means the chain starts with
whatever else is free, or with nothing.

The binary is `LUCINA_QODER_BIN`, else `$HOME/.local/bin/qodercli`, else — when the setting holds a name with no
`/` in it — the first `qodercli` on `PATH`, which is where an npm global install lands; a leg that is switched on and
found nowhere says so once and lets the other free models answer (finding N17). One call is one process, and at most
`MAX_LIVE_CLI_PROCESSES` of them run at a time: the queue is inside the leg, so a turn makes the CLI wait rather than
the machine (finding N11).

## JEV decides the tier of a hard turn

JEV gets one new question, `difficulty`, and no new request: it is an entry of the turn's *intent* call
(`jev_route::intent_questions`), on the same state, under the same timeout, breaker and the spoken path's own
cap (`crates/lucina-server/src/jev_route.rs`). A turn asks JEV once. The word comes back with the intent
verdict (`jev_route::difficulty_of`), sending nothing the `intent` question does not already send. The
question offers the two answers a turn can act on — `standard` and `hard`: `simple` is not asked, because
with one free lane there is nothing left for it to buy, and a word the turn cannot act on is only work for
JEV. A word outside that pair costs the turn its tier and nothing else: the JEV parser drops the answer and
keeps the intent it was asked beside (TC-C038, finding N3), so the turn runs plain.

| Answer | The turn runs on |
| --- | --- |
| `standard`, JEV down, the question off, an outside word dropped by the parser | the free Qoder model, the plain deadline |
| `hard` at or above `LUCINA_JEV_HARD_MIN` (default `0.7`) | `LUCINA_QODER_HARD_MODEL` under `LUCINA_QODER_HARD_TIMEOUT_SECS` |

The turn's line says which answer it was, truthfully: `why="difficulty_unanswered"` when JEV replied and the
parser dropped the word, `why="difficulty_off"` when the owner switched the question out of the request, and
`jev_unavailable` only when JEV really did not answer. `tier_of` keeps `jev_simple` and `jev_unknown_answer` for
a verdict that was never parsed — a replay or a test builds one by hand — which is where those two words come
from now.

The tier belongs to the turn, not to the model: `run_turn` opens the turn with its own `TurnTier` cell
(`lucina_llm::with_turn_tier`), the classifier writes that cell, and the Qoder leg reads it when it picks a
lane. So two turns in flight keep their own lanes, a turn that stops before the classifier starts plain, and
the read-only `POST /jev/route` replay — which judges a text without running a turn — sets nothing anywhere.

`LUCINA_QODER_HARD_MODEL` defaults to `efficient`. What may be handed to the CLI is an **allow-list**, not a list
of names known to cost: `QODER_DEFAULT_MODEL` (`efficient`) and whatever the owner adds to
`LUCINA_QODER_FREE_MODELS` (empty by default) — every one of them a name `qodercli` itself has, since a lane the CLI
does not know fails the turn's first leg and benches it (`chain.rs:216`, TC-C038, finding 3). The lane wrapper's word
for the default lane, `auto-free`, is **not** on the list: it is mapped to the lane itself before the list is asked,
the way `lucina-agentd`'s `hosts::qoder_model` maps it (`docs/design/agents-pipeline.md`), so a file written by the
wrapper names a lane the CLI has. Anything else is refused wherever it is
written — `LUCINA_QODER_MODEL`, the lane file, the hard tier's name, a request's own `model`, the agents daemon's
lane, `LUCINA_REACH_AGENTS_MODEL` — and a refusal is one warning line per place and lane (`lucina_llm::
qoder_lane_refused`), with the free lane answering instead (TC-C038, finding N4). Every one of those places is a
setting the owner wrote, so its refusals are remembered by name and place — one line each, forever, which is what
makes the second call quiet. A name that arrives in a *request body* has no setting behind it and no bound on how
many there will be, so that one is said twice at most: once for a word that is shaped like a paid lane and once for
any other, kept on the client rather than in the global set (TC-C038, finding 5). The list is one set of functions,
`lucina_llm::free_qoder_model` and `free_qoder_model_on`, which `lucina-agentd`'s lane and the reach agent's model
check both call, so the daemon, the agent loop and the server cannot disagree about which lanes cost
(findings N5, N6). `lucina_llm::paid_qoder_model` is the old three-name deny-list, and it is only what a lane is
*known* to cost: a lane Qoder adds tomorrow is refused by the list above, not run once and caught afterwards.
Seeding that list from `qodercli --model-list` at start-up is the obvious next step and is not done here: this
change's rules forbid running the CLI in a test, so no test could hold the answer still.

Today `efficient` is the only Qoder lane that costs no credits, so a hard turn buys the longer deadline
rather than a stronger weight. `LUCINA_JEV_DIFFICULTY=off` stops the question; every turn then runs the
plain free model. `LUCINA_QODER_TIMEOUT_SECS` (default 90) is the plain one; the hard one
(`LUCINA_QODER_HARD_TIMEOUT_SECS`, default 180, bounded to 5..600 and never below the plain one) is the
hard lane's.

The turn's own budget moves with it: `Inner::turn_deadline` is `LUCINA_TURN_DEADLINE_MS` (default 90 s) for
an ordinary turn and `max(LUCINA_TURN_DEADLINE_MS, LUCINA_QODER_HARD_TIMEOUT_SECS)` for one JEV judged hard.
Without that the extra time is a number nobody can use — the agent loop cancelled the call at 90 s, the chain
never reached its next leg, and the turn ended on its "time limit" outcome (`crates/lucina-server/src/chat.rs`,
`chat/juno_turn.rs`). One setting prices the hard turn, and it bounds the turn rather than the reverse; a
state with no hard lane (a named paid provider, or no `qodercli`) never grows on its account. A call that
does run out of time leaves the chain's next leg its chance, and the turn its plain sentence: an empty
answer is never what the owner reads.

The credit guard outranks the tier and a pin alike: the first response that reports credits spent switches
every later call to the free `fallback_model` and says so once (`lucina_llm::credits`). After that, `hard`
buys the deadline only.

## What is said about it

One line at start (`turn model: which provider answers first…`): the provider, the model that answers,
which stand behind it, the hard lane's name, and whether the model holds the card. One line per turn
(`event="tier"`, target `lucina_jev::route`): the tier JEV gave, why, its confidence, and the model that
now answers — the name asked of the client at that moment (`Inner::turn_lane`), because the lane file is
re-read on every call and a name kept from start-up is the one thing that can disagree with the lane the turn
really runs (finding N12). The surfaces that ask the tier are the ones that run inside the turn's scope
(`chat.rs:1059`), and `LUCINA_PLANNER=tools` is among them: it skips the routing decision, not the judgement
(finding N7). **Not every surface runs a judged turn**: nine of them open no scope and ask no deadline of their
own, so they get the plain free lane under `LUCINA_TURN_DEADLINE_MS`, never the hard one, and no `event="tier"`
line — `chat/secret_turn.rs:92`, `chat/about_turn.rs:101`, `chat/reach_turn.rs:189`, `chat/meshy_turn.rs:325`,
`chat/memo_turn.rs:85`, `chat/drive_turn.rs:105`, `chat/media_turn.rs:279`, `chat/plugin_turn.rs:146` and
`chat/share_turn.rs:293,302` (TC-C038, finding 6). A long document sent to a note, a share or a media turn is
therefore not judged at all: wrapping those nine in the turn's own tier cell is a round whose file set holds
them. Nothing is logged per call about a provider that is
not in use; the JEV sample line (`docs/diagnostics.md`, `crates/lucina-server/src/jev_samples.rs`) carries the
same tier word and JEV's own difficulty answer with it (finding N14), and
`/health` reports `modelProvider` with `qoder.{available, model, usage, fallback}`.

## The payment error rule

An explicitly chosen paid primary that answers **402** is out for 24 hours
(`lucina_llm::PAYMENT_COOLDOWN`), not the 300 seconds an auth refusal gets: the credit is not coming
back within a turn, and the free models answer meanwhile. The event is logged once, with how long it
waits (`lucina_llm::payment`), and `/health`'s `qoder.fallback` snapshot says whether that cooldown is
open (`payment_cooldown`). Other errors keep their cooldowns.

**The day survives a restart**, because a restart is how the owner's settings land: the hold is kept in
one line under the data directory — `<data dir>/model-payment-hold`, the unix second the hold ends at and
the error class that opened it, and nothing that belongs to the owner — written by replacing the file
(write a `.tmp` at mode `0600`, set it again before the rename since an older `.tmp` keeps the mode it had, and
remove it when the rename fails) so a restart landing mid-write sees either the old hold or the new one, and no
stray temp file is left to read (`lucina_llm::FallbackModel::with_payment_state`, finding N16). A read of a deadline
that has passed is no hold and the file goes with it, so a key the owner refilled is tried again, and the
primary answering clears it. Only the payment hold is kept: a 401, a 429 and a timeout are too short to be
worth a restart's attention, and nothing else about a fallback is written down.

## Settings

`LUCINA_MODEL_PROVIDER`, `LUCINA_JEV_DIFFICULTY`, `LUCINA_JEV_HARD_MIN`, `LUCINA_QODER_FALLBACK`,
`LUCINA_QODER_BIN`, `LUCINA_QODER_MODEL`, `LUCINA_QODER_MODEL_FILE`, `LUCINA_QODER_FREE_MODELS` (the names
beside `efficient` that cost nothing), `LUCINA_QODER_TIMEOUT_SECS`,
`LUCINA_QODER_HARD_MODEL`, `LUCINA_QODER_HARD_TIMEOUT_SECS` (which also sets a hard turn's
`LUCINA_TURN_DEADLINE_MS`, never shortening it), `LUCINA_NOTEBOOKS_MODEL`. No new host, URL or secret: the free models
are the ones already configured (`DEEPSEEK_*`, `MISTRAL_*`, `RAFFY_*`), and the CLI is the one
`lucina-agentd` already runs.

`LUCINA_QODER_FALLBACK` predates this change, where it switched off a *backup*; now that the CLI is the model
her turns run on, `off` switches off the default turn model. It is the right setting for a machine that must not
spawn `qodercli` at all, and on such a machine it empties the chain unless a free provider is configured: the
start-up line then says `first=none behind=[]`, and a turn says it has no free model (`LlmError::NoModel`). Set
`LUCINA_QODER_FALLBACK` back on, or give the chain a leg — `MISTRAL_KEY_FILE`, or the tailnet model.
