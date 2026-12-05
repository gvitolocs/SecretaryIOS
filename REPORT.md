# LA-R261 / LA-C122 — a `lane` run that was dismissed ends its agentd work job (fixes WORK-29)

Change: LA-C122. Lead: LA. Run: LA-R261. Fixes: WORK-29.
Branch `la-r261-work-dismissed`, base `933a469a` (`origin/main`). Files:
`crates/lucina-agents/src/work.rs`, `crates/lucina-agentd/src/summary.rs`, one test added to
`crates/lucina-agentd/src/manager/work.rs`.
Host nezopt, every build through `bq run --class long`, `TMPDIR=$HOME/scratch/tmp`.

## What was seen, and why the count was wrong

Live on nezopt, 2026-12-05: `lagent work ls` held nine work jobs in state `running` whose lane
state was `dismissed` — JD-R067, JD-R069, JD-R070, JD-R073, LA-R090, PH-R112, PH-R119, PH-R120,
SD-R011 — each of them noted `unknown lane state: dismissed`. `GET /agents/summary` answered 29
running, where `lane ls` has 17 running and 3 sessions make 20.

The cause is one missing word. `lane dismiss` closes a finished run that needs nothing further
(`lane dismiss --help`: "Say a finished run needs nothing further, so `lane stale` stops listing
it") and leaves the state word `dismissed`. `WorkState::from_lane` (`work.rs:113`) did not know it,
and `apply_status` has exactly two arms for a state (`work.rs:456`): a word it knows moves the job,
a word it does not leaves `job.state` as it was and writes `unknown lane state: {raw}` into the
note (`work.rs:472-475`). So a running job stays running: `pollable` (`manager/work.rs:1899`) says
a non-terminal job is worth asking, the next pass asks `lane`, `lane` says `dismissed` again, the
note is rewritten and the state again does not move. Nine runs sat there, and the summary counted
each one — `Run::from_job` (`summary.rs:70`) gives a job the state agentd holds for it.

Nothing was seen live from this worktree: the nine runs are no longer in `lane ls --all` here and
agentd's socket does not answer from the offload container. The numbers above are the card's.

## The change

**`from_lane("dismissed")` is `WorkState::Stopped`** (`work.rs:132`), and the variant's doc says so
(`work.rs:103`): `lane stop` says `stopped`, `lane dismiss` says `dismissed`. It is not a new
variant, because `Stopped` already is the end that means "a person ended it and its work is not
taken": `is_terminal` (`work.rs:152`), `wait_exit_code` 10, and `run_state_for` writes the `failed`
end row (`lucina-agents/src/ids.rs:956`) — an end, never a success. A sixteenth state would be a
new word for the poller, the id ledger and `lagent work wait` to learn, and would buy no rule that
`Stopped` does not already carry. It would also be unexpressible here: the existing
`ALL: [WorkState; 15]` (`work.rs:772`) and `terminal_states_and_exit_codes` count the variants, and
this card may not edit an existing test.

**The poller needs no change, and this is what the added test proves.** With the word known, one
pass is enough: `poll_one` (`manager/work.rs:1515`) reads the status, `apply_status` gives the job
`Stopped` and drops the `unknown lane state:` note in favour of `lane`'s own words (`work.rs:461`),
then `job.state.is_terminal() && job.ended_at.is_none()` → `finish` (`manager/work.rs:1607`), which
writes the end row through `run_state_for`. A job already ended is never moved back: the store is
only overwritten for a job that matches `pollable(j) || j.state == WorkState::Lost`
(`manager/work.rs:1622-1624`), and `pollable` is false for any terminal state, so the ended job is
not asked about again either.

**`dismissed` is added to the list of words that count nowhere** in `count`'s doc (`summary.rs:147`)
— no counting logic moved for it. A `dismissed` row of `lane ls` never counted (the rule is
"`state` exactly `running` or exactly `queued`", and `only_running_and_queued_count` already keeps
an `r8 dismissed` row); a dismissed own job now arrives as `stopped`, which is already out.

**A word nobody knows counts nowhere, and the answer says `partial`.** The second half of the fix,
because the first half only fixes the one word: `lane_state_unknown` (`work.rs:599`) asks whether a
job's last `lane` answer is a word `from_lane` does not know; `Run::from_job` then gives that job
`unknown_lane_word` (`summary.rs:36,70`) instead of the state it carries — that state is agentd's
guess from before the answer, not `lane`'s word — and `count` keeps such a run out of both totals
and answers `partial: true` (`summary.rs:197,207`). `partial` already meant "this answer is short of
the truth" for a `lane ls` that failed or printed lines nobody could read; a job whose state was
answered in words nobody could read is the same case, and the sessions count and whatever `lane ls`
did say stay real. `Manager::counts` builds every own job through `Run::from_job`
(`manager/work.rs:1341-1348`), so `GET /agents/summary` and the `lagent ls` header carry the rule
with no change of their own.

## The words `lane` can print, and the two still unmapped

`every_state_word_lane_can_print_is_one_from_lane_knows` (`work.rs:1879`) holds the list in one
const and is the check that would have caught WORK-29. The words are `lane`'s own, from the binary
on this host (`~/.local/bin/lane`): the unfinished ones `lane ls` prints (`prepared`, `queued`,
`running`), the ends `lane wait --help` names as a run's answer (`reported_done`, `verified`,
`verify_failed`, `failed`, `all_exhausted`, `dirty_after_quota`, `ended_with_jobs_queued`,
`ended_dirty`, `ended_empty`, `lost`, `stopped`) and `dismissed`. It is the list `summary::count`
copies in its doc comment, with `dismissed` added.

`lane wait --help` names two more ends this code still does not map: `injection_reported` and
`lane_busy`. Each owes a decision on the id row it writes before it is a `WorkState`, and that is
another card's call; they stay out of the list, and they are the reason the unknown-word rule
matters today rather than in the abstract. An unknown word is now safe: the job counts nowhere and
the card says `partial`.

## Tests

All five were written before the fix; `f7b874ec` is the commit that holds the first three,
`8e776c6a` the last two. The fix is `59e95004` (the word) and `281aaf09` (the rule).

- **`a_dismissed_lane_run_is_an_end_and_not_a_running_one`** (`work.rs:1948`) — `from_lane`
  ("dismissed") is `Stopped`, terminal, never `running`/`queued`/`starting`, and the end's wait code
  is 10. Red at f7b874ec, the one red line captured verbatim at the time:

  ```
  ---- work::tests::a_dismissed_lane_run_is_an_end_and_not_a_running_one stdout ----
  thread 'work::tests::a_dismissed_lane_run_is_an_end_and_not_a_running_one' (2578) panicked at crates/lucina-agents/src/work.rs:1889:9:
  assertion `left == right` failed: dismissed is an end, not a new state
    left: None
   right: Some(Stopped)
  test result: FAILED. 52 passed; 1 failed; 0 ignored; 0 measured; 160 filtered out; finished in 0.03s
  error: test failed, to rerun pass `-p lucina-agents --lib`
  ```

- **`a_dismissed_lane_run_ends_the_job_on_the_poll_that_reads_it`**
  (`manager/work.rs:3145`) — the poller, over a stand-in `lane` that only answers the status of a
  dismissed run: a `Running` job with the unknown-state note ends on that very pass, its
  `lane_state` is `dismissed`, the note is `lane`'s own, `ended_at` is set, `pollable` is false and
  the id ledger's last row for the run is `failed`. A second pass leaves state, `ended_at` and note
  untouched: an ended job is not moved back. Red at f7b874ec on the first assertion
  (`kept.state.is_terminal()`) — with the word unknown, the poll leaves the job `Running`.
- **`a_dismissed_lane_state_takes_an_own_job_out_of_the_running_count`** (`summary.rs:479`) — the
  card's own numbers: one lane row plus one running job lane never listed is 2 running; after
  `apply_status` reads `dismissed` it is 1, and the job is out of both totals. Red at f7b874ec on
  `assert_eq!(job.state, WorkState::Stopped)` — `apply_status` left `Running`.
- **`every_state_word_lane_can_print_is_one_from_lane_knows`** (`work.rs:1879`) — the list above,
  each word mapping to a `WorkState` whose `as_str` is not `suspended` (a word `lane` prints is
  never one only agentd gives). Red at 8e776c6a on the last entry:
  `lane can print "dismissed", from_lane does not know it`.
- **`a_job_whose_lane_word_is_unknown_counts_nowhere_and_says_the_answer_partial`**
  (`summary.rs:523`) — `apply_status` with `injection_reported`: the job keeps `running` and carries
  the note, so `count` must not take that `running` for the truth. The job is out of both totals,
  `partial` is true while it exists, and a job with a known word leaves `partial` to `lane ls`
  alone. Red at 8e776c6a on the first count (`running` was 2) and on `partial` (was false).

Only the first red line was captured as output, and it is quoted verbatim. The red lines of the
other four are not: when they were written `bq` refused new long jobs (`HELD: free disk 55 GiB … <
60`, later `load … > 60`), and the round that lost them also lost `/home/nez/scratch/`, where the
logs lived. What is stated for them above is the assertion that fails on the named commit, read
from the code of that commit — not its output. The green runs are the two commands below, from this
tree.

## Checks (verbatim)

```
$ TMPDIR=$HOME/scratch/tmp bq run --class long -- cargo test -p lucina-agents --lib work
   Compiling lucina-agents v0.1.0 (/home/nez/Projects/.worktrees/SecretaryIOS/la-r261-work-dismissed/crates/lucina-agents)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 11.16s
     Running unittests src/lib.rs (target/debug/deps/lucina_agents-699299aad51ec90a)
running 54 tests
test work::tests::a_dismissed_lane_run_is_an_end_and_not_a_running_one ... ok
test work::tests::every_state_word_lane_can_print_is_one_from_lane_knows ... ok
… (the other 52 lines, each `… ok`)
test result: ok. 54 passed; 0 failed; 0 ignored; 0 measured; 160 filtered out; finished in 0.02s
```

(the two lines named are the whole point of the run; the other 52 passed as they did before)

```
$ TMPDIR=$HOME/scratch/tmp bq run --class long -- cargo test -p lucina-agentd --lib summary
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.19s
     Running unittests src/lib.rs (target/debug/deps/lucina_agentd-c3ae87fb6d5cbff5)
running 16 tests
test summary::tests::a_dismissed_lane_state_takes_an_own_job_out_of_the_running_count ... ok
test summary::tests::a_job_whose_lane_word_is_unknown_counts_nowhere_and_says_the_answer_partial ... ok
… (the other 14 lines, each `… ok`, among them `only_running_and_queued_count`,
`own_jobs_count_by_their_state_and_lane_rows_win_the_id` and
`a_job_becomes_a_run_wearing_lanes_own_words`: none of them moved)
test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 422 filtered out; finished in 0.01s
```

`--lib summary` cannot reach the poller test — `a_dismissed_lane_run_ends_the_job_on_the_poll_that_reads_it`
lives in `manager::work::tests`, and no part of that name contains `summary` — so it was run by its
own filter as well:

```
$ TMPDIR=$HOME/scratch/tmp bq run --class long -- cargo test -p lucina-agentd --lib a_dismissed
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.18s
     Running unittests src/lib.rs (target/debug/deps/lucina_agentd-c3ae87fb6d5cbff5)
running 2 tests
test summary::tests::a_dismissed_lane_state_takes_an_own_job_out_of_the_running_count ... ok
test manager::work::tests::a_dismissed_lane_run_ends_the_job_on_the_poll_that_reads_it ... ok
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 436 filtered out; finished in 0.05s
```

The first time that filter ran, the poller test died on its own setup rather than on an assertion:
`tempfile::tempdir` asked for `$HOME/scratch/tmp`, which did not exist (the host wiped
`/home/nez/scratch/` between rounds), and the answer was
`called \`Result::unwrap()\` on an \`Err\` value: Custom { kind: NotFound, … path: "/home/nez/scratch/tmp/.tmpyJKQkY" … }`
at `manager/work.rs:3147`. `mkdir -p $HOME/scratch/tmp` and the same command again is what is
pasted above; that is also why the card puts `TMPDIR=$HOME/scratch/tmp` on every line.

`cargo clippy` was not run: round 3 gives me the two test commands above and nothing else, and
`clippy -p lucina-agentd --all-targets` stops in `lucina-agents` on LA-C102's finding
(`turn_watch.rs:83`, `clippy::question_mark`) before it reaches anything. Both files here are
`rustfmt --edition 2021 --check` clean, and only they were formatted.

## Not done here, and why

- **`injection_reported` and `lane_busy`.** `lane wait --help` prints both as ends; neither is
  mapped, because each needs a decision about the id row it owes (`run_state_for`) before it is a
  `WorkState`. They are named in the every-word test, and the unknown-word rule is what makes them
  harmless until someone makes it.
- **The nine jobs on nezopt.** Nothing here moves stored state: the next pass after agentd is built
  with this change ends them (`apply_status` → `finish`), which is what the poller test covers.
  agentd's socket does not answer from this container, so the live confirmation belongs to the
  lead's verify on nezopt.
