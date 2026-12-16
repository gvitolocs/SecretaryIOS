----------------------------- MODULE InstagramClient -----------------------------
(***************************************************************************)
(* Lucina Instagram clients: the five overlap / race / starvation mechanisms *)
(* shared by the Web app (web/src/views/Instagram.tsx, lib/instagramImages.ts, *)
(* state/instagramBadge.ts, components/InstagramViewer.tsx, lib/swr.ts) and  *)
(* iOS (Features/Instagram/InstagramStore.swift, InstagramScreen.swift,      *)
(* InstagramViewer.swift, Shared/SignedImage.swift). One account, one grid,  *)
(* one tab: a badge poll and a watch poll race the owner's POST /opened and  *)
(* changeWatch over one shared request seq; a cancelled tab load can strand  *)
(* the tab; a background refresh poll can overwrite a newer profile or drop  *)
(* appended page-2 items; signed images retry under persistent 503/410; and  *)
(* the viewer opens on a grid position.                                       *)
(*                                                                          *)
(* The boolean constants are the audit fix knobs (FALSE = the buggy code     *)
(* today, TRUE = fixed):                                                     *)
(*   BadgeSeqGuarded        - badge/watch responses carry the seq they were  *)
(*                            issued with; once POST /opened or changeWatch   *)
(*                            advanced the seq, stale responses are dropped   *)
(*                            (IGW-04, IGI-01, IGI-02).                       *)
(*   CancelReleasesLoadLock - a cancelled load releases loading[tab], so the  *)
(*                            re-opened tab loads instead of staying stranded *)
(*                            empty (IGI-03).                                 *)
(*   PollRespectsOrdinal    - the background refresh poll carries its         *)
(*                            generation; a stale response never overwrites a *)
(*                            newer profile generation; a same-generation     *)
(*                            refresh merges (mergeFirstPage) instead of      *)
(*                            clobbering the appended page-2 items            *)
(*                            (IGW-02, IGW-03, IGI-05).                       *)
(*   ResignBoundedAndCapped - image re-sign retries are capped at MaxRetries  *)
(*                            and land in a terminal "failed" state under     *)
(*                            persistent 503/410 (IGW-05, IGI-08).            *)
(*   ViewerKeyAnchored      - the viewer selection is anchored on the opened  *)
(*                            item's key and re-clamped on prepend/prune; a   *)
(*                            bare positional index shifts or goes out of     *)
(*                            range (IGW-06, IGI-05).                         *)
(*                                                                          *)
(* Bounded domains: the two largest runs still check in seconds - fixed      *)
(* 141,561 distinct states, resign_storm_bug 212,121; all 12 cfgs in ~2 min. *)
(* See README-client.md for the per-finding file:line citations.             *)
(***************************************************************************)
EXTENDS Integers, FiniteSets, Sequences

CONSTANTS BadgeSeqGuarded, CancelReleasesLoadLock, PollRespectsOrdinal,
          ResignBoundedAndCapped, ViewerKeyAnchored, MaxRetries

(***************************************************************************)
(* Bounds. One shared issue counter (seq) for the badge and the watch poll:  *)
(* a race (poll + opened, or poll + toggle) fits in two issues. MaxCancels   *)
(* bounds the user's cancels so the cancel/re-open cycle cannot run forever  *)
(* and the tab liveness property is provable. TryCap bounds the retry counter *)
(* in unbounded (buggy) mode so the state space stays finite. ImgKeys is one *)
(* representative image key: the per-key imgSt/tries are independent and      *)
(* symmetric, so checking one image key checks them all.                      *)
(***************************************************************************)
MaxSeq == 2
MaxGen == 2          \* gen: 1 (initial) .. 2 (after ServerPost); greq.g = 0 means no poll in flight
MaxLen == 2
MaxCancels == 2
TryCap == MaxRetries + 1
Tabs == {1}
Keys == {1, 2}
ImgKeys == {1}       \* symmetry reduction: the per-key imgSt/tries are independent and symmetric, so one image key covers them all (the grid keeps Keys)
P1 == <<1>>          \* the first page, as a poll response carries it
NewKey == 2          \* the page-2 item: LoadMore appends it, a refresh prepends it

VARIABLES seq, badge, bapplied, breq, srvBadge, oooBadge,
          watch, watchIntent, wapplied, wreq, srvWatch,
          tabState, live, cancelled, cancels,
          gen, items, greq, staleApplied, appendDropped, sameGenMerge,
          openedKey, viewerIdx, prepWhileViewer,
          imgSt, tries

bwv == <<seq, badge, bapplied, breq, srvBadge, oooBadge,
         watch, watchIntent, wapplied, wreq, srvWatch>>
tb == <<tabState, live, cancelled, cancels>>
gr == <<gen, items, greq, staleApplied, appendDropped, sameGenMerge>>
vw == <<openedKey, viewerIdx, prepWhileViewer>>
im == <<imgSt, tries>>
vars == <<bwv, tb, gr, vw, im>>

NoBadge == [s |-> 0, v |-> 0]
NoWatch == [s |-> 0, v |-> FALSE]
NoGrid == [g |-> 0, it |-> <<>>]

ElemOf(s, k) == \E i \in 1..Len(s) : s[i] = k
PosOf(s, k) == CHOOSE i \in 1..Len(s) : s[i] = k
RemoveAt(s, p) == SubSeq(s, 1, p - 1) \o SubSeq(s, p + 1, Len(s))

\* Grid keys are unique: this backs PosOf's CHOOSE (the key-anchored viewer
\* clamp) and keeps MergePage1 from duplicating an item.
NoDup(s) == \A i, j \in 1..Len(s) : i # j => s[i] # s[j]

ViewerOpen == openedKey # 0
GridReady == \E t \in Tabs : tabState[t] = "loaded"

\* The key-anchored fix: re-clamp the viewer onto the opened key whenever the
\* grid changes. With ViewerKeyAnchored = FALSE the index is left alone (the
\* positional bug); when the key is gone the viewer shows its missing state.
Reanchor(newItems) ==
    IF ViewerKeyAnchored /\ ViewerOpen
    THEN IF ElemOf(newItems, openedKey) THEN PosOf(newItems, openedKey) ELSE 0
    ELSE viewerIdx

Init ==
    /\ seq = 0
    /\ badge = 0 /\ bapplied = 0 /\ breq = NoBadge /\ srvBadge = 1 /\ oooBadge = FALSE
    /\ watch = FALSE /\ watchIntent = 0 /\ wapplied = 0 /\ wreq = NoWatch /\ srvWatch = FALSE
    /\ tabState = [t \in Tabs |-> "idle"] /\ live = [t \in Tabs |-> FALSE]
    /\ cancelled = [t \in Tabs |-> FALSE] /\ cancels = 0
    /\ gen = 1 /\ items = P1 /\ greq = NoGrid /\ staleApplied = FALSE
    /\ appendDropped = FALSE /\ sameGenMerge = FALSE
    /\ openedKey = 0 /\ viewerIdx = 0 /\ prepWhileViewer = FALSE
    /\ imgSt = [k \in ImgKeys |-> "idle"] /\ tries = [k \in ImgKeys |-> 0]

(***************************************************************************)
(* Badge / watch: GET /badges and GET /watch responses carry the seq issued   *)
(* with (breq.s, wreq.s). Opened and WatchToggle advance the shared seq and   *)
(* the applied seq (bapplied, watchIntent), so a response issued before them  *)
(* is stale. Guarded mode drops it (and records the out-of-order arrival in   *)
(* oooBadge); unguarded mode applies it over the newer state.                 *)
(***************************************************************************)

BadgePollStart ==
    /\ seq < MaxSeq /\ breq.s = 0 /\ srvBadge = 1
    /\ seq' = seq + 1
    /\ breq' = [s |-> seq + 1, v |-> srvBadge]
    /\ UNCHANGED <<badge, bapplied, srvBadge, oooBadge,
                   watch, watchIntent, wapplied, wreq, srvWatch, tb, gr, vw, im>>

BadgePollDrop ==
    /\ breq.s # 0 /\ BadgeSeqGuarded /\ breq.s < bapplied
    /\ breq' = NoBadge
    /\ oooBadge' = TRUE
    /\ UNCHANGED <<seq, badge, bapplied, srvBadge,
                   watch, watchIntent, wapplied, wreq, srvWatch, tb, gr, vw, im>>

BadgePollApply ==
    /\ breq.s # 0
    /\ ~(BadgeSeqGuarded /\ breq.s < bapplied)
    /\ badge' = breq.v
    /\ bapplied' = breq.s
    /\ breq' = NoBadge
    /\ UNCHANGED <<seq, srvBadge, oooBadge,
                   watch, watchIntent, wapplied, wreq, srvWatch, tb, gr, vw, im>>

\* POST /opened: the owner opens the account; the server clears and the client
\* zeroes its badge and registers its own seq, so the poll in flight is stale.
Opened ==
    /\ seq < MaxSeq /\ srvBadge = 1
    /\ seq' = seq + 1
    /\ badge' = 0
    /\ bapplied' = seq + 1
    /\ srvBadge' = 0
    /\ UNCHANGED <<breq, oooBadge, watch, watchIntent, wapplied, wreq, srvWatch, tb, gr, vw, im>>

\* A new server event after the clear: the badge may legitimately rise again.
SrvEvent ==
    /\ srvBadge = 0
    /\ srvBadge' = 1
    /\ UNCHANGED <<seq, badge, bapplied, breq, oooBadge,
                   watch, watchIntent, wapplied, wreq, srvWatch, tb, gr, vw, im>>

WatchPollStart ==
    /\ seq < MaxSeq /\ wreq.s = 0
    /\ seq' = seq + 1
    /\ wreq' = [s |-> seq + 1, v |-> srvWatch]
    /\ UNCHANGED <<badge, bapplied, breq, srvBadge, oooBadge,
                   watch, watchIntent, wapplied, srvWatch, tb, gr, vw, im>>

\* changeWatch: the owner toggles; the client and the server both flip, and the
\* intent seq is registered so the watchList poll in flight becomes stale.
WatchToggle ==
    /\ seq < MaxSeq
    /\ watch' = ~watch
    /\ srvWatch' = ~srvWatch
    /\ watchIntent' = seq + 1
    /\ seq' = seq + 1
    /\ UNCHANGED <<badge, bapplied, breq, srvBadge, oooBadge, wapplied, wreq, tb, gr, vw, im>>

WatchPollDrop ==
    /\ wreq.s # 0 /\ BadgeSeqGuarded /\ (wreq.s < watchIntent \/ wreq.s < wapplied)
    /\ wreq' = NoWatch
    /\ UNCHANGED <<seq, badge, bapplied, breq, srvBadge, oooBadge,
                   watch, watchIntent, wapplied, srvWatch, tb, gr, vw, im>>

WatchListApply ==
    /\ wreq.s # 0
    /\ ~(BadgeSeqGuarded /\ (wreq.s < watchIntent \/ wreq.s < wapplied))
    /\ watch' = wreq.v
    /\ wapplied' = wreq.s
    /\ wreq' = NoWatch
    /\ UNCHANGED <<seq, badge, bapplied, breq, srvBadge, oooBadge,
                   watchIntent, srvWatch, tb, gr, vw, im>>

(***************************************************************************)
(* Tabs: the load lock is tabState = "loading" with a fetch in flight (live). *)
(* Cancel while loading: the fixed code releases the lock (back to "idle");   *)
(* the buggy code leaves "loading" behind with no fetch in flight, so the     *)
(* re-open is dropped and the tab is stranded empty.                          *)
(***************************************************************************)

RequestTab(t) ==
    /\ t \in Tabs
    /\ tabState[t] = "idle"
    /\ tabState' = [tabState EXCEPT ![t] = "loading"]
    /\ live' = [live EXCEPT ![t] = TRUE]
    /\ UNCHANGED <<bwv, cancelled, cancels, gr, vw, im>>

TabDone(t) ==
    /\ t \in Tabs /\ live[t]
    /\ live' = [live EXCEPT ![t] = FALSE]
    /\ tabState' = [tabState EXCEPT ![t] = "loaded"]
    /\ UNCHANGED <<bwv, cancelled, cancels, gr, vw, im>>

TabErr(t) ==
    /\ t \in Tabs /\ live[t]
    /\ live' = [live EXCEPT ![t] = FALSE]
    /\ tabState' = [tabState EXCEPT ![t] = "error"]
    /\ UNCHANGED <<bwv, cancelled, cancels, gr, vw, im>>

Cancel(t) ==
    /\ t \in Tabs
    /\ tabState[t] = "loading" /\ live[t] /\ cancels < MaxCancels
    /\ cancels' = cancels + 1
    /\ live' = [live EXCEPT ![t] = FALSE]
    /\ cancelled' = [cancelled EXCEPT ![t] = TRUE]
    /\ tabState' = [tabState EXCEPT ![t] = IF CancelReleasesLoadLock THEN "idle" ELSE "loading"]
    /\ UNCHANGED <<bwv, gr, vw, im>>

(***************************************************************************)
(* Grid / poll: the server advances its generation (ServerPost); the client   *)
(* appends the page-2 item (LoadMore). The background refresh poll carries    *)
(* its generation (greq.g); with PollRespectsOrdinal a stale response is      *)
(* dropped; a same-generation response merges (MergePage1, the web app's      *)
(* mergeFirstPage). Otherwise a response overwrites the grid and can lose the *)
(* appended item: staleApplied records the stale overwrite, appendDropped the *)
(* dropped append - even a same-generation clobber the ordinal guard alone    *)
(* would miss.                                                                *)
(***************************************************************************)

\* The fixed refresh path (the web app's mergeFirstPage, pageCache.ts:230): the
\* refreshed first page lands in the server's order while an appended page-2
\* item the response does not carry is kept.
MergePage1(resp, s) ==
    IF ElemOf(s, NewKey) /\ ~ElemOf(resp, NewKey)
    THEN Append(resp, NewKey)
    ELSE resp

ServerPost ==
    /\ GridReady /\ gen < MaxGen
    /\ gen' = gen + 1
    /\ UNCHANGED <<bwv, tb, items, greq, staleApplied, appendDropped, sameGenMerge, vw, im>>

LoadMore ==
    /\ GridReady /\ gen > 0
    /\ ~ElemOf(items, NewKey) /\ Len(items) < MaxLen
    /\ items' = Append(items, NewKey)
    /\ viewerIdx' = Reanchor(items')
    /\ UNCHANGED <<bwv, tb, gen, greq, staleApplied, appendDropped, sameGenMerge, openedKey, prepWhileViewer, im>>

\* The background refresh poll: issued at the current generation while the
\* server has not advanced yet, carrying the first page. Once in flight it
\* records greq.g = gen >= 1 (greq.g = 0 means none), so ServerPost makes it
\* stale and PollDrop / the stale PollApply both become enabled.
PollStart ==
    /\ GridReady /\ gen < MaxGen /\ greq.g = 0
    /\ greq' = [g |-> gen, it |-> P1]
    /\ UNCHANGED <<bwv, tb, gen, items, staleApplied, appendDropped, sameGenMerge, vw, im>>

PollDrop ==
    /\ greq.g # 0 /\ PollRespectsOrdinal /\ greq.g < gen
    /\ greq' = NoGrid
    /\ UNCHANGED <<bwv, tb, gen, items, staleApplied, appendDropped, sameGenMerge, vw, im>>

\* The refresh response lands. Fixed: the guard above already excludes a stale
\* response, and a same-generation response merges over the grid (MergePage1),
\* so the appended page-2 item survives. Buggy: the response replaces the grid
\* wholesale - even at greq.g = gen - and appendDropped records any page-2 item
\* it loses.
PollApply ==
    /\ greq.g # 0
    /\ ~(PollRespectsOrdinal /\ greq.g < gen)
    /\ items' = IF PollRespectsOrdinal
                THEN MergePage1(greq.it, items)
                ELSE greq.it
    /\ greq' = NoGrid
    /\ staleApplied' = (staleApplied \/ greq.g < gen)
    /\ appendDropped' = (appendDropped \/ (ElemOf(items, NewKey) /\ ~ElemOf(items', NewKey)))
    /\ sameGenMerge' = (sameGenMerge \/ (PollRespectsOrdinal /\ greq.g = gen /\ ElemOf(items, NewKey)))
    /\ viewerIdx' = Reanchor(items')
    /\ UNCHANGED <<bwv, tb, gen, openedKey, prepWhileViewer, im>>

\* A background refresh prepends the new item at the top of the grid.
Prepend ==
    /\ GridReady /\ ~ElemOf(items, NewKey) /\ Len(items) < MaxLen
    /\ items' = <<NewKey>> \o items
    /\ prepWhileViewer' = (prepWhileViewer \/ ViewerOpen)
    /\ viewerIdx' = Reanchor(items')
    /\ UNCHANGED <<bwv, tb, gen, greq, staleApplied, appendDropped, sameGenMerge, openedKey, im>>

Prune(p) ==
    /\ GridReady /\ Len(items) > 1 /\ p \in 1..Len(items)
    /\ items' = RemoveAt(items, p)
    /\ viewerIdx' = Reanchor(items')
    /\ UNCHANGED <<bwv, tb, gen, greq, staleApplied, appendDropped, sameGenMerge, openedKey, prepWhileViewer, im>>

\* The viewer opens on a grid position; the opened key is remembered.
OpenViewer(p) ==
    /\ GridReady /\ p \in 1..Len(items)
    /\ openedKey' = items[p]
    /\ viewerIdx' = p
    /\ UNCHANGED <<bwv, tb, gr, prepWhileViewer, im>>

(***************************************************************************)
(* Images: a signed image that fails (persistent 503/410) is asked again.     *)
(* A retry can also succeed (ImgLoad -> "loaded"). Capped mode: after        *)
(* MaxRetries tries it lands in the terminal "failed". Uncapped mode: it      *)
(* retries up to TryCap and never terminates. ImgLoad carries no fairness:    *)
(* under persistent failure the success never arrives, so the retry storm     *)
(* stays a fair behavior.                                                     *)
(***************************************************************************)

ImgStart(k) ==
    /\ GridReady /\ ElemOf(items, k) /\ imgSt[k] = "idle"
    /\ imgSt' = [imgSt EXCEPT ![k] = "retry"]
    /\ UNCHANGED <<bwv, tb, gr, vw, tries>>

ImgFail(k) ==
    /\ imgSt[k] = "retry" /\ tries[k] < TryCap
    /\ tries' = [tries EXCEPT ![k] = tries[k] + 1]
    /\ imgSt' = [imgSt EXCEPT ![k] = IF ResignBoundedAndCapped /\ tries[k] + 1 >= MaxRetries
                                     THEN "failed" ELSE "retry"]
    /\ UNCHANGED <<bwv, tb, gr, vw>>

\* The re-sign succeeds and the picture loads: "loaded" is terminal, like
\* "failed". No fairness on this action (see Fairness).
ImgLoad(k) ==
    /\ imgSt[k] = "retry"
    /\ imgSt' = [imgSt EXCEPT ![k] = "loaded"]
    /\ UNCHANGED <<bwv, tb, gr, vw, tries>>

Next == BadgePollStart \/ BadgePollDrop \/ BadgePollApply \/ Opened \/ SrvEvent
        \/ WatchPollStart \/ WatchPollDrop \/ WatchListApply \/ WatchToggle
        \/ \E t \in Tabs : RequestTab(t) \/ TabDone(t) \/ TabErr(t) \/ Cancel(t)
        \/ ServerPost \/ LoadMore \/ PollStart \/ PollDrop \/ PollApply \/ Prepend
        \/ \E p \in 1..MaxLen : OpenViewer(p) \/ Prune(p)
        \/ \E k \in ImgKeys : ImgStart(k) \/ ImgFail(k) \/ ImgLoad(k)

Fairness ==
    /\ WF_vars(BadgePollStart) /\ WF_vars(BadgePollDrop) /\ WF_vars(BadgePollApply)
    /\ WF_vars(Opened) /\ WF_vars(SrvEvent)
    /\ WF_vars(WatchPollStart) /\ WF_vars(WatchPollDrop)
    /\ WF_vars(WatchListApply) /\ WF_vars(WatchToggle)
    /\ \A t \in Tabs : WF_vars(RequestTab(t)) /\ WF_vars(TabDone(t))
                       /\ WF_vars(TabErr(t)) /\ WF_vars(Cancel(t))
    /\ WF_vars(ServerPost) /\ WF_vars(LoadMore)
    /\ WF_vars(PollStart) /\ WF_vars(PollDrop) /\ WF_vars(PollApply)
    /\ WF_vars(Prepend)
    /\ \A p \in 1..MaxLen : WF_vars(OpenViewer(p)) /\ WF_vars(Prune(p))
    /\ \A k \in ImgKeys : WF_vars(ImgStart(k)) /\ WF_vars(ImgFail(k))
    \* No WF_vars(ImgLoad(k)): the success path is optional, so under persistent
    \* failure the uncapped retry storm stays a fair behavior.

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety.                                                                    *)
(***************************************************************************)

TypeOK ==
    /\ seq \in 0..MaxSeq
    /\ badge \in 0..1 /\ bapplied \in 0..MaxSeq
    /\ breq.s \in 0..MaxSeq /\ breq.v \in 0..1 /\ srvBadge \in 0..1
    /\ oooBadge \in BOOLEAN
    /\ watch \in BOOLEAN /\ watchIntent \in 0..MaxSeq /\ wapplied \in 0..MaxSeq
    /\ wreq.s \in 0..MaxSeq /\ wreq.v \in BOOLEAN /\ srvWatch \in BOOLEAN
    /\ tabState \in [Tabs -> {"idle", "loading", "loaded", "error"}]
    /\ live \in [Tabs -> BOOLEAN] /\ cancelled \in [Tabs -> BOOLEAN]
    /\ cancels \in 0..MaxCancels
    /\ gen \in 1..MaxGen
    /\ Len(items) <= MaxLen /\ \A i \in 1..Len(items) : items[i] \in Keys
    /\ NoDup(items)
    /\ greq.g \in 0..MaxGen /\ greq.it \in {<<>>, P1}
    /\ staleApplied \in BOOLEAN /\ appendDropped \in BOOLEAN /\ sameGenMerge \in BOOLEAN
    /\ openedKey \in Keys \cup {0} /\ viewerIdx \in 0..MaxLen
    /\ prepWhileViewer \in BOOLEAN
    /\ imgSt \in [ImgKeys -> {"idle", "retry", "loaded", "failed"}]
    /\ tries \in [ImgKeys -> 0..TryCap]

\* srvBadge = 0 means: opened cleared the badge and no new server event landed
\* since. A stale poll must never resurrect the badge in that window.
BadgeStaysCleared == srvBadge = 0 => badge = 0

\* srvWatch is the last watch intent; an older watchList response must never
\* revert the toggled value.
WatchMatchesLastIntent == watch = srvWatch

\* staleApplied is set when a poll response older than the current generation
\* overwrote the grid; appendDropped is set when a poll application lost an
\* appended page-2 item - including the same-generation clobber (PollApply
\* replacing the grid at greq.g = gen) that the ordinal guard alone misses.
NoStaleProfileOrAppendLoss == ~staleApplied /\ ~appendDropped

\* While the viewer is open on an item that is still in the grid, the index
\* must be in range and resolve to that same key. (The IF keeps TLC from ever
\* indexing the sequence out of range.)
ViewerTracksOpenedItem ==
    ~ViewerOpen \/ ~ElemOf(items, openedKey)
    \/ IF viewerIdx >= 1 /\ viewerIdx <= Len(items)
       THEN items[viewerIdx] = openedKey
       ELSE FALSE

ResignAttemptsBounded == ResignBoundedAndCapped => \A k \in ImgKeys : tries[k] <= MaxRetries

(***************************************************************************)
(* Liveness (checked under Spec's fairness).                                 *)
(***************************************************************************)

\* A requested tab is never stranded empty: once it leaves "idle" it eventually
\* reaches "loaded" or "error" - even across a cancel and a re-open.
TabEventuallyLoads ==
    \A t \in Tabs : [] (tabState[t] = "idle"
                        \/ <> (tabState[t] \in {"loaded", "error"}))

\* Under persistent 503/410 every started image eventually reaches "loaded" or
\* the terminal "failed" - no retry storm, no livelock.
ImageEventuallyTerminates ==
    \A k \in ImgKeys : [] (imgSt[k] = "idle"
                           \/ <> (imgSt[k] \in {"loaded", "failed"}))

(***************************************************************************)
(* Witnesses (cfgs that MUST FAIL: the interesting states are reached).      *)
(***************************************************************************)

\* An out-of-order badge poll really arrives after POST /opened (and, guarded,
\* is cleanly dropped).
NeverOutOfOrderBadge == ~oooBadge

\* This witness checks reachability of the cancel-and-re-open state; TabEventuallyLoads
\* in InstagramClient_fixed.cfg proves it loads again.
NeverCancelAndReopenTab == ~(\E t \in Tabs : cancelled[t] /\ tabState[t] = "loading" /\ live[t])

\* A refresh prepend really happens while the viewer is open (and, anchored,
\* the selection stays on the opened key).
NeverPrependDuringViewer == ~prepWhileViewer

\* Persistent failure really reaches the terminal "failed".
NeverResignTerminalFail == ~(\E k \in ImgKeys : imgSt[k] = "failed")

\* A same-generation refresh poll really applies over a grid that still holds
\* the appended page-2 item - the situation the ordinal guard alone misses;
\* fixed, MergePage1 keeps NewKey (fixed.cfg's NoStaleProfileOrAppendLoss
\* proves nothing was dropped).
NeverSameGenMerge == ~sameGenMerge
=============================================================================