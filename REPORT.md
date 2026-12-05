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

---

# LA-R253 — `tests/cli.rs` counts the tools the server really serves (SVTEST-04)

Change: LA-C117. Lead: LA. Run: LA-R253. Fixes: SVTEST-04.
Branch `la-r253-svtest04-cli-count`, base `3fd382fe` (`origin/main`). Host nezopt.
Test-only, allowed by the coordinator for VALUES ONLY. Both runs through `bq
run --class long`, `TMPDIR=$HOME/scratch/tmp`. No `src/` file touched.

## The defect

`tests/cli.rs::token_issue_list_revoke` hardcoded the tool count of a fresh
token: 55 for a `read,chat,write` token (`:49`) and 38 for the default
`read,chat` one (`:54`, `:85`). `tests/mcp.rs` kept its list current and
`cli.rs` was never told, so `--test cli` is red on main.

## 1. The red run

`bq run --class long -- cargo test -p secretary-mcp --test cli`, on the
untouched tree (`3fd382fe`):

```
running 2 tests
test token_add_scope_gives_the_computer_tools ... ok
test token_issue_list_revoke ... FAILED

---- token_issue_list_revoke stdout ----

thread 'token_issue_list_revoke' (6615) panicked at crates/secretary-mcp/tests/cli.rs:49:5:
assertion `left == right` failed
  left: 59
 right: 55

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.09s
```

Red as reported: the server serves 59, the test asked for 55.

## 2. What was added since 55, and who sees it

`tools/list` filters `tools::specs()` by `ToolSpec::allowed` (`src/mcp.rs:403`,
`src/tools.rs:821`): a tool is listed when its own `scope` is granted, or the
`also_allowed` alternative is. The four names that arrived after `cli.rs` was
written (`git show 360a7085 -- …/tests/mcp.rs`, `git show b7387111 -- …/tests/mcp.rs`):

| tool | commit | scope (`src/tools.rs`) | the `read,chat,write` token | the `grok` token, `read,chat` |
|---|---|---|---|---|
| `mail_list` | `360a7085` | `Scope::Read` (`:960`) | yes | yes |
| `mail_read` | `360a7085` | `Scope::Read` (`:962`) | yes | yes |
| `mail_send` | `360a7085` | `Scope::Write` (`:964`) | yes | **no** |
| `secret_run` | `b7387111` | `Scope::Chat` (`:865`) | yes | yes |

`token issue --scopes` defaults to `read,chat` (`src/cli.rs:63`), which is why
the second token is the `grok` column. So 55 → **59** and 38 → **41**;
`mail_send` is the only one of the four the default scopes miss. None of them
is `computer`/`agents`/`notebooks`/`photos`, so no explicit-only gate is
involved, and `diagnostics_*` stays out of both sets (`offered`,
`src/mcp.rs:106`, needs a diagnostics store the harness has not).

The same `secret_run` was missing from a third place, `tests/mcp.rs`
`scopes_are_enforced` (`:205`), a hand-written list for a `chat`-only token:
fixed by name in `5e3680af`, allowed by the lead under this same SVTEST-04 rule.

## 3. The fix — option (a): one shared list, names instead of numbers

Chosen because it is strictly stronger than a count and is not weaker anywhere:

- `ALL_TOOLS` moved from `tests/mcp.rs` to `tests/common/mod.rs`, byte-identical
  (same 59 names, same order, `[&str; 59]`), verified with `diff` against the
  block taken out of `3fd382fe`. `tests/mcp.rs` still gets it through
  `use common::*;`, so its `assert_eq!(names, ALL_TOOLS)` is unchanged.
- `cli.rs:49` is now `assert_eq!(h.tool_names(&token).await, ALL_TOOLS)` — the
  exact names, in listing order, for the `read,chat,write` token. `mcp.rs`
  applies no filter of its own, so there is no filter to carry over.
- `READ_CHAT_TOOLS: [&str; 41]` joins it in `common/mod.rs`: `ALL_TOOLS` minus
  the eighteen `Scope::Write` names, derived from `tools::specs()` and checked
  with `grep`/`diff` rather than by hand. Both `grok` assertions (`:54`, `:85`)
  compare against it by name.
- No `>=`, no `contains`, no count left in the test. The third `cli.rs` case
  (`token_add_scope_gives_the_computer_tools`) already asks for
  `computer_task` by name and was left alone.

That is `0e357d84`: one commit, three test files, `rustfmt --edition 2021
--check` clean on all three.

## 4. The green run

```
$ bq run --class long -- cargo test -p secretary-mcp --test cli
running 2 tests
test token_add_scope_gives_the_computer_tools ... ok
test token_issue_list_revoke ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.40s
(exit 0)

$ bq run --class long -- cargo test -p secretary-mcp --test mcp
test result: FAILED. 34 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.53s
```

`--test cli` is green. `--test mcp` had **one failure that predates this change
and is not the same defect**; the lead allowed the one-name fix under the same
SVTEST-04 rule, so it is in `5e3680af` (see the last paragraph of this section):

`scopes_are_enforced`, `crates/secretary-mcp/tests/mcp.rs:205`:

```
assertion `left == right` failed
  left: ["ask_lucina", "lucina_decide", "lucina_decision_status", "lucina_decision_withdraw", "secret_request", "secret_run", "lucina_job_status"]
 right: ["ask_lucina", "lucina_decide", "lucina_decision_status", "lucina_decision_withdraw", "secret_request", "lucina_job_status"]
```

That `vec![…]` is a hand-written expectation of a `chat`-only token, and
`b7387111` put `secret_run` in as `Scope::Chat` without adding it there — the
same third place, one file over. That it is not this change's doing is
checkable, not argued:

- `git diff --stat 3fd382fe HEAD` → `cli.rs`, `common/mod.rs`, `mcp.rs` only.
  **No `src/` file changed**, so nothing that produces the list changed.
- The failing block is byte-identical between base and HEAD: `diff` of
  `git show 3fd382fe:…/mcp.rs` lines 266-278 against HEAD lines 204-216 is
  empty (the 62-line shift is the moved `ALL_TOOLS`). The moved `const` is not
  referenced anywhere in `scopes_are_enforced`.
- The test that *does* use the moved list, `initialize_and_tools_list`, is in
  the 34 that pass. So the move is sound and the remaining red is independent.

`5e3680af` adds that one name, `"secret_run".to_string()`, after
`"secret_request"` — the position the server serves it, straight off the `left`
line above — and nothing else: no other name, no assertion removed or loosened,
`rustfmt --check` clean on the file. **Not run**: the lead runs the check, so
the `FAILED. 34 passed; 1 failed` line above stays as it was observed before
that commit, and the green of `--test mcp` is the lead's to record.

Still found and not changed, because nothing authorised it: `tests/oauth.rs`
carries the same staleness — `:267` asserts 55 for a `read chat write` grant
(real: 59) and `:338` asserts 32 for a `read`-only grant (real: 34, since
`mail_list` and `mail_read` are `Scope::Read`). Not run here; read off
`tools::specs()`.

## Commits

- `0e357d84` LA-C117: `tests/cli.rs` counts what the server really serves (SVTEST-04)
- `5e3680af` LA-C117: `scopes_are_enforced` knows `secret_run` exists too
- `2d72e928` LA-C117: the report, plus one more report commit for `5e3680af`

Trailers on each: `Lead: LA`, `Run: LA-R253`, `Change: LA-C117`,
`Fixes: SVTEST-04`.
