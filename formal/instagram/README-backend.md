# Instagram backend — TLC model (`InstagramBackend.tla`)

Models the concurrency of `crates/secretary-instagram` for the audit findings
**IGB-01 … IGB-12**: the owner request vs the detached low-priority refresh on the
JSON flight lock and the single API lane, the store's in-memory entry, the client's
`d<offset>` paging across a refresh, and the disk cache's pins / `.part` bytes / `full`.

One scenario in three phases (`s.stage`), each phase an interleaving test of its own
mechanism; a phase's state is dropped when it ends, so the graph stays small: every one of
the 16 configs explores under 700 distinct states (`fixed` explores 690 in <20 s), at
identical bounds `MaxYield = 2, MaxItems = 3, PageSize = 1, Cap = 2, MaxDls = 3`.

```
JAVA=java JAR=~/tools/tla/tla2tools.jar
(cd formal/instagram && "$JAVA" -XX:+UseParallelGC -cp "$JAR" tlc2.TLC \
    -config InstagramBackend_fixed.cfg -metadir /tmp/igb -workers auto InstagramBackend.tla)
```

## Knobs

One constant per finding, `TRUE`/`FALSE` = fix on/off. `PartCleanOnAbort` and
`StickyFullBug` are separate on purpose: IGB-06 (`.part` garbage) and IGB-08 (sticky
`full`) then fail in different configs, on their own.

| constant | fix on | the bug it re-enables | source |
| --- | --- | --- | --- |
| `OwnerWaitsOnLowFlight` | `FALSE` | `TRUE`: the owner parks on the flight lock the low refresh holds | service.rs:713-717 |
| `LowYieldBounded` | `TRUE` | `FALSE`: `api_get_low` yields without an exit but the owner leaving | upstream.rs:195-200 |
| `ClaimRaiiGuard` | `TRUE` | `FALSE`: a dropped task leaves the key claimed | service.rs:879-882 |
| `StoreDoubleChecked` | `TRUE` | `FALSE`: `cached()` inserts its disk copy without re-checking | store.rs:191-199 |
| `StickyFullBug` | `FALSE` | `TRUE`: shrinking the pins never re-runs eviction, `full` sticks | cache.rs:118-120, 272 |
| `PartCleanOnAbort` | `TRUE` | `FALSE`: a dropped download leaves its `.part` on disk | upstream.rs:331-338, cache.rs:143-151 |
| `AnchoredCursor` | `TRUE` | `FALSE`: the page cursor is `d<offset>`, which a prepend invalidates | service.rs:86-88, 586-602 |

`StickyFullBug` is `FALSE` in `..._part_eviction_bug.cfg` and `PartCleanOnAbort` is `TRUE`
in `..._sticky_full_bug.cfg`, so neither finding borrows the other's mechanism.

`s.part` is a three-valued field: `"none"` (no `.part`),
`"active"` (an in-flight download opened it, `DlStart`, cache.rs:210-215), `"orphan"`
(left behind by `DlAbort` with `PartCleanOnAbort = FALSE`). `DlOk` renames the `"active"`
one onto the final path. Only an `"orphan"` is `garbage`: eviction skips it
(cache.rs:259) while `Over` still counts its bytes (cache.rs:238).

## Exit codes

Line 1 of every `.cfg` says what TLC must do with it. Terminal states are by design
(the phases end), so `CHECK_DEADLOCK FALSE`. Not in `formal/run-gap-checks` (that runner
globs `delegate/` and `devices/` only); run the command above.

| first line | what TLC reports | exit |
| --- | --- | --- |
| `MUST PASS` | no violation | 0 |
| `MUST FAIL` | a **safety** invariant violated, with an error trace | 12 |
| `MUST FAIL LIVENESS` | a **temporal** violation (`<>` never satisfied), no safety one | 13 |

A liveness bug config therefore lists `INVARIANTS TypeOK` **only**: TLC stops at the first
violated invariant, so keeping the safety invariant that the same knob breaks (e.g.
`OwnerNotStuckBehindLow`) would report rc 12 and never reach the temporal violation. That
is why `OwnerEventuallyServed` and `RefreshEventuallyCompletes` have a dedicated
`*_liveness_bug.cfg` next to their safety config.

## Configurations

| cfg | verdict | knob that is off | finding | source |
| --- | --- | --- | --- | --- |
| `InstagramBackend_fixed.cfg` | MUST PASS (rc 0) | none (all seven fixes on) | — | all of the below |
| `InstagramBackend_owner_starvation_bug.cfg` | MUST FAIL (rc 12), `OwnerNotStuckBehindLow` | `OwnerWaitsOnLowFlight=TRUE`, `LowYieldBounded=FALSE` | IGB-01, IGB-02 | service.rs:679-687, 713-717; upstream.rs:121, 182-189, 195-200 |
| `InstagramBackend_owner_starvation_liveness_bug.cfg` | MUST FAIL LIVENESS (rc 13), `OwnerEventuallyServed`; `INVARIANTS TypeOK` only | same two knobs | IGB-01, IGB-02 | as above |
| `InstagramBackend_claim_leak_bug.cfg` | MUST FAIL (rc 12), `NoGhostClaim` | `ClaimRaiiGuard=FALSE` | IGB-05 | service.rs:847-856, 863-866, 879-882 |
| `InstagramBackend_claim_leak_liveness_bug.cfg` | MUST FAIL LIVENESS (rc 13), `RefreshEventuallyCompletes`; `INVARIANTS TypeOK` only | `ClaimRaiiGuard=FALSE` | IGB-05 | as above |
| `InstagramBackend_store_rollback_bug.cfg` | MUST FAIL (rc 12), `StoreMonotone` | `StoreDoubleChecked=FALSE` | IGB-03 | store.rs:191-194, 199 vs 238-249 |
| `InstagramBackend_sticky_full_bug.cfg` | MUST FAIL LIVENESS (rc 13), `FullEventuallyClears`; `INVARIANTS TypeOK` only | `StickyFullBug=TRUE` (`PartCleanOnAbort=TRUE`) | IGB-08 | cache.rs:118-120, 131-133, 226-231, 272-283; service.rs:1567-1569, 1669-1690 |
| `InstagramBackend_part_eviction_bug.cfg` | MUST FAIL (rc 12), `NoPartEvictsGoodMedia` | `PartCleanOnAbort=FALSE` (`StickyFullBug=FALSE`) | IGB-06 | cache.rs:210-215, 238, 253-271; upstream.rs:331-338 |
| `InstagramBackend_offset_cursor_bug.cfg` | MUST FAIL (rc 12), `NoCursorSkipOnRefresh` | `AnchoredCursor=FALSE` | IGB-12 | service.rs:45-46, 86-88, 586-602, 1162-1164, 1218-1220, 1244-1246, 1332-1334; store.rs:110-117 |
| `InstagramBackend_fixed_witness.cfg` | MUST FAIL (rc 12) | all fixes on | — | the seven situations below |

## Invariants (safety)

| invariant | what it rules out | source | finding |
| --- | --- | --- | --- |
| `TypeOK` | field domains (bounds) | — | — |
| `OneApiInFlight` | two calls on the API lane at once | upstream.rs:113-115, 241 | holds everywhere (control) |
| `OwnerNotStuckBehindLow` | owner parked on a flight the warmer holds open | service.rs:713-717 + upstream.rs:195-200 | IGB-01, IGB-02 |
| `NoGhostClaim` | key marked refreshing with no task behind it | service.rs:853 vs 863-866, 879-882 | IGB-05 |
| `StoreMonotone` | the store entry reverting to an older copy | store.rs:191-194, 199 vs 238-249 | IGB-03 |
| `NoCursorSkipOnRefresh` | a page re-showing an item after a prepend | service.rs:586-602 + store.rs:110-117 | IGB-12 |
| `NoPartEvictsGoodMedia` | a real file deleted for an orphan `.part`'s bytes | cache.rs:238, 259 + 210-215 | IGB-06 |

Read `OwnerNotStuckBehindLow` honestly: in the fixed model it holds **structurally**,
because `OwnerWaitsOnLowFlight = FALSE` means the state machine never enters `"blk"` - the
request bypasses the low-priority flight lock rather than waiting on it and being released.
`ReqUnblocked` is then dead code in the fixed run, so the invariant is a shape check, not a
concurrency proof. It only bites in `..._owner_starvation_bug.cfg`, where the knob is on and
it fails (rc 12). What the fixed model actually asserts about IGB-01 is the liveness
property `OwnerEventuallyServed`: it is in `InstagramBackend_fixed.cfg`'s `PROPERTIES`, and
`InstagramBackend_owner_starvation_liveness_bug.cfg` shows it genuinely fails when the
queueing is put back (rc 13).

`NoPartEvictsGoodMedia` is no longer vacuous through `s.part` never being set: `DlStart`
really does open a `.part` in the fixed model as well (witnesses `NeverPartCreated` and
`NeverCleanAbort`), and with `PartCleanOnAbort = FALSE` the leftover really does make an
eviction delete a file it should have kept (`..._part_eviction_bug.cfg`, rc 12, with
`StickyFullBug = FALSE` so IGB-08 is not part of it). What the fixed model leans on is that
only an `"orphan"` counts as `garbage` - an in-flight `.part` becomes the committed file, so
its bytes are not wasted - and `PartCleanOnAbort = TRUE` is precisely what stops an orphan
from existing. That is the fix being asserted, not a modelling trick; the statement is still
one-directional (with the knob on, `badEvict` has no way to fire), which is exactly why the
separate knob and the witness configs are needed to make IGB-06 testable at all.

## Liveness (`Spec == Init /\ [][Next]_vars /\ WF_vars(Next)`)

| property | statement | source | finding | shown to bite in |
| --- | --- | --- | --- | --- |
| `OwnerEventuallyServed` | `[](req waiting => <>req answered)` | service.rs:679-687; upstream.rs:182-189, 195-200 | IGB-01, IGB-02 | `..._owner_starvation_liveness_bug.cfg` (rc 13) |
| `RefreshEventuallyCompletes` | `[](claimed => <>~claimed)` | service.rs:847-856, 882 | IGB-02, IGB-05 | `..._claim_leak_liveness_bug.cfg` (rc 13) |
| `FullEventuallyClears` | `[](full => <>~full)` | cache.rs:118-120, 234-283; service.rs:1567-1569 | IGB-08 | `..._sticky_full_bug.cfg` (rc 13) |

All three are also in `InstagramBackend_fixed.cfg` (`PROPERTIES`), where they must hold.

## Witnesses (`Never…` invariants; each MUST FAIL = the state is reached)

| witness cfg | formula | the situation it proves reachable | source |
| --- | --- | --- | --- |
| `..._witness_contended.cfg` | `NeverContended` | owner request and low refresh in flight together | service.rs:685, 717 |
| `..._witness_aborted_refresh.cfg` | `NeverAbortedRefresh` | a refresh task dropped while it holds the claim | service.rs:879-882 |
| `..._witness_store_race.cfg` | `NeverConcurrentStoreReadWrite` | a write lands between `cached()`'s map check and its insert | store.rs:191-199 vs 238-249 |
| `..._witness_full_recovered.cfg` | `NeverFullRecovered` | the cache is full, the pins shrink, `full` clears | cache.rs:118-120, 234-283 |
| `..._witness_part_abort.cfg` | `NeverCleanAbort`, `NeverPartCreated` | a download opens its `.part` and an abort deletes it (the `PartCleanOnAbort` path is taken); the first formula already implies the second | cache.rs:210-215; upstream.rs:331-338 |
| `..._witness_paging.cfg` | `NeverRefreshDuringPaging` | `merge_front` prepends while a page is in flight | store.rs:110-117 + service.rs:586-602 |
| `InstagramBackend_fixed_witness.cfg` | all seven listed | one of them is certainly reached; each formula has its own config for the rest | — |

TLC stops at the first violated invariant, so a config that lists several only proves that
*one* of them is reached; the single-formula configs are what pin each situation down (the
two `.part` witnesses share a config because `NeverCleanAbort` implies `NeverPartCreated`).

## Modeling scope & limitations

* **Phase splitting.** The three stages are separate interleaving tests: `LaneDone` and
  `FeedDone` reset the phase's state, so nothing is asserted *across* a boundary (e.g. that
  an eviction happens while the client is still paging). What is checked is the internal
  race of each mechanism, not a composition of the three.
* **Single episode.** `ReqArrive` needs `req = "idle"` and nothing returns it to `"idle"`
  inside the phase, so there is exactly one owner request per run; `RefCancel` needs
  `~aborted`, so the refresh can be dropped at most once (the starvation trace uses exactly
  that: claim, drop, claim again, then the owner parks). Downloads are one at a time (`dl` is
  a two-valued program counter) and `MaxDls` caps how many may start, so at most one `.part`
  is tracked at a time - and that is a representational limit, not a proved property: the
  single three-valued field `s.part` collapses an orphan and a concurrent in-flight `.part`
  into one slot (an orphan survives `DlStart`), so the two cannot be told apart even in
  principle, and `garbage` counts an orphan as a single unit of bytes. Nothing here says
  anything about repeated epochs, several concurrent downloads, or an orphan `.part`
  alongside an in-flight one.
* **`NoCursorSkipOnRefresh` covers re-shown items only.** `cbad` records a page serving an
  id it already served, which is what `merge_front`'s front-prepend does to a `d<offset>`
  cursor. Feed *expiry* (items falling off the tail, so a page skips ahead and an item is
  never shown) is not modelled - the model's feed only grows. The name of the invariant and
  the wording in the config comment ("and, for an expiry, drop out") are stronger than the
  check.
* **Eviction is an approximation.** `Squeezed` drops everything unpinned in one step rather
  than deleting the oldest file until under the cap, so the *order* IGB-06 depends on is
  abstracted away; what is kept is "the orphan's bytes are counted, its file is not
  selectable".
* **Fairness is coarse.** `WF_vars(Next)` only rules out stuttering forever while `Next` is
  enabled; it does not force any *particular* action. Every liveness result therefore leans on
  the bug state having no other enabled step (the starvation and claim-leak states are
  terminal, the sticky-`full` one loops on `WatchOn`/`LetGo` only). It stands in for the tokio
  scheduler, the `api_gate` mutex and the 100 ms sleep, none of which have real timing here.
* **Bounds.** `MaxYield`, `MaxItems`, `Cap`, `MaxDls` are finite on purpose; the findings are
  reproduced at the smallest bound that shows them, and no result generalises to a longer
  yield loop or a bigger cache.
* TLC proves the model, not `crates/secretary-instagram`; the line references are the bridge.

## Not modelled

IGB-04, IGB-07, IGB-09, IGB-10 and IGB-11 are not interleavings of shared state, so this
model says nothing about them; they stay with the Rust tests in `crates/secretary-instagram`.
