# Instagram backend — TLC model (`InstagramBackend.tla`)

Models the concurrency of `crates/secretary-instagram` for the audit findings
**IGB-01 … IGB-12**: the owner request vs the detached low-priority refresh on the
JSON flight lock and the single API lane, the store's in-memory entry, the client's
`d<offset>` paging across a refresh, and the disk cache's pins / `.part` bytes / `full`.

One scenario in three phases (`s.stage`), each phase an interleaving test of its own
mechanism; a phase's state is dropped when it ends, so the graph stays small
(few thousand states per config, all bounds identical):
`MaxYield = 2, MaxItems = 3, PageSize = 1, Cap = 2, MaxDls = 3`.

```
JAVA=java JAR=~/tools/tla/tla2tools.jar
(cd formal/instagram && "$JAVA" -XX:+UseParallelGC -cp "$JAR" tlc2.TLC \
    -config InstagramBackend_fixed.cfg -metadir /tmp/igb -workers auto InstagramBackend.tla)
```

Line 1 of every `.cfg` says what TLC must do with it: `MUST PASS` → rc 0,
`MUST FAIL` / `MUST FAIL LIVENESS` → rc 12 (witness passing = model too weak).
Terminal states are by design, so `CHECK_DEADLOCK FALSE`. Not in `formal/run-gap-checks`
(that runner globs `delegate/` and `devices/` only); run the command above.

## Configurations

| cfg | verdict | knob that is off | finding | source |
| --- | --- | --- | --- | --- |
| `InstagramBackend_fixed.cfg` | MUST PASS | none (all six fixes on) | — | all of the below |
| `InstagramBackend_owner_starvation_bug.cfg` | MUST FAIL (`OwnerNotStuckBehindLow`, then `OwnerEventuallyServed`) | `OwnerWaitsOnLowFlight=TRUE`, `LowYieldBounded=FALSE` | IGB-01, IGB-02 | service.rs:679-687, 713-717; upstream.rs:121, 182-189, 195-200 |
| `InstagramBackend_claim_leak_bug.cfg` | MUST FAIL (`NoGhostClaim`, then `RefreshEventuallyCompletes`) | `ClaimRaiiGuard=FALSE` | IGB-05 | service.rs:847-856, 863-866, 879-882 |
| `InstagramBackend_store_rollback_bug.cfg` | MUST FAIL (`StoreMonotone`) | `StoreDoubleChecked=FALSE` | IGB-03 | store.rs:191-194, 199 vs 238-249 |
| `InstagramBackend_sticky_full_bug.cfg` | MUST FAIL LIVENESS (`FullEventuallyClears`) | `StickyFullBug=TRUE` | IGB-08 | cache.rs:118-120, 131-133, 226-231, 272-283; service.rs:1567-1569, 1669-1690 |
| `InstagramBackend_part_eviction_bug.cfg` | MUST FAIL (`NoPartEvictsGoodMedia`) | `StickyFullBug=TRUE` (leftover `.part`) | IGB-06 | cache.rs:210-215, 238, 253-271; upstream.rs:331-338 |
| `InstagramBackend_offset_cursor_bug.cfg` | MUST FAIL (`NoCursorSkipOnRefresh`) | `AnchoredCursor=FALSE` | IGB-12 | service.rs:45-46, 86-88, 586-602, 1162-1164, 1218-1220, 1244-1246, 1332-1334; store.rs:110-117 |
| `InstagramBackend_fixed_witness.cfg` | MUST FAIL | all fixes on | — | the five situations below, one cfg each |

## Invariants (safety)

| invariant | what it rules out | source | finding |
| --- | --- | --- | --- |
| `TypeOK` | field domains (bounds) | — | — |
| `OneApiInFlight` | two calls on the API lane at once | upstream.rs:113-115, 241 | holds everywhere (control) |
| `OwnerNotStuckBehindLow` | owner parked on a flight the warmer holds open | service.rs:713-717 + upstream.rs:195-200 | IGB-01, IGB-02 |
| `NoGhostClaim` | key marked refreshing with no task behind it | service.rs:853 vs 863-866, 879-882 | IGB-05 |
| `StoreMonotone` | the store entry reverting to an older copy | store.rs:191-194, 199 vs 238-249 | IGB-03 |
| `NoCursorSkipOnRefresh` | a page re-showing (or stepping over) an item after a prepend | service.rs:586-602 + store.rs:110-117 | IGB-12 |
| `NoPartEvictsGoodMedia` | a real file deleted for a half-written `.part`'s bytes | cache.rs:238, 259 + 210-215 | IGB-06 |

## Liveness (`Spec == Init /\ [][Next]_vars /\ WF_vars(Next)`)

| property | statement | source | finding |
| --- | --- | --- | --- |
| `OwnerEventuallyServed` | `[](req waiting => <>req answered)` | service.rs:679-687; upstream.rs:182-189, 195-200 | IGB-01, IGB-02 |
| `RefreshEventuallyCompletes` | `[](claimed => <>~claimed)` | service.rs:847-856, 882 | IGB-02, IGB-05 |
| `FullEventuallyClears` | `[](full => <>~full)` | cache.rs:118-120, 234-283; service.rs:1567-1569 | IGB-08 |

## Witnesses (`Never…` invariants; each MUST FAIL = the state is reached)

| witness cfg | formula | the situation it proves reachable | source |
| --- | --- | --- | --- |
| `..._witness_contended.cfg` | `NeverContended` | owner request and low refresh in flight together | service.rs:685, 717 |
| `..._witness_aborted_refresh.cfg` | `NeverAbortedRefresh` | a refresh task dropped while it holds the claim | service.rs:879-882 |
| `..._witness_store_race.cfg` | `NeverConcurrentStoreReadWrite` | a write lands between `cached()`'s map check and its insert | store.rs:191-199 vs 238-249 |
| `..._witness_full_recovered.cfg` | `NeverFullRecovered` | the cache is full, the pins shrink, `full` clears | cache.rs:118-120, 234-283 |
| `..._witness_paging.cfg` | `NeverRefreshDuringPaging` | `merge_front` prepends while a page is in flight | store.rs:110-117 + service.rs:586-602 |
| `InstagramBackend_fixed_witness.cfg` | all five at once | none of the checks above is vacuous | — |

## Not modelled

IGB-04, IGB-07, IGB-09, IGB-10 and IGB-11 are not interleavings of shared state, so this
model says nothing about them; they stay with the Rust tests in `crates/secretary-instagram`.
