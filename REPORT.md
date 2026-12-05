# LA-C120 — a double tap on a chat bubble selects its text (iOS)

Change: LA-C120. Lead: LA. Run: LA-R257. Fixes: IOSCH-01 (the owner's ask: "on the lucina chat on ios when i
double tap a message i want to select text").
Branch `la-r257-chat-dbltap`, base `b3da4f63` (`origin/main` as of 2026-12-05). Host: nezopt — Swift written
here, **nothing built**: there is no iOS toolchain on this host, so `xcodebuild` was never attempted and the
lead compiles and runs it on the Mac.

## 1. The design, as the lead gave it

Swap on double tap. The normal bubble is untouched — it keeps its one `Text` — and a double tap on its words
replaces that `Text`, for that one bubble only, with a real `UITextView` holding the same words. Because
nothing enters the view tree until the double tap, single taps (links, buttons), the long-press menu, the
swipe to reply and the scroll all stay exactly as they were. The text view takes the first responder after
layout, selects the word under the finger and leaves the system's menu up; being one text view, its handles
then reach across the whole message, every paragraph. It goes away — the bubble becomes a `Text` again — on
an empty selection, on losing the first responder, on another bubble's double tap, and on a tap elsewhere in
the chat. Only one bubble is ever in it, because the message's id lives in the chat's state.

## 2. The files

| file | what it is |
|---|---|
| `ios/Secretary/Features/Chat/SelectableBubbleText.swift` | new: `ChatBubbleText` (the swap and its gesture), `SelectableBubbleText` (the `UIViewRepresentable` and its coordinator), `BubbleTextUI` (the conversion helper) |
| `ios/Secretary/Features/Chat/MessageActionViews.swift` | `ChatActions`: `selectingTextId`, `selectText(in:)`, `endTextSelection(on:)`; the row's swipe is off while its own bubble is being selected in |
| `ios/Secretary/Features/Chat/ChatView.swift` | `MessageRow` carries the chat's `ChatActions`; the bubble's `Text` at the old :445 is now `ChatBubbleText`; the row passes its state to `AttachmentMessage` |
| `ios/Secretary/Features/Chat/AttachmentBubbles.swift` | the media bubble's caption at the old :97 is the same `ChatBubbleText` |
| `ios/SecretaryTests/ChatBubbleSelectionTests.swift` | new: the conversion, five cases, plus the one-bubble state |
| `ios/SecretaryUITests/ChatSelectionTests.swift` | new: the four on-device checks (§5) |
| `REPORT.md` | this file (it held LA-C108's report) |

`ios/project.yml` is **not** touched and needs no entry: XcodeGen globs `Secretary`, `SecretaryTests` and
`SecretaryUITests` as directories, so a new file in one of them is in its target the moment it exists on disk.

Four commits: the state, the new file, the call sites, the tests.

## 3. Each requirement, and where it is met

| requirement | where |
|---|---|
| the bubble's text is one `Text`, unchanged in the normal state | `ChatBubbleText.bubble` — the `else` branch is literally `Text(source)`, and both call sites keep their own `.padding`/`.foregroundStyle`/`.tint`/`.background`/`.accessibility…` chain around it |
| both call sites converted | `ChatView.swift` (plain bubble) and `AttachmentBubbles.swift` (media caption), both `ChatBubbleText(item:isUser:actions:)` |
| caught with `.simultaneousGesture(SpatialTapGesture(count: 2))` | `ChatBubbleText.body`; simultaneous, so a single tap waits for nothing beyond the system's own double-tap wait, and the row's swipe and long press keep their touches |
| not added while `actions.selecting` is on | `ChatBubbleText.offered` → `including: .none`. Also off on the bubble that is already a text view, whose double taps belong to UIKit (a second word inside the message) |
| `UIViewRepresentable` around a `UITextView`, `isEditable = false`, `isSelectable = true`, `isScrollEnabled = false`, `backgroundColor = .clear`, `textContainerInset = .zero`, `textContainer.lineFragmentPadding = 0` | `SelectableBubbleText.makeUIView`, in that order |
| the same attributed string, converted | `source` is the very expression the `Text` had (`LinkText.attributed` for his, `ChatMarkdown.inline` for hers); `BubbleTextUI.attributed(from:base:color:)` is the conversion |
| the same font and foreground colour as the `Text` | `UIFont.preferredFont(forTextStyle: .body)` — `.body` is what both call sites render (one explicitly, one by default) — and `.white` / `.label`, which is what `Color.white` and `Color.primary`/`Theme.text` are |
| `adjustsFontForContentSizeCategory` | set, on a font built from a text style, so Dynamic Type rescales it as SwiftUI's does |
| `sizeThatFits` so it takes the `Text`'s size | `sizeThatFits(_:uiView:context:)` (iOS 16+; the target is 17, §4), measured as `ComposerTextView` measures, and capped to the proposed width so a short message keeps a narrow bubble |
| links keep working inside it | `BubbleTextUI` writes `.link` per run and `linkTextAttributes` carries the bubble's tint (white on his, the accent on hers), so the text view opens them as UIKit normally does |
| becomes first responder after layout, selects the WORD under the tap point | `Coordinator.selectWord(in:)`: `DispatchQueue.main.async` (after the swap's layout), `becomeFirstResponder()`, `closestPosition(to:)` + `tokenizer.rangeEnclosingPosition(_:with: .word, inDirection: .storage(.forward))`. The point is the `SpatialTapGesture` value, in the same coordinate space the `Text`/text view occupies |
| shows the system edit menu | the callout the system raises itself for a first responder with a non-empty selection — no `UIMenuController`, no `UIEditMenuInteraction`; the UI test asserts the "Copy" that only a real selection brings (§5) |
| ends on an empty selection | `textViewDidChangeSelection`, suppressed only during the activation that causes one |
| ends when it resigns first responder | `textViewDidEndEditing`, plus `stop()` on the way out giving the responder up rather than leaving it dangling |
| ends when another bubble is double-tapped | `selectText(in:)` moves the single id; the old bubble's representable disappears with it |
| ends on a tap elsewhere in the chat | a `UITapGestureRecognizer` on the window (`cancelsTouchesInView = false`, recognising simultaneously), which ignores touches that land inside the text view — the caret, the handles and the word double taps stay the system's |
| only one bubble at a time, id in the chat view's state | `ChatActions.selectingTextId`. `ChatActions` is the chat view's own state object (`@State` in `ChatView`, in the environment of the transcript and the composer), and this is the same kind of per-message state the `flashId` and `scrollRequest` beside it. `MessageRow` and `AttachmentMessage` take it as an explicit `ChatActions?` rather than reading `@Environment`: `AllChatsView` builds rows too and injects no actions at all, where an environment read would be a missing value and not a nil |

Three judgement calls inside the design, worth knowing before the Mac run:

- **The late ending is refused by id.** `endTextSelection(on:)` clears the state only while that bubble still
  holds it, and the tap-away is deferred one runloop. Without both, a double tap landing on another bubble in
  the same event ends the new selection as it is created — the endings arrive from a text view that is on its
  way out, and the order of the two callbacks is not something to guess at.
- **The row's swipe is off while its own bubble is a text view.** Dragging a selection handle across a message
  is a horizontal drag, and `HorizontalPan` would otherwise answer it with a reply.
- **The text view's own drag interaction is removed.** A selection is normally a drag source, so a long press
  on a selected word starts dragging it out; this bubble only has to hand over text, and the chat has its own
  row long-press and its own file drop.

## 4. The Mac finding, and the deployment target

**No Mac target compiles these files, so no `#if canImport(UIKit)` guard was added and there is no "Mac's
selection as is" to preserve.** What was checked in `ios/project.yml` (the only `project.yml` in the tree):
all ten targets are `platform: iOS`; no `SUPPORTS_MACCATALYST` and no macOS/Catalyst destination anywhere;
the app and the widget target are `TARGETED_DEVICE_FAMILY: "1,2"` (iPhone, iPad); there is no checked-in
`.xcodeproj`/`.pbxproj` (XcodeGen generates the project from this one spec) and no `Package.swift` in the
repository at all. The extension targets list their sources file by file, and none of them reaches into
`Features/Chat` — the only targets that compile the chat are `Secretary`, `SecretaryTests` and
`SecretaryUITests`, all iOS. Consistent with that, the chat is already UIKit-only:
`MessageActionViews.swift:2` imports UIKit unconditionally, `ChatActions` uses `UIPasteboard`,
`UIAccessibility` and `UIImpactFeedbackGenerator`, and `HorizontalPan` is a `UIGestureRecognizerRepresentable`.

The `#if canImport(UIKit)` / `import AppKit` pair in `Shared/LucinaTokens.swift` is not evidence of a Mac
target either: `tools/design-tokens/src/main.rs:186` emits both branches into the generated file for any
platform. Nothing on this change needs a platform guard.

One correction to the run sheet: **the deployment target is iOS 17.0**, not 16
(`options.deploymentTarget.iOS: "17.0"`; `ios/README.md` says the same, with per-target overrides for
`SecretaryPhotoUpload` at 27.0 and `SecretaryWidgets` at 18.0 — neither compiles the chat). This changes
nothing here: every API used — `SpatialTapGesture`, `sizeThatFits(_:uiView:context:)`,
`textDragInteraction`, `closestPosition(to:)`, the tokenizer call, the `AttributedString` conversions — is
iOS 16 or older, so no `if #available` was needed anywhere.

## 5. The tests

Unit (`ChatBubbleSelectionTests`): `testWordsAreUnchanged`, `testBoldStaysBold`, `testCodeStaysMonospaced`,
`testLinkKeepsItsURL`, `testColorAppliesThroughout`, `testOnlyOneBubbleIsSelectableAtATime`. The conversion
is the part that can be wrong quietly — a UIKit attribute whose SwiftUI spelling is not what was assumed
simply renders plain — so each of the four things `Text` shows from those strings is checked in the result,
plus the words being identical to what the `Text` showed. None of it calls `@MainActor` code from a default
argument or a static stored property: the base font is a computed property of the `@MainActor` test case, so
no `UIFont` is built in an initialiser that runs off the actor.

UI (`ChatSelectionTests`, on the mock, `ios/scripts/run-mock.sh start`, with `SecretaryFlowTests`' launch
arguments):

1. `testDoubleTapOnABubbleSelectsItsText` — the bubble becomes a text view and the system's menu offers
   "Copy", which a bare caret does not get: the menu item is the non-empty selection.
2. `testSingleTapOnABubbleSelectsNothing` — nothing swapped, no system menu, not the bubble's own menu
   either, composer where it was.
3. `testLongPressStillShowsTheBubblesOwnMenu` — "Hide"/"Copy text", names the bubble's own menu uses and the
   system's edit menu never does ("Copy text", not "Copy").
4. `testTapElsewhereEndsTheSelection` — the ending rule, from the composer taking the first responder.

The app is never left: no springboard, no Settings, no home button, no `XCUIApplication(bundleIdentifier:)`
of anything else. No existing test was edited.

## 6. What could not be done, and what to watch on the Mac

- **Round 3: the Mac build found one more, in the unit test — `UIFontDescriptor` has no `design`.** The
  monospaced-code assertion read `fontDescriptor.design == .monospaced`, a SwiftUI notion (`Font.Design`)
  rather than a UIKit one. It now compares the face the conversion produced against the face it builds for a
  code span (`UIFont.monospacedSystemFont(ofSize:weight:)`, the same call) by `fontName`, and additionally
  against the body font, so a code span that came out in the proportional body face fails on both counts. The
  size assertion stays. `symbolicTraits` was not used instead because whether `monospacedSystemFont` carries
  `.traitMonoSpace` is not known from nezopt, and a test that guesses at a trait would fail for the wrong
  reason. Nothing else in either test file reads a property UIKit does not have: the rest is `symbolicTraits`,
  `pointSize`, `fontName`, `attribute(_:at:effectiveRange:)`, `enumerateAttribute(_:in:using:)` and
  `String(source.characters)` on the app side, and plain XCUITest queries on the UI side.
- **Round 2: the Mac build found two errors here, and both were the shape of mistake nezopt cannot see.**
  `SelectableBubbleText.swift` bound `NSRange(run.range, in: source)` with `guard let` — that initialiser for an
  `AttributedString` range is not optional, only the `String` one is — and named the intent type
  `AttributedStringInlinePresentationIntent` instead of Foundation's `InlinePresentationIntent` (which
  `VaultView.swift:360` already spells correctly, in this tree, one screen away). Fixed in the round-2 commit;
  `run.range` is now a plain `let` with the `upperBound <= length` check kept as its own guard. Nothing else in
  the file or in either test used either pattern: the tests only build `NSRange(location:length:)` over the
  `NSAttributedString`, and no other file in `ios/` converts an
  `AttributedString` run range.
- **Nothing was compiled or run here.** nezopt has no iOS toolchain, so every claim below is the lead's Mac
  build's, not this host's: as of round 3 the app target compiles, and the unit tests and the UI tests have
  still never been executed — the six unit assertions and the four UI checks are unproven, and the first run of
  either suite on the Mac is where they will be learned. The code is written against the APIs' documented
  availability and against precedent in this tree (`ComposerTextView`
  for the representable, its sizing and its coordinator; `PixivReaderZoom` for a `@MainActor` coordinator with
  an `@objc` recognizer action; `NoteText` reading `run.link` off markdown's runs; `DrivePreviews` writing
  `inlinePresentationIntent`).
- **The bubble's long-press menu stays attached while the bubble is a text view.** `.contextMenu` has no
  enable flag, so leaving the row's menu alone meant not touching it. If a long press inside a selection
  turns out to raise the row's preview as well as the system's menu, the fix is to branch the row on
  `actions.selectingTextId == item.id` and drop the `.contextMenu` for that one state.
- **`~~strikethrough~~` does not survive the swap.** The conversion re-expresses strong emphasis, emphasis and
  code — the three whose SwiftUI-scope spelling is certain — and leaves the rest. `Text` shows the strike, the
  text view would show it plain. The words, the bold, the italics, the code face and the links are identical.
- **The conversion takes the font from the caller, because a SwiftUI `Font` cannot be read back as a `UIFont`.**
  `.body` is what both call sites render today. A bubble that ever gets its own `.font(...)` must pass the
  matching `UIFont` in, or its selection will show the body size.
- **The link colour is `UIColor(named: "AccentColor")`**, the app's global accent asset, because `Theme.accent`
  is a SwiftUI `Color` and a text view needs a `UIColor`. Verified the pair is the token's: `#4A5BB5` light,
  `#7F8FE0` dark, the same numbers `LucinaTokens.Colors.accent` holds.
- **The tap-away watcher needs the text view to be in a window** at the moment after layout. If it ever is
  not, the tap elsewhere is the one ending missing; the empty selection, the lost first responder and another
  bubble's double tap still end it.
- **VoiceOver keeps the row's own label** (the call site's `.accessibilityLabel` describes the message), so in
  text mode the bubble reads as one labelled element and the context menu's "Copy text" action remains the
  accessible path. The double tap is the sighted interaction the owner asked for.
