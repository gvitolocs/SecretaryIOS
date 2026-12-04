import AppIntents
import SwiftUI
import WidgetKit

/// The Control Center / Lock Screen / Action button control: one tap opens the memo
/// recorder, which records when the app is active (see MemoRecordingActivity, MemoStartGate).
@available(iOS 18.0, *)
struct MemoRecordControl: ControlWidget {
    var body: some ControlWidgetConfiguration {
        StaticControlConfiguration(kind: "tech.getsecretary.app.memo-record") {
            ControlWidgetButton(action: StartMemoRecordingIntent()) {
                Label("Lucina memo", systemImage: "waveform")
            }
        }
        .displayName("Record a memo with Lucina")
        .description("Starts a voice memo at once. Lucina transcribes and summarises it.")
    }
}
