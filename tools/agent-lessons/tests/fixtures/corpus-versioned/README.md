# corpus-versioned — a small corpus, for what the big one cannot show

Four lane runs and three agentd rows. Two lane records carry a `guidelines_hash` field (in one spelling,
and in `guidelinesHash` in the other) and their rows join them; the third value is on an agentd row alone.
None of them is an agent record: a row of `work/jobs.json` is a lane run, and the version an agent worked
from lives on the record the daemon starts for that agent, which this job does not open. So the field is
read and named, and `M15` still says *not measured* — that is the whole point of this corpus.

Four things this corpus is for:

- **A version read off a record, and still not a coverage.** `M15` names each hash and how many records it
  was read off, in the same line that says the coverage is not measured; `corpus-lane-only`, a night with
  no such field anywhere, says the same thing with nothing to name.
- **Below the floor.** Four runs is under `MIN_RUNS` (5), so nothing is proposed:
  a corpus this small says nothing, and the tool must know it.
- **A store with no id ledger.** `state/ids/` is absent — a missing id store is a quiet empty, not
  an error.
- **Byte-identical reruns.** The determinism test runs the tool twice on this
  corpus and on the big one and compares every byte.

Times are the same 2026-11/12 week so the `--date 2026-12-01` used with it sits
inside the window. `note`, `reason`, `title` hold CANARY for the same reason they
do in `corpus/`.
