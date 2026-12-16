# InstagramClient — TLA+ model of the Lucina Instagram clients (LS-C025 / LS-R064)

`InstagramClient.tla` models the five overlap / race / starvation mechanisms audited across the Web
client (`web/src/`) and the iOS client (`ios/Secretary/Features/Instagram/`). The boolean constants
are the fix knobs: `FALSE` = the buggy code today, `TRUE` = fixed. Domains are bounded on purpose
(one tab, seq `0..2`, gen `1..2`, grid items `1..2`, one representative image key, retries capped by
`MaxRetries`). Every cfg finishes in seconds: the two largest are `fixed` (141,561 distinct states)
and `resign_storm_bug` (212,121); all 12 cfgs complete in ~2 min via `verify-gate`.

Run a cfg with `java -cp tla2tools.jar TLC InstagramClient_fixed.cfg` from this directory.

## Fix knobs and findings

| Knob | FALSE (bug) | TRUE (fix) | Findings |
|---|---|---|---|
| `BadgeSeqGuarded` | overlapping `GET /badges` / `GET /watch` responses overwrite a newer `POST /opened` / `changeWatch` / `reset` | responses carry their issue seq; stale ones are dropped | IGW-04, IGI-01, IGI-02 |
| `CancelReleasesLoadLock` | a cancelled `load` keeps `loading[tab]` held; the re-opened tab load is dropped, tab stranded empty | cancel releases the lock; the re-open loads | IGI-03 |
| `PollRespectsOrdinal` | the background `refreshing` poll bypasses the generation guard and overwrites a newer profile / drops appended page-2 items — even at the same generation (`PollApply` replaces `items` wholesale) | stale poll responses are dropped by ordinal; a same-generation refresh merges the new first page over the grid (`mergeFirstPage`) instead of clobbering the appended items | IGW-02, IGW-03, IGI-05 |
| `ResignBoundedAndCapped` | unbounded image re-sign retry loop under 503/410 never reaches terminal `Failed` | attempts capped at `MaxRetries`, terminal `failed` | IGW-05, IGI-08 |
| `ViewerKeyAnchored` | positional viewer index shifts to the wrong item or out of range on prepend/prune | selection anchored on the item key, reactive clamp / missing state | IGW-06, IGI-05 |

## Cfgs

| Cfg | Expectation | Checks | Findings |
|---|---|---|---|
| `InstagramClient_fixed.cfg` | MUST PASS | all safety invariants + both liveness properties | all five mechanisms fixed |
| `InstagramClient_badge_watch_bug.cfg` | MUST FAIL | `BadgeStaysCleared` (a stale `GET /badges` response resurrects the badge `POST /opened` cleared) | IGW-04, IGI-01 |
| `InstagramClient_watch_lost_bug.cfg` | MUST FAIL | `WatchMatchesLastIntent` (a stale `GET /watch` response reverts the owner's `changeWatch` toggle; same constants, isolated invariant set so IGI-02 is proved on its own run) | IGI-02 |
| `InstagramClient_tab_starvation_bug.cfg` | MUST FAIL LIVENESS | `TabEventuallyLoads` | IGI-03 |
| `InstagramClient_poll_overwrite_bug.cfg` | MUST FAIL | `NoStaleProfileOrAppendLoss` (`staleApplied` or `appendDropped`) | IGW-02, IGW-03, IGI-05 |
| `InstagramClient_poll_merge_witness.cfg` | MUST FAIL | `NeverSameGenMerge` (a same-generation refresh really applies over the appended page-2 grid and merges instead of clobbering; `fixed.cfg`'s `NoStaleProfileOrAppendLoss` proves `NewKey` survives) | IGW-02, IGW-03, IGI-05 |
| `InstagramClient_resign_storm_bug.cfg` | MUST FAIL LIVENESS | `ImageEventuallyTerminates` | IGW-05, IGI-08 |
| `InstagramClient_viewer_shift_bug.cfg` | MUST FAIL | `ViewerTracksOpenedItem` | IGW-06, IGI-05 |
| `InstagramClient_ooo_badge_witness.cfg` | MUST FAIL | `NeverOutOfOrderBadge` (the stale poll really arrives and is dropped) | IGW-04, IGI-01 |
| `InstagramClient_cancel_reopen_witness.cfg` | MUST FAIL | `NeverCancelAndReopenTab` (the cancel + re-open / `RequestTab` state is really reached; the "eventually loads" half is proved by `fixed.cfg`'s `TabEventuallyLoads`) | IGI-03 |
| `InstagramClient_viewer_prepend_witness.cfg` | MUST FAIL | `NeverPrependDuringViewer` (prepend really happens under the open viewer, selection stays anchored) | IGW-06, IGI-05 |
| `InstagramClient_resign_fail_witness.cfg` | MUST FAIL | `NeverResignTerminalFail` (terminal `failed` really reached) | IGW-05, IGI-08 |

> **TLC stops at the first violated invariant**, so a bug cfg that must prove one specific finding
> keeps only that invariant in its set. That is why the badge findings (`BadgeStaysCleared`,
> IGW-04/IGI-01) and the watch finding (`WatchMatchesLastIntent`, IGI-02) now live in separate runs
> — `badge_watch_bug.cfg` vs `watch_lost_bug.cfg` — under the same `BadgeSeqGuarded = FALSE`
> constants, so TLC proves each independently rather than halting on the first one it reaches.

## Invariants, liveness properties, witnesses — code citations

| Model element | Meaning | Web citation | iOS citation | Findings |
|---|---|---|---|---|
| `BadgeStaysCleared` | a stale badge poll never resurrects the badge after `POST /opened` cleared it | `web/src/state/instagramBadge.ts:57-59` (`refreshInstagramBadges` applies `GET /badges` with no seq guard), `:73-76` (poll on start, every 2 min, and on focus — overlapping responses), `:43-46` (`apply` writes the signal + shell badge) | `ios/Secretary/Features/Instagram/InstagramStore.swift:130-134` (`refreshWatching` re-reads `badges`), `:157` (`api.opened(username)` result re-reads `badges`), `:118` (only `CancellationError` is ignored — a slow response still lands) | IGW-04, IGI-01 |
| `WatchMatchesLastIntent` | an older `watchList` response never reverts the owner's toggle | `web/src/state/instagramBadge.ts:19-21` (`refreshInstagramWatched` overwrites `watched`), `:65-67` (`resetInstagramBadges`), `:52-54` (`setInstagramBadges` after opening) | `InstagramStore.swift:229-235` (`watch`/`unwatch` mutate `watched`, then `api.badges()`), `:238-240` (`setWatchSettings` re-reads `watchList`) | IGI-02 |
| `NeverOutOfOrderBadge` | the out-of-order badge response really arrives after `POST /opened` and is cleanly dropped | `instagramBadge.ts:57-59` + `:73-76` (a poll in flight when the owner opens lands after the clear) | `InstagramStore.swift:157` (the `opened` answer races the concurrent `badges` read at `:133`) | IGW-04, IGI-01 |
| `TabEventuallyLoads` | a requested tab (even after cancel + re-open) never stays stranded empty | `web/src/lib/swr.ts:77-80` (`createEffect(on(key, ...))` + `onCleanup` bumping `generation` — the cancel/invalidate side), `:55-63` (`loading` set only while a copy is missing) | `InstagramStore.swift:101` (`loading: Set<String>`), `:182-185` (`guard !loading.contains(key) else { return }` — the re-open dropped), `:188-201` (`loading.insert(key)` / `defer remove`), `InstagramScreen.swift:224` (`.task(id: tab)` re-fires `store.load` on tab switch), `:197-198` (spinner while `loading.contains(tab)`) | IGI-03 |
| `NeverCancelAndReopenTab` | cancel-while-loading + immediate re-open really happens (the "eventually loads" half is proved by fixed.cfg's TabEventuallyLoads) | `swr.ts:34-37` (`mine = ++generation`, `stale()`), `:66` (stale answer dropped) | `InstagramStore.swift:118` (cancelled task guard), `InstagramScreen.swift:224` (re-open on tab change) | IGI-03 |
| `NoStaleProfileOrAppendLoss` | an older poll never overwrites the newer profile generation (`staleApplied`), and no poll application ever drops an appended page-2 item (`appendDropped`) — including the same-generation clobber the ordinal guard alone would miss. Under `PollRespectsOrdinal = TRUE` the `~staleApplied` conjunct holds structurally (a stale response is dropped by the ordinal guard, never applied), while the `~appendDropped` conjunct is proved non-trivially across same-generation merges (`PollApply` at `greq.g = gen` runs `MergePage1`), witnessed by `poll_merge_witness.cfg` | `web/src/views/Instagram.tsx:119-133` (`pollWhileRefreshing` refresh poll loop, `MAX_POLLS` at `:73`; the answer is applied at `:126-130` with no generation guard), `:100-108` + `:112-113` (`absorb`/`mergeFirstPage`, the fixed merge), `web/src/lib/pageCache.ts:229-233` (`mergeFirstPage`: fresh page first, then the old items it does not carry), `:151-158` (refresh absorb path), `:161-163` (append page filter); `swr.ts:30-37`, `:66` (generation guard the poll bypasses) | `InstagramStore.swift:108` (`generation`), `:138-142` + `:145`, `:156` (`mine == generation` guards), `:163-176` (`settle` polling while `refreshing`; `:169-170` replaces `pages[posts]` / `bundle` wholesale at the same generation, dropping appended items), `:197-216` (paged `load` with cursor append) | IGW-02, IGW-03, IGI-05 |
| `ViewerTracksOpenedItem` | while open on an existing item, the viewer resolves to that key and stays in range | `web/src/components/InstagramViewer.tsx:43` (`index` clamped once at init), `:48` (`slide = props.slides[index()]` positional), `web/src/views/Instagram.tsx:827` (`slideIndexOf(f().items(), i())` opens by position) | `InstagramViewer.swift:31-42` (`startIndex`/`startID`/`index(of:)` — the key-anchored selection), `:54-56` (`selectedID` state + `selection` memo), `InstagramScreen.swift:190` (viewer request built from `start: index`) | IGW-06, IGI-05 |
| `NeverPrependDuringViewer` | a refresh prepend really happens while the viewer is open and the selection stays anchored | `Instagram.tsx:481-497` (the refreshing profile bundle folds new posts in under the open viewer) | `InstagramStore.swift:161-174` (`settle` refresh lands new items while the viewer is up), `InstagramViewer.swift:25` (comment: new slides must not move the viewer) | IGW-06, IGI-05 |
| `ResignAttemptsBounded` / `ImageEventuallyTerminates` | **`ResignAttemptsBounded` is a structural/control invariant**, not the IGW-05/IGI-08 proof: `tries[k] <= MaxRetries` is enforced by construction when `ResignBoundedAndCapped = TRUE` (`ImgFail` lands in `failed` at the cap) and is vacuously gated when `FALSE`. The real proof is the liveness property `ImageEventuallyTerminates` — every started image reaches terminal `loaded` or `failed` under fairness (a retry can also succeed via `ImgLoad` → `loaded`); it fails `rc=13` in `resign_storm_bug.cfg` and passes `rc=0` in `fixed.cfg` | `web/src/lib/instagramImages.ts:55` (`RETRY_MS`), `:59-62` (`retrying`/`failed`, "it keeps being asked"), `:76`, `:96-101` (`onLoad` clears `retrying`/`failed` — the success path), `:105-114` (`attempts`, `failed` at `attempts === 2` but retries continue) | `InstagramStore.swift:178-180` (`resigned` re-sign), `ios/Secretary/Shared/SignedImage.swift:74-79` (`.task(id: url)` reload — no cap, no terminal state on the iOS side) | IGW-05, IGI-08 |
| `NeverResignTerminalFail` | persistent failure really reaches the terminal `failed` | `instagramImages.ts:105-114` | `SignedImage.swift:74-79`, `InstagramStore.swift:178-180` | IGW-05, IGI-08 |

Findings not part of the five mechanisms modeled here (audited separately): IGW-01, IGW-07,
IGI-04, IGI-06, IGI-07, IGI-09, IGI-10.

## Model notes

- One shared issue counter `seq` (`0..2`) for the badge and the watch poll: a race (poll + `opened`,
  or poll + `changeWatch`) fits in two issues.
- `TryCap = MaxRetries + 1` bounds the retry counter in unbounded (buggy) mode so the state space
  stays finite (it still strictly exceeds `MaxRetries`, so the uncapped storm violates
  `ImageEventuallyTerminates` cleanly); in capped mode `tries` never exceeds `MaxRetries`.
  `ImgLoad` (the success path into `loaded`) carries no `WF` fairness: under persistent 503/410 the
  success simply never arrives, which keeps the uncapped retry storm a fair behavior so
  `resign_storm_bug.cfg` still fails `ImageEventuallyTerminates`.
- The grid starts at page 1 (`<<1>>`) at gen 1; `ServerPost` advances gen once (1→2), `LoadMore`
  appends key 2 (page 2), a refresh `Prepend`s it at the top, `Prune` removes any position — exactly
  the mutations that shift a positional viewer index. A background refresh poll issued while the
  server has not advanced yet records `greq.g = gen >= 1` (`greq.g = 0` means none in flight), so the
  generation advance makes its response stale.
- `PollApply` models both refresh outcomes: with `PollRespectsOrdinal` the response merges over the
  grid (`MergePage1`, the web app's `mergeFirstPage`) so an appended page-2 item survives even at
  `greq.g = gen`; without it the response replaces `items` wholesale — the clobber the iOS `settle`
  still does at `InstagramStore.swift:169-170` — and `appendDropped` records the loss.
  `sameGenMerge` witnesses that the same-generation situation really arises (see
  `InstagramClient_poll_merge_witness.cfg`).
- `NoDup(items)` inside `TypeOK` states the grid keys are unique: it backs `PosOf`'s `CHOOSE` (the
  key-anchored viewer clamp) and keeps `MergePage1` from duplicating an item.
- Liveness properties are wrapped in `[]` so the "started image / left-idle tab" precondition is
  checked at every state of every fair behavior.

## Modeling scope & limitations

- The model bounds everything deliberately: one account, one tab (`Tabs = {1}`), `MaxSeq = 2`,
  `MaxGen = 2`, grid keys `{1, 2}` with `MaxLen = 2`, `MaxRetries = 2`, `TryCap = MaxRetries + 1`.
- Image state lives on one representative key (`ImgKeys = {1}`): the per-key `imgSt`/`tries` are
  independent and symmetric, so checking one image key checks them all — a symmetry reduction that
  keeps the two-key grid state space from multiplying over the image dimensions.
- `MaxCancels = 2` bounds the user's cancels so the cancel/re-open cycle cannot run forever and
  `TabEventuallyLoads` is provable under `WF_vars` fairness (`Spec == Init /\ [][Next]_vars /\ Fairness`).
  Real clients do not bound cancels; the bound is a modeling device that keeps the state space finite
  and the liveness argument going, so cancel behavior beyond two rounds is out of scope.
- The refresh poll is modeled as carrying exactly the first page (`P1 = <<1>>`) and the grid holds
  at most the two keys `{1, 2}`; deeper pagination, cursors and multi-account grids are not modeled.