import ActivityKit
import AppIntents
import Foundation

// The voice-memo recording on the Lock Screen and in the Dynamic Island, like Voice Memos:
// timer, and pause/resume/stop buttons. Compiled into the app and the SecretaryWidgets
// extension. The buttons are LiveActivityIntents, which iOS runs in the app's process (the
// app is alive while it records); the app installs `MemoRecordingCommands.handle`. They pause,
// resume and stop a recording that exists; none can start one (RICH-06: the microphone starts
// only from a fresh tap on a record button, see MemoStartGate). The widget's and the control's buttons are
// `RecordMemoButtonIntent` and `RecordMemoControlIntent` (plain AppIntents, not offered to Shortcuts, opening the app);
// `StartMemoRecordingIntent` (Siri, App Shortcuts) only opens the Memos screen. A recording starts only when the
// app is active and the tap is under 5 s old. These used to be an AudioRecordingIntent and a LiveActivityIntent
// that started the mic backgrounded, also with the phone locked.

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

/// Siri, an AppShortcut or a Shortcuts automation: opens Secretary at the recorder and never starts the microphone
/// (they cannot prove a tap). Not a LiveActivityIntent or an AudioRecordingIntent (both run backgrounded).
struct StartMemoRecordingIntent: AppIntent {
    static let title: LocalizedStringResource = "Record a memo with Lucina"
    static let description = IntentDescription("Opens Secretary at the voice memo recorder. Tap Record there. Lucina transcribes and summarises it.")
    static let openAppWhenRun = true

    @MainActor
    func perform() async throws -> some IntentResult {
        let trace = DebugEvents.intent("start_memo_recording"); defer { trace.end() }
        WidgetRouter.openRecorder(.siriOrShortcut)
        return .result()
    }
}

/// The button on the Voice memo widget: a tap on a record button on screen. Not offered to Shortcuts, so only the
/// widget can run it.
struct RecordMemoButtonIntent: AppIntent {
    static let title: LocalizedStringResource = "Record a memo"
    static let isDiscoverable = false
    static let openAppWhenRun = true

    @MainActor
    func perform() async throws -> some IntentResult {
        let trace = DebugEvents.intent("record_memo_widget_button"); defer { trace.end() }
        WidgetRouter.openRecorder(.widgetButton)
        return .result()
    }
}

/// The button of the Control Center / Lock Screen control. Not offered to Shortcuts either.
struct RecordMemoControlIntent: AppIntent {
    static let title: LocalizedStringResource = "Record a memo"
    static let isDiscoverable = false
    static let openAppWhenRun = true

    @MainActor
    func perform() async throws -> some IntentResult {
        let trace = DebugEvents.intent("record_memo_control_button"); defer { trace.end() }
        WidgetRouter.openRecorder(.controlButton)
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
