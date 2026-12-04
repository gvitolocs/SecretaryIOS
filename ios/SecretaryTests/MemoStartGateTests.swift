import AppIntents
import UIKit
import XCTest
@testable import Secretary

/// RICH-06: the memo microphone starts only from a fresh owner gesture. No audio hardware: a fake target counts starts.
@MainActor
final class MemoStartGateTests: XCTestCase {
    @MainActor private final class FakeTarget: MemoStartTarget {
        var isRecording = false
        var starts = 0
        func startRecording() async { starts += 1; isRecording = true }
    }

    private let now = Date(timeIntervalSince1970: 1_800_000_000)

    func testFreshTapWhileActiveStarts() async {
        let target = FakeTarget()
        let started = await MemoStartGate.request(via: .widget, tappedAt: now.addingTimeInterval(-1), now: now, sceneActive: true, target: target)
        XCTAssertTrue(started)
        XCTAssertEqual(target.starts, 1)
    }

    func testStaleRouteIsRefused() async {
        let target = FakeTarget()
        let started = await MemoStartGate.request(via: .widget, tappedAt: now.addingTimeInterval(-5.5), now: now, sceneActive: true, target: target)
        XCTAssertFalse(started)
        XCTAssertEqual(target.starts, 0)
        XCTAssertEqual(MemoStartGate.decide(tappedAt: now.addingTimeInterval(-60), now: now, sceneActive: true), .refuse(reason: "stale_route"))
        XCTAssertEqual(MemoStartGate.decide(tappedAt: now.addingTimeInterval(-5), now: now, sceneActive: true), .start, "5 s is the limit, inclusive")
    }

    func testRouteWhileNotActiveIsRefused() async {
        let target = FakeTarget()
        let started = await MemoStartGate.request(via: .control, tappedAt: now, now: now, sceneActive: false, target: target)
        XCTAssertFalse(started)
        XCTAssertEqual(target.starts, 0)
        XCTAssertEqual(MemoStartGate.decide(tappedAt: now, now: now, sceneActive: false), .refuse(reason: "not_active"))
    }

    func testAlreadyRecordingDoesNotStartAgain() async {
        let target = FakeTarget()
        target.isRecording = true
        let started = await MemoStartGate.request(via: .inAppButton, tappedAt: now, now: now, sceneActive: true, target: target)
        XCTAssertFalse(started)
        XCTAssertEqual(target.starts, 0)
    }

    func testReasonsAreTheDocumentedOnes() {
        XCTAssertEqual([MemoStartReason.widget, .control, .intent, .inAppButton].map(\.rawValue), ["widget", "control", "intent", "in_app_button"])
    }

    /// The Live Activity's buttons pause, resume and stop; the commands they send have no start, and the start
    /// intent is neither a LiveActivityIntent nor an AudioRecordingIntent (both run backgrounded).
    func testLiveActivityIntentsCannotStart() async throws {
        let target = FakeTarget()
        var sent: [MemoRecordingCommand] = []
        let saved = MemoRecordingCommands.handle
        MemoRecordingCommands.handle = { sent.append($0) }
        defer { MemoRecordingCommands.handle = saved }

        _ = try await PauseMemoRecordingIntent().perform()
        _ = try await ResumeMemoRecordingIntent().perform()
        _ = try await StopMemoRecordingIntent().perform()
        XCTAssertEqual(sent, [.pause, .resume, .stop])
        XCTAssertEqual(target.starts, 0)

        let start: Any = StartMemoRecordingIntent()
        XCTAssertFalse(start is any LiveActivityIntent)
        if #available(iOS 18, *) { XCTAssertFalse(start is any AudioRecordingIntent) }
    }

    /// The start intent only hands the app a route (opened with the app, gated); it never touches the recorder itself.
    func testStartIntentOnlyRoutes() async throws {
        var routed: [(String, MemoStartReason)] = []
        let saved = WidgetRouter.open
        WidgetRouter.open = { routed.append(($0, $1)) }
        defer { WidgetRouter.open = saved }
        _ = try await StartMemoRecordingIntent().perform()
        XCTAssertEqual(routed.map(\.0), ["memos/record"])
        XCTAssertEqual(routed.map(\.1), [.intent])
    }

    func testLifecycleNotificationsNeverStart() async {
        let target = FakeTarget()
        let center = NotificationCenter.default
        for name in [UIApplication.didEnterBackgroundNotification, UIApplication.willResignActiveNotification,
                     UIApplication.didBecomeActiveNotification, UIApplication.willEnterForegroundNotification,
                     UIScene.didEnterBackgroundNotification, UIScene.willDeactivateNotification] {
            center.post(name: name, object: nil)
        }
        try? await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(target.starts, 0)
        XCTAssertFalse(target.isRecording)
        XCTAssertFalse(MemoRecordingCenter.recorder.isActive, "the app's own recorder stays idle too")
    }
}
