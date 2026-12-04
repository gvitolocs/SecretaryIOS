import ActivityKit
import AppIntents
import Foundation

// The voice-memo recording on the Lock Screen and in the Dynamic Island, like Voice Memos:
// timer, and pause/resume/stop buttons. Compiled into the app and the SecretaryWidgets
// extension. The buttons are LiveActivityIntents, which iOS runs in the app's process (the
// app is alive while it records); the app installs `MemoRecordingCommands.handle`. They pause,
// resume and stop a recording that exists; none can start one (RICH-06: the microphone starts
// only from a fresh owner gesture, see MemoStartGate). `StartMemoRecordingIntent` (the control,
// the widget, Shortcuts) is a plain AppIntent that opens the app at the recorder; it records
// only when the app is active and the tap is under 5 s old. It was an AudioRecordingIntent and
// a LiveActivityIntent that started the mic backgrounded, also with the phone locked.

struct MemoRecordingAttributes: ActivityAttributes {
    struct ContentState: Codable, Hashable {
        var paused: Bool
        /// Recorded seconds when this state was sent.
        var elapsed: Double
        /// When that was (the running timer counts on from it).
        var at: Date
        /// True when a call or another app paused it.
        var interrupted: Bool = false

        /// The date a running `Text(timerInterval:)` starts from.
        var timerStart: Date { at.addingTimeInterval(-elapsed) }
    }

    var startedAt: Date
}

enum MemoRecordingCommand: String, Sendable {
    case pause, resume, stop
}

enum MemoRecordingCommands {
    /// Set by the app at launch; nil in the widget extension (never runs the intents).
    @MainActor static var handle: ((MemoRecordingCommand) -> Void)?
}

/// Not a LiveActivityIntent or an AudioRecordingIntent: those run backgrounded and could start the
/// microphone with nobody looking. This opens the app (the phone must be unlocked) and the route is gated.
struct StartMemoRecordingIntent: AppIntent {
    static let title: LocalizedStringResource = "Record a memo with Lucina"
    static let description = IntentDescription("Opens Secretary at the voice memo recorder and records when the app is active. Lucina transcribes and summarises it.")
    static let openAppWhenRun = true

    @MainActor
    func perform() async throws -> some IntentResult {
        let trace = DebugEvents.intent("start_memo_recording"); defer { trace.end() }
        if let open = WidgetRouter.open {
            open("memos/record", .intent)
        } else {
            WidgetRouter.pending = PendingRoute(route: "memos/record", via: .intent, at: Date())
        }
        return .result()
    }
}

struct PauseMemoRecordingIntent: LiveActivityIntent {
    static let title: LocalizedStringResource = "Pause recording"

    @MainActor
    func perform() async throws -> some IntentResult {
        let trace = DebugEvents.intent("pause_memo_recording"); defer { trace.end() }
        MemoRecordingCommands.handle?(.pause)
        return .result()
    }
}

struct ResumeMemoRecordingIntent: LiveActivityIntent {
    static let title: LocalizedStringResource = "Resume recording"

    @MainActor
    func perform() async throws -> some IntentResult {
        let trace = DebugEvents.intent("resume_memo_recording"); defer { trace.end() }
        MemoRecordingCommands.handle?(.resume)
        return .result()
    }
}

struct StopMemoRecordingIntent: LiveActivityIntent {
    static let title: LocalizedStringResource = "Stop and save recording"

    @MainActor
    func perform() async throws -> some IntentResult {
        let trace = DebugEvents.intent("stop_memo_recording"); defer { trace.end() }
        MemoRecordingCommands.handle?(.stop)
        return .result()
    }
}
