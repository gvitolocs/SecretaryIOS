# corpus-lane-only — a night of lane runs, and no daemon started any of them

Six `status.json` files, `state/work/jobs.json` an empty array, no `state/ids/` at all. Everything
ended clean and answered: one attempt, verify passed, nothing dirty, nothing empty, no refusal. So
the night has runs enough to speak (`MIN_RUNS` is 5) and nothing to complain about but the numbers
the records do not hold.

What it is for, after LA-C087:

- **No guideline version anywhere, and nobody to blame for it.** `M15` counts over the runs agentd
  knows, because only the daemon's row carries the version a worked from; a lane record carries none
  by design. With no agentd run in the window the coverage is `0 of 0`, the report says so and says
  why, and `T11` stays quiet — it does not raise a proposal about a field nothing in the night could
  have written. `corpus-versioned` is the same metric with the runs present.
- **The package, in its smallest shape.** One item, the one that fired: `numbers-the-records-do-not-hold`.
- **An agentd store that is empty rather than missing**: `[]` is a quiet night, not a broken one.

Times are the same 2026-11/12 week, so `--date 2026-12-01` sits inside the window. `note` and
`reason` hold CANARY for the same reason they do in the other corpora.
