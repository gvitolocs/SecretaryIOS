# LA-C108 — the owner's session data never lands on GitHub

Change: LA-C108. Lead: LA. Run: LA-R243. Refs: AGENT-18 (fixes).
Branch `la-r243-session-data-guard`, base `1ccfad13` (`origin/main` as of 2026-12-05). Host nezopt.
Rust only: one crate, one workflow, two systemd user units. Everything ran through `bq`
with `TMPDIR=$HOME/scratch/tmp`.

## 1. The hole

An agent committed helper scripts to a branch of this **public** repository holding the owner's
account details, his Keep secret names (`secret://personal/prod#<NAME>` in a word — his project, not
the app's) and approval ids (`apr_` + 22 characters). It is not part of the app — it is his session.
GitHub cannot refuse a push, so the answer has to be a check that fails loudly and reaches him
anyway:

- `crates/session-data-guard` — four rules over the lines a change **adds**, and a CLI.
- `.github/workflows/session-data.yml` — every branch, every push, every pull request.
- `deploy/session-data-guard/{service,timer}` — nezopt asks the remote every five minutes,
  whether anyone pushed or not. **Not installed**: LA-R243 says the lead does, and the recipe is
  in the service file's header.

One promise runs through all three: **the matched text is never carried and never printed**. A
`Hit` is `{rule, path, line}` with no fourth field, and the report line is
`approval_id tools/deploy-helper.sh:4`. The check can therefore be as loud as it needs to be
without becoming a second copy of the leak.

## 2. The four rules, and the narrowing that came from main

`rules::scan(path, line)` is pure. The task said to narrow with a test rather than with an
allow-list of files, and that is what happened — measured on main first, then written down.

| rule | hits | voids, and why it is legitimate |
|---|---|---|
| `keep_secret_name` | a word starting `KEEP_` carrying `PASSWORD`/`PSW`/`PIN`/`TOKEN`/`SECRET`/`KEY` as a `_`-separated segment | the Google Keep notes code (`KEEP_COLORS`, `KEEP_ROTATED`, `KEEP_BACKUP_DIR`), a keyword reached through a longer identifier (`LUCINA_SECRET_KEEP_QWEN_KEY_FILE`), a keyword that is only part of a word (`KEEP_KEYWORDS`), test material, and a name printed in prose to document it |
| `secret_ref` | `secret://` followed by a reference | a placeholder (`secret://<project>/…`, `secret://{}/…`, `…#NAME`, the scheme alone, a regex for the format), the repository's own service projects [`APP_PROJECTS`] — `lucina`, `lucinaos`, `apis`, `agents`, `pokoin` — and test material |
| `approval_id` | `apr_` + 20 or more of `[A-Za-z0-9_-]`, as its own word | test material: a path containing `test`/`fixture`, **or** a line inside a `#[cfg(test)]` module of a `.rs` file |
| `email_in_tools` | any e-mail address under `tools/` | only domains IANA reserves for documentation (`example.com`, `.test`, `.invalid`, …) — nothing else voids an address |

The voids are three, and none of them is a list of files: test material, doc prose (for the names)
and the app's own projects (for references). Documentation never voids the address rule: the
owner's e-mail in a helper script has no reading where it documents anything.

`#[cfg(test)]` is the one thing a single line cannot say, so `git.rs` walks the file's braces —
blind to comments, strings, raw strings, char literals and lifetimes — to learn which lines sit in a
test module. `secretary-server/src/approvals.rs` and `src/notify/live.rs` hold ids of exactly the
leaked shape inside such modules, and they are not hits.

## 3. `tree` on today's main: clean, and here is what it looked at

```
$ ./target/release/session-data-guard tree 1ccfad13
(exit 0, no output)
```

This worktree has no `origin` configured (`git remote -v` is empty — the lane setup points the
common dir at `/home/nez/scratch/offload/lane/…`), so the rev scanned is `1ccfad13`, the commit
`origin/main` was stated to be at when LA-R243 was written. On nezopt proper, `tree origin/main`
is the same object.

The scan is not vacuously clean. Measured at `1ccfad13`:

- **776 candidate lines** are read: 686 in 96 files carry `KEEP_`, `secret://` or `apr_`, plus 90
  `@`-bearing lines under `tools/`.
- **140 `secret://` references.** 88 of them name `lucina` (80), `apis` (4), `lucinaos` (2),
  `agents` (1), `pokoin` (1) — the application's own vaults, voided by the project rule. 11 lines
  carry `secret://personal/prod#…`, all in `crates/lucina-server/tests/secret_keep.rs`, voided as
  test material — **see §6, that one is the lead's call, not mine.**
- **7 lines** hold an `apr_` id of the leaked shape: two in `secretary-server/src/approvals.rs`, two
  in `src/notify/live.rs` (all four inside `#[cfg(test)]` modules), one in
  `secretary-server/tests/notifications.rs` and two in `ios/SecretaryTests/ApprovalsTests.swift`
  (test paths). Every one is a fixture: mixed case, twenty to twenty-two characters. The
  guard caught this report spelling one out in full, which is why it is not spelled out here.
- **19 lines** hold a `KEEP_…` name carrying one of the six words; 7 of them sit outside a test
  path, and those are one `///` line, one `docs/design/secret-keep.md` example, one longer
  identifier and four `#[test]` bodies.
- **5 lines** under `tools/` hold an address: 4 on `example.test`, 1 on `lane.invalid`. Zero real
  addresses.

**Main is clean and stayed clean, so no rule needed widening.** The two narrowings that came out of
this work were made because *the guard's own source* tripped it — `KEEP_KEYWORDS` containing `KEY`,
and the `secret://|apr_` alternation in its own grep pattern — see the commit `7e21a41c`. Both are
now matched on segment and cut at `|`, with a test each way and one test that scans the guard's own
pattern lines.

## 4. The CI gate

`.github/workflows/session-data.yml`: `push` on `branches: ['**']` and `pull_request`,
`permissions: contents: read`, no secret anywhere.

- a normal push scans `github.event.before..github.event.after` — the lines *this push added*;
- a created branch has an all-zero base, so there is no range: its whole tree is scanned;
- a force-push past what was fetched cannot resolve the base: the same;
- a deleted branch has an all-zero head: nothing landed, nothing to say;
- exit 1 (a hit) and exit 2 (the check could not run) both stop the change. An unrunnable check is
  never a pass.

## 5. The timer, and the decision card I chose

`session-data-guard watch --repo … --state …` is a oneshot unit on a 5-minute user timer:
`git fetch --prune origin`, then for every remote branch and tag whose head the state file has not
seen, the commits that are new to it — and for each, the lines that commit added on top of its first
parent (a merge adds none: its lines came from the ref that was scanned).

**The alert.** One line appended to the owner's Lucina timeline
(`$LUCINA_DATA_DIR/timeline.jsonl`), with `meta: {kind: "watch", via: "session-data-guard"}`. That
is the existing quiet route: `crates/secretary-server/src/notify/ingest.rs:162` — `agent_chat()`,
which classify consults — returns true for any item with a non-empty `meta.via`, so the item is
machine-written and **no notification is raised**. Nothing reaches the phone, and nothing new had to
be added to get that.

**The decision card, and what I chose.** Yes, a service-facing route exists:
`POST /api/secretary/decisions` on lucina-rs loopback (`127.0.0.1:8790`), the same handler Lucina's
own decisions go to; `/v1/decisions` is device-token-only and therefore wrong for a unit. So for
`keep_secret_name` and `approval_id` — the two rules that say his *own* data is public, in
`watch::ESCALATING` — one card is raised: `impact: high`, `reversible: false`, `urgency: high`,
`topic: session-data-guard`, two options (revoke and rewrite the branch out / not mine, leave it).
`secret_ref` and `email_in_tools` only tell, they do not ask: a reference is a name, not yet a
value, and an address in a script is for him to read on the timeline. A card that cannot be raised
is said about on stderr and never loses the timeline record, because the line is already written.

**No new credential.** `SECRETARY_API_TOKEN_FILE` (falling back to `SECRETARY_API_TOKEN`) is the
name `lucina-server/src/config.rs:485`, `decide.rs:1700` and `lucina-memo/src/prompter/mod.rs:57`
already read, delivered by `%h/.config/lucina-rs/lucina.env`. The file is opened at the moment the
card is posted and its content is never printed. `LUCINA_DATA_DIR` is the existing owner-data name
from `deploy/lucina-presence.env.example`.

**Once per `(branch, commit)`.** `~/.local/share/session-data-guard/state.json` holds each ref's
last-scanned head and the commits reported for it; it is written as `<name>.json.tmp` and renamed,
so a tick killed halfway leaves the old state readable. A ref the fetch pruned is dropped — which is
correct and not a loss: a branch that comes back under the same name is a leak on GitHub again, and
is reported again. A state file of another version stops the tick (exit 2) rather than being
silently reset, because a reset re-reports everything. A commit that several refs hold is scanned
under the first of them: the others are excluded from the search, being already covered.

## 6. Found and not changed

`crates/lucina-server/tests/secret_keep.rs` holds 11 `secret://personal/prod#KEEP_…` strings as
test fixtures — `KEEP_TELEGRAM_BOT_TOKEN`, `KEEP_FLAREON_LIST_LOGIN`, `KEEP_JUNO_APP` alongside
`KEEP_A`, `KEEP_B`. If any of those is the name of a real entry in his `personal` vault, then the
name is public even though the value is not, and this repository's own test file is the leak. I
kept the test-material void — the task voids test material explicitly for `approval_id`, and a rule
that reports fixtures teaches everyone to ignore it — and **the lead should decide the other half**:
let `secret_ref` ignore [`is_test_material`] too (one term in one `if` in `scan_with`) and
`tree 1ccfad13` reports those 11 lines — each is `secret://personal/prod#…`, which is neither a
placeholder nor an app project. Not guessed at here.

## 7. Checks

```
$ bq run --class long --who LA-C108 -- cargo test -p session-data-guard
test result: ok. 38 passed; 0 failed; 0 ignored; 0 measured; finished in 0.06s   (src/, lib)
test result: ok. 0 passed; 0 failed; …                                          (bin)
test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; finished in 2.54s    (tests/cli.rs)
test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; finished in 4.91s   (tests/watch.rs)
test result: ok. 0 passed; 0 failed; …                                           (doc-tests)
(exit 0)

$ bq run --class long --who LA-C108 -- cargo clippy -p session-data-guard --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.34s
(exit 0, no warning emitted)
```

56 tests, and the ones that matter were red first: a root commit (`<sha>^` does not exist) failed
until `commit_hits` diffed against the empty tree `4b825dc6`; a commit sitting on a branch and its
tag was reported **zero** times until the tick stopped excluding refs it had never scanned; a branch
deleted and re-pushed failed on `checkout -b` until the fixture used `-B`; and the guard reported
three lines of its own source until both rules were narrowed.

`cargo fmt -p session-data-guard -- --check` is clean (only this crate's files were touched),
`Cargo.lock` carries the new package, and the branch scans itself clean:

```
$ ./target/release/session-data-guard diff 1ccfad13 HEAD   → exit 0
$ ./target/release/session-data-guard tree HEAD            → exit 0
```

Nothing outside `tempfile` is written by a test, no test opens a socket beyond 127.0.0.1, no
`.env`/token file is read by anything here, nothing was killed and no sudo was used.

## 8. The enforcement line

For `~/.claude/reference/enforcement.md` — rule, check, where it runs (the lead adds it):

```
- **Session data never on GitHub** (owner's account details, `secret://…#KEEP_…` names, `apr_…` ids, his address under `tools/`): `session-data-guard diff|tree` in `.github/workflows/session-data.yml` on every push and PR of every branch, and `session-data-guard watch` as the nezopt user timer `session-data-guard.timer` every 5 min → quiet timeline line, plus a decision card for `keep_secret_name`/`approval_id`. LA-C108 / LA-R243 / AGENT-18.
```

## Commits

- `31df5b90` LA-C108: the session-data guard crate, four rules over added lines
- `0a439120` LA-C108: the CI gate that scans every branch for session data
- `7e21a41c` LA-C108: the keyword is a segment, and an alternation is not a name
- `c36db396` LA-C108: the nezopt timer that watches the remote, not installed
- `e70bc3de` LA-C108: the gate and the timer, tested against a real repository
- this report

Trailers on each: `Lead: LA`, `Run: LA-R243`, `Change: LA-C108`, `Fixes: AGENT-18`.
