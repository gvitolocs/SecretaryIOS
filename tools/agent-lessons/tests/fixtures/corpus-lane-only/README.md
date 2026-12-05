# corpus-lane-only — a night of lane runs, and no agentd row among them

Six `status.json` files, `state/work/jobs.json` an empty array, no `state/ids/` at all. Everything
ended clean and answered: one attempt, verify passed, nothing dirty, nothing empty, no refusal. So
the night has runs enough to speak (`MIN_RUNS` is 5) and nothing to complain about but the numbers
the records do not hold.

What it is for, after LA-C087:

- **No guideline version anywhere, and nobody to blame for it.** The version an agent worked from is on
  the agent records, and this job reads no agent records — a night of lane runs is not a night whose
  runs lost their version. `M15` says *not measured* and says what it waits for, and `T11` stays quiet
  on this corpus and on every other one until agent records are read. `corpus-versioned` is the same
  metric with a version field present on some records, where the line names it and still calls it a
  field rather than a coverage.
- **The package, in its smallest shape.** One item, the one that fired: `numbers-the-records-do-not-hold`.
- **An agentd store that is empty rather than missing**: `[]` is a quiet night, not a broken one.

Times are the same 2026-11/12 week, so `--date 2026-12-01` sits inside the window. `note` and
`reason` hold CANARY for the same reason they do in the other corpora.
