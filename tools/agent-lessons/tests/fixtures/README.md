# The nightly's test corpus (LA-C085)

`corpus/` is one night's worth of records, written by hand in the shapes `lane` and `lucina-agentd`
actually write — `status.json` per lane run directory, `work/jobs.json` as agentd's run store,
`ids/ids.jsonl` as the id store. `corpus-versioned/` is a second, smaller one whose records carry a
`guidelines_hash` field under both spellings, so a version that arrives is named rather than dropped —
and is still not a coverage, because the version belongs to the agent records and this job reads none of
them (§"What it cannot say" in `docs/design/agent-lessons.md`).
`corpus-lane-only/` is a third: a night of lane runs and no agentd row at all, which is the shape
that must not raise the guideline proposal (LA-C087).

It is invented, like `crates/lucina-agents/tests/fixtures/lane/README.md` says of its own samples,
but the field names and both layout generations come from this repository: the older generation is
what the captured lane fixtures hold (`queued_at`, `dir`, `dirty_files`, `cooldowns`), the newer is
what a live `status.json` holds today (`created`, `updated`, `current.n`, `dirty_baseline`).

Nothing here is a real run and nothing here is a real sentence. Where a record would hold free text
— a note, a result excerpt, an attempt reason, a refusal snippet, a ledger title, a `spec.md` — the
field carries a `CANARY` marker instead, and `tests/no_leak.rs` fails if the word appears in any
output. `repo/` is a decoy that looks like the owner's checkout: it holds the owner's core rules,
the agent guidelines and a source file — the three things a proposal would have to edit to change
the system — and `tests/read_only.rs` checks all of them are untouched, byte for byte.

What is in `corpus/`:

| store | what it holds |
| --- | --- |
| `lane/` | 18 run directories: 16 with a readable `status.json`, `la-r116-rho` with none, `la-r117-sigma` with one that is not JSON — plus `_locks/` and `_probe/`, the two bookkeeping directories `lane` keeps among its runs, which are not runs and must not be counted as unreadable ones |
| `state/work/jobs.json` | 6 agentd rows — 4 of them the same runs `lane` describes, 2 (`la-r118-omicron`, `la-r119-direct`) that only agentd ever heard of |
| `state/work/la-r100-alpha/` | `spec.md`, `run.out`, `run.err`: text a run leaves behind, which the tool must never open |
| `state/ids/ids.jsonl` | 42 lines: 39 rows (`id`-shaped JSON), 1 line that is not JSON, 2 blank — of the 39, 35 are `run` rows, 4 are `change` rows, and one of the run rows is an annotation row |

The 16 readable lane runs are 15 inside the report's 14-day window (2026-11-17 to 2026-12-01) and
one, `la-r090-old`, from October outside it. `la-r109-kappa` carries a state neither store's schema
allows (`paused_by_hand`) and `la-r110-lambda` is still `running`.

`corpus-versioned/` holds four lane runs and three agentd rows for three of them, and no id store:
two lane records carry the version under each of the two spellings (`guidelines_hash`,
`guidelinesHash`), and the third is on the agentd row alone (`guidelinesHash`). Every one of those rows
is still a lane run, and a lane run has no version of its own — so `M15` names what was read and says it
is not a coverage. Four runs is under `MIN_RUNS`, so it raises nothing either way.

The numbers the tests assert are the numbers these files say. The shared ones — which thresholds fire,
which stay quiet, which packages get written — are listed in `tests/support/mod.rs`, so changing a
fixture means changing the expectation in one place.

