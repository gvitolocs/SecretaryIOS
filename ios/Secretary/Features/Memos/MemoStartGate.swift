import Foundation
import SwiftUI
import UIKit

/// The memo microphone starts only from a TAP on a record button on screen (RICH-06): the in-app Record button, the
/// memo widget's button, the control's button. The tap must be at most `MemoStartGate.maxAge` seconds old when the app
/// acts on it, and the scene active; a tap that reaches an inactive scene waits for it to become active. A link
/// (`secretary://open/memos/record`), Siri, a Shortcut, a lifecycle callback or a Live Activity button never starts it:
/// the Memos screen opens with Record ready and a line that says to tap it.

enum MemoSceneState: Equatable {
    case active, inactive, background

    init(_ state: UIApplication.State) {
        switch state {
        case .active: self = .active
        case .inactive: self = .inactive
        default: self = .background
        }
    }

    init(_ phase: ScenePhase) {
        switch phase {
        case .active: self = .active
        case .inactive: self = .inactive
        default: self = .background
        }
    }
}

/// How a start that passed the gate ended (the `outcome` of `memo.start`).
enum MemoStartOutcome: String {
    case started
    case refusedPermission = "refused_permission"
    case busy
}

/// Proof that the gate let a start through: `MemosStore.record(_:)` takes one, and only the gate can make it.
struct MemoTap {
    let surface: MemoStartSurface
    fileprivate init(surface: MemoStartSurface) { self.surface = surface }
}

#if DEBUG
extension MemoTap {
    /// The DEBUG self-tests started by a launch argument (no route, no lifecycle callback).
    static let selfTest = MemoTap(surface: .inAppButton)
}
#endif

@MainActor
final class MemoStartGate {
    static let maxAge: TimeInterval = 5
    static let notice = String(localized: "Tap Record to start")

    var scene: @MainActor () -> MemoSceneState
    var clock: () -> TimeInterval
    var isRecording: @MainActor () -> Bool
    var start: @MainActor (MemoTap) async -> MemoStartOutcome
    /// The line the Memos screen shows after a refusal (nil clears it).
    var onNotice: (String?) -> Void = { _ in }

    private var held: (surface: MemoStartSurface, at: TimeInterval?)?
    private var starting = false
    /// Waits out the 5 s of a held tap and refuses it with the notice if nothing released it (nil when nothing is held).
    private(set) var holdTask: Task<Void, Never>?
    private let sleep: (TimeInterval) async -> Void
    private var observers: [NSObjectProtocol] = []

    /// `center` is where the app's lifecycle notifications come from: the gate releases (or drops) a held tap on
    /// `didBecomeActive` / `didEnterBackground` itself, so it never depends on a SwiftUI onChange having fired.
    init(scene: @escaping @MainActor () -> MemoSceneState, clock: @escaping () -> TimeInterval = MemoClock.now,
         center: NotificationCenter = .default,
         sleep: @escaping (TimeInterval) async -> Void = { try? await Task.sleep(for: .seconds($0)) },
         isRecording: @escaping @MainActor () -> Bool, start: @escaping @MainActor (MemoTap) async -> MemoStartOutcome) {
        self.scene = scene
        self.clock = clock
        self.sleep = sleep
        self.isRecording = isRecording
        self.start = start
        observers.append(center.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in await self?.sceneChanged(.active) }
        })
        observers.append(center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in await self?.sceneChanged(.background) }
        })
    }

    /// A record route from `surface`, tapped at `at` (`MemoClock`). True when it started a recording.
    @discardableResult
    func request(_ surface: MemoStartSurface, at: TimeInterval?) async -> Bool {
        guard surface.isTap else { return refuse("not_a_tap", surface, at) }
        if starting || isRecording() { return false }
        switch scene() {
        case .background: return refuse("not_active", surface, at)
        case .inactive:
            hold(surface, at)
            return false
        case .active: return await begin(surface, at)
        }
    }

    /// The scene changed: a held tap starts when it becomes active (if still fresh), and is dropped in the background.
    func sceneChanged(_ state: MemoSceneState) async {
        guard let tap = held else { return }
        switch state {
        case .active:
            release()
            if !starting, !isRecording() { await begin(tap.surface, tap.at) }
        case .background:
            release()
            refuse("not_active", tap.surface, tap.at)
        case .inactive:
            break
        }
    }

    private func hold(_ surface: MemoStartSurface, _ at: TimeInterval?) {
        holdTask?.cancel()
        held = (surface, at)
        let remaining = max(0, Self.maxAge - (at.map { clock() - $0 } ?? Self.maxAge))
        holdTask = Task { [weak self] in
            await self?.sleep(remaining)
            guard !Task.isCancelled, let self, let tap = self.held else { return }
            self.release()
            self.refuse("stale_route", tap.surface, tap.at)
        }
    }

    private func release() {
        held = nil
        holdTask?.cancel()
        holdTask = nil
    }

    @discardableResult
    private func begin(_ surface: MemoStartSurface, _ at: TimeInterval?) async -> Bool {
        guard let at, case let age = clock() - at, age <= Self.maxAge, age >= -1 else { return refuse("stale_route", surface, at) }
        starting = true
        defer { starting = false }
        let outcome = await start(MemoTap(surface: surface))
        DebugEvents.record("memo.start", ["via": surface.rawValue, "outcome": outcome.rawValue])
        onNotice(nil)
        return outcome == .started
    }

    @discardableResult
    private func refuse(_ reason: String, _ surface: MemoStartSurface, _ at: TimeInterval?) -> Bool {
        var fields: [String: Any] = ["reason": reason, "via": surface.rawValue]
        if let at { fields["age_ms"] = Int((clock() - at) * 1000) }
        DebugEvents.record("memo.start_refused", fields)
        onNotice(Self.notice)
        return false
    }
}
