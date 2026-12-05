# LA-R261 / LA-C122 — a `lane` run that was dismissed ends its agentd work job (fixes WORK-29)

Change: LA-C122. Lead: LA. Run: LA-R261. Fixes: WORK-29.
Branch `la-r261-work-dismissed`, base `933a469a` (`origin/main`). Files:
`crates/lucina-agents/src/work.rs`, `crates/lucina-agentd/src/summary.rs`, two tests added to
`crates/lucina-agentd/src/manager/work.rs`.
Host nezopt, every build through `bq run --class long`, `TMPDIR=$HOME/scratch/tmp`.

## What was seen, and why the count was wrong

Live on nezopt, 2026-12-05: `lagent work ls` held nine work jobs in state `running` whose lane
state was `dismissed` — JD-R067, JD-R069, JD-R070, JD-R073, LA-R090, PH-R112, PH-R119, PH-R120,
SD-R011 — each of them noted `unknown lane state: dismissed`. `GET /agents/summary` answered 29
running, where `lane ls` has 17 running and 3 sessions make 20.

The cause is one missing word. `lane dismiss` closes a finished run that needs nothing further
(`lane dismiss --help`: "Say a finished run needs nothing further, so `lane stale` stops listing
it") and leaves the state word `dismissed`. `WorkState::from_lane` (`work.rs:117`) did not know it,
and `apply_status` has exactly two arms for a state (`work.rs:464`): a word it knows moves the job,
a word it does not leaves `job.state` as it was and writes `unknown lane state: {raw}` into the
note (`work.rs:481`). So a running job stays running: `pollable` (`manager/work.rs:1899`) says
a non-terminal job is worth asking, the next pass asks `lane`, `lane` says `dismissed` again, the
note is rewritten and the state again does not move. Nine runs sat there, and the summary counted
each one — `Run::from_job` (`summary.rs:70`) gives a job the state agentd holds for it.

Nothing was seen live from this worktree: the nine runs are no longer in `lane ls --all` here and
agentd's socket does not answer from the offload container. The numbers above are the card's.

## The change

**`from_lane("dismissed")` is `WorkState::Stopped`** (`work.rs:140`), and the variant's doc says so
(`work.rs:107`): `lane stop` says `stopped`, `lane dismiss` says `dismissed`. It is not a new
variant, because `Stopped` already is the end that means "a person ended it and its work is not
taken": `is_terminal` (`work.rs:165`), `wait_exit_code` 10, and `run_state_for` writes the `failed`
end row (`lucina-agents/src/ids.rs:956`) — an end, never a success. A sixteenth state would be a
new word for the poller, the id ledger and `lagent work wait` to learn, and would buy no rule that
`Stopped` does not already carry. It is also unexpressible on this card: `ALL: [WorkState; 15]`
(`work.rs:780`) and `terminal_states_and_exit_codes` count the variants, and an existing test may
not be edited.

**The other two words of `lane`'s, from the coordinator's round 4.**
`injection_reported` (`lane wait --help`, 10: "the worker reported instructions in its input that
did not come from the brief … accept it with `--reviewed` or dismiss it") is `WorkState::EndedDirty`
(`work.rs:132`), and `lane_busy` (12: "the lane was busy for a short hold and nothing was done or
failed … run it again") is `WorkState::Queued` (`work.rs:122`). Both variants say what their word
means now (`work.rs:89-90`, `work.rs:99-100`).

`EndedDirty` is the end this code already reserves for "the run is over and what it left waits for
the lead" — `remote.rs:927` builds it from a patch nobody committed. It is terminal, `run_state_for`
gives it the `failed` row (`ids.rs:950-956`) and `wait_exit_code` 7, so it is counted in neither
running nor queued. `VerifyFailed` was the other candidate and is wrong: it says the work was
checked and found bad, which is more than an injection report says, and it shares exit 1 with
`failed`. `Stopped` says an owner ended it, which nobody did.

`Queued` is the one state that already means "not ended, waiting, counts as queued":
`is_terminal` false → `pollable` asks again and no `finish` runs; `run_state_for(Queued)` is `None`
→ no end row and nothing against the worker; and because the word was read, lane's own note — the
one that says until when — is the note the job carries. `EndedEmpty` was ruled out at once (8 is a
worker outcome), and `Starting` would have made the run look like one agentd had not handed over.

**The poller needs no change, and this is what the added test proves.** With the word known, one
pass is enough: `poll_one` (`manager/work.rs:1515`) reads the status, `apply_status` gives the job
`Stopped` and drops the `unknown lane state:` note in favour of `lane`'s own words (`work.rs:469`),
then `job.state.is_terminal() && job.ended_at.is_none()` → `finish` (`manager/work.rs:1607`), which
writes the end row through `run_state_for`. A job already ended is never moved back: the store is
only overwritten for a job that matches `pollable(j) || j.state == WorkState::Lost`
(`manager/work.rs:1622-1624`), and `pollable` is false for any terminal state, so the ended job is
not asked about again either. `lane_busy` is the same path with the opposite outcome, and that test
is new (below).

**`dismissed` is added to the list of words that count nowhere** in `count`'s doc (`summary.rs:147`)
— no counting logic moved for it. A `dismissed` row of `lane ls` never counted (the rule is
"`state` exactly `running` or exactly `queued`", and `only_running_and_queued_count` already keeps
an `r8 dismissed` row); a dismissed own job now arrives as `stopped`, which is already out.

**A word nobody knows counts nowhere, and the answer says `partial`.** The second half of the fix,
because the first half only fixes the one word: `lane_state_unknown` (`work.rs:607`) asks whether a
job's last `lane` answer is a word `from_lane` does not know; `Run::from_job` then gives that job
`unknown_lane_word` (`summary.rs:36,70`) instead of the state it carries — that state is agentd's
guess from before the answer, not `lane`'s word — and `count` keeps such a run out of both totals
and answers `partial: true` (`summary.rs:202,212`). `partial` already meant "this answer is short of
the truth" for a `lane ls` that failed or printed lines nobody could read; a job whose state was
answered in words nobody could read is the same case, and the sessions count and whatever `lane ls`
did say stay real. `Manager::counts` builds every own job through `Run::from_job`
(`manager/work.rs:1341-1348`), so `GET /agents/summary` and the `lagent ls` header carry the rule
with no change of their own.

## The seventeen words `lane` can print

`every_state_word_lane_can_print_is_one_from_lane_knows` (`work.rs:1881`) holds them in one const,
and it is the check that would have caught WORK-29: with every word mapped, a state that arrives is
never left standing as the state before it. The words are `lane`'s own, from the binary on this
host (`~/.local/bin/lane`): the thirteen answers `lane wait --help` names by exit code (`verified`,
`reported_done`, `failed`, `verify_failed`, `all_exhausted`, `dirty_after_quota`,
`ended_with_jobs_queued`, `ended_dirty`, `ended_empty`, `lost`, `injection_reported`, `stopped`,
`lane_busy`), the three unfinished ones `lane ls` prints (`prepared`, `queued`, `running`) and
`dismissed` (`lane dismiss --help`: "Say a finished run needs nothing further, so `lane stale` stops
listing it"). `summary::count`'s doc comment copies the same list (`summary.rs:145-155`).

The test does more than loop the list: it says out loud what the two settled words must be —
`injection_reported` terminal, no success, writing the row of an end; `lane_busy` not terminal, the
state the count takes as queued, owing no id row. Nothing was mapped on the strength of the loop
alone.

## Tests

Six tests, each written before the behaviour it asks for. `f7b874ec` holds the first three,
`8e776c6a` the next two, `f785ef67` the two of round 4; the fixes are `59e95004` (`dismissed`),
`281aaf09` (the unknown-word rule) and `1d8eeed9` (the two words of round 4).

- **`a_dismissed_lane_run_is_an_end_and_not_a_running_one`** (`work.rs:1982`) — `from_lane`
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
- **`a_dismissed_lane_state_takes_an_own_job_out_of_the_running_count`** (`summary.rs:484`) — the
  card's own numbers: one lane row plus one running job lane never listed is 2 running; after
  `apply_status` reads `dismissed` it is 1, and the job is out of both totals. Red at f7b874ec on
  `assert_eq!(job.state, WorkState::Stopped)` — `apply_status` left `Running`.
- **`every_state_word_lane_can_print_is_one_from_lane_knows`** (`work.rs:1881`) — the seventeen
  words above, each mapping to a `WorkState` whose `as_str` is not `suspended` (a word `lane` prints
  is never one only agentd gives), and the two explicit readings: `injection_reported` terminal,
  `run_state_for` → `failed`, wait code not 0; `lane_busy` not terminal, `== WorkState::Queued`,
  `run_state_for` → `None`. Red at 8e776c6a on `dismissed` ("lane can print \"dismissed\", from_lane
  does not know it") and at f785ef67 on the two of round 4.
- **`a_job_whose_lane_word_is_unknown_counts_nowhere_and_says_the_answer_partial`**
  (`summary.rs:528`) — the rule for a word that is on no list: the job keeps the state it had and
  carries `unknown lane state: …`, so `count` must not take that state for `lane`'s answer. The job
  is out of both totals, `partial` is true while it exists, and a job with a known word leaves
  `partial` to `lane ls` alone. Red at 8e776c6a on the first count (`running` was 2) and on `partial`
  (was false).
- **`a_lane_busy_hold_leaves_the_job_queued_and_asked_about_again`** (`manager/work.rs:3204`) — the
  poller on the retryable word: a `Running` job whose status says `lane_busy` comes out `Queued`,
  unended, still `pollable`, still carrying lane's note ("… busy until …", `note_from_lane` true)
  and the run's last id row is still `started`: no end row. A second pass finds the same job, still
  unended, still one row. Red at f785ef67 on `assert_eq!(kept.state, WorkState::Queued)` — with the
  word unknown the poll left it `Running` with the note `unknown lane state: lane_busy`.

### The test this round had to move, and the ones it did not

Item 5 of the card: no test that was in the tree before LA-C122 asserts either word is unknown.
`every_lane_state_maps` (`work.rs:810`, from before this run) lists thirteen words and the ones it
calls unknown (`sleeping`, `""`, `suspended`) — neither of the two is among them; and
`apply_status_with_unknown_state` (`work.rs:998`) uses `hibernating`. Both were left exactly as they
are, and both pass.

One test of this run did stand in the way, and the coordinator should know it: round 2's
`a_job_whose_lane_word_is_unknown_counts_nowhere_and_says_the_answer_partial` used
`injection_reported` as its example of a word nobody reads. Once the word is mapped that test
asserts the opposite of the change, so its example moved to `hibernating` — the same word the
pre-existing unknown-state test uses, and one `lane` does not print. The rule it tests is untouched;
what it lost is the concrete word, and that is a fair price for the mapping the coordinator decided.
The word list itself now proves nothing is left unmapped, which is what round 4 asked for.


Only the first red line was captured as output, and it is quoted verbatim. The red lines of the
other five are not: when they were written `bq` refused new long jobs (`HELD: free disk 55 GiB … <
60`, later `load … > 60`), the round that lost them also lost `/home/nez/scratch/` where the logs
lived, and round 4 lets me run only the targeted tests on the final tree. What is stated for them
above is the assertion that fails on the named commit, read from the code of that commit — not its
output. The green runs are the commands below, from this tree.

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

The rounds of this card give me the targeted test commands and nothing else — no
`scripts/check-fast`, no other `bq` job — and `clippy -p lucina-agentd --all-targets` stops in
`lucina-agents` on LA-C102's finding (`turn_watch.rs:83`, `clippy::question_mark`) before it reaches
anything. The three files here are `rustfmt --edition 2021 --check` clean, and only they were
formatted.

### Round 4, after the two new mappings (`1d8eeed9`)

```
$ TMPDIR=$HOME/scratch/tmp bq run --class long -- cargo test -p lucina-agents --lib work
   Compiling lucina-agents v0.1.0 (/home/nez/Projects/.worktrees/SecretaryIOS/la-r261-work-dismissed/crates/lucina-agents)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 10.50s
     Running unittests src/lib.rs (target/debug/deps/lucina_agents-699299aad51ec90a)
running 54 tests
test work::tests::a_dismissed_lane_run_is_an_end_and_not_a_running_one ... ok
test work::tests::every_state_word_lane_can_print_is_one_from_lane_knows ... ok
… (the other 52 lines, each `… ok`: `every_lane_state_maps`, `terminal_states_and_exit_codes`,
`apply_status_with_unknown_state` among them, none of them edited)
test result: ok. 54 passed; 0 failed; 0 ignored; 0 measured; 160 filtered out; finished in 0.03s

$ TMPDIR=$HOME/scratch/tmp bq run --class long -- bash -c "cargo test -p lucina-agentd --lib summary && cargo test -p lucina-agentd --lib lane_busy"
   Compiling lucina-agents v0.1.0 (…/crates/lucina-agents)
   Compiling lucina-agentd v0.1.0 (…/crates/lucina-agentd)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 53.46s
     Running unittests src/lib.rs (target/debug/deps/lucina_agentd-c3ae87fb6d5cbff5)
running 16 tests
test summary::tests::a_job_whose_lane_word_is_unknown_counts_nowhere_and_says_the_answer_partial ... ok
… (the other 15 lines, each `… ok`)
test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 423 filtered out; finished in 0.01s
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.18s
     Running unittests src/lib.rs (target/debug/deps/lucina_agentd-c3ae87fb6d5cbff5)
running 1 test
test manager::work::tests::a_lane_busy_hold_leaves_the_job_queued_and_asked_about_again ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 438 filtered out; finished in 0.05s
```

The `summary` filter re-ran the dismissed count test and the whole LA-C102 list with
`injection_reported` now a known word, and `--lib lane_busy` is the round-4 poller test; the
`a_dismissed` filter above it is the round-3 run, unchanged since.

## Not done here, and why

- **The nine jobs on nezopt.** Nothing here moves stored state: the next pass after agentd is built
  with this change ends them (`apply_status` → `finish`), which is what the poller test covers.
  agentd's socket does not answer from this container, so the live confirmation belongs to the
  lead's verify on nezopt.
- **A word of its own for an injection.** `lagent work ls` will show such a job as `ended_dirty`,
  with `laneState: "injection_reported"` next to it, because `EndedDirty` is the state it is. If the
  coordinator wants the word itself in the list — and `lane accept` treats it apart, refusing an
  injection until `--reviewed "<note>"` answers it — that is a sixteenth `WorkState`, and it cannot
  be done on this card: `ALL` (`work.rs:780`) and `terminal_states_and_exit_codes` (`work.rs:855`)
  enumerate the variants and would both have to grow, and an existing test may not be edited.
- **The wait codes are agentd's, and one of them no longer matches `lane`'s.** `lane wait --help`
  says `stopped` is 11 and `injection_reported` is 10; `terminal_states_and_exit_codes` has asserted
  `Stopped => 10` since before this run, so `lagent work wait` answers 10 for a stopped run and 7
  (EndedDirty's code) for an injection. Nothing in the mapping depends on the code, and fixing the
  table means editing that test. Reported, not touched.
- **The gateway and the clients** are as LA-C102's report left them: `/v1/agents/summary` already
  maps, and Juno, the desk and the phone still count list rows. This card changes what the route
  says, not who reads it.
