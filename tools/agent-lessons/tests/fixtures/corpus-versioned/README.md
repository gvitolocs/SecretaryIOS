# corpus-versioned — a small corpus, for what the big one cannot show

Four lane runs and three agentd rows. Two lane records carry the guideline version of the rules the
run worked under (`guidelines_hash` in one spelling, `guidelinesHash` in the other) and their rows
join them; the third version is on the agentd row alone, which is where a live version comes from —
`lane` writes no version field. That is what `M15` asks — *runs that saw guideline version X: x of y*
— counted over the runs agentd knows (LA-C087); the live records of the big corpus hold no such
field, so that one shows the "not recorded" half.

Four things this corpus is for:

- **A version count that is not zero.** `M15` reads `3 of 3` over the daemon's runs, takes the
  version from both spellings of both stores, and names the versions it counted. `corpus-lane-only`
  is the same metric with no daemon run in the night, where it reads `0 of 0` and raises nothing.
- **Below the floor.** Four runs is under `MIN_RUNS` (5), so nothing is proposed:
  a corpus this small says nothing, and the tool must know it.
- **A store with no id ledger.** `state/ids/` is absent — a missing id store is a quiet empty, not
  an error.
- **Byte-identical reruns.** The determinism test runs the tool twice on this
  corpus and on the big one and compares every byte.

Times are the same 2026-11/12 week so the `--date 2026-12-01` used with it sits
inside the window. `note`, `reason`, `title` hold CANARY for the same reason they
do in `corpus/`.
