# corpus-versioned — a small corpus, for what the big one cannot show

Four lane runs, two of them carrying the guideline version of the rules the run
worked under (`guidelines_hash` in one spelling, `guidelinesHash` in the other).
That is what `M15` asks — *runs that saw guideline version X: x of y* — and the
live records of 2026-11-17 to 2026-12-01 hold no such field at all, so the big
corpus can only show the "not recorded" half of that metric.

Four things this corpus is for:

- **A version count that is not zero.** `M15` reads `2 of 4`, in both spellings,
  and names the version it counted.
- **Below the floor.** Four runs is under `MIN_RUNS` (5), so nothing is proposed:
  a corpus this small says nothing, and the tool must know it.
- **An empty agentd store.** `state/work/jobs.json` is `[]` and there is no
  `state/ids/` at all — a missing id store is a quiet empty, not an error.
- **Byte-identical reruns.** The determinism test runs the tool twice on this
  corpus and on the big one and compares every byte.

Times are the same 2026-11/12 week so the `--date 2026-12-01` used with it sits
inside the window. `note`, `reason`, `title` hold CANARY for the same reason they
do in `corpus/`.
