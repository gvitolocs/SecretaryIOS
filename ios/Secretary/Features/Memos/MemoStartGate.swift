import Foundation
import UIKit

/// The microphone of the memo recorder starts only from a fresh owner gesture (RICH-06): a tap that
/// reaches the app while its scene is active, no more than `MemoStartGate.maxAge` seconds after the tap.
/// A stale or deferred route (stored earlier, applied on a later foreground) opens the Memos screen with the
/// record button ready, and does not start the mic.
@MainActor
protocol MemoStartTarget: AnyObject {
    var isRecording: Bool { get }
    func startRecording() async
}

@MainActor
enum MemoStartGate {
    static let maxAge: TimeInterval = 5

    enum Decision: Equatable {
        case start
        case refuse(reason: String)
    }

    /// Whether the scene is in the foreground right now (a test passes its own answer).
    static func sceneIsActive() -> Bool { UIApplication.shared.applicationState == .active }

    static func decide(tappedAt: Date, now: Date, sceneActive: Bool) -> Decision {
        if !sceneActive { return .refuse(reason: "not_active") }
        let age = now.timeIntervalSince(tappedAt)
        if age > maxAge || age < -1 { return .refuse(reason: "stale_route") }
        return .start
    }

    /// Starts the recording when the gesture is fresh; true when it did. Logs `memo.start` or `memo.start_refused`.
    @discardableResult
    static func request(via reason: MemoStartReason, tappedAt: Date, now: Date = Date(), sceneActive: Bool = MemoStartGate.sceneIsActive(),
                        target: some MemoStartTarget) async -> Bool {
        switch decide(tappedAt: tappedAt, now: now, sceneActive: sceneActive) {
        case let .refuse(why):
            DebugEvents.record("memo.start_refused", ["reason": why, "via": reason.rawValue,
                                                      "age_ms": Int(now.timeIntervalSince(tappedAt) * 1000)])
            return false
        case .start:
            if target.isRecording { return false }
            DebugEvents.record("memo.start", ["reason": reason.rawValue])
            await target.startRecording()
            return true
        }
    }
}

extension MemosStore: MemoStartTarget {
    var isRecording: Bool { recorder.isActive }
    func startRecording() async { await record() }
}
