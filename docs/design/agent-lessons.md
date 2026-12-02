# The nightly learner: reading how the agents were used (LA-C085)

Status (2026-12-02): the tool exists, is tested and has run for real once. `tools/agent-lessons`,
standalone like `tools/deploy-guard`, green under `cargo test --manifest-path
tools/agent-lessons/Cargo.toml` and clean under clippy with `-D warnings`. LA-C087 followed the first
live night (1082 runs, 9 proposals) and fixed what it showed: lane's own bookkeeping directories are
no longer counted as unreadable runs, the guideline coverage `M15` is said as *not measured* instead of
as a zero read off records that cannot carry the version, and the night now also writes one short ranked
page, `package-<date>.md` (§5). The unit files exist
(`deploy/lucina-agent-lessons.{service,timer}`) and **nothing of it is installed**: no binary was
copied to `~/.local/bin`, no `systemctl --user` call of any kind was made.
The rules every session follows are in [`docs/repo-workflow.md`](../repo-workflow.md); the run
records it reads are what [`docs/design/agents.md`](agents.md) and `crates/lucina-agents/src/work.rs`
write.

## Why

The owner's wish, 2026-12-01 through the coordinator: every night Lucina Agents reads how it was
used, collects the data, and proposes how to improve. The coordinator's decision, which is the shape
of this change: **the job reports and proposes only**. It never changes a rule, a gate, a config or a
line of code, and it never applies a proposal. That constraint is the interesting part of the design,
because "an agent that improves itself" is exactly the shape of change this repo keeps in the
owner's and the coordinator's hands: the guidelines a runner works under, the gates that refuse it and
the queue that decides when it runs are not its to edit, and a nightly that could edit them would
make every later night unreadable.

So the deliverable is not a feedback loop. It is a reader that says what happened in numbers, and a
writer that turns a number worth acting on into a text package a human decides over.

A word on the source: this change's brief named `la-r185-read-lessons`'s report (§3, §4, §5 row S6)
as its design source, and that file is not in this sandbox — `/home/nez/scratch/lane-out/` does not
exist and the repo holds no reference to LA-R185. The metric list below follows the brief's own list
of numbers; the `M`-numbering is this change's. If LA-R185 numbered the same things differently, its
numbers are the ones to keep and this note should be re-cut against it — nothing in the semantics
here depends on the numbering.

## 1. What it reads, field by field

Three stores, and within them only the fields below. The list is code, not prose: `input::READ`
holds every `<file>:<key path>` it takes, and every key the reader is asked for that appears in
`input::FORBIDDEN` is refused before it is looked up — so a record that carries a `note` says nothing
to the nightly, and `Run` and `Metrics` have no field that could hold one.

| store | file | fields read | for |
| --- | --- | --- | --- |
| lane runs | `<lane-dir>/<run>/status.json` | `id`, `state`, `lead`, `run`, `change`, `final_lane`, `model`, `created`, `updated`, `queued_at`, `queue_position`, `runner_lost`, `attempts`, `attempts[].lane`, `attempts[].outcome`, `verify`, `verify.ran`, `verify.exit_code`, `verify.timed_out`, `diffgate`, `diffgate.exit_code`, `diffgate.refused`, `diffgate.report.refusals` (length only), `diffgate.report.waived` (length only), `dirty_files`, `dirty_baseline.paths` (length only), `cooldowns` (length only), `accepted.at`, `dismissed.at`, `status_errors`, `guidelines_hash` / `guidelinesHash` | the state of each run, its retries, its verify and gate results, the timestamps |
| agentd run store | `<state-dir>/work/jobs.json` | `id`, `lead`, `runId`, `change`, `state`, `laneState`, `lane`, `finalLane`, `queuePosition`, `createdAt`, `endedAt`, `verifyExit`, `dirtyFiles`, `empty`, `attempts`, `attempts[].lane`, `attempts[].outcome`, `runnerLost`, `laneLost`, `statusErrors`, `direct`, `guidelinesHash` | runs agentd knows that lane's directory does not, and the end times lane does not keep |
| id store | `<state-dir>/ids/ids.jsonl` | `id`, `kind`, `state`, `utc` | whether a run that said done was ever accepted or dismissed, and how long the answer took |

`diffgate.report.refusals` and `waived` are counted and not opened: the arrays hold `snippet`, `why`,
`file` and `side`, which are what a run said, so `attempts[].duration_s` is left out for the same
reason — a duration per attempt is a number, but the key sits in a record whose sibling keys are text,
and the allowlist is one key deep on purpose. The ledger rows are read as transitions only: `refs`,
`lane`, `model`, `title`, `by`, `spec`, `where`, `base`, `result`, `repo`, `workspace`, `branch` and
`agent` are not taken, and the whole `annotation` object stays unread (an annotation is a ledger line
the rules refused: it is counted by its `state` of `note` and never opened).

Lane keeps folders of its own among the run directories — `_alerts`, `_cooldown`, `_fence`, `_guard`,
`_host`, `_locks`, `_prio`, `_probe`, `_scopes`, `_slots` — and none of them is a run. An entry under
`<lane-dir>` whose name starts with `_` is skipped before its `status.json` is looked for, silently:
its lack of a record is not a finding, it is the shape of the directory. A directory named like a run
that has no `status.json` is still a record the nightly could not read, and says so in `M1` — the
first live night counted ten bookkeeping folders as broken runs until LA-C087 stopped it.

Nothing else, in any of them. Never opened, by name:

- `<lane-dir>/<run>/spec.md`, `attempt-*/` (`stdout.log`, `stderr.log`, the agent's own JSON),
  `hooks/`, `tools/`, `shim/`, `guard-events.jsonl`, `*-refused.jsonl`, `transcript*`, `*.jsonl`
  other than the id store, and every diff;
- `<state-dir>/work/<id>/spec.md` and the run's captured output;
- `status.json`'s and `jobs.json`'s text fields — `note`, `result_excerpt`, `title`,
  `attempts[].reason`, `diffgate.report.refusals[].{snippet,why,file,side}`, `verify` in agentd's row
  (there it is the command line, not an exit code), `dirty_check`, `running_looks`, `looks`;
- the id store's text fields and its `prev` hash;
- any repository path at all, for anything but reading this note, and any `.env`, key, token or unit
  file.

Two consequences worth stating plainly. A path a record names — a workspace, a spec file — is not
metadata this tool copies: it identifies the owner's checkout, so it stays in the record. And a
refusal is a count and a rule name, never what was refused: `M6` can say that the gate refused three
lines in two runs without saying what any of them was.

The two stores are joined on `id` (the lane run id, which is also the directory name and
`WorkJob.id`); a run whose lane record and agentd row disagree about state, attempt count or dirty
files keeps the lane value and the night counts one conflict — reported, never resolved. The id store
is joined on `runId` = the ledger row's `id`, of kind `run`, and the change comes from the run's own
`change` field rather than the ledger's `refs`, which is text-adjacent and not read. A run only one
store knows is kept and says so — the fixtures contain both, and the report's `M1` line prints the
split.

## 2. What it computes

`M1` what was read (the corpus, so every other number has a denominator) · `M2` how the runs ended,
in the tokens `WorkState` knows, with a state it does not know counted as `unknown` and never
dropped · `M3` retries, as attempts per run (`lane` records attempts and no retry count) · `M4` runs
that came back with nothing · `M5` runs that landed on one attempt · `M6` diff-gate refusals ·
`M7` workspaces left dirty, and ones that started dirty · `M8` runs that said done and were never
accepted or dismissed · `M9` `all_exhausted` and `dirty_after_quota` · `M10` the verify-failure rate ·
`M11` time from the ledger's `started` row to its `accepted`/`dismissed` row · `M12` how long a run
took, from its own two timestamps · `M13` the same cut per lane · `M14` per lead · `M15` which guideline
version a run saw — *not measured*, because the version lives on the agent records and this job reads no
part of them (§3).

`M11`, `M12` and `M15` are the numbers the records do not hold as given. The first two are derived from
timestamps and the report says so, and each prints how many runs it could measure — a median over 5 runs
of a 17-run night is not a fact about the system, and pretending it is would be the interesting failure.
`M15` is not derived at all: it has no denominator here, so it prints no number.

The day the report speaks for is `--date` when one is given and otherwise the newest timestamp in the
corpus; a run is in the window when the day it began — its ledger's `started` row, else its own
`created` — falls inside it, and a run with no timestamp at all cannot be placed outside the night it
was read from. Every run in the window gets its own line in the report, with its state, attempts,
verify exit, dirty files, whether anyone answered it and how long it took: a set of aggregates the
coordinator cannot check against a record is not a report.

## 3. The numbers it cannot have today

`guidelines_hash` exists on an agent record (`AgentRecord`, the `agents.guidelines_hash` column of
`agents.db`, added by LA-C082) and in no run record at all. So `M15` reads **"not measured: agent records
are not read by this job"**, and `T11` — the threshold that would ask for the version to be on the record
of every run — crosses nothing and raises no proposal: a finding about a denominator the tool cannot see
would be a guess dressed as a count. To know whether a change in the guidelines improved the runs, the
version has to be read where it is written, which is the agent record, and this job opens only the lane
run directories, agentd's `work/jobs.json` and the id ledger.

That is not what the first live night did, and the story of the correction is worth keeping. Its page
ranked `T11` first on "0 of 330": the 330 were rows of `work/jobs.json`, and **a row of that file is a
lane run** — the job agentd was asked to start, kept in agentd's own copy of the lane's fields — not an
agent record. No lane run carries a version and none ever will, so the zero was certain before the night
was read, and a threshold that fires on every night measures nothing. An earlier reading of the same
metric (LA-C085) had divided by *every* run of the night, lane and agentd alike, and the first fix
(LA-C087, mid-day) narrowed it to the daemon's rows; both denominators were the wrong kind of record.
The line now names what it waits for.

`T11` keeps its code, its row in the report and its place in `proposals::RULES`, so the day a change
gives this job the agent records it only has to be given a measure. Reading the version out of
`agents.db` would need a SQLite dependency and a fourth store, which the brief forbids, and no dependency
was added. What the tool does with a version it happens to find on a record is still tested:
`tests/fixtures/corpus-versioned` carries the field under both spellings, `M15` names each hash and how
many records it was read off, and says in the same breath that it is a field and not a coverage;
`tests/fixtures/corpus-lane-only` is a night of lane runs alone, which says the same thing about the
version.

Also printed as `not recorded`, not guessed: turns per run (no store counts them), the runner's exit
code (`runner_pid` and `runner_lost` exist, an exit status does not), cost or tokens per run, and per
guideline-rule refusal counts beyond the rule names. The fixture corpus has a run in an unknown state
and one still running, so an unmeasurable duration is a case the tests cover rather than a surprise.

## 4. Thresholds

A threshold is a number plus a floor on the denominator, so a night with two runs cannot raise a
finding about rates. `proposals::MIN_RUNS` is 5: below it nothing fires at all, and the night writes
its report and nothing else — the fixture corpus's small sibling (`corpus-versioned`, four runs) is
the test of that. All twelve are printed in the report, fired or quiet, each with what the night
measured and the line it had to cross: a threshold that is not visible is a threshold the owner
cannot argue with.

| code | fires when | the package it writes | why that line |
| --- | --- | --- | --- |
| `T1` | ≥2 runs left the workspace dirty | `runs-end-with-a-dirty-workspace` | one dirty run is a host being used; two in a fortnight is a habit the next run inherits |
| `T2` | verify failed on ≥15% of the runs it ran on, with ≥5 such runs | `verify-fails-on-a-fifth-of-the-runs` | one failure in ten is a flaky test; one in five is a lane or a gate problem |
| `T3` | ≥40% of runs needed more than one attempt | `most-runs-need-more-than-one-go` | retries are normal; needing them twice as often as not is not |
| `T4` | ≥2 runs came back empty | `runs-come-back-empty` | an empty run spends a lane's allowance and leaves nothing to read |
| `T5` | ≥2 runs said done and were never accepted or dismissed | `nobody-answers-the-runs-that-say-done` | an unanswered `done` is the queue lying to itself: the next night cannot learn from it |
| `T6` | median settle lag ≥3 days | `an-answer-takes-days` | a done run that waits three days for an answer trains nobody |
| `T7` | ≥2 runs the diff gate refused | `the-diff-gate-refuses-repeatedly` | two refusals in a fortnight is a guideline the runners keep missing |
| `T8` | ≥1 record it could not read, or ≥1 unreadable id row | `records-cannot-be-read` | a corrupt `status.json` is a hole in the night, and a signal in itself |
| `T9` | ≥2 attempts stopped on quota or an unreachable lane | `quota-stops-runs-before-they-finish` | a lane that is not there is not the runner's failure |
| `T10` | ≥1 run whose every attempt stopped that way | `a-lane-ran-out-of-quota` | a run with no lane left has nowhere to go but a report |
| `T11` | the guideline version on every agent record of the night — a measure this job has no records for, so it crosses nothing (§3) | `the-guideline-version-is-not-recorded` | without it no rule change can ever be measured, and the code stays so the day agent records are read it can be |
| `T12` | the report printed at least one number as not recorded | `numbers-the-records-do-not-hold` | a silent gap in the data is the thing a nightly should complain about |

`T12` fires on every night until §3 is fixed, which is the point of it: it is the finding the corpus
cannot answer for itself. `T11` is the same question one level up — it waits for records this job does not
open — and so it is quiet on every night until someone feeds it. The lines are deliberately blunt and the counts are
absolute where a rate would need a denominator the data does not have yet. They are not tuned: the
first real weeks will say whether 15% and 3 days are the right numbers, which is why they are one
table in one file (`proposals::RULES`) rather than a config the unit could change. The fixture night
fires nine of them and leaves `T3` (29% against a 40% line), `T6` (2d 19h against 3 days) and `T11`
quiet, so both branches of every line are covered by a test.

## 5. What it writes, and why a rerun is identical

Only under `--out` (default `~/scratch/agent-lessons`), through one funnel — `output::Out` is the
only place in the crate that creates a file or a directory, and it refuses a relative path that is
empty, absolute, contains `..`, a `/` inside a component, or a control character. Slugs come from
`output::slug`, applied to names the tool wrote itself.

```
--out/report-<date>.md                 the night: M1…M15, per lane, per lead, thresholds, proposals
--out/package-<date>.md                the one page: at most five findings, ranked, each one paragraph
--out/proposals/<slug>/proposal.md     what is proposed, measured numbers, the alternative, the risk
--out/proposals/<slug>/evidence/metrics.csv   metric,scope,count rows — ids and names, never text
--out/proposals/<slug>/check.md        how the owner would know it worked
```

The report is long and a night of findings arrives as a stream of packages, so the night writes a page
in front of them (`package-<date>.md`, LA-C087): **at most five** items, the findings that crossed a
line ranked by the runs, attempts or records one change would take away in this window — biggest first,
the threshold code breaking a tie, which is the whole rule and it is printed on the page. The number is
a count the night measured, never an estimate of hours; a finding that saves nothing does not fire and
does not appear. Each item is one paragraph with four parts: `Measured` (the number the threshold line
read), `Would save`, `Asks` (the change in a line) and `Check` — a predicate over the metric lines of a
later report, such as `M15 measured = agent records read` or `M12 unmeasured = 0`, so a human sees whether it worked by reading two
numbers rather than interpreting a sentence — plus the path of its `proposals/<slug>/` directory. The
page opens by stating that nothing here was applied and that the owner's core rules change only through
the coordinator, and that rule is not only stated but shaped: the page names no file it could change,
holds no diff, no path of the checkout, and no proposal of its own beyond the ones the night raised.
Findings ranked out of the page keep their full packages on disk and are listed in the report, which
points at the page; a night that crossed nothing writes a page that says so, with no items.

Byte-identical over the same input, because the tool reads no clock (`--date`, or the newest
timestamp in the records), reads no environment, sorts everything through `BTreeMap`/sorted vectors,
and never prints its own `--out` path. A package that a later night does not raise stays on disk and
is named in the report as stale — the nightly never deletes, which is the same rule that keeps it
from writing anywhere else.

## 6. What it never does

Never writes outside `--out`; never opens a repository path for writing; never calls a network
service; never runs another program; never reads an environment value. Each one is a test and a line
in the source gate: `tests/read_only.rs` (a manifest of the whole input world, by path, length and
mtime, before and after; and a run in which every file but the three records has been chmod-000,
whose output must be byte-identical to the normal one), `tests/no_leak.rs` (`CANARY` in every text
field of every fixture, and none of it in any output, on stdout or stderr), and
`tests/source_gate.rs`, which reads the crate's own `src/*.rs` — outside their test modules — and
refuses `env::var`, `SystemTime`/`Instant`, `process::Command`, `std::net::`, any write outside
`output.rs` and any read outside `input.rs`/`output.rs`. The gate is the part that catches the next
change that wants "just one little helper" from the environment.

## 7. How a proposal reaches a human

A run that raised something exits 1, which the unit maps to a good run (`SuccessExitStatus=0 1`) so
only a real failure notifies. The page is the delivery: `~/scratch/agent-lessons/package-<date>.md` is
the five things worth a minute each, `report-<date>.md` is the night behind them with every threshold
and every slug, and `proposals/<slug>/` is a self-contained thing to forward, quote in a brief, or
leave. The coordinator reads the page — that is the whole delivery mechanism; the nightly opens no
connection, sends nothing, and runs no other program to tell anyone.

Then, and only then, does anything change. A proposal is evidence for a decision and never the
decision: it names no diff, and a package whose text carried one would fail its own test. The owner's
core rules — `AGENTS.md`, `docs/agent-guidelines.md`, the gates in `crates/`, the units in `deploy/`
— change only through the coordinator, in a change of its own with a merge and a deploy behind it.
`proposal.md` says so in its "How this reaches a human" section, and `check.md` says what the next
night's numbers would have to do for the change to have been worth making.

## 8. Deploy

`deploy/lucina-agent-lessons.service` and `.timer` are carried, not installed: a user timer at 03:10
`Europe/Copenhagen`, `Persistent=true`, `Type=oneshot`, `Nice=19`, `IOSchedulingClass=idle`,
`CPUWeight=10`, `MemoryMax=256M`, `PrivateNetwork=yes`, `ProtectSystem=strict`,
`ProtectHome=read-only` and `ReadWritePaths` for `--out` alone — the sandbox drawn around the promise
in §6, so a build that broke the rule would meet `EROFS` instead of a passing test. Installing it is
the owner's call and is written out in the unit header.

## 9. What is not tested

The nightly has read a live corpus exactly once, on 2026-12-02 (1082 runs, nine proposals), and that
night is what LA-C087 was: the bookkeeping folders counted as broken runs, `T11` raised over records that
cannot carry a version, and nine packages where the coordinator had asked for one page. The `T11` of that
page — "0 of 330 daemon runs", ranked first — was wrong twice over: the 330 were lane runs, and no lane
run holds a guideline version, so the finding measured a field nothing in the night could have (see §3).
What the tool reads today, the fixture night of §4 crosses nine lines and pages five of them with `T11`
quiet.
Every behavioural test still runs on fixtures — reading the live stores from a test is not what this tool is
for — so `tests/fixtures/` holds `corpus` (the full night), `corpus-versioned` (a small one under the
floor, whose run records carry the version field under both spellings) and `corpus-lane-only` (a night of
lane runs alone). None of them is an agent record, which is what the `M15` line is for.
The schema knowledge in §1 comes from the code that writes it (`crates/lucina-agents/src/work.rs`,
`src/ids.rs`, `crates/lucina-agentd/src/manager/{work,ids}.rs`) and from the captured lane fixtures in
`crates/lucina-agents/tests/fixtures/lane/`, and the fixtures here are hand-written against both. What
that cannot prove: that a real `status.json` has no fourth layout generation this reader misses, that
real timestamps never arrive out of order, what the join in §1 does when both stores are populated
(the first live night had lane and no agentd state at all, so its `M1` line said so), which other
folder names `lane` will one day keep among its runs — any new `_`-prefixed directory is covered by the
rule, not by the ten names, and a directory that does not start with `_` and is not a run will be
reported as an unreadable one — and how many of the twelve thresholds a real fortnight crosses. The
first live nights are the test of §4 and of the ranking in §5, which is why §4 is printed in every
report and the ranking rule is printed on the page.
