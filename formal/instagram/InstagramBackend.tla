--------------------------- MODULE InstagramBackend ---------------------------
(***************************************************************************)
(* The Instagram backend (crates/secretary-instagram): one owner request   *)
(* and one detached background refresh sharing the per-key JSON flight     *)
(* lock (service.rs::fetch_shared) and the one API lane (upstream.rs       *)
(* ::api_call), the profile store's in-memory entry (store.rs::cached vs   *)
(* update_feed), the client's `d<offset>` paging across a refresh's        *)
(* front-prepend (feed_json vs merge_front), and the disk cache with its   *)
(* pins, its .part leftovers and its `full` flag (cache.rs).               *)
(*                                                                         *)
(* Pure TLA+ (no PlusCal), so TLC runs it directly. The model is one       *)
(* scenario in three phases, each phase an interleaving test of its own    *)
(* mechanism; when a phase ends its state is dropped, which keeps the      *)
(* state space in the hundreds of states:                                  *)
(*   "lane"  the owner request vs the low-priority refresh  (IGB-01/02/05) *)
(*   "feed"  the store entry vs a write vs client paging    (IGB-03/12)   *)
(*   "cache" downloads, pins, .part garbage and `full`      (IGB-06/08)   *)
(*                                                                         *)
(* .part and `full` have separate knobs (PartCleanOnAbort, StickyFullBug),  *)
(* so IGB-06 and IGB-08 are validated independently; see README-backend.md. *)
(***************************************************************************)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS OwnerWaitsOnLowFlight, LowYieldBounded, ClaimRaiiGuard, StoreDoubleChecked,
          StickyFullBug, PartCleanOnAbort, AnchoredCursor, MaxYield, MaxItems,
          PageSize, Cap, MaxDls

(* The whole state is one record: 7 lane fields, 10 feed fields, 9 cache
   fields. Declared here, above the operators that read it. *)
VARIABLES s
vars == <<s>>

\* ---- the small domains that bound the state space ----
Items == 1..MaxItems              \* feed item ids, and the media keys
Keys == Items
Tasks == {"req", "ref"}           \* the owner request task, the detached refresh
Stages == {"lane", "feed", "cache"}
OwnerP == {"idle", "blk", "gate", "snd", "ok"}
RefP == {"idle", "yld", "snd", "abs", "fin"}
DlP == {"idle", "down"}
\* The .part of the one cache key this model downloads: absent, in flight
\* (DlStart opens it, DlOk renames it away), or left behind by an abort.
PartP == {"none", "active", "orphan"}
BusyRef == {"yld", "snd", "abs"}  \* the refresh holds the flight lock (service.rs:717)
WaitReq == {"blk", "gate", "snd"} \* an owner request registered in users_waiting
DoneReq == {"idle", "ok"}
DoneRef == {"idle", "fin"}

\* ---- helpers (only Len and SubSeq are taken from Sequences) ----
Min2(a, b) == IF a < b THEN a ELSE b
SetOf(q) == { q[i] : i \in 1..Len(q) }
Prep(k, q) == [i \in 1..(Len(q) + 1) |-> IF i = 1 THEN k ELSE q[i - 1]]
IdxOf(q, x) == IF x \in SetOf(q) THEN CHOOSE i \in 1..Len(q) : q[i] = x ELSE 0
NoDup(q) == \A i \in 1..Len(q) : \A j \in 1..(i - 1) : q[i] # q[j]
\* Upstream::users_waiting (upstream.rs:121), held by an owner request across the
\* whole api_get (the RAII Pending guard, upstream.rs:182-189).
usersWaiting == IF s.req \in WaitReq THEN 1 ELSE 0
\* The JSON flight lock of the refresh's cache key (service.rs:713-717).
flightHeld == s.ref \in BusyRef
\* Bytes of an orphaned .part still on disk: counted in the total
\* (cache.rs:238), skipped by eviction (cache.rs:259), and never reclaimed -
\* the in-flight download's own .part is not garbage, it becomes the file.
garbage == IF s.part = "orphan" THEN 1 ELSE 0
\* cache.rs:272: `full` is what eviction could not get under the cap.
Over(m) == (Cardinality(m) + garbage) > Cap
\* cache.rs:253-271: everything that is pinned (or the profile store) stays.
Squeezed(m, p) == IF Over(m) THEN (m \cap p) ELSE m

Init ==
    s = [stage |-> "lane",
         req |-> "idle", ref |-> "idle", claimed |-> FALSE, api |-> {},
         yl |-> 0, aborted |-> FALSE,
         feed |-> <<>>, mem |-> 0, rdr |-> FALSE, got |-> {}, offs |-> 0,
         anch |-> 0, paged |-> FALSE, cbad |-> FALSE, mid |-> FALSE, race |-> FALSE,
         media |-> {}, pins |-> {}, part |-> "none", full |-> FALSE,
         dl |-> "idle", dls |-> 0, badEvict |-> FALSE, recovered |-> FALSE,
         abortClean |-> FALSE]

(* ---- phase "lane": the owner request and the detached refresh (IGB-01, IGB-02) ----
   fetch_cached serves the stale copy and spawns the refresh at Priority::Low
   (service.rs:679-687); the owner's own fetch_shared waits for the same key's
   flight lock (service.rs:713-717), while api_get_low refuses to send as long as
   an owner request is registered (upstream.rs:195-200). *)

ReqArrive ==
    /\ s.stage = "lane" /\ s.req = "idle"
    /\ s' = [s EXCEPT !.req = IF OwnerWaitsOnLowFlight /\ flightHeld THEN "blk" ELSE "gate"]

\* IGB-01 fixed: an owner request never queues behind the low-priority flight.
ReqUnblocked ==
    /\ s.stage = "lane" /\ s.req = "blk" /\ ~flightHeld
    /\ s' = [s EXCEPT !.req = "gate"]

\* The request reaches the API gate (upstream.rs:241): one caller at a time.
ReqSend ==
    /\ s.stage = "lane" /\ s.req = "gate" /\ s.api = {}
    /\ s' = [s EXCEPT !.req = "snd", !.api = @ \cup {"req"}]

ReqDone ==
    /\ s.stage = "lane" /\ s.req = "snd"
    /\ s' = [s EXCEPT !.req = "ok", !.api = @ \ {"req"}]

\* claim_refresh inserts the key in refreshes.0 (service.rs:847-856), and the
\* spawned task is what holds the flight lock.
ClaimRefresh ==
    /\ s.stage = "lane" /\ s.ref = "idle" /\ ~s.claimed
    /\ s' = [s EXCEPT !.ref = "yld", !.claimed = TRUE, !.yl = 0]

\* IGB-02: api_get_low sleeps 100 ms per turn while users_waiting > 0
\* (upstream.rs:196-198); with the knob off it has no exit but the owner leaving.
RefYield ==
    /\ s.stage = "lane" /\ s.ref = "yld" /\ usersWaiting > 0 /\ s.yl < MaxYield
    /\ s' = [s EXCEPT !.yl = @ + 1]

RefSend ==
    /\ s.stage = "lane" /\ s.ref = "yld" /\ s.api = {}
    /\ (usersWaiting = 0 \/ (LowYieldBounded /\ s.yl >= MaxYield))
    /\ s' = [s EXCEPT !.ref = "snd", !.api = @ \cup {"ref"}]

RefDone ==
    /\ s.stage = "lane" /\ s.ref = "snd"
    /\ s' = [s EXCEPT !.ref = "abs", !.api = @ \ {"ref"}]

\* The answer is folded into the store and refresh_done clears the key
\* (service.rs:863-866, 882).
RefAbsorb ==
    /\ s.stage = "lane" /\ s.ref = "abs"
    /\ s' = [s EXCEPT !.ref = "fin", !.claimed = FALSE]

\* IGB-05: the task is dropped (the owner navigated away, a stop). refresh_done
\* at service.rs:882 is skipped; with the guard it is a Drop impl instead.
RefCancel ==
    /\ s.stage = "lane" /\ s.ref \in BusyRef /\ ~s.aborted
    /\ s' = [s EXCEPT !.ref = "idle",
             !.claimed = IF ClaimRaiiGuard THEN FALSE ELSE @,
             !.aborted = TRUE,
             !.api = IF s.ref = "snd" THEN @ \ {"ref"} ELSE @]

LaneDone ==
    /\ s.stage = "lane" /\ ~s.claimed
    /\ s.req \in DoneReq /\ s.ref \in DoneRef
    /\ s' = [s EXCEPT !.stage = "feed", !.req = "idle", !.ref = "idle",
             !.api = {}, !.yl = 0, !.aborted = FALSE]

(* ---- phase "feed": the store's in-memory entry and the client's paging
   (IGB-03, IGB-12) ---- *)

\* Store::feed -> cached(): the map check drops its lock, then the disk copy is
\* loaded with nothing held (store.rs:191-194).
StoreRead ==
    /\ s.stage = "feed" /\ ~s.rdr /\ s.mem = 0
    /\ s' = [s EXCEPT !.rdr = TRUE]

\* IGB-03: the insert at store.rs:199 is unconditional; the fix re-checks under
\* the lock and keeps the entry a concurrent write put there.
StorePublish ==
    /\ s.stage = "feed" /\ s.rdr
    /\ s' = [s EXCEPT !.rdr = FALSE,
             !.mem = IF StoreDoubleChecked /\ s.mem # 0 THEN s.mem ELSE 0]

\* update_feed under the write lock: merge_front puts what is new in front
\* (store.rs:110-117, 238-249) - and that is the front-prepend a page in flight
\* has to survive (IGB-12).
StoreWrite(k) ==
    /\ s.stage = "feed" /\ k \in Items \ SetOf(s.feed)
    /\ s' = [s EXCEPT !.feed = Prep(k, @),
             !.mem = Len(s.feed) + 1,
             !.race = @ \/ s.rdr,
             !.mid = @ \/ (s.got # {} /\ ~s.paged)]

\* feed_json: where the page starts. The bug (IGB-12) is `d<offset>` (service.rs:86-88,
\* 588-602): merge_front did prepend (store.rs:110-117), so the same offset now names
\* another item. The fix anchors on the last id the client saw.
PageAt == IF AnchoredCursor /\ s.anch # 0 THEN IdxOf(s.feed, s.anch) ELSE s.offs
\* end = (start + DISK_PAGE).min(len), served at 1162-1164, 1218-1220, 1244-1246,
\* 1332-1334.
PageEn == Min2(PageAt + PageSize, Len(s.feed))
PageSeq == SubSeq(s.feed, PageAt + 1, PageEn)

Page ==
    /\ s.stage = "feed" /\ ~s.paged
    /\ s' = [s EXCEPT !.got = @ \cup SetOf(PageSeq),
             !.offs = PageEn,
             !.anch = IF PageSeq # <<>> THEN PageSeq[Len(PageSeq)] ELSE @,
             !.paged = (PageEn >= Len(s.feed)),
             !.cbad = @ \/ (\E i \in 1..Len(PageSeq) : PageSeq[i] \in s.got)]

FeedDone ==
    /\ s.stage = "feed" /\ ~s.rdr
    /\ s' = [s EXCEPT !.stage = "cache", !.feed = <<>>, !.mem = 0, !.rdr = FALSE,
             !.got = {}, !.offs = 0, !.anch = 0, !.paged = FALSE,
             !.cbad = FALSE, !.mid = FALSE, !.race = FALSE]

(* ---- phase "cache": downloads, pins, .part leftovers, `full` (IGB-06, IGB-08) ---- *)

\* DiskCache::pin / pin_kept_media (cache.rs:122-128, service.rs:1669-1690).
WatchOn ==
    /\ s.stage = "cache"
    /\ \E k \in Keys \ s.pins : s' = [s EXCEPT !.pins = s.pins \cup {k}]

\* IGB-08: set_pinned after an unwatch (cache.rs:118-120) never re-runs
\* eviction, so `full` stays set although the bytes are free again; the fix
\* recomputes it when the pins shrink.
LetGo ==
    /\ s.stage = "cache" /\ s.pins # {}
    /\ \E k \in s.pins :
         LET p1 == s.pins \ {k}
             m1 == IF StickyFullBug THEN s.media ELSE Squeezed(s.media, p1)
         IN s' = [s EXCEPT !.pins = p1,
                  !.media = m1,
                  !.full = IF StickyFullBug THEN @ ELSE Over(m1),
                  !.recovered = @ \/ (s.full /\ ~Over(m1)),
                  !.badEvict = @ \/ (garbage > 0 /\ m1 # s.media)]

\* mirror_tick gives way while the cache is full (service.rs:1567-1569), so a
\* write - the only thing that runs eviction (cache.rs:226-231) - cannot happen.
\* The download opens its .part on disk (cache.rs:210-215).
DlStart ==
    /\ s.stage = "cache" /\ s.dl = "idle" /\ ~s.full /\ s.dls < MaxDls
    /\ s' = [s EXCEPT !.dl = "down", !.dls = @ + 1,
             !.part = IF s.part = "orphan" THEN @ ELSE "active"]

\* IGB-06: media_to_file's remove_file (upstream.rs:331-338) is what deletes the
\* .part; it is only awaited, so dropping the download's future leaves the file
\* on disk (cache.rs:143-151) unless the abort cleans up (PartCleanOnAbort).
DlAbort ==
    /\ s.stage = "cache" /\ s.dl = "down"
    /\ s' = [s EXCEPT !.dl = "idle",
             !.part = IF s.part = "orphan" THEN "orphan"
                      ELSE IF PartCleanOnAbort THEN "none" ELSE "orphan",
             !.abortClean = @ \/ (s.part = "active" /\ PartCleanOnAbort)]

\* commit_media renames the .part onto the final path -> account ->
\* evict_if_needed (cache.rs:218-231, 234-283).
DlOk(k) ==
    /\ s.stage = "cache" /\ s.dl = "down" /\ k \in Keys \ s.media
    /\ LET m1 == Squeezed(s.media \cup {k}, s.pins)
       IN s' = [s EXCEPT !.dl = "idle",
                !.media = m1,
                !.part = IF s.part = "orphan" THEN @ ELSE "none",
                !.full = Over(m1),
                !.badEvict = @ \/ (garbage > 0 /\ m1 # (s.media \cup {k}))]

Next ==
    \/ ReqArrive \/ ReqUnblocked \/ ReqSend \/ ReqDone
    \/ ClaimRefresh \/ RefYield \/ RefSend \/ RefDone \/ RefAbsorb \/ RefCancel
    \/ LaneDone
    \/ StoreRead \/ StorePublish \/ Page \/ FeedDone
    \/ \E k \in Items \ SetOf(s.feed) : StoreWrite(k)
    \/ WatchOn \/ LetGo \/ DlStart \/ DlAbort
    \/ \E k \in Keys \ s.media : DlOk(k)

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

(* ---- safety ---- *)
TypeOK ==
    /\ s.stage \in Stages
    /\ s.req \in OwnerP /\ s.ref \in RefP
    /\ s.claimed \in BOOLEAN /\ s.aborted \in BOOLEAN
    /\ s.api \in SUBSET Tasks /\ s.yl \in 0..MaxYield
    /\ Len(s.feed) <= MaxItems /\ NoDup(s.feed)
    /\ \A i \in 1..Len(s.feed) : s.feed[i] \in Items
    /\ s.mem \in 0..MaxItems /\ s.rdr \in BOOLEAN
    /\ s.got \in SUBSET Items /\ s.offs \in 0..MaxItems /\ s.anch \in 0..MaxItems
    /\ s.paged \in BOOLEAN /\ s.cbad \in BOOLEAN /\ s.mid \in BOOLEAN
    /\ s.race \in BOOLEAN
    /\ s.media \in SUBSET Keys /\ s.pins \in SUBSET Keys
    /\ s.part \in PartP /\ s.full \in BOOLEAN
    /\ s.dl \in DlP /\ s.dls \in 0..MaxDls
    /\ s.badEvict \in BOOLEAN /\ s.recovered \in BOOLEAN
    /\ s.abortClean \in BOOLEAN

\* The api_gate mutex is held for a whole request: one call on the lane at a
\* time (upstream.rs:113-115, 241).
OneApiInFlight == Cardinality(s.api) <= 1

\* IGB-01: the owner must not sit on a flight that the warmer is holding open.
\* In the fixed model this is structural - OwnerWaitsOnLowFlight = FALSE keeps the
\* request out of "blk" - so the property below, not this invariant, is the real
\* check; the two starvation cfgs show neither is vacuous.
OwnerNotStuckBehindLow == ~(s.req = "blk" /\ s.ref = "yld")

\* IGB-05: no task left, but the key still marked as refreshing.
NoGhostClaim == ~(s.ref = "idle" /\ s.claimed)

\* IGB-03: the entry never goes back to an older write.
StoreMonotone == s.mem = Len(s.feed)

\* IGB-12: a page never re-shows (nor steps over) an item across a prepend.
NoCursorSkipOnRefresh == ~s.cbad

\* IGB-06: an orphaned .part's bytes must not push a real file out of the cache.
\* Not vacuous: every download really does create a .part (NeverPartCreated), and
\* with PartCleanOnAbort = FALSE the leftover does force such an eviction.
NoPartEvictsGoodMedia == ~s.badEvict

(* ---- liveness (the starvation findings) ---- *)

\* IGB-01/IGB-02: a request that is on its way is answered. This is the check that
\* carries IGB-01 in the fixed model, where OwnerNotStuckBehindLow holds by
\* construction; the liveness cfg shows it fails when the queueing is put back.
OwnerEventuallyServed ==
    []((s.req \in WaitReq) => <>(s.req = "ok"))

\* IGB-02/IGB-05: a claimed refresh does not keep the key forever.
RefreshEventuallyCompletes == [](s.claimed => <> ~(s.claimed))

\* IGB-08: a full cache that has room again says so.
FullEventuallyClears == [](s.full => <> ~(s.full))

(* ---- witnesses (MUST FAIL: the interesting states are reached) ---- *)
NeverContended == ~(s.req # "idle" /\ s.ref # "idle")
NeverAbortedRefresh == ~s.aborted
NeverConcurrentStoreReadWrite == ~s.race
NeverFullRecovered == ~s.recovered
\* witness: a download really creates its .part (MUST FAIL in the fixed cfgs)
NeverPartCreated == s.part = "none"
\* witness: a download really creates its .part and an abort really removes it
NeverCleanAbort == ~s.abortClean
NeverRefreshDuringPaging == ~s.mid
=============================================================================
