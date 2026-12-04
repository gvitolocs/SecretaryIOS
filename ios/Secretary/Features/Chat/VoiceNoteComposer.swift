import AVFoundation
import SwiftUI
import UIKit

enum VoiceMicPermission { case undetermined, denied, granted }

/// What the controller needs from the audio and the chat: a seam so the state machine runs without a
/// microphone (tests use a fake; `StoreVoiceBackend` is the real one).
///
/// Contract: while a note records, nothing leaves the phone. `start` only captures to a local file; the upload
/// begins in `deliver`, which the controller calls only for an owner's send.
@MainActor
protocol VoiceNoteBackend: AnyObject {
    var isReady: Bool { get }
    var micPermission: VoiceMicPermission { get }
    var meter: (any VoiceMeter)? { get }

    func requestPermission()
    /// Nothing may play while recording (voice notes, Lucina's voice, a message read aloud).
    func silenceAudio()
    /// Starts capturing to a local file; false: it did not start (`onProblem` got the reason, if there is one).
    func start(onProblem: @escaping (String) -> Void) async -> Bool
    /// Stops capturing and returns the file. Nil: too short, or nothing recorded.
    func finish() -> VoiceNote?
    /// Stops and throws the capture away. Safe when nothing records.
    func discard()
    /// Uploads the note as a voice message. False: it was not taken (no chat); the caller keeps the note.
    func deliver(_ note: VoiceNote, onFailure: @escaping (String) -> Void) -> Bool
}

/// The mic button's state machine, Telegram style:
/// - press and hold: records (`holding`); let go: sends;
/// - slide left past 100 pt: cancels; slide up past 80 pt: locks (`locked`, hands-free);
/// - locked: a tap on the send button sends, the trash discards;
/// - under half a second: thrown away with a "Hold to record" tip;
/// - VoiceOver: double-tap starts a locked recording, double-tap again sends.
///
/// Nothing sends itself, nothing leaves the phone before an owner's send, and nothing records unattended:
/// - the audio is a local file until the owner sends it;
/// - a touch the system cancels while the app goes to the background (or went inactive a moment before)
///   discards the note; while the app stays in the foreground (Control Center, a call banner) it locks the
///   recording (`LockReason.systemCancel`);
/// - going to the background discards a recording that is held or starting and stops one the system locked
///   into a draft; one the owner locked (slide up, VoiceOver) goes on;
/// - shortly before ten minutes it stops into a draft, which the owner sends or discards.
///
/// The chat store owns the one controller, so a draft survives tab changes; the app's scene observer feeds
/// `sceneChanged`.
@Observable
@MainActor
final class VoiceNoteController {
    enum Phase: Equatable { case idle, starting, holding, locked }

    /// How a recording came to be locked. Only the owner's own gestures count as deliberate.
    enum LockReason: String, Equatable {
        case slideUp = "slide_up"
        case voiceover
        case systemCancel = "system_cancel"
    }

    enum SendReason: String { case release, tap, voiceover }
    enum DraftReason: String { case cap, background }
    enum CancelReason: String {
        case slideLeft = "slide_left"
        case trash
        case background
        case systemCancelLeaving = "system_cancel_leaving"
        case signOut = "sign_out"
    }

    /// Inactive and then in the background within this long is one departure from the foreground.
    static let leavingGrace: TimeInterval = 1
    /// Recording stops this long before `VoiceNote.maxDuration`.
    static let capMargin: TimeInterval = 10

    private(set) var phase: Phase = .idle
    /// Why the locked recording is locked (nil when it is not).
    private(set) var lockReason: LockReason?
    /// A recording that stopped by itself (the cap, the background): kept as a file, never sent until the owner says so.
    private(set) var draft: VoiceNote?
    /// The finger's offset from where it went down (global points).
    private(set) var translation: CGSize = .zero
    /// "Hold to record" after a tap that was too short.
    private(set) var tip: String?
    /// A short problem under the composer (microphone refused or busy, send failed); clears itself.
    private(set) var error: String? {
        didSet {
            errorTask?.cancel()
            guard error != nil else { return }
            errorTask = Task { [weak self] in
                try? await Task.sleep(for: .seconds(6))
                if !Task.isCancelled { self?.error = nil }
            }
        }
    }
    @ObservationIgnored private var errorTask: Task<Void, Never>?

    @ObservationIgnored private let backend: any VoiceNoteBackend
    /// DebugEvents in the app; tests collect them.
    @ObservationIgnored var log: @MainActor (String, [String: Any]) -> Void = { DebugEvents.record($0, $1) }
    @ObservationIgnored var now: @MainActor () -> Date = { Date() }
    /// The finger is down on the button (the current touch began).
    @ObservationIgnored private var touching = false
    /// This touch locked the recording: lifting it must not send.
    @ObservationIgnored private var lockedThisTouch = false
    /// This touch began on the locked recording's send button.
    @ObservationIgnored private var touchOnLocked = false
    /// The finger lifted while the recorder was still starting.
    @ObservationIgnored private var releasedWhileStarting: VoiceGesture.Release?
    /// Lock as soon as the recorder runs (VoiceOver started it, or the system cancelled the touch meanwhile).
    @ObservationIgnored private var lockWhenStarted: LockReason?
    /// The scene's last phase, and when it went inactive (nil: it is not inactive).
    @ObservationIgnored private var scene: ScenePhase = .active
    @ObservationIgnored private var resignedAt: Date?
    /// Wall clock of the recording's start: the recorder's own clock stops while it is paused (a call).
    @ObservationIgnored private var recordingStartedAt: Date?
    /// Bumped by every start and every reset: a start that finishes late sees it changed and does nothing.
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var watchdog: Task<Void, Never>?
    @ObservationIgnored private var tipTask: Task<Void, Never>?
    @ObservationIgnored private(set) var startTask: Task<Void, Never>?

    init(backend: any VoiceNoteBackend) {
        self.backend = backend
    }

    var isRecording: Bool { phase != .idle }
    /// What the recording bar reads.
    var meter: (any VoiceMeter)? { backend.meter }

    // MARK: Touches

    func touchChanged(_ value: CGSize) {
        if !touching {
            touching = true
            lockedThisTouch = false
            touchOnLocked = phase == .locked
            translation = .zero
            if phase == .idle { begin(locked: nil) }
            return
        }
        guard !touchOnLocked else { return }
        translation = value
        guard phase == .holding else { return }
        switch VoiceGesture.outcome(value) {
        case .cancel: cancel(reason: .slideLeft)
        case .lock: lock(.slideUp)
        case .keep: break
        }
    }

    func touchEnded(_ value: CGSize) {
        defer {
            touching = false
            touchOnLocked = false
            lockedThisTouch = false
            translation = .zero
        }
        if touchOnLocked {
            if phase == .locked, VoiceGesture.isTap(value) { send(reason: .tap) }
            return
        }
        if lockedThisTouch { return }
        switch phase {
        case .starting:
            releasedWhileStarting = VoiceGesture.release(value)
        case .holding:
            switch VoiceGesture.release(value) {
            case .send: send(reason: .release)
            case .cancel: cancel(reason: .slideLeft)
            case .lock: lock(.slideUp)
            }
        case .idle, .locked:
            break
        }
    }

    /// The system took the touch away without an end. In the background that is the app going away: the note
    /// is discarded. In the foreground (Control Center, a call banner) the recording is kept, locked by the
    /// system, which is not the owner's lock: it never sends itself, and the background turns it into a draft.
    func touchCancelled() {
        guard touching else { return }
        touching = false
        touchOnLocked = false
        translation = .zero
        if scene == .background {
            if phase == .holding || phase == .starting { cancel(reason: .systemCancelLeaving) }
            return
        }
        if phase == .holding { lock(.systemCancel) }
        if phase == .starting { lockWhenStarted = .systemCancel }
    }

    // MARK: Scene

    /// The scene's phase changed (the app's scene observer passes it in). Going to the background ends what the
    /// owner is not holding on to; nothing records, or sends, behind their back.
    func sceneChanged(_ newScene: ScenePhase) {
        let resigned = resignedAt
        scene = newScene
        switch newScene {
        case .active:
            resignedAt = nil
        case .inactive:
            if resigned == nil { resignedAt = now() }
        case .background:
            resignedAt = nil
            leaveForeground(afterInactiveFor: resigned.map { now().timeIntervalSince($0) })
        @unknown default:
            break
        }
    }

    private func leaveForeground(afterInactiveFor inactive: TimeInterval?) {
        switch phase {
        case .idle:
            break
        case .starting, .holding:
            cancel(reason: .background)
        case .locked:
            guard lockReason == .systemCancel else { return }
            // The touch was cancelled by this departure itself (inactive, then background within a moment).
            if let inactive, inactive < Self.leavingGrace {
                cancel(reason: .systemCancelLeaving)
            } else {
                stopToDraft(.background)
            }
        }
    }

    /// Sign-out: nothing records and no draft stays on the phone.
    func discardAll() {
        if phase != .idle { cancel(reason: .signOut) }
        if let note = draft {
            draft = nil
            try? FileManager.default.removeItem(at: note.url)
        }
    }

    // MARK: VoiceOver

    /// Double-tap: starts a locked recording; again: sends it.
    func accessibilityToggle() {
        switch phase {
        case .idle: begin(locked: .voiceover)
        case .holding, .locked: send(reason: .voiceover)
        case .starting: break
        }
    }

    // MARK: Actions

    private func begin(locked: LockReason?) {
        guard draft == nil, backend.isReady else { return }
        error = nil
        tip = nil
        switch backend.micPermission {
        case .undetermined:
            // First use: the system prompt takes the touch; the next press records.
            backend.requestPermission()
            return
        case .denied:
            error = String(localized: "Secretary can't use the microphone. Allow it in Settings › Privacy › Microphone.")
            return
        case .granted:
            break
        }
        backend.silenceAudio()
        phase = .starting
        releasedWhileStarting = nil
        lockWhenStarted = locked
        generation += 1
        let token = generation
        let earlier = startTask
        Haptics.light()
        startTask = Task {
            // A take that was cancelled while it was starting finishes first (and throws its recording away):
            // every take owns its own recording, so the new one can never adopt the old one.
            await earlier?.value
            guard token == generation, phase == .starting else { return }
            let started = await backend.start { [weak self] in self?.error = $0 }
            guard token == generation, phase == .starting else {
                // Discarded (signed out, left the foreground) while starting; a newer recording is not touched.
                if started, phase == .idle { backend.discard() }
                return
            }
            guard started else {
                phase = .idle
                return
            }
            phase = .holding
            recordingStartedAt = now()
            startWatchdog()
            log("voice.start", [:])
            if let reason = lockWhenStarted {
                if reason == .systemCancel, scene == .background {
                    cancel(reason: .systemCancelLeaving)
                    return
                }
                lock(reason)
                lockedThisTouch = touching
                if reason == .voiceover {
                    UIAccessibility.post(notification: .announcement, argument: String(localized: "Recording. Double-tap to send."))
                }
            } else if let release = releasedWhileStarting {
                switch release {
                case .send: send(reason: .release)
                case .cancel: cancel(reason: .slideLeft)
                case .lock: lock(.slideUp)
                }
            } else {
                switch VoiceGesture.outcome(translation) {
                case .cancel: cancel(reason: .slideLeft)
                case .lock: lock(.slideUp)
                case .keep: break
                }
            }
        }
    }

    private func lock(_ reason: LockReason) {
        guard phase == .holding else { return }
        phase = .locked
        lockReason = reason
        lockedThisTouch = touching
        translation = .zero
        Haptics.light()
        log("voice.lock", ["reason": reason.rawValue])
    }

    /// Stops and sends; a note under half a second is dropped with the tip. If the chat is gone the note
    /// is kept as a draft with the error.
    func send(reason: SendReason = .tap) {
        guard phase == .holding || phase == .locked, backend.isReady else { return }
        let note = backend.finish()
        reset()
        guard let note else {
            showTip()
            return
        }
        Haptics.light()
        guard handOver(note) else {
            draft = note
            return
        }
        log("voice.send", ["reason": reason.rawValue])
    }

    /// Stops a recording the owner did not ask to send (the cap, the background) and keeps it as a draft.
    private func stopToDraft(_ reason: DraftReason) {
        guard phase == .holding || phase == .locked else { return }
        let note = backend.finish()
        reset()
        guard let note else { return }
        draft = note
        log("voice.stop_to_draft", ["reason": reason.rawValue])
    }

    /// Sends the draft the owner reviewed; it stays a draft until the chat has taken it.
    func sendDraft() {
        guard let note = draft else { return }
        Haptics.light()
        guard handOver(note) else { return }
        draft = nil
        log("voice.send", ["reason": SendReason.tap.rawValue])
    }

    private func handOver(_ note: VoiceNote) -> Bool {
        let taken = backend.deliver(note) { [weak self] in self?.error = $0 }
        if !taken { error = String(localized: "Couldn't send this. Try again.") }
        return taken
    }

    /// Throws the draft away (its file too).
    func discardDraft() {
        guard let note = draft else { return }
        draft = nil
        try? FileManager.default.removeItem(at: note.url)
        Haptics.light()
        log("voice.cancel", ["reason": CancelReason.trash.rawValue])
    }

    /// Throws the recording away (slide left, or the trash when locked).
    func cancel(reason: CancelReason = .trash) {
        guard phase != .idle else { return }
        // Also while starting: the recorder may be coming up right now, and that take must not survive.
        backend.discard()
        reset()
        // Sliding left keeps the finger down: its moves must not start a new recording.
        if reason != .slideLeft { touching = false }
        Haptics.light()
        log("voice.cancel", ["reason": reason.rawValue])
    }

    private func reset() {
        generation += 1
        startTask?.cancel()
        phase = .idle
        lockReason = nil
        translation = .zero
        releasedWhileStarting = nil
        lockWhenStarted = nil
        recordingStartedAt = nil
        watchdog?.cancel()
        watchdog = nil
    }

    private func showTip() {
        tip = String(localized: "Hold to record")
        tipTask?.cancel()
        tipTask = Task {
            try? await Task.sleep(for: .seconds(1.6))
            if !Task.isCancelled { tip = nil }
        }
    }

    /// Stops into a draft just before the ten-minute cap; notices a recorder that stopped by itself (audio system reset).
    private func startWatchdog() {
        watchdog?.cancel()
        watchdog = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(250))
                guard let self else { return }
                if self.watchdogTick() { return }
            }
        }
    }

    /// One look at the recorder; true: the watchdog is done.
    func watchdogTick() -> Bool {
        guard phase == .holding || phase == .locked, let recorder = meter else { return true }
        if !recorder.isActive {
            error = recorder.error
            backend.discard()
            reset()
            return true
        }
        let limit = VoiceNote.maxDuration - Self.capMargin
        // A paused recording (an interruption) does not advance `elapsed` but still holds the microphone session.
        let wall = recordingStartedAt.map { now().timeIntervalSince($0) } ?? 0
        if recorder.elapsed >= limit || wall >= limit {
            stopToDraft(.cap)
            return true
        }
        return false
    }
}

/// The recorder the real backend drives (`MemoRecorder`; tests use a fake that needs no microphone).
@MainActor
protocol VoiceNoteRecording: VoiceMeter {
    func start() async
    func stop() -> FinishedRecording?
    func discard()
}

extension MemoRecorder: VoiceNoteRecording {}

/// What the real backend needs from the chat store. There is deliberately no voice socket in it: audio leaves the
/// phone only through `uploadVoiceNote`.
@MainActor
protocol VoiceNoteChat: AnyObject {
    var voiceRecorder: any VoiceNoteRecording { get }
    func takeReply() -> TimelineItem?
    @discardableResult func beginReply(_ item: TimelineItem) -> Bool
    func uploadVoiceNote(_ note: VoiceNote, replyTo: String?) async -> Bool
}

extension ChatStore: VoiceNoteChat {
    var voiceRecorder: any VoiceNoteRecording { noteRecorder }
    func uploadVoiceNote(_ note: VoiceNote, replyTo: String?) async -> Bool {
        await sendVoiceNote(note, replyTo: replyTo)
    }
}

/// The real thing: the chat's AAC recorder (a local file) and its upload.
///
/// Every take owns its own recording. `takes` counts them: `start` notes its number, and when `discard` (or a newer
/// take) has moved the counter on by the time the recorder is up, that recording is thrown away, file and all. A
/// recorder that is already running at `start` belongs to an abandoned take and is never adopted.
@MainActor
final class StoreVoiceBackend: VoiceNoteBackend {
    private weak var chat: (any VoiceNoteChat)?
    private var takes = 0

    init(chat: any VoiceNoteChat) {
        self.chat = chat
    }

    var isReady: Bool { chat != nil }
    var meter: (any VoiceMeter)? { chat?.voiceRecorder }

    var micPermission: VoiceMicPermission {
        switch AVAudioApplication.shared.recordPermission {
        case .undetermined: .undetermined
        case .denied: .denied
        default: .granted
        }
    }

    func requestPermission() {
        Task { _ = await AVAudioApplication.requestRecordPermission() }
    }

    func silenceAudio() {
        ChatAudio.shared.stopAll()
    }

    /// Records AAC to a file. The voice socket is not opened here: audio leaves only in `deliver`.
    func start(onProblem: @escaping (String) -> Void) async -> Bool {
        guard let recorder = chat?.voiceRecorder else { return false }
        // Whatever is running now is an earlier take's: never the new note's audio.
        if recorder.isActive { recorder.discard() }
        takes += 1
        let take = takes
        await recorder.start()
        guard take == takes else {
            // Cancelled (or replaced) while the recorder was coming up: this take's recording must not live on.
            if recorder.isActive { recorder.discard() }
            return false
        }
        if !recorder.isActive, let problem = recorder.error { onProblem(problem) }
        return recorder.isActive
    }

    func finish() -> VoiceNote? {
        guard let recorder = chat?.voiceRecorder else { return nil }
        let levels = recorder.levelHistory
        guard let finished = recorder.stop() else { return nil }
        return VoiceNote(url: finished.url, duration: finished.duration, levels: levels, recordedAt: finished.startedAt)
    }

    /// Ends the current take, started or still starting.
    func discard() {
        takes += 1
        if let recorder = chat?.voiceRecorder, recorder.isActive { recorder.discard() }
    }

    func deliver(_ note: VoiceNote, onFailure: @escaping (String) -> Void) -> Bool {
        guard let chat else { return false }
        // A reply when the quote bar is up (swipe left before recording).
        let reply = chat.takeReply()
        Task {
            if !(await chat.uploadVoiceNote(note, replyTo: reply?.id)) {
                try? FileManager.default.removeItem(at: note.url)
                if let reply { chat.beginReply(reply) }
                onFailure(String(localized: "Couldn't send this. Try again."))
            }
        }
        return true
    }
}

enum Haptics {
    @MainActor static func light() {
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
    }
}

/// The mic in place of the send button. One view across idle, holding and locked, so the touch that
/// started a recording keeps being tracked while the composer turns into the recording bar.
struct VoiceMicButton: View {
    @Bindable var voice: VoiceNoteController
    @GestureState private var pressing = false

    private var holding: Bool { voice.phase == .holding || voice.phase == .starting }
    private var locked: Bool { voice.phase == .locked }

    var body: some View {
        ZStack {
            if locked {
                Image(systemName: "arrow.up.circle.fill")
                    .font(.system(size: 34))
                    .symbolRenderingMode(.hierarchical)
                    .foregroundStyle(Theme.accent)
            } else {
                Image(systemName: "mic.fill")
                    .font(.system(size: holding ? 22 : 18, weight: .semibold))
                    .foregroundStyle(holding ? Color.white : Theme.accent)
                    .frame(width: holding ? 58 : 34, height: holding ? 58 : 34)
                    .background(holding ? AnyShapeStyle(Theme.accentFill) : AnyShapeStyle(Theme.accentSoft), in: Circle())
            }
        }
        .frame(width: 38, height: 38)
        .offset(x: holding ? max(-VoiceGesture.cancelDistance, min(0, voice.translation.width)) : 0,
                y: holding ? max(-VoiceGesture.lockDistance, min(0, voice.translation.height)) : 0)
        .animation(.spring(response: 0.25, dampingFraction: 0.8), value: voice.phase)
        .overlay(alignment: .bottom) {
            if holding { lockHint.offset(y: -64) }
        }
        .overlay(alignment: .topTrailing) {
            if let tip = voice.tip {
                Text(tip)
                    .font(.caption.weight(.semibold))
                    .fixedSize()
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(.regularMaterial, in: Capsule())
                    .offset(y: -40)
                    .transition(.opacity)
                    .accessibilityIdentifier("voiceNoteTip")
            }
        }
        .contentShape(Rectangle())
        .gesture(
            DragGesture(minimumDistance: 0, coordinateSpace: .global)
                .updating($pressing) { _, state, _ in state = true }
                .onChanged { voice.touchChanged($0.translation) }
                .onEnded { voice.touchEnded($0.translation) }
        )
        .onChange(of: pressing) { _, down in
            // A touch the system cancelled resets the gesture state without calling onEnded.
            guard !down else { return }
            Task { @MainActor in voice.touchCancelled() }
        }
        .accessibilityElement()
        .accessibilityAddTraits(.isButton)
        .accessibilityLabel(Text(voice.isRecording ? "Send voice note" : "Record voice note"))
        .accessibilityHint(Text(voice.isRecording ? "Double-tap to send." : "Double-tap to start recording, double-tap again to send."))
        .accessibilityAction { voice.accessibilityToggle() }
        .accessibilityIdentifier("chatMic")
    }

    /// The lock above the button while holding: it rises with the finger and closes at the threshold.
    private var lockHint: some View {
        let progress = min(1, VoiceGesture.lockProgress(voice.translation))
        return VStack(spacing: 4) {
            Image(systemName: progress >= 1 ? "lock.fill" : "lock.open")
                .font(.system(size: 15, weight: .semibold))
            Image(systemName: "chevron.up")
                .font(.system(size: 11, weight: .bold))
                .opacity(1 - progress)
        }
        .foregroundStyle(Theme.accent)
        .frame(width: 36, height: 58)
        .background(.regularMaterial, in: Capsule())
        .offset(y: -progress * 24)
        .accessibilityHidden(true)
    }
}

/// What takes the place of the attach button and the text field while a note records: the red dot and
/// the time, the live waveform, and "‹ slide to cancel" (holding) or the trash (locked).
struct VoiceRecordingBar: View {
    @Bindable var voice: VoiceNoteController
    let recorder: any VoiceMeter

    var body: some View {
        HStack(spacing: 10) {
            if voice.phase == .locked {
                Button { voice.cancel() } label: {
                    Image(systemName: "trash")
                        .font(.system(size: 19))
                        .foregroundStyle(Theme.negative)
                        .frame(width: 34, height: 38)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(Text("Discard voice note"))
                .accessibilityIdentifier("voiceNoteDiscard")
            }
            HStack(spacing: 6) {
                TimelineView(.periodic(from: .now, by: 0.5)) { context in
                    Circle()
                        .fill(Color.red)
                        .frame(width: 9, height: 9)
                        .opacity(recorder.state == .recording && Int(context.date.timeIntervalSinceReferenceDate * 2) % 2 == 0 ? 1 : 0.35)
                }
                Text(MemoTime.clock(recorder.elapsed))
                    .font(.body.monospacedDigit())
                    .accessibilityIdentifier("voiceNoteTimer")
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(Text("Recording, \(MemoTime.clock(recorder.elapsed))"))
            LiveWaveform(levels: recorder.levels, live: recorder.state == .recording)
                .frame(height: 26)
                .frame(maxWidth: voice.phase == .locked ? .infinity : 90)
            if voice.phase != .locked {
                Spacer(minLength: 0)
                Label("Slide to cancel", systemImage: "chevron.left")
                    .labelStyle(SlideHintLabelStyle())
                    .font(.subheadline)
                    .foregroundStyle(Theme.textSecondary)
                    .opacity(VoiceGesture.cancelHintOpacity(voice.translation))
                    .offset(x: max(-VoiceGesture.cancelDistance, min(0, voice.translation.width)) * 0.5)
                    .lineLimit(1)
                    .accessibilityHidden(true)
            }
        }
        .padding(.horizontal, 12)
        .frame(minHeight: 40)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("voiceNoteBar")
    }
}

/// "‹ Slide to cancel": the chevron before the words, smaller and tighter than a plain Label.
private struct SlideHintLabelStyle: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: 4) {
            configuration.icon.font(.caption.weight(.semibold))
            configuration.title
        }
    }
}

/// A recording that stopped by itself (the ten-minute cap, the app going to the background) waits here: play it,
/// send it or discard it. Nothing leaves the phone until the owner taps send.
struct VoiceDraftBar: View {
    @Bindable var voice: VoiceNoteController
    let note: VoiceNote
    private var audio: ChatAudio { .shared }
    private let key = "voice-draft"

    private var playing: Bool { audio.currentKey == key && audio.isPlaying }

    var body: some View {
        HStack(spacing: 10) {
            Button {
                audio.stop()
                voice.discardDraft()
            } label: {
                Image(systemName: "trash")
                    .font(.system(size: 19))
                    .foregroundStyle(Theme.negative)
                    .frame(width: 34, height: 38)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(Text("Discard voice note"))
            .accessibilityIdentifier("voiceDraftDiscard")
            Button {
                audio.toggle(key, spoken: true) { note.url }
            } label: {
                Image(systemName: playing ? "pause.fill" : "play.fill")
                    .font(.system(size: 17))
                    .foregroundStyle(Theme.accent)
                    .frame(width: 30, height: 38)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(Text(playing ? "Pause" : "Play"))
            .accessibilityIdentifier("voiceDraftPlay")
            VStack(alignment: .leading, spacing: 1) {
                Text(MemoTime.clock(note.duration))
                    .font(.body.monospacedDigit())
                Text("Recording stopped. Not sent yet.")
                    .font(.caption)
                    .foregroundStyle(Theme.textSecondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 12)
        .frame(minHeight: 40)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("voiceDraftBar")
    }
}
