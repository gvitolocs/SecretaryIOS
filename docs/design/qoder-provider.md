# Qoder answers first (2026-12-25, TC-C038)

Her turns run on the **free** models. The paid ones answer only when the owner names one.

`LUCINA_MODEL_PROVIDER` picks who answers, and its default is now `qoder`:

| Value | Who answers a turn | Behind it |
| --- | --- | --- |
| `qoder` (default) | the Qoder CLI's free lane (`crates/lucina-llm/src/qoder.rs`) | Mistral if configured, then the tailnet model if configured |
| `deepseek` | DeepSeek | the free chain above |
| `mistral` | Mistral, when it has a key | the free chain above |
| `raffy` | DeepSeek: the tailnet llama-server is a by-name provider (`docs/design/mistral-provider.md`, "Trying a provider") | the free chain above |

An unrecognised value logs a warning and is treated as `qoder`: a typo is not permission to pay. With
`mistral` named but no key, the free chain answers — not DeepSeek, which the owner did not ask for.

Nothing free configured and no provider named means no turn model at all: the turn then says she has no
*free* model and names the free remedies — the `qodercli` to install, `MISTRAL_KEY_FILE` to set, and
`LUCINA_QODER_FALLBACK` if it was turned off (`LlmError::NoModel`). She does not send him to a paid key for
a failure that has nothing to do with one. `LUCINA_MODEL_PROVIDER=deepseek` also makes a turn model exist
again, and it costs money: name it only when paying is the point.

This is about *her turns* — and about the Notebooks pipeline, which is handed the same model (`st.model`,
`crates/lucina-server/src/notebooks.rs`): with the default provider a notebook ask runs on the free chain and
spends nothing, and DeepSeek comes back to it only when `LUCINA_MODEL_PROVIDER` names it
(`docs/design/notebooks-api.md`, "Models"). The pipeline is steered by `LUCINA_NOTEBOOKS`, which only turns it
on or off; the by-name `POST /try` route still asks whichever provider the request names, because that is what
he asked it to do — and a paid client is built for that request alone (`crates/lucina-server/src/model_try.rs`).

The chain is `lucina_llm::FreeChain` (`crates/lucina-llm/src/chain.rs`): Qoder first, then the free
providers that exist, in that order. A paid provider is never a leg of it, so a turn that runs on the
chain cannot spend; a named paid primary is the *primary* of a `FallbackModel`, with the chain behind it.
The Qoder CLI runs with no tools (`--tools ""`), an empty MCP config under `--strict-mcp-config`, **no** settings
sources at all (`--setting-sources ""`, with `--settings {"disableAllHooks":true}`) and no session persistence, so
it cannot reach the owner's agentd environment. `LUCINA_QODER_FALLBACK=off` (or a test config) takes the CLI leg
out — and since the CLI is the first leg, off means the chain starts with whatever else is free, or with nothing.

## JEV decides the tier of a hard turn

JEV gets one new question, `difficulty`, and no new request: it is an entry of the turn's *intent* call
(`jev_route::intent_questions`), on the same state, under the same timeout, breaker and the spoken path's own
cap (`crates/lucina-server/src/jev_route.rs`). A turn asks JEV once. The word comes back with the intent
verdict (`jev_route::difficulty_of`), sending nothing the `intent` question does not already send. The
question offers the two answers a turn can act on — `standard` and `hard`: `simple` is not asked, because
with one free lane there is nothing left for it to buy, and a word the turn cannot act on is only work for
JEV. A turn that gets one anyway understands it: it is the plain model, logged as `jev_simple`.

| Answer | The turn runs on |
| --- | --- |
| `standard`, JEV down, the question off, an unknown word | the free Qoder model, the plain deadline |
| `simple`, volunteered by JEV although it is not offered | the same: the plain model, the plain deadline |
| `hard` at or above `LUCINA_JEV_HARD_MIN` (default `0.7`) | `LUCINA_QODER_HARD_MODEL` under `LUCINA_QODER_HARD_TIMEOUT_SECS` |

The turn's line says which answer it was, truthfully: `why="jev_unknown_answer"` for a word outside the set
(the set is checked once, in `tier_of`, on the word as JEV gave it), `why="difficulty_off"` when the owner
switched the question out of the request, and `jev_unavailable` only when JEV really did not answer.

The tier belongs to the turn, not to the model: `run_turn` opens the turn with its own `TurnTier` cell
(`lucina_llm::with_turn_tier`), the classifier writes that cell, and the Qoder leg reads it when it picks a
lane. So two turns in flight keep their own lanes, a turn that stops before the classifier starts plain, and
the read-only `POST /jev/route` replay — which judges a text without running a turn — sets nothing anywhere.

`LUCINA_QODER_HARD_MODEL` defaults to `efficient`. A name from the paid list (`ultimate`, `performance`,
`auto`) is never handed to the CLI at all — not from `LUCINA_QODER_MODEL`, not from the lane file, not from
the hard tier's name, not from a request's own `model`: the refusal is one warning line per place that says
which place, and the free model answers instead. The list is one function, `lucina_llm::paid_qoder_model`,
and `lucina-agentd`'s `paid_only` calls it, so the daemon and the server cannot disagree about which lanes
cost. (The agent loop's own rule is spelled differently: `crates/lucina-tools/src/tools/reach.rs` calls a
DeepSeek model paid unless its name ends in `-free`.)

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
now answers. Nothing is logged per call about a provider that is not in use; the JEV sample line
(`docs/diagnostics.md`, `crates/lucina-server/src/jev_samples.rs`) carries the same tier word, and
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
(write a `.tmp`, rename) so a restart landing mid-write sees either the old hold or the new one
(`lucina_llm::FallbackModel::with_payment_state`, `crates/lucina-server/src/lib.rs`). A read of a deadline
that has passed is no hold and the file goes with it, so a key the owner refilled is tried again, and the
primary answering clears it. Only the payment hold is kept: a 401, a 429 and a timeout are too short to be
worth a restart's attention, and nothing else about a fallback is written down.

## Settings

`LUCINA_MODEL_PROVIDER`, `LUCINA_JEV_DIFFICULTY`, `LUCINA_JEV_HARD_MIN`, `LUCINA_QODER_FALLBACK`,
`LUCINA_QODER_BIN`, `LUCINA_QODER_MODEL`, `LUCINA_QODER_MODEL_FILE`, `LUCINA_QODER_TIMEOUT_SECS`,
`LUCINA_QODER_HARD_MODEL`, `LUCINA_QODER_HARD_TIMEOUT_SECS` (which also sets a hard turn's
`LUCINA_TURN_DEADLINE_MS`, never shortening it). No new host, URL or secret: the free models
are the ones already configured (`DEEPSEEK_*`, `MISTRAL_*`, `RAFFY_*`), and the CLI is the one
`lucina-agentd` already runs.

`LUCINA_QODER_FALLBACK` predates this change, where it switched off a *backup*; now that the CLI is the model
her turns run on, `off` switches off the default turn model. It is the right setting for a machine that must not
spawn `qodercli` at all, and on such a machine it empties the chain unless a free provider is configured: the
start-up line then says `first=none behind=[]`, and a turn says it has no free model (`LlmError::NoModel`). Set
`LUCINA_QODER_FALLBACK` back on, or give the chain a leg — `MISTRAL_KEY_FILE`, or the tailnet model.
