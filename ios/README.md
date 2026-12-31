# ios/

The native SwiftUI app for Secretary: a thin client of `secretary-server`'s
`/v1` API (`../docs/server-api.md`). Product logic stays in the Rust engines and
in Lucina; the app sends requests and renders the views it gets back.

- iOS 17+, bundle id `tech.getsecretary.app` (`tech.getsecretary.app.dev` in Debug). No Swift
  packages: the maps (the deals map, places in the chat) are MapKit (`Shared/LucinaMap.swift`,
  `Features/Places/`), with no keys.
- Tabs (2026-10-26): **Chat** (the conversation with Lucina, job cards; no avatar),
  **Lucina** (her 3D stage, AR, wardrobe and voice; loaded only when the tab first opens),
  **Shopping**, **Training** (the LucinaGym screens and the weight), **Plugins** (notes, tasks,
  memos, media, gallery, Pokémon, …). **Settings** is a sheet from the gear in every tab.
- Auth: email + password (`POST /v1/auth/device`) or a `sec_…` device key. The
  token lives in the Keychain (`afterFirstUnlockThisDeviceOnly`) and is sent as
  `Authorization: Bearer`.
- Server: `https://getsecretary.tech`. Debug builds accept
  `-SecretaryBaseURL http://localhost:8791` and have a hidden developer row in
  Settings (tap Version five times). ATS allows plain HTTP only to local hosts.

## Layout

```
project.yml                 xcodegen spec (targets Secretary, SecretaryTests, SecretaryUITests)
Secretary/App/              AppModel (session, token, banner), RootView, tabs
Secretary/Core/             APIClient, APIError, Keychain, ServerConfig, engine protocol, wire types
Secretary/Features/Chat/    ChatStore (persisted, job polling), ChatView = transcript + composer
Secretary/Features/Lucina/  the Lucina tab: LucinaStage (web view, lazy), studio, AR, wardrobe
Secretary/Features/Shopping/ loose item normalisation, optimistic toggles
Secretary/Features/Gym/     GymTransport (HTTP now, FFI later), GymStore, ported LucinaGym screens
Secretary/Features/Weight/  BodyClient.swift (all body wire knowledge), WeightStore, WeightView
Secretary/Features/Settings/ health, device, sign out, change password
scripts/run-mock.sh         runs the web mock with an iOS overlay (Bearer, /v1/auth/device)
Resources/…/AppIcon        the Lucina portrait (personal fan art: private builds only, never the App Store)
screenshots/                every tab, light and dark
```

## Build and test

The gym runs the Rust engine on the device, so build the static library first
(`ios/Frameworks/`, gitignored; needs the `aarch64-apple-ios` and `-sim` targets):

```sh
scripts/build-ios-core.sh        # from the repo root: SecretaryCore.xcframework
cd ios
xcodegen generate
SIM=05958E3F-AAC6-4F62-9E00-B318CF024A11   # "Secretary iPhone 17"

# compile check, unsigned
xcodebuild -project Secretary.xcodeproj -scheme Secretary -destination "id=$SIM" \
  -derivedDataPath build CODE_SIGNING_ALLOWED=NO build

# tests: the Keychain needs at least ad-hoc signing on the simulator
# (an unsigned build gets errSecMissingEntitlement, -34018)
scripts/run-mock.sh start
xcodebuild -project Secretary.xcodeproj -scheme Secretary -destination "id=$SIM" \
  -derivedDataPath build CODE_SIGN_IDENTITY=- CODE_SIGN_STYLE=Manual DEVELOPMENT_TEAM= test
```

`SecretaryUnit` runs only the unit tests. UI tests sign in to the mock as
`owner@example.test` / `dev-password-123` (or with the access key `dev`).

## CI: Xcode 27 on GitHub's hosted Mac

`../.github/workflows/ios-build.yml` compiles and tests on GitHub's standard runner labelled `xcode-27`
(macOS 27, arm64): our own Mac is an Intel one and Xcode 27 is Apple-silicon only. It runs on `push` to
`main`, on a `pull_request` and on `workflow_dispatch`, and only when `ios/`, the crates behind
`SecretaryCore.xcframework`, `scripts/build-ios-core.sh` or the workflow itself changed.

- `build`: Xcode 27.2 (`DEVELOPER_DIR`), the Rust core, a pinned xcodegen whose SHA-256 is checked,
  `xcodegen generate`, then `xcodebuild archive` (scheme `Secretary`, Release, `generic/platform=iOS`)
  **ad hoc signed** — `CODE_SIGN_IDENTITY=-`, `CODE_SIGN_STYLE=Manual`, `AD_HOC_CODE_SIGNING_ALLOWED=YES`,
  no team, no profile — so the entitlements of every target sit inside the archive. The artifact is
  `secretary-iphoneos-<commit>` (the archive without dSYMs, kept a day), with `entitlements/` beside it.
- `test`: the `SecretaryUnit` scheme on the newest iPhone simulator the image has, unsigned. Reported,
  never a gate on the upload. An unsigned simulator run is what makes `Core/Keychain.swift` answer
  `errSecMissingEntitlement` (-34018); a local run that wants the Keychain tests to pass needs the
  ad-hoc flags of the section above.

Signing and release stay on our own Mac: the workflow uses no key, certificate, profile, account or
secret, adds none, and prints none. Its logs and artifact are public, so keep host names, addresses and
people out of anything it echoes. Two things this build cannot carry: `$(AppIdentifierPrefix)` resolves to
nothing without a profile (the source entitlements saved beside the archive keep the `$(…)` spellings for
the re-signing run to expand), and a crash from it cannot be symbolicated from the artifact alone, because
no dSYMs are uploaded.

## Secretary Dev

A phone test run installs **Secretary Dev** next to the owner's app instead of replacing it:
`xcodebuild test -scheme Secretary …` (the test action builds the Debug configuration), or any
build with an explicit `-configuration Debug`. A plain `xcodebuild build -scheme Secretary` builds
Release, which is the owner's app id. `SECRETARY_ID_SUFFIX` in `project.yml` gives the Debug build
the bundle ids `tech.getsecretary.app.dev` and `…app.dev.<extension>`, the app group
`group.tech.getsecretary.shared.dev`, the keychain group `tech.getsecretary.shared.dev` and the
name "Secretary Dev", all through the Info.plist keys `SecretaryBundleIdBase` /
`SecretaryAppGroup` / `SecretaryKeychainGroup` that `Core/Keychain.swift` (`SecretaryIdentity`) is
the only Swift reader of. Release keeps the shipped ids and name exactly, so `ios-install` still
updates the owner's app; the Debug app starts signed out and shares no keychain item, container or
widget state with it. The `.dev` App ID, the `.dev` keychain groups and the capabilities Apple
grants per App ID (family controls, HealthKit, push) have to be registered for it once, under the
same team.

## On a device

```sh
xcodebuild -project Secretary.xcodeproj -scheme Secretary -configuration Release \
  -destination 'platform=iOS,name=<device name>' -derivedDataPath build/device \
  -allowProvisioningUpdates DEVELOPMENT_TEAM=<team id> CODE_SIGN_STYLE=Automatic build
xcrun devicectl device install app --device <devicectl id> build/device/Build/Products/Release-iphoneos/Secretary.app
xcrun devicectl device process launch --device <devicectl id> tech.getsecretary.app
```

With a free (personal) team the provisioning profile expires after 7 days;
rebuild and reinstall then. TestFlight needs a paid Apple Developer team.

## Launch and tab timing

`App/PerfLog.swift` times the launch (process start → first Chat frame) and every tab switch
(tap → that tab's first frame) in every build:

- Instruments → **Points of Interest** (`tech.getsecretary.app`): the `Launch` interval, one
  `Setup` interval per store AppModel builds, a `Tab` interval per switch, and the Lucina
  stage's `LucinaStageLoad` / `LucinaStageReady` events.
- Console.app (pick the iPhone; filter `subsystem:tech.getsecretary.app category:Perf`): one
  `perf …` line per measurement.
- `-SecretaryPerfSelfTest`: after launch the app opens every tab (some twice), checks that no
  switch rebuilt the root or re-ran the app setup, and appends the summary to
  `Documents/perf-selftest.txt`. `scripts/perf-selftest.sh <Secretary.app> <out dir> [runs]`
  installs a build, runs it cold `runs` times and copies the file back. Target: first chat frame
  under 1 s on the iPhone 16e (the summary marks it PASS/FAIL).

## The mock

`scripts/run-mock.sh start|stop|restart` copies `web/mock/server.mjs` (from
nezopt over SSH, or the local clone) into `ios/.mock/` (gitignored) and inserts
`scripts/mock-overlay.js` when the mock lacks it: Bearer device tokens on every
route (CSRF-exempt, as on the real server), `POST /v1/auth/device` and
`POST /v1/session/password`. The patched copy is never committed.

## Next

- Gym is local-first: `FFIGymTransport` runs `secretary-ffi` on `Application Support/Secretary/gym.json`
  (offline, like the original LucinaGym). Gym settings can move training to the server engine, and
  upload/download the whole history (`export_json` → `restore_json`). Live op replay between the two
  engines is not possible as is: each engine creates its own workout/set ids, so a command recorded on
  one refers to ids the other never made. Two-way sync needs engine-side id assignment from the client
  (or an id map) first.
- A body-weight `FFIBodyTransport` the same way (`secretary_body_*` is already in the library).
- TestFlight, which needs the owner's paid Apple developer team.

## Notifications (docs/notifications.md)

- The bell in the navigation bar opens the in-app notification center (the server inbox:
  mark read, swipe, tap opens the right tab). Settings → Notifications mirrors the web
  settings (categories, quiet hours, Do Not Disturb, previews) plus this iPhone's switch.
- Local notifications (`Features/Notifications`): new inbox entries while the app runs or
  refreshes in the background (`BGAppRefreshTask` `tech.getsecretary.app.refresh`), Lucina's
  timeline messages when the chat is not in view, and Lucina's reminders and calendar events
  scheduled ahead so they fire with the app closed.
- APNs is built but off (`SecretaryAPNsEnabled: false`, no `aps-environment`): the free
  Personal Team cannot use it. Until a paid team exists, the home-screen web app gives real
  push on the iPhone (Web Push, iOS 16.4+).

## Owner approvals (Features/Approvals)

When Lucina, the secrets broker or agentd need the owner's permission, the server holds a request
(`/v1/approvals`, contract "Owner approvals v1") and this iPhone asks:

- `ApprovalsStore` long-polls `GET /v1/approvals?status=pending&since=<cursor>&wait=25` while the app is active
  (the server answers as soon as the list changes; every 3 s against a server without long polls), never in the
  background (a push or a background refresh asks once). A server without the routes (404) is left alone: no
  banner, one request every 30 s.
- The prompt is a bottom sheet in a window of its own (`ApprovalPresenter`), above every tab and every other
  sheet: who is asking, the summary, the exact details in monospace, risk and sensitive badges, a countdown.
- Each new request id posts one local notification (`approval.<id>`, category `APPROVAL`; `APPROVAL_SENSITIVE`
  for a sensitive one, whose Approve also opens the app, because a notification's buttons are per category).
  Deny, and Approve of a non-sensitive request, are answered from the notification; a sensitive Approve opens the
  prompt. No APNs: the free Personal Team has none.
- A sensitive approve is signed: a Secure Enclave P-256 key (`[.privateKeyUsage, .userPresence]`) signs
  `secretary-approval-v1\n{id}\n{payloadHash}\n{decision}` after Face ID or the passcode, and the base64 DER
  signature goes in `proof`. Or, with an optional 6-digit PIN (v2 addendum), `pin` goes in the decide body: the
  fallback when Face ID isn't available (PIN pad; 403 `pin_wrong` + `attemptsLeft`, 429 `pin_locked`). Deny never
  needs either.
- Setup has no password (v2): Settings → Approvals → Set up creates the key and registers it
  (`POST /v1/approvals/keys {publicKey, label, proof:{signature}}`; the new key signs
  `secretary-approval-key-v1\n{thisDeviceId}\n{publicKeyB64}`), then offers "Choose a PIN (optional)"
  (`PUT /v1/approvals/pin`). Changing or removing the PIN sends the current PIN or a proof over
  `secretary-approval-pin-v1\n{thisDeviceId}`. The approvals UI is English only (no it/da strings).
- Screenshots: `SHOTS="approval approval-plain" scripts/device-shots.sh …` (fixture data, nothing is sent).
## Device bridge (docs/device-bridge.md)

Settings → Lucina's access turns each source on, with an explanation before iOS asks:

| Source | How | Notes |
|---|---|---|
| Alarms, timers | AlarmKit (iOS 26) | Only alarms Secretary made; Clock's own alarms are out of reach. |
| Reminders, calendar | EventKit, full access | Deletes and calendar changes need a tap in the app. |
| Health | HealthKit | Weight → Weight tab; weigh-ins and gym workouts → Health; daily summary and workouts → Lucina. |
| Places | CoreLocation visits | Needs "Always". Coordinates rounded to ~10 m. |
| Focus | Focus filter intent | Add "Tell Lucina" to a Focus in iOS Settings. |
| Safari | Safari Web Extension (`Extensions/SecretarySafari`) | Domain + title, once per domain per 5 min; the user enables it in Safari. |
| Screen Time | DeviceActivity report + monitor extensions | Report shown in-app; only the name of a passed limit reaches Lucina. |

Siri / Shortcuts: Ask Lucina, Add to shopping, Start workout, Log weight.

Commands arrive as timeline items (`meta.kind: "device_command"`), are run once, acked with
`POST /v1/device/commands/{id}/result`, expire after 10 minutes, and are ignored when they
predate this install or sign-in. Events queue on disk until `POST /v1/device/events` answers 200.

Extensions reach the server themselves: the app writes the token and server URLs to the
shared keychain group (`$(AppIdentifierPrefix)tech.getsecretary.shared`) only while Safari or
Screen Time is on.

### Signing on the free Personal Team (tested 2026-10-21)

- Signs and installs: HealthKit, Family Controls (development), keychain sharing, Siri,
  AlarmKit, EventKit, location, the Safari extension and both DeviceActivity extensions.
- Refused: **App Groups** ("profile doesn't match the application-groups entitlement"), so
  nothing here relies on them.
- Needs the paid Apple Developer Program: Family Controls **distribution** (Apple must
  approve it for TestFlight / App Store), TestFlight itself, push notifications (APNs), and
  profiles longer than 7 days.

## Lucina Agents (Features/Agents)

Plugins → Agents: the coding agents on nezopt (`/v1/agents/*`, contract `docs/design/agents-api.md`).
- List: `GET /v1/agents/items` (archived toggle, pull to refresh), grouped by state bucket. `AgentsStore` keeps one SSE
  stream (`GET /v1/agents/stream`) while an Agents screen is up and the app is active: `Last-Event-ID` resume,
  `stream.reset` → refetch, backoff 1/2/5/10/30 s; without the stream the screens poll (list 5 s, open agent 3 s).
- Agent: timeline (`afterSeq` pages; tool-call rows folded by `callId`, assistant chunks joined, Markdown via `NoteMarkdownView`),
  composer (`send`, `activeTurnBehavior: "steer"` while running), Stop, Archive, pending permissions with Allow/Deny
  (`POST /v1/agents/{id}/permissions/{requestId}`; "Also in Approvals" when the bridge filed an `approvalId`), read-only diff
  (`/v1/agents/workspaces/{id}/diff`). Strings are English only. No terminals.
- Device tests run in English: `xcodebuild test … -testLanguage en -testRegion US` (the iPhone is Danish).
- `-SecretaryInitialTab agents` opens the screen (SCREENSHOTS builds).

## Who called? (Features/Callers, Extensions/CallerDirectory)

Plugins → Who called?: caller screening with Jev (contract: `POST /v1/callers/screen`, `GET /v1/callers/directory`).
- **Lookup:** one number or a pasted list (new lines, commas, semicolons, or `+45… +357…` side by side; 20 per request, longer
  lists make several). One card per number: label, spam and pick-up odds, kind + odds, reasons, source (`jev`, `rules` when Jev
  was down, `contact`). `lang` is the app's language (en/it/da). A lookup is never recorded as an incoming call.
- **Call Directory extension** `tech.getsecretary.app.calldirectory` (CallKit `CXCallDirectoryProvider`, full reload only): adds
  the saved labels as identification entries, strictly ascending. The owner turns it on once in Settings › Phone › Call Blocking
  & Identification; the screen shows the status (`getEnabledStatusForExtension`) and an Open Settings button.
- **Sync** (`CallersStore`): on launch and each time the app comes to the front, at most every 15 min (60 s after a failure) →
  fetch, validate, sort, dedup (`CallerDirectoryList`) → save → `reloadExtension`, only when the list changed (or never loaded)
  and the extension is on. Sign-out removes the list and empties the extension.
- **Storage:** the app and the extension share the list through the shared keychain group (one item, plain text, readable after
  first unlock), because the App Group `group.tech.getsecretary.shared` is not registered yet; it switches to a file in the group
  container by itself once the group is in every entitlement (same as `WidgetStore`). Do not add the group to only some targets:
  the widgets and the app would then look in different places.
- **Tests:** `SecretaryTests/CallersTests.swift`. `-SecretaryInitialTab callers` opens the screen and
  `-SecretaryCallersLookup "+45 70 40 52 05"` fills in and runs a lookup (SCREENSHOTS/DEBUG builds).
- **Block likely spam** (on by default, owner 2026-10-29): iOS cannot decide while a call rings, so the blocking list holds only
  numbers already above the owner's limits (spam ≥ 0.60 and pick-up ≤ 0.25 by default, steppers on the screen). With the setting on
  the sync asks `GET /v1/callers/directory?block=1&spam=0.60&pickup=0.25`; the answer's `block` list is saved beside `entries`
  (file format `SCD2`; `SCD1` still reads) and the extension adds it with `addBlockingEntry`, ascending, before the labels. The
  switch and thresholds sit in the same shared store (`CallerBlockSettings`), so the extension never blocks with the switch off.
  Off: the block list is emptied and the extension reloaded at once. The screen lists the blocked numbers (label from the entries)
  with **Allow** (`POST /v1/callers/allow {number}`, then a new sync and reload); a looked-up number above the limits says "Would
  be blocked" next to the same button. Contacts, allowed and invalid numbers are never listed by the server.
