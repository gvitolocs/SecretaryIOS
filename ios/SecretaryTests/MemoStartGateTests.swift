import AppIntents
import XCTest
@testable import Secretary

/// RICH-06: the memo microphone starts only from a TAP on a record button on screen (the in-app Record button, the
/// memo widget's button, the control's button), fresh (at most 5 s), with the scene active (an inactive scene holds the
/// tap until it is). A link, Siri, a Shortcut, a lifecycle callback or a Live Activity button start nothing.
/// No audio hardware: the gate's `start` is a counter.
@MainActor
final class MemoStartGateTests: XCTestCase {
    private final class Harness {
        var starts = 0
        var recording = false
        var scene: MemoSceneState = .active
        var time: TimeInterval = 1_000
        var notices: [String?] = []
        var outcome: MemoStartOutcome = .started
        var gate: MemoStartGate!
        let center = NotificationCenter()
        /// The hold's expiry sleep: forever, unless a test lets the 5 s pass at once.
        var expiresAtOnce = false

        @MainActor init() {
            gate = MemoStartGate(scene: { [unowned self] in scene }, clock: { [unowned self] in time }, center: center,
                                 sleep: { [unowned self] _ in if !expiresAtOnce { try? await Task.sleep(for: .seconds(3600)) } },
                                 isRecording: { [unowned self] in recording },
                                 start: { [unowned self] _ in
                                     starts += 1
                                     await Task.yield()
                                     if outcome == .started { recording = true }
                                     return outcome
                                 })
            gate.onNotice = { [unowned self] in notices.append($0) }
        }
    }

    func testFreshButtonTapStartsOnce() async {
        for surface in [MemoStartSurface.inAppButton, .widgetButton, .controlButton] {
            let h = Harness()
            let started = await h.gate.request(surface, at: h.time - 1)
            XCTAssertTrue(started, surface.rawValue)
            XCTAssertEqual(h.starts, 1, surface.rawValue)
            let again = await h.gate.request(surface, at: h.time)
            XCTAssertFalse(again, "already recording")
            XCTAssertEqual(h.starts, 1)
        }
    }

    func testStaleTapIsRefusedAndShowsTheNotice() async {
        let h = Harness()
        let started = await h.gate.request(.widgetButton, at: h.time - 5.5)
        XCTAssertFalse(started)
        XCTAssertEqual(h.starts, 0)
        XCTAssertEqual(h.notices.compactMap { $0 }.count, 1, "the Memos screen says to tap Record")
        let edge = await h.gate.request(.widgetButton, at: h.time - 5)
        XCTAssertTrue(edge, "5 s is inside the window")
    }

    func testTapWithoutATimeIsStale() async {
        let h = Harness()
        let started = await h.gate.request(.controlButton, at: nil)
        XCTAssertFalse(started)
        XCTAssertEqual(h.starts, 0)
    }

    func testLinkAndSiriNeverStart() async {
        for surface in [MemoStartSurface.link, .siriOrShortcut] {
            let h = Harness()
            let started = await h.gate.request(surface, at: h.time)
            XCTAssertFalse(started, surface.rawValue)
            await h.gate.sceneChanged(.active)
            XCTAssertEqual(h.starts, 0, surface.rawValue)
            XCTAssertEqual(h.notices.compactMap { $0 }.count, 1, "it opens Memos with Record ready")
        }
    }

    func testBackgroundSceneRefusesAndDoesNotHold() async {
        let h = Harness()
        h.scene = .background
        let started = await h.gate.request(.widgetButton, at: h.time)
        XCTAssertFalse(started)
        h.scene = .active
        await h.gate.sceneChanged(.active)
        XCTAssertEqual(h.starts, 0, "a refused tap does not start later")
    }

    func testInactiveSceneHoldsTheTapUntilActive() async {
        let h = Harness()
        h.scene = .inactive
        let held = await h.gate.request(.controlButton, at: h.time)
        XCTAssertFalse(held)
        XCTAssertEqual(h.starts, 0)
        h.time += 2
        h.scene = .active
        await h.gate.sceneChanged(.active)
        XCTAssertEqual(h.starts, 1, "2 s later, still inside the window")
        await h.gate.sceneChanged(.active)
        XCTAssertEqual(h.starts, 1, "a held tap is used once")
    }

    func testHeldTapThatGetsStaleIsRefused() async {
        let h = Harness()
        h.scene = .inactive
        _ = await h.gate.request(.controlButton, at: h.time)
        h.time += 6
        h.scene = .active
        await h.gate.sceneChanged(.active)
        XCTAssertEqual(h.starts, 0)
        XCTAssertEqual(h.notices.compactMap { $0 }.count, 1)
    }

    func testHeldTapDropsWhenTheAppGoesToTheBackground() async {
        let h = Harness()
        h.scene = .inactive
        _ = await h.gate.request(.widgetButton, at: h.time)
        await h.gate.sceneChanged(.background)
        h.scene = .active
        await h.gate.sceneChanged(.active)
        XCTAssertEqual(h.starts, 0)
    }

    /// The scene moving through every state with no tap starts nothing (what didEnterBackground, willResignActive and
    /// the scene notifications turn into: only `sceneChanged`).
    func testSceneChangesWithoutATapStartNothing() async {
        let h = Harness()
        for state in [MemoSceneState.inactive, .background, .inactive, .active, .inactive, .active] {
            await h.gate.sceneChanged(state)
        }
        XCTAssertEqual(h.starts, 0)
        XCTAssertFalse(h.recording)
    }

    func testTwoTapsAtOnceStartOnce() async {
        let h = Harness()
        async let a = h.gate.request(.inAppButton, at: h.time)
        async let b = h.gate.request(.inAppButton, at: h.time)
        let results = await [a, b]
        XCTAssertEqual(h.starts, 1)
        XCTAssertEqual(results.filter { $0 }.count, 1)
    }

    func testRefusedStartDoesNotLeaveItHeld() async {
        let h = Harness()
        h.outcome = .refusedPermission
        let started = await h.gate.request(.inAppButton, at: h.time)
        XCTAssertFalse(started)
        XCTAssertEqual(h.starts, 1)
        await h.gate.sceneChanged(.active)
        XCTAssertEqual(h.starts, 1)
    }

    // MARK: A held tap is never dropped silently

    /// The release does not depend on MainTabs' onChange having fired: the app becoming active is enough.
    func testHeldTapIsReleasedByDidBecomeActive() async {
        let h = Harness()
        h.scene = .inactive
        _ = await h.gate.request(.widgetButton, at: h.time)
        XCTAssertEqual(h.starts, 0)
        h.time += 1
        h.scene = .active
        h.center.post(name: UIApplication.didBecomeActiveNotification, object: nil)
        for _ in 0..<50 where h.starts == 0 { await Task.yield() }
        XCTAssertEqual(h.starts, 1)
        XCTAssertNil(h.gate.holdTask, "released, so nothing is left to expire")
    }

    func testHeldTapThatExpiresShowsTheNotice() async {
        let h = Harness()
        h.expiresAtOnce = true
        h.scene = .inactive
        _ = await h.gate.request(.controlButton, at: h.time)
        h.time += 6
        await h.gate.holdTask?.value
        XCTAssertEqual(h.starts, 0)
        XCTAssertEqual(h.notices.compactMap { $0 }.count, 1, "the button is never unexplained")
        h.scene = .active
        await h.gate.sceneChanged(.active)
        XCTAssertEqual(h.starts, 0, "an expired hold is gone")
    }

    func testDidEnterBackgroundDropsTheHold() async {
        let h = Harness()
        h.scene = .inactive
        _ = await h.gate.request(.widgetButton, at: h.time)
        h.center.post(name: UIApplication.didEnterBackgroundNotification, object: nil)
        for _ in 0..<20 { await Task.yield() }
        h.scene = .active
        h.center.post(name: UIApplication.didBecomeActiveNotification, object: nil)
        for _ in 0..<20 { await Task.yield() }
        XCTAssertEqual(h.starts, 0)
    }

    func testFutureStampIsRefused() async {
        let h = Harness()
        let ahead = await h.gate.request(.widgetButton, at: h.time + 2)
        XCTAssertFalse(ahead, "a stamp from the future is not a fresh tap")
        let slightly = await h.gate.request(.widgetButton, at: h.time + 0.5)
        XCTAssertTrue(slightly, "half a second of clock skew is fine")
    }

    // MARK: Intents and the route the app handles

    /// What AppModel installs in `WidgetRouter.open`: the route goes to the gate with its surface and tap time.
    private func wire(_ h: Harness) -> (restore: () -> Void, done: () async -> Void) {
        var tasks: [Task<Void, Never>] = []
        let saved = WidgetRouter.open
        WidgetRouter.open = { route, surface, at in
            XCTAssertEqual(route, "memos/record")
            tasks.append(Task { _ = await h.gate.request(surface, at: at) })
        }
        return ({ WidgetRouter.open = saved }, { for t in tasks { await t.value } })
    }

    func testWidgetAndControlButtonsStartOnce() async throws {
        let h = Harness()
        let w = wire(h)
        defer { w.restore() }
        _ = try await RecordMemoButtonIntent().perform()
        await w.done()
        XCTAssertEqual(h.starts, 1)

        let c = Harness()
        let w2 = wire(c)
        defer { w2.restore() }
        _ = try await RecordMemoControlIntent().perform()
        await w2.done()
        XCTAssertEqual(c.starts, 1)
    }

    func testSiriShortcutIntentsOpenMemosOnly() async throws {
        let h = Harness()
        let w = wire(h)
        defer { w.restore() }
        _ = try await StartMemoRecordingIntent().perform()
        _ = try await RecordMemoIntent().perform()
        await w.done()
        XCTAssertEqual(h.starts, 0)
        XCTAssertEqual(h.notices.compactMap { $0 }.count, 2, "one line per run")
    }

    func testIntentKindsAndDiscoverability() {
        let start: Any = StartMemoRecordingIntent()
        XCTAssertFalse(start is any LiveActivityIntent)
        if #available(iOS 18, *) { XCTAssertFalse(start is any AudioRecordingIntent) }
        XCTAssertFalse(RecordMemoButtonIntent.isDiscoverable, "Shortcuts cannot run the widget's button")
        XCTAssertFalse(RecordMemoControlIntent.isDiscoverable, "Shortcuts cannot run the control's button")
    }

    func testWidgetBodyLinkIsALink() {
        let route = WidgetRoute.route(from: WidgetRoute.url("memos/record"))
        XCTAssertEqual(route, "memos/record")
        XCTAssertEqual(MemoStartSurface.link.isTap, false)
        XCTAssertEqual([MemoStartSurface.inAppButton, .widgetButton, .controlButton].allSatisfy(\.isTap), true)
    }

    func testSurfaceNames() {
        XCTAssertEqual([MemoStartSurface.inAppButton, .widgetButton, .controlButton, .link, .siriOrShortcut].map(\.rawValue),
                       ["in_app_button", "widget_button", "control_button", "link", "siri_or_shortcut"])
    }

    // MARK: The Live Activity

    /// The Live Activity's real handler (installed by the app) on the app's own recorder: idle stays idle.
    func testLiveActivityCommandsNeverStartTheRealRecorder() async throws {
        let saved = MemoRecordingCommands.handle
        defer { MemoRecordingCommands.handle = saved }
        MemoRecordingCenter.install()
        _ = try await PauseMemoRecordingIntent().perform()
        _ = try await ResumeMemoRecordingIntent().perform()
        _ = try await StopMemoRecordingIntent().perform()
        MemoRecordingCommands.handle?(.resume)
        XCTAssertFalse(MemoRecordingCenter.recorder.isActive)
        XCTAssertEqual(MemoRecordingCenter.recorder.state, .idle)
    }

    func testLiveActivityIntentsSendOnlyTheirCommands() async throws {
        var sent: [MemoRecordingCommand] = []
        let saved = MemoRecordingCommands.handle
        MemoRecordingCommands.handle = { sent.append($0) }
        defer { MemoRecordingCommands.handle = saved }
        _ = try await PauseMemoRecordingIntent().perform()
        _ = try await ResumeMemoRecordingIntent().perform()
        _ = try await StopMemoRecordingIntent().perform()
        XCTAssertEqual(sent, [.pause, .resume, .stop])
    }
}
