import XCTest
@testable import Secretary

/// RICH-06 through the app's real route handler (`AppModel.openWidgetRoute`, `openPendingWidgetRoute`, `openMemo`) and
/// `MemosStore.init`'s wiring, with a fake recorder behind the gate: no audio hardware.
@MainActor
final class MemoStartRouteTests: XCTestCase {
    private var app: AppModel!
    private var time: TimeInterval = 5_000
    private var starts: [MemoStartSurface] = []
    private var savedOpen: ((String, MemoStartSurface, TimeInterval) -> Void)?
    private var savedPending: PendingRoute?
    private var suite: String!

    override func setUp() async throws {
        savedOpen = WidgetRouter.open
        savedPending = WidgetRouter.pending
        suite = "MemoStartRouteTests-\(UUID().uuidString)"
        app = AppModel(defaults: UserDefaults(suiteName: suite)!)
        let gate = app.memos.startGate!
        gate.scene = { .active }
        gate.clock = { [unowned self] in time }
        gate.isRecording = { false }
        gate.start = { [unowned self] tap in
            starts.append(tap.surface)
            return .started
        }
    }

    override func tearDown() async throws {
        WidgetRouter.open = savedOpen
        WidgetRouter.pending = savedPending
        UserDefaults().removePersistentDomain(forName: suite)
        app = nil
    }

    private func settle() async { await app.memoStartTask?.value }

    func testButtonRouteFromASignedInAppStartsOnceWithTheTapTime() async {
        app.signInForTests()
        app.openWidgetRoute("memos/record", via: .widgetButton, tappedAt: time - 1)
        await settle()
        XCTAssertEqual(starts, [.widgetButton])
        XCTAssertTrue(app.showMemos)
        XCTAssertEqual(app.selectedTab, .plugins)
    }

    func testStaleButtonRouteOpensMemosAndRefuses() async {
        app.signInForTests()
        app.openWidgetRoute("memos/record", via: .controlButton, tappedAt: time - 6)
        await settle()
        XCTAssertEqual(starts, [])
        XCTAssertTrue(app.showMemos)
        XCTAssertNotNil(app.memos.startNotice)
    }

    func testLinkOpensMemosAndNeverStarts() async {
        app.signInForTests()
        app.openWidgetRoute("memos/record")
        await settle()
        app.openWidgetRoute("memos/record", via: .siriOrShortcut, tappedAt: time)
        await settle()
        XCTAssertEqual(starts, [])
        XCTAssertTrue(app.showMemos)
        XCTAssertNotNil(app.memos.startNotice, "Memos opens with Record ready and the line that says to tap it")
    }

    /// RICH-06's own scenario: a route stored while signed out and replayed on a later foreground.
    func testParkedRouteKeepsItsSurfaceAndTapTimeAndReplaysStale() async {
        app.openWidgetRoute("memos/record", via: .widgetButton, tappedAt: time)
        let parked = try? XCTUnwrap(app.pendingWidgetRoute)
        XCTAssertEqual(parked?.via, .widgetButton)
        XCTAssertEqual(parked?.at, time)
        XCTAssertEqual(starts, [])

        time += 6
        app.signInForTests()
        app.openPendingWidgetRoute()
        await settle()
        XCTAssertNil(app.pendingWidgetRoute)
        XCTAssertEqual(starts, [], "a parked tap replayed after 5 s is refused")
        XCTAssertTrue(app.showMemos, "but it still opens Memos")
    }

    func testParkedRouteReplayedInTimeStarts() async {
        app.openWidgetRoute("memos/record", via: .controlButton, tappedAt: time)
        time += 2
        app.signInForTests()
        app.openPendingWidgetRoute()
        await settle()
        XCTAssertEqual(starts, [.controlButton])
    }

    func testFutureStampThroughTheRouteIsRefused() async {
        app.signInForTests()
        app.openWidgetRoute("memos/record", via: .widgetButton, tappedAt: time + 3)
        await settle()
        XCTAssertEqual(starts, [])
    }

    func testRouteWithoutATapTimeIsRefused() async {
        app.signInForTests()
        app.openWidgetRoute("memos/record", via: .widgetButton)
        await settle()
        XCTAssertEqual(starts, [])
    }

    func testOpenMemoClearsAnOldRefusal() async {
        app.memos.startNotice = "Tap Record to start"
        app.openMemo(nil)
        XCTAssertNil(app.memos.startNotice, "an old refusal never shows up on an unrelated visit")
    }

    func testResetClearsTheNotice() {
        app.memos.startNotice = "Tap Record to start"
        app.memos.reset()
        XCTAssertNil(app.memos.startNotice)
    }

    // MARK: MemosStore.init's wiring

    func testStoreWiringIsConservative() async {
        let store = MemosStore(api: { nil })
        let gate = store.startGate!
        XCTAssertFalse(gate.isRecording(), "an idle recorder")
        var tap: MemoTap { .selfTest }
        weak var weakStore = store
        _ = weakStore
        var holder: MemosStore? = store
        holder = nil
        _ = holder
        // Once the store is gone the gate must neither claim to be idle nor start anything.
        let orphan = await Self.orphanGate()
        XCTAssertTrue(orphan.isRecording(), "?? true: a gone store counts as recording")
        let outcome = await orphan.start(tap)
        XCTAssertEqual(outcome, .busy)
    }

    private static func orphanGate() async -> MemoStartGate {
        var store: MemosStore? = MemosStore(api: { nil })
        let gate = store!.startGate!
        store = nil
        return gate
    }
}
