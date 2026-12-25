# TC-R143 / TC-C038 — Lucina answers with Qoder first, JEV picks the tier for a hard turn, no paid provider by default

Change: TC-C038. Lead: TC. Run: TC-R143.
Branch `tc-c038-qoder-first`, base `2c4ba897`. Host nezopt, workspace
`/home/nez/Projects/.worktrees/SecretaryIOS/tc-c038-qoder-first`; every build through `bq run --class long`,
`TMPDIR=$HOME/scratch/tmp`. Two commits carry the change: `ecf90190` the model side (`crates/lucina-llm`) and
`d398985b` the turn side (`crates/lucina-server`, the docs, and the two accessors `FreeChain::names` and
`QoderFree::model_name` the server side needs); a later commit touches this file's wording alone.
No secret was read or printed: this lane works with setting names only.
This file is the repo-root `REPORT.md`, which carries one lane's report at a time; the version here replaced
LA-C122's, and that text stays in git history.

## The decision it implements

Owner, verbatim: *"fix qoder being the first, otherwise decided by JEV if that's a difficult task."*

Her turns ran on DeepSeek — a paid provider — with the free Qoder CLI as the thing that answered only when
DeepSeek refused (`LUCINA_MODEL_PROVIDER` defaulted to `deepseek`). The free models were one leg deep, behind a
wrapper, and nothing in the turn knew how hard the turn was. Now Qoder answers first,
JEV says when a turn is hard, and a paid provider is reached only by a setting whose name says it costs.

## 1. Qoder is the first choice for every purpose

`LUCINA_MODEL_PROVIDER` gained `qoder`, the `#[default]` arm of the enum (`config.rs:18-27`, field
`config.rs:277`); `Config::from_lookup` (`config.rs:485`) reads it at `config.rs:721-740`, where an unknown value
warns and falls back to it (`config.rs:732-739`) — which is also the safe direction: a typo cannot spend money.

One model is built for a turn, in `AppState::build` (`lib.rs:315`), and every purpose that model serves —
the agent, the composer, the summaries, the judges — goes through it. So making the turn's model free makes
*every* purpose free; no purpose has its own paid path to re-open. With the default provider there is no paid
primary at all: the free chain *is* the turn's model (`lib.rs:411-426`), and the DeepSeek entry of `/health`
reports what that provider holds (a key nothing is asked to use) with no usage of its own. `Config::active_model`
maps `Qoder` onto the DeepSeek shape (`config.rs:461`) because the route and the name still need one shape to
describe; it does not make a call.

The CLI leg itself is unchanged in what it sends (`crates/lucina-llm/src/qoder.rs`): the same prompt over
`qodercli -p`, asked with `--tools ""`, `--strict-mcp-config` with an empty `--mcp-config`, `--setting-sources
user` and `--no-session-persistence` (`spawn_cli`, `qoder.rs:479-500`), and the credit guard in front of it.

## 2. What stands behind Qoder

`FreeChain` (`crates/lucina-llm/src/chain.rs:24`) holds the Qoder CLI leg first, then one leg per free HTTP
provider that has a key, in the order the brief names: **mistral** (`mistral-small-latest`, the report agent),
then **raffy** (the tailnet `qwen3-4b`). `FreeChain::complete` asks each leg in turn; a leg that
errors — subprocess failure, timeout, quota, rate limit, 5xx — is passed over and the next is asked. A paid
provider is never a leg of it: `free_legs` (`lib.rs:286`) returns only the keyed free clients, and it leaves out
whichever of them the owner named as the primary, so a turn never asks the same model twice.

When nothing free answers, the chain returns the first leg's error, or `LlmError::NoKey` when no leg answered at
all (`chain.rs:146`) — which is exactly what a keyless primary returned before, so the turn keeps the plain
sentence it already has (`model_refusal_text`, `planner.rs:178-206`: "I can't reach my model right now." for a leg
that failed, "I have no model key set up, so I can't answer." when nothing free is configured). Behaviour 4 asked
for the today wording, and it needed no change.

Each leg is wrapped in its own `BusyWaitModel` (`lib.rs:292-299`), so a busy local gateway is retried inside its leg
and one busy leg does not send the whole chain around again. The paid primary, when there is one, keeps the
wrapper it had.

**Where "never the paid provider" is enforced:** the chain is built from free legs only — the CLI and the keyed
free HTTP clients — and the provider the owner named is never one of them (`lib.rs:348`, `free_legs` at
`lib.rs:286`). `FallbackModel::new(primary, chain, …)` (`lib.rs:414`) is the only place a paid model becomes the
turn's model, and it exists only when `LUCINA_MODEL_PROVIDER` names one. Nothing else in the server asks a paid
client for a turn.

## 3. JEV decides the tier

A third question joins `intent` and `tools`: purpose `difficulty`, one choice of the three words
`simple` / `standard` / `hard` (`jev_route.rs:193-219`). It is asked **once per turn**, in the same `tokio::join!`
as the intent question (`context.rs:221`), so it costs no extra round of waiting; it carries the same
`intent_state(t, &recent)` and nothing more (`classify_intent` and `difficulty_questions` share it verbatim), and
it inherits JEV's own timeout and the rule that no answer at all is an answer that changes nothing.
`LUCINA_JEV_DIFFICULTY=off` stops the question (`jev_route.rs:230`), like its neighbours.

`tier_of` (`jev_route.rs:236`) turns that answer into a lane, and `context.rs:243` puts it on the turn's model:

| JEV answered | the turn runs on | `why` in the record |
| --- | --- | --- |
| `hard` at ≥ `LUCINA_JEV_HARD_MIN` (0.7) | the hard lane: `LUCINA_QODER_HARD_MODEL`, under `LUCINA_QODER_HARD_TIMEOUT_SECS` (180 s) | `jev_hard` |
| `hard` below the threshold | the plain free lane | `hard_below_threshold` |
| `simple` / `standard` | the plain free lane | `jev_simple` / `jev_standard` |
| nothing, or the question off/unavailable | the plain free lane | `jev_unavailable` |
| a word that is not one of the three | the plain free lane | `jev_unknown_answer` |
| JEV was never consulted for this turn | the plain free lane | `not_asked` |

Only `hard` above the threshold changes the lane (`Tier` is `Simple`/`Standard`/`Hard`, `qoder.rs:45`; `Standard`
is what a plain turn runs on). Today exactly one free model is known (`efficient`), so `LUCINA_QODER_HARD_MODEL`
defaults to it and `hard` buys the **longer deadline** — the branch the brief describes for "only one free model
exists". When the CLI offers him another lane that costs no credits, `LUCINA_QODER_HARD_MODEL` is the one setting
that puts the hard turns on it — a name read from `LUCINA_QODER_MODEL_FILE` stays the *plain* lane, because that
file names what every turn runs on, not what a hard one does. Should that file name a lane that charges, `hard`
does not follow it: the hard lane stays the free one, which is the direction the guard already points in. A paid
name in `LUCINA_QODER_HARD_MODEL` is ignored
(`qoder.rs:165-178`): the hard lane cannot be bought.

The tier rides on the Qoder leg as ambient per-turn state (`QoderFree::set_tier`, an `AtomicU8`, `qoder.rs:254`),
set by `Inner::set_turn_tier` (`lib.rs:255`) from the classifier and cleared silently at the top of every turn by
`Inner::clear_turn_tier` (`lib.rs:266`, called at `chat.rs:1038`), so a `hard` never leaks into the next turn.
With two turns in flight the leg holds the last tier set — the same shape of limitation the intent cache already
has, and it costs an answer being slightly early or late for the second turn's calls, never a paid call.

**The credit guard outranks the tier.** A response that reports credits spent (`credits > 0`) still latches
`force_efficient`, and every later call then goes to the free `fallback_model` — `QODER_DEFAULT_MODEL`, the word
`efficient`, which no setting changes (`qoder.rs:268`). The event is logged once and edge-triggered
(`qoder.rs:666-675`), so an already-efficient client does not log again. The tier cannot push a turn onto a model
that charges, and a lane the owner pinned with `LUCINA_QODER_MODEL` outranks the tier as it always did
(`resolve_model`, `qoder.rs:262-278`).

**Where the turn's record says JEV judged it hard.** Inside the file scope there are two places a turn is
recorded, and the tier now appears in both: the per-turn log line (`jev_route.rs:252`,
`event="tier" tier=hard why=jev_hard confidence=Some(0.9) model=<name>`) and the JEV intent sample
(`jev_samples.rs:37`, which gains a `"tier"` key beside the intent it already keeps). The metadata row of a turn
lives in `crates/lucina-store`, which this lane's file list does not include — see *Not done* below.

## 4. What the log says

- **Once at start** (`lib.rs:450`): `provider=qoder first=<model> behind=["mistral", "raffy"] hard=<model|""> local=<bool>`
  — which provider answers first and which stand behind it, in one line.
- **Once per turn** (`jev_route.rs:252`): `event="tier"`, with the tier JEV gave, why, its confidence, and the
  model that now answers.
- **Nothing per call** about a provider that is not in use. `set_turn_tier` is silent, the classifier speaks, and
  no call site logs a provider name. The two build lines that existed are the two that changed: the CLI's
  (`lib.rs:339`) says `qoder free model: available` — it is not a fallback any more — and `lib.rs:321`, a named
  `mistral` with no key, now says *the free models answer* instead of *DeepSeek answers*, because that is what
  happens: a turn does not reach for a paid provider the owner did not name just because the one he named has no
  key.
- The payment rule logs once with the time it will be tried again (below).

## 5. The payment error rule

`should_fallback` (`fallback.rs:35`) gives 402 its own cooldown: `PAYMENT_COOLDOWN = 24 h` (`fallback.rs:28`)
instead of the 300 s an auth refusal gets, and `cooldown_for` (`fallback.rs:152`) is where that day is chosen — so
an explicitly named paid primary that answers with a payment error stays out for a day, `in_cooldown`
(`fallback.rs:165`) skipping it while the free models answer. Other errors keep the cooldowns they had.
`record_fallback_trigger` (`fallback.rs:182`) says it once, on target `lucina_llm::payment`, with `primary`,
`backup` and `retry_in_secs` — the time it will be tried again — and a second 402 inside an open payment window
does not say it again; the `/health` snapshot carries `payment_cooldown` and `primary_down_for_secs`
(`fallback.rs:68,81`) so the wait is readable without the log.

## Settings

New, with defaults. Names follow their neighbours (`LUCINA_JEV_*_MIN`, `LUCINA_QODER_*`); read at call time like
`LUCINA_JEV_TOOL_MIN`, so a run can be steered without a rebuild.

| name | default | what it does |
| --- | --- | --- |
| `LUCINA_MODEL_PROVIDER` | `qoder` | the new default; `deepseek` and `raffy` put the paid DeepSeek first and `mistral` puts Mistral first when it has a key — only a named choice reaches a paid model |
| `LUCINA_JEV_DIFFICULTY` | on | `off` stops the tier question; every turn then runs the plain free lane |
| `LUCINA_JEV_HARD_MIN` | `0.7` | the confidence a `hard` needs to change the lane |
| `LUCINA_QODER_HARD_MODEL` | `efficient` (`QODER_DEFAULT_MODEL`) | what `hard` runs on; a paid name is ignored |
| `LUCINA_QODER_HARD_TIMEOUT_SECS` | `180` | the `hard` deadline, clamped to at least the plain one |

Read as they were, unchanged: `LUCINA_QODER_MODEL`, `LUCINA_QODER_MODEL_FILE`, `LUCINA_QODER_BIN`,
`LUCINA_QODER_TIMEOUT_SECS` (90), `LUCINA_QODER_FALLBACK`, `LUCINA_JEV_SAMPLES`, `LUCINA_JEV_INTENT_MIN`,
`LUCINA_MODEL_BUSY_WAIT_MS` (90000). No new URL, host, socket or environment read exists beyond the five names above,
and no key handling changed.

## Files

**`crates/lucina-llm/`** (`ecf90190`, except the two accessors named above, which are in `d398985b`)
- `src/chain.rs` — `FreeChain`, the free chain asked in order, legs wrapped, `names()` for the start line.
- `src/qoder.rs` — `Tier`, the ambient tier, the hard model and hard deadline, the credit guard made
  edge-triggered, `model_name()` for the log line.
- `src/fallback.rs` — 402 → 24 h, `payment_cooldown`, one log line naming the retry time.
- `src/lib.rs` — the new exports.
- `tests/chain.rs` (new), `tests/qoder.rs`, `tests/fallback.rs`, `tests/support/mod.rs` — the chain's own tests,
  the hard lane, the credit guard, the payment cooldown. Nothing here touches a real provider: the fakes are local
  HTTP servers and fake `qodercli` scripts (POSIX `sh` for everything added here, python where the file already had
  python — which is what the Verification section's 13 are).

**`crates/lucina-server/`** (`d398985b`)
- `src/config.rs` — `ModelProvider::Qoder` as the default, its parse arm, `label()`, `active_model()`.
- `src/jev_route.rs` — the `difficulty` question, `HARD_MIN`/`hard_min()`, `difficulty_enabled()`, `tier_of()`,
  `log_turn_tier()`, `judge_difficulty()`, two tests.
- `src/context.rs` — the tier is judged in the same join as the intent question, put on the model, and recorded.
- `src/chat.rs` — `clear_turn_tier()` at the top of a turn; the "not asked" case in the sample line.
- `src/lib.rs` — the chain and its legs (`free_legs`, `TurnPrimary`), the provider → primary mapping, the start
  line, `Inner::{free, turn_model, turn_hard_model}`, `set_turn_tier`/`clear_turn_tier`, four tests.
- `src/jev_samples.rs` — a `"tier"` key on the sample.
- `src/api.rs` — `modelProvider` reports `qoder`; one test rewritten for the new default (below).
- `src/busy_wait.rs` — one doc comment and one assertion message named the old default; the wording follows.

**fixtures**
- `tests/common/mod.rs` — `harness_with` now sets `cfg.model_provider = DeepSeek` explicitly, with a comment saying
  why. The harness has no CLI to run and wires a fake HTTP DeepSeek that 52 of the 55 integration suites answer
  against; leaving it on the new default would have had all of them assert against a model that never answers. That
  is a change to a shared fixture and it is deliberate, not a loosened expectation: what those suites test is what a
  turn does once a model answers, and each now names the provider it tests. What the *default* does is tested where
  the default is not overridden — the four new `lib.rs` tests build their own config, as does the rewritten
  `api.rs` health test.
- `tests/model_try.rs` — one assertion really was about the old default:
  `raffy_reads_its_own_defaults_and_the_default_provider_is_qoder` (:245) builds a bare `Config::for_data_dir` and
  used to assert `ModelProvider::DeepSeek`; the mandate of this change is that it now asserts `Qoder` (:259). The
  other four `DeepSeek` assertions in the file (:69, :124, :263, :288) and its `modelProvider == "deepseek"` health
  check (:272) were never about the default — they say a *named* provider is not moved by a key turning up, and they
  still say that. Only two of their names, which ended `_deepseek_stays_the_default`, now end
  `_the_named_provider_stays`, since with the harness naming its provider the old words were no longer true of what
  they assert. One assertion there did encode the *old contract* and had to move with it:
  `the_switch_moves_her_chat_to_mistral_only_with_a_key` (:149) ended with "the switch without a key: she keeps
  working on DeepSeek", which is precisely what Behaviour 1 forbids — a turn reaching a paid provider the owner did
  not name. It now asserts the new contract instead, and more strongly than before: the turn comes back
  `LlmError::NoKey` (this harness has no CLI and no second free model) and the keyed, reachable DeepSeek fake
  records **zero** requests. No golden file, parity fixture or baseline was touched.

**docs**
- `docs/design/qoder-provider.md` (new) — the provider table, what stands behind Qoder, the tier table, the credit
  guard, the payment rule, the settings.
- `docs/design/mistral-provider.md` — Mistral is now the chain's second leg, not a fallback; a mistral setting
  without a key leaves the free models answering, not DeepSeek.
- `docs/local-models.md` (Her turns row), `docs/design/message-delete.md` (§1.8: Qoder CLI row added, DeepSeek
  labelled as no longer the default).
- `REPORT.md` (this file) — the lane's report, outside the brief's file list on purpose.

## Not done, and why

- **The tier is not on the turn's metadata row.** That row is built in `crates/lucina-store`, which the brief's
  file list does not include. The tier is recorded per turn in the log and in the JEV sample file; a third place
  needs its own lane.
- **A tier for a paid primary.** When the owner names `deepseek`, `hard` cannot change the model (the paid primary
  has one model) and does not lengthen its deadline: the longer deadline belongs to the Qoder hard lane. The
  turn's line still says `tier=hard`, so the judgement is on the record either way.
- **Notebooks still has its own paid client.** `notebooks.rs:71` builds a `DeepSeek` from `cfg.deepseek` for the
  Notebooks pipeline — its module doc says so (`notebooks.rs:10`) — and that pipeline is not the turn's model: it is
  a separate surface with its own settings (`LUCINA_NOTEBOOKS`, `LUCINA_NOTEBOOKS_QWEN_*`), outside this brief's file
  list, so it is left as it is. Everything that runs *a turn* — the agent, the composer, the summaries, the judges —
  goes through `st.model`, which is now free by default. If the owner wants Notebooks on the free models too, that is
  the next lane, and it is one client and one setting wide.
- **`deploy/`**: no file under `deploy/lucina-rs/` names `LUCINA_MODEL_PROVIDER` (grepped), so there was no deploy
  default to change; nezopt's live setting is outside this workspace and untouched.

## What proves it

Behaviour by behaviour, the test that says it:

| the rule | the test |
| --- | --- |
| Qoder answers first, nothing else is asked | `lucina-llm/tests/chain.rs:qoder_answers_first_and_nothing_else_is_asked` |
| a keyed, reachable paid provider is never asked by default | `lucina-server/src/lib.rs:a_keyed_paid_provider_is_not_asked_by_default`, `…the_free_cli_answers_and_the_paid_provider_is_not_asked` |
| a failed Qoder walks mistral, then the tailnet model, in that order | `…/chain.rs:qoder_failure_walks_the_free_models_in_order` |
| nothing free configured → the plain "no model" sentence, not a paid call | `…/chain.rs:an_empty_chain_reports_no_model`, `lib.rs:a_keyed_paid_provider_is_not_asked_by_default` |
| only a sure `hard` changes the lane | `jev_route.rs:only_a_sure_hard_changes_the_lane` |
| the new question is one choice of the three words, with intent's state | `jev_route.rs:the_difficulty_question_is_one_choice_of_three_words` |
| `hard` = the hard model, under the longer deadline; a paid hard model refused | `lucina-llm/tests/qoder.rs:hard_tier_selects_the_hard_model`, `hard_tier_runs_under_the_longer_deadline`, `hard_model_setting_refuses_a_paid_lane`, `hard_timeout_is_clamped_and_never_below_the_plain_one` |
| the credit guard outranks the tier and is logged once | `…/qoder.rs:credit_guard_outranks_the_hard_tier_and_logs_once` |
| the tier is the turn's, not the process's | `…/chain.rs:the_tier_lands_on_the_qoder_leg`, `lib.rs:the_tier_lands_on_the_chain_and_a_test_model_has_none` |
| 402 → 24 h, others unchanged, announced once with the retry time | `…/fallback.rs:a_payment_error_is_out_for_a_day_and_the_rest_are_not`, `paid_primary_402_stays_out_and_is_announced_once`, `auth_error_keeps_the_short_cooldown` |
| `qoder` is the default and only a named value is paid | `config.rs:qoder_is_the_default_provider_and_only_a_named_value_is_paid` |
| `/health` says `qoder` and has no `fallback` unless a paid provider is named | `api.rs:the_free_model_is_the_primary_and_a_named_paid_provider_keeps_a_fallback` |

## Verification

Ran on nezopt with `RUSTC_WRAPPER=` (the shared `sccache` server is wedged in this container: `Failed to send
data to or receive data from server`, and `sccache --start-server` never returns — unrelated to these edits, so the
wrapper is off for every build here).

- `cargo test -p lucina-server --lib`: **944 passed, 0 failed, 3 ignored**.
- `cargo test -p lucina-server --tests --no-fail-fast`: 57 suites, **1310 passed, 0 failed, 3 ignored** — the run
  after every edit this lane made, fixtures and the `TurnPrimary` alias included. Two assertions had to move with
  the new default, both in `tests/model_try.rs` and both named above (one was the old default, one the old
  keyless-`mistral` contract); corrected rather than dropped, `--test model_try` alone then runs **12 passed,
  0 failed**. No other suite reported a failure, so those two are the whole fallout of the new default.
- `cargo test -p lucina-llm`: the lib **4 passed**, `deepseek.rs` **8**, `mistral.rs` **10**, `chain.rs` **8**,
  `fallback.rs` **18** — each 0 failed; `tests/qoder.rs` is **20 passed, 13 failed**, and all
  13 fail the same way, with `qodercli exit 76: lane shim: python is refused here` — every one of them drives a fake
  written as `#!/usr/bin/env python3` (`qoder_py`, `tests/qoder.rs:45-56`), which this lane's sandbox refuses (a
  probe script with that shebang exits 76 here). None of the 13 is a test this lane wrote: their names appear nowhere
  in this change's diff of that file. Every test the lane did add — `hard_tier_selects_the_hard_model`,
  `hard_tier_runs_under_the_longer_deadline`, `pinned_lane_beats_the_hard_tier`,
  `credit_guard_outranks_the_hard_tier_and_logs_once`, `hard_model_setting_refuses_a_paid_lane`,
  `hard_timeout_is_clamped_and_never_below_the_plain_one` — runs on a POSIX `sh` fake for exactly that reason, and
  passes. A run on a host where the fakes may start python is the check that closes this gap, and it is the one
  thing this lane could not do.
- `cargo test -p lucina-jev`: passes. The crate is not modified by this change — the tier question rides on the
  existing `Jev::decide(purpose, state, questions)` and `Question::choice`, so `lucina-jev` needed nothing.
- `cargo clippy -p lucina-llm -p lucina-server --all-targets`: `lucina-llm` clean. My code produced one warning,
  `type_complexity` on the four-tuple the build destructures (`lib.rs:362`), and it is fixed with a named
  `TurnPrimary<'a>` alias (`lib.rs:276`) rather than an `#[allow]`. What is left in `lucina-server` is the trunk's
  own `redundant closure` at `notebooks.rs:320`, and the other warnings clippy lists here
  (`lucina-agentd`, `lucina-agents`, `secretary-server`) are in files this lane does not touch.
- `cargo fmt --all -- --check` does not pass on this branch and did not before it: it wants to reflow **221 files**
  across the workspace (36 in `lucina-agentd`, 30 in `lucina-agents`, 26 in `secretary-server`, 23 in
  `lucina-server`, …) — the tree keeps hand-wrapped source. A `cargo fmt -p` pass here reformatted about twenty files
  outside the brief's list — `decide.rs` alone moved 572 lines — and all of them were reverted, so this lane contains
  no formatting change to code it did not write. Against that check, **one** file this lane touched is flagged:
  `jev_samples.rs`, in two hunks whose long lines (`enabled()`'s `is_ok_and`, and the two `assert_eq!`/`collect`
  lines in its test) are all pre-existing — the lines this change adds are formatted, and those three stay as the
  file had them.
- The live binary was not run: this workspace has no `qodercli` to call and no gateway to answer it. The default is
  tested with a fake CLI script that replies with one JSON object and a fake HTTP provider that counts requests, and
  the test that matters here — a `deepseek`-keyed config under the default provider never contacts it — passes
  (`lib.rs:a_keyed_paid_provider_is_not_asked_by_default`, `…the_free_cli_answers_and_the_paid_provider_is_not_asked`).
