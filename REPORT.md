# CO-C018 — a share turn is never offered Juno's tools

Change: CO-C018. Lead: CO. Run: CO-R077. Refs: LA-R172 (review, security).
Branch `co-juno-shared-guard`, base `fe85e8c4` (live `lucina-rs`). Host nezopt.
Everything below ran through `bq` (`--class long`), crate `lucina-server` only, `TMPDIR=$HOME/scratch/tmp`.

## The hole

`chat/share_turn.rs` builds the tools of a share turn in `tools_for` and dropped only
`NOT_WITH_SHARED_CONTENT` — the six `secret*` names and `root_exec` — from the owner's own
registry (`share_turn.rs:25`, used at `:244`). The owner registry is the one the server builds
with the laptop in it: `lib.rs:675` adds `lucina_tools::tools::juno::all()` (`juno_tools`,
`juno_call`, `juno_screenshot`, `juno_bash`, `juno_events` — `lucina-tools/src/tools/juno.rs:1354`)
whenever `cfg.juno_tools` is on, and `Registry::builtin` never had them.

So a share carrying a note — his words, and a picture/file whose text is untrusted and may itself
carry an instruction — ran its tool loop with `Ctx::…with_origin(Origin::Owner).owner_turn()`
(`share_turn.rs:276`) and the laptop's five tools listed to the model. `juno_call` and
`juno_bash` are exactly the tools that act on his machine.

## 1. The red run

`chat::share_turn::tests::a_share_turn_gets_no_juno_tool` (in the existing test module, nothing
else touched): his registry as `lib.rs` builds it — `Registry::builtin(&ToolSelection::All)` plus
the real `juno::all()` — plus one invented `juno_clipboard` standing for the juno tool named after
this fix, so the test asks for a prefix and not for five names. Both branches of the share are
asked: a note ("what is this?", "check my university email for the 6th", the secret-save note) and
the bare file, whose focused set is handed a `juno_screenshot` to prove the filter reaches it.

```
$ bq run --class long --who CO-C018-red -- cargo test -p lucina-server --lib share_turn
running 8 tests
test chat::share_turn::tests::a_share_turn_gets_no_juno_tool ... FAILED
test chat::share_turn::tests::an_asking_note_is_seen_and_a_mentioning_note_is_not ... ok
test chat::share_turn::tests::the_busy_share_says_the_card_and_that_the_note_did_not_run ... ok
test chat::share_turn::tests::the_secret_sentence_is_one_plain_line_in_the_reply_language ... ok
test chat::share_turn::tests::the_share_reply_begins_with_the_secret_sentence_once ... ok
test chat::share_turn::tests::a_bare_file_keeps_the_focused_set_and_secrets_stay_out ... ok
test chat::share_turn::tests::a_request_with_an_image_gets_her_full_tools ... ok
test chat::share_turn::tests::an_asking_note_still_gets_no_secret_tool ... ok

thread 'chat::share_turn::tests::a_share_turn_gets_no_juno_tool' (12838) panicked at crates/lucina-server/src/chat/share_turn.rs:419:17:
what is this?: juno_tools offered next to shared content
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace

test result: FAILED. 7 passed; 1 failed; 0 ignored; 0 measured; 693 filtered out; finished in 0.11s
```

Committed as the red commit before the fix (`ea528a27`), so the failure is in the branch history.

## 2. The fix

`share_turn.rs:38` — one prefix rule, applied to both branches of `tools_for`:

```rust
const JUNO_PREFIX: &str = "juno_";

/// `reg` without every `juno_*` tool.
fn without_juno(reg: Registry) -> Registry {
    let blocked: Vec<&str> = reg
        .names()
        .into_iter()
        .filter(|name| name.starts_with(JUNO_PREFIX))
        .collect();
    reg.without(&blocked)
}
```

`tools_for` now returns `without_juno(focused())` for a bare file and
`without_juno(full.without(NOT_WITH_SHARED_CONTENT))` for a note. `Registry::without` matches names
exactly, so the names to drop are read from the registry itself: the rule covers whatever the
registry holds, including a juno tool added tomorrow. `NOT_WITH_SHARED_CONTENT` keeps its seven
names; nothing else changed, and no other test was touched. Committed as `7742c797`.

## 3. Can a share turn reach Juno another way? No.

Checked, in order:

- **Routing to a Juno turn.** `juno_turn::try_turn` has exactly one call site — `chat.rs:2286`,
  inside `json_turn_rest`. A share leaves `json_turn` at `chat.rs:2099` (`return
  share_turn::run(t, memory).await;`), and `json_turn` itself is called from one place
  (`chat.rs:1385`). `juno_turn::wants_juno` (`juno_turn.rs:223`) is reached from `runs`, which is
  reached from `route`, which is reached from that same `try_turn`. A message that carries shared
  content therefore never runs a Juno loop, never settles a pending `juno_*` action
  (`juno_turn.rs:244-308`) and never gets `JUNO_SYSTEM`/`NO_TOOL_RULE` from `planner_system`
  through the Juno window. Nothing to block there: the early return is the block, and it predates
  this change.
- **A tool loop that skips the filter.** `tools_turn` (`chat.rs:3636`) runs `st.registry`
  unfiltered, so it *would* offer the laptop next to shared content — but its only call site is
  gated by `!normal_share` (`chat.rs:1131`), and the only share left out is a voice-only one, whose
  message is his own transcript with no `<Shared content>` block (`share/mod.rs:1769-1776`,
  `normal_share` at `chat.rs:1100`). Not a path to the laptop, and tools mode is not the live
  planner. Left as it is.
- **Before the share branch.** `decide::owner_answer` (`chat.rs:2055`) does run first, but it only
  parses a `dc-…` answer, records it and files an ops line (`decide.rs:1524`, `record_ops` at
  `decide.rs:882`); it executes no tool. `decide::status_answer` reads the log. `youtube_turn`
  starts a background job of its own.
- **The share's own tools.** `crate::share::tools::all` is `attachments_search` and
  `attachments_get` (`share/tools.rs:14`) over the attachment memory. `grep -rn juno
  crates/lucina-server/src/share/` returns nothing.
- **The tools a note still gets.** `lucina_agents`, the delegate tools and the reach tools are in
  the request set; neither `lucina-tools/src/tools/reach.rs` nor `delegate.rs` mentions juno, and
  `crates/lucina-delegate` has no juno reference either — they speak to other services, not to the
  laptop's bridge.

One thing found and not changed, since it is a wording question rather than a door: a share that
comes from Juno's Chat (`source: "juno-chat"`) still gets `JUNO_SYSTEM` in its system text through
`juno_fact` (`chat.rs:1170`). Those tools are now absent from the offer, so the text describes
laptop work she cannot do in this turn — and that same sentence tells her to act on the laptop
*only* through `juno_*` calls made in the turn and never to claim one that did not happen
(`chat.rs:78`), so it errs toward saying so rather than pretending. Worth a look in a change of its
own; not guessed at here.

## 4. Checks

```
$ bq run --class long --who CO-C018-green-share -- cargo test -p lucina-server --lib share_turn
test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 693 filtered out; finished in 0.17s
(exit 0)

$ bq run --class long --who CO-C018-green-juno -- cargo test -p lucina-server --lib juno_turn
running 16 tests … all ok
test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 685 filtered out; finished in 0.13s
(exit 0)

$ bq run --class long --who CO-C018-clippy -- cargo clippy -p lucina-server --lib
    Checking lucina-server v0.1.0 (…/crates/lucina-server)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1m 19s
(exit 0, no warning emitted)
```

`rustfmt --edition 2021` on the one file changed (`share_turn.rs`), and `--check` on it is clean.
The existing `tests/share.rs` case `a_request_with_an_image_has_her_full_tools` asks for calendar,
notes, tasks and reminders in the offer and forbids `secrets_status` — read, not run: the fix
removes only `juno_*` names, so it holds. No other test mentions the share's tool list.

## Commits

- `ea528a27` CO-C018: red test — a share turn is offered the laptop's tools
- `7742c797` CO-C018: a share turn never gets a juno_* tool
- this report

Trailers on each: `Lead: CO`, `Run: CO-R077`, `Change: CO-C018`, `Refs: LA-R172`.
