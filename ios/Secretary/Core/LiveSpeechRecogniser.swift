import AVFoundation
import Foundation
import os
import Speech

// One on-device recogniser for live speech, used by the Lucina tab's on-screen words (`LivePartials`)
// and its offline fallback (`VoiceInput`). The owner speaks Italian and English to Lucina, so the
// same audio is listened to in more than one language at once and the text shown and delivered is
// the candidate the engine is most sure of.
//
// On iOS 26 and later a candidate is heard by Apple's `SpeechAnalyzer` / `SpeechTranscriber`, the
// engine `MemoOnDeviceTranscriber` already uses, with volatile results for the live text; below iOS
// 26, or when that engine cannot take a language, the candidate falls back to `SFSpeechRecognizer`.
// A model the device lacks is installed through `AssetInventory` in the background, never while the
// owner waits for a turn, so that turn runs with what is already there.

/// The languages live speech is listened to, in one place. Italian and English are always tried;
/// the app's own language joins the list when it is another speech language this app can map.
enum VoiceLanguages {
    /// The two the owner speaks to Lucina. Ties fall back to this order, so Italian wins a tie.
    static let base = ["it", "en"]

    /// A speech tag (`"it-IT"`, `"en_US"`, `"da"`) to a bare ISO 639-1 code.
    static func normalize(_ language: String) -> String {
        let separators = CharacterSet(charactersIn: "-_ ")
        let head = language.lowercased().components(separatedBy: separators).first ?? ""
        return String(head.prefix(2))
    }

    /// The recogniser locale for a language, or nil when this app has no on-device locale for it.
    static func locale(for language: String) -> Locale? {
        switch normalize(language) {
        case "it": return Locale(identifier: "it-IT")
        case "en": return Locale(identifier: "en-US")
        case "da": return Locale(identifier: "da-DK")
        case "de": return Locale(identifier: "de-DE")
        case "es": return Locale(identifier: "es-ES")
        case "fr": return Locale(identifier: "fr-FR")
        default: return nil
        }
    }

    /// The candidate list for the app's language: Italian and English, plus the app's own language when
    /// it is another supported one. The pure form takes the language so it can be unit-tested.
    static func candidates(appLanguage: String) -> [String] {
        let app = normalize(appLanguage)
        guard !app.isEmpty, locale(for: app) != nil, !base.contains(app) else { return base }
        return base + [app]
    }

    /// The candidate list for the language the app is running in.
    static func candidates() -> [String] { candidates(appLanguage: AppLanguage.effectiveCode) }
}

/// One candidate's latest live words and how sure its engine is of them (nil before the engine scores them).
struct LiveHeard: Equatable, Sendable {
    var language: String
    var text: String
    var confidence: Double?

    init(language: String, text: String, confidence: Double?) {
        self.language = language
        self.text = text
        self.confidence = confidence
    }

    /// A candidate counts as heard only when it has words; trailing space is not speech.
    var hasSpeech: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
}

/// Which candidate's text is shown and delivered. A pure function so the rule can be unit-tested on its own.
enum LiveSpeechChoice {
    /// How much more confident a challenger must be than the incumbent to take the lead (0...1).
    /// A narrow late gain in another language then leaves the shown text alone (it does not flicker).
    static let takeoverMargin: Double = 0.06

    /// The winning language, or nil when every candidate is silent.
    ///
    /// - A candidate with no words never wins.
    /// - Among those with words, confidence decides; a candidate the engine has not scored yet carries
    ///   no evidence and loses to one it has.
    /// - The incumbent (the language being shown, seeded from the last delivered turn) keeps the lead
    ///   unless another beats it by `takeoverMargin`, so a tie and a late, narrow change of leader hold.
    /// - Before anything is shown there is no incumbent: the most confident candidate wins outright,
    ///   and equal confidence falls back to the order of `candidates` (Italian first).
    static func winner(of candidates: [LiveHeard], current: String?) -> String? {
        let spoken = candidates.filter(\.hasSpeech)
        guard let first = spoken.first else { return nil }

        // The best evidence, keeping the earlier candidate on a tie (Italian before English).
        var best = first
        for candidate in spoken.dropFirst() where outranks(candidate, best) { best = candidate }

        let incumbent = current.flatMap { language in spoken.first { $0.language == language } }

        // Nothing to compare yet — no incumbent, or no confidence on the incumbent or the leader:
        // hold the language last delivered (before any turn, the first candidate to have spoken).
        guard let incumbent, let incumbentScore = incumbent.confidence, let bestScore = best.confidence else {
            return incumbent?.language ?? best.language
        }

        // A leader is replaced only by a clear margin, so a tie and a narrow late change do not flicker.
        return bestScore - incumbentScore > takeoverMargin ? best.language : incumbent.language
    }

    /// True when `a` is clearly ahead of `b`: a higher score, or a score where `b` has none. An
    /// unscored candidate never overtakes; equal scores never overtake (so the earlier one stays).
    private static func outranks(_ a: LiveHeard, _ b: LiveHeard) -> Bool {
        switch (a.confidence, b.confidence) {
        case let (a?, b?): return a > b
        case (.some, nil): return true
        case (nil, .some): return false
        case (nil, nil): return false
        }
    }
}

/// The words of one turn in one language, as an engine delivers them phrase by phrase: the phrases it has
/// finalised, plus the volatile tail it is still revising. The text of the turn is finals then tail. Both
/// live engines feed it: the iOS 26 engine accumulates a result per range into it, `SFSpeechRecognizer`
/// hands it a whole-turn snapshot. A pure value type so the accumulation can be unit-tested on its own.
struct LiveSpeechTurn: Equatable, Sendable {
    /// A confidence weighted by the length of the words it covers; nil when no word carried a score.
    struct Confidence: Equatable, Sendable {
        private var weight = 0.0
        private var total = 0.0
        var value: Double? { weight > 0 ? total / weight : nil }
        init() {}
        /// Adds a stretch of `length` characters the engine scored `score`.
        mutating func add(_ score: Double, length: Double) {
            guard length > 0 else { return }
            weight += length
            total += score * length
        }
        /// Merges another stretch's scored length into this one.
        mutating func add(_ other: Confidence) {
            weight += other.weight
            total += other.total
        }
    }

    private(set) var finals: [String] = []
    private(set) var tail = ""
    private var finalsConfidence = Confidence()
    private var tailConfidence = Confidence()

    /// The whole turn: the finalised phrases followed by the tail still being revised.
    var text: String {
        [finals.joined(separator: " "), tail].filter { !$0.isEmpty }.joined(separator: " ")
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// The length-weighted mean over every scored stretch, nil when none was scored.
    var confidence: Double? {
        var total = finalsConfidence
        total.add(tailConfidence)
        return total.value
    }

    /// Folds one engine result in. A final result moves the words into the finals; a volatile one replaces
    /// only the tail the engine has not yet finalised.
    mutating func apply(text piece: String, confidence: Confidence, isFinal: Bool) {
        let trimmed = piece.trimmingCharacters(in: .whitespacesAndNewlines)
        if isFinal {
            if !trimmed.isEmpty { finals.append(trimmed) }
            finalsConfidence.add(confidence)
            tail = ""
            tailConfidence = Confidence()
        } else {
            tail = trimmed
            tailConfidence = confidence
        }
    }

    /// A whole-turn snapshot from an engine that reports the full text every time (`SFSpeechRecognizer`).
    static func whole(_ text: String, meanConfidence: Double?, length: Double) -> LiveSpeechTurn {
        var turn = LiveSpeechTurn()
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty { turn.finals = [trimmed] }
        if let meanConfidence { turn.finalsConfidence.add(meanConfidence, length: max(length, 1)) }
        return turn
    }
}

/// When a finished turn closes for good. `finish` means "no more audio", not "ignore what comes": results
/// that arrive after it still update the text, and the turn closes — delivering once — when every live
/// engine has drained or a time limit has passed, whichever happens first. The wait after the end has ONE
/// bound, `waitSeconds`, measured from `finish`, and it holds even when the engines are still coming up: if
/// `setUp` is slow (a model inventory or the analyser not answering) the turn still closes with the text it
/// has, rather than hanging. Once the engines are known to be up a shorter `flushSeconds` window runs for
/// their last words, but the turn never waits past `waitSeconds`. A cancel closes with nothing delivered.
/// Pure (no timers, no concurrency) so the rule is unit-tested on its own; the recogniser drives it with
/// `receiveFinish`, `engineStarted`, `audioEnded`, `engineFinished`, `deadlineReached`, `cancel`, and owns
/// when each bound actually fires.
struct LiveTurnClose {
    /// How long to wait, once the engines are up, for their last words.
    static let flushSeconds = 1.0
    /// How long to wait in total from `finish`, including the engines coming up. The hard bound on the wait.
    static let waitSeconds = 3.0

    /// True once the turn may no longer change (delivered, or cancelled with nothing delivered).
    private(set) var isClosed = false
    /// Whether the close carries the final text; false after a cancel ("nothing after a cancel").
    private(set) var delivers = true
    /// Engines still expected to report. A count suffices: each registers once and drains once.
    private var running = 0
    /// Whether the live engines were told there is no more input; an engine started after that cannot hold
    /// the close.
    private var ended = false
    /// Whether `finish` was received; the bounded wait runs only after this.
    private var finished = false

    /// `finish` arrived: the bounded wait begins. True when the turn is already over (the audio had stopped
    /// and nothing is draining), so it closed now.
    mutating func receiveFinish() -> Bool {
        finished = true
        return ended && running == 0 ? close() : false
    }

    /// An engine began that may still deliver its last words. Ignored once the audio has ended or the turn
    /// closed, so a late engine cannot extend a turn that is already over (the recogniser refuses it too).
    mutating func engineStarted() {
        guard !ended, !isClosed else { return }
        running += 1
    }

    /// The live engines were told there is no more input. True when `finish` had already arrived and nothing
    /// is draining, so the turn closed now.
    mutating func audioEnded() -> Bool {
        ended = true
        return finished && running == 0 ? close() : false
    }

    /// A registered engine drained its stream. True when it was the last after the audio had ended and
    /// `finish` had arrived, so the turn closed now.
    mutating func engineFinished() -> Bool {
        guard !isClosed, running > 0 else { return false }
        running -= 1
        return finished && ended && running == 0 ? close() : false
    }

    /// A bound the caller scheduled has fired — the `flushSeconds` window after the engines came up, or the
    /// `waitSeconds` bound from `finish`. After `finish` this closes the turn with the text it has, whether or
    /// not the engines ever came up. True when it closed here.
    mutating func deadlineReached() -> Bool {
        guard finished, !isClosed else { return false }
        return close()
    }

    /// A new turn or a discard: close and deliver nothing. True when it closed here; a second call is ignored.
    @discardableResult
    mutating func cancel() -> Bool {
        guard !isClosed else { return false }
        delivers = false
        return close()
    }

    /// When a deadline-driven close happens, in seconds after `finish`, given the engines came up at
    /// `readyAfter` (nil if they never did): the earlier of the whole-wait bound and the flush window. The
    /// recogniser schedules two timers — `waitSeconds` from `finish` and `flushSeconds` from ready — and
    /// `deadlineReached` closes on whichever fires first, so the pair implements exactly this value.
    static func deadline(readyAfter: TimeInterval?) -> TimeInterval {
        guard let readyAfter else { return waitSeconds }
        return min(waitSeconds, readyAfter + flushSeconds)
    }

    @discardableResult
    private mutating func close() -> Bool { isClosed = true; return true }
}

/// Runs its body at most once, so an engine that reports its terminal event twice — a final result followed
/// by the task's closing callback — decrements the waiting count only once.
private final class OnceFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var fired = false

    func fire(_ body: () -> Void) {
        lock.lock()
        guard !fired else { lock.unlock(); return }
        fired = true
        lock.unlock()
        body()
    }
}

/// One recogniser for live speech over several languages: it listens to the same microphone buffers in
/// each candidate and hands the winning candidate's text to `onUpdate`, seeded with the language last
/// delivered. It is built synchronously (so the caller can open the microphone immediately) and brings its
/// engines up in the background, holding up to three seconds of the buffers that arrive meanwhile, in order.
final class LiveSpeechRecogniser: @unchecked Sendable {
    /// A spoken update: the winning candidate's text, its language, and whether the turn has closed.
    /// `isFinal` is true exactly once — on the close that ends the turn — never for a `SpeechTranscriber`
    /// phrase that finalises mid-turn. Reports that arrive after `finish` (the last words) keep coming
    /// with `isFinal` false until the turn closes.
    typealias Update = @Sendable (_ text: String, _ language: String?, _ isFinal: Bool) -> Void

    /// How much audio to hold while the engines come up: three seconds, in order.
    static let maxPendingSeconds = 3.0

    private let lock = NSLock()
    private let candidateOrder: [String]
    private let onUpdate: Update
    /// `finish` waits up to `LiveTurnClose.waitSeconds` for the last words when true (the offline
    /// `VoiceInput`); false closes at once (`StreamedCommand`, which shows the server's transcript in the end).
    private let flushOnFinish: Bool
    private let log = Logger(subsystem: "tech.getsecretary.voice", category: "live")

    private var heard: [String: LiveHeard] = [:]
    private var current: String?
    private var chosenText = ""
    private var chosenLanguage: String?
    private var finished = false        // no more audio; results still flush until the turn closes
    private var closed = false          // the turn closed for good; reports and new engines are ignored
    private var enginesStopped = false  // the engine-audio stop runs once, when the engines are actually up
    private var turnClose = LiveTurnClose()
    private var flushDeadline: Task<Void, Never>?   // the 1 s window once the engines are up
    private var waitDeadline: Task<Void, Never>?     // the 3 s bound from `finish`, even while they come up

    // The engines. Brought up by `setUp` (async) after the first buffer; a microphone buffer appended
    // before that is ring-buffered and flushed to them in order once `ready` flips.
    private var setupStarted = false
    private var ready = false
    private var pendingFormat: AVAudioFormat?     // the microphone's hardware format, set once on the first buffer
    private var ring: [AVAudioPCMBuffer] = []
    private var ringSeconds = 0.0
    private var ringDroppedSeconds = 0.0          // audio past the three-second store, counted to report once (N1)
    private var sfRequests: [SFSpeechAudioBufferRecognitionRequest] = []
    private var sfTasks: [SFSpeechRecognitionTask] = []
    private var servedFallback: Set<String> = []
    // The iOS 26 `SpeechAnalyzer` pumps, behind a version gate so the rest of the file compiles below 26.
    private var pumps: [AnyObject] = []

    /// The language last chosen: the caller may seed the next turn with it so ties keep holding.
    var chosen: (text: String, language: String?) {
        lock.lock()
        defer { lock.unlock() }
        return (chosenText, chosenLanguage)
    }

    /// Prepares to listen in every candidate language. Nil only when speech recognition is not already
    /// allowed (it never prompts, matching the old `LivePartials`). `current` seeds the incumbent with the
    /// language last delivered. Building the engines themselves is deferred to the first `append` so this
    /// returns at once and the caller can start the microphone without waiting.
    init?(current: String?, flushOnFinish: Bool = true, onUpdate: @escaping Update) {
        guard SFSpeechRecognizer.authorizationStatus() == .authorized else { return nil }
        self.candidateOrder = VoiceLanguages.candidates()
        self.current = current
        self.flushOnFinish = flushOnFinish
        self.onUpdate = onUpdate
    }

    /// Feeds the same microphone buffer to every engine. Safe on the audio thread. The first buffer starts
    /// the engines coming up in the background; buffers that arrive before they are ready are kept (in
    /// order, bounded to three seconds) and delivered to them the moment they are.
    func append(_ buffer: AVAudioPCMBuffer) {
        lock.lock()
        guard !finished else { lock.unlock(); return }
        if !ready {
            let copy = buffer.analyzerCopy()
            let started = setupStarted
            setupStarted = true
            if !started {
                let duration = Double(buffer.frameLength) / max(buffer.format.sampleRate, 1)
                pendingFormat = buffer.format   // read by setUp on the background task; set once, here
                if let copy { ring.append(copy); ringSeconds += duration }
                lock.unlock()
                Task { await self.setUp() }
                return
            }
            if ringSeconds < Self.maxPendingSeconds, let copy {
                ring.append(copy)
                ringSeconds += Double(buffer.frameLength) / max(buffer.format.sampleRate, 1)
            } else {
                // The store is full: the newest audio is dropped and the oldest kept, so the start of the
                // sentence survives. Count what was dropped to report it once the engines are up (N1).
                ringDroppedSeconds += Double(buffer.frameLength) / max(buffer.format.sampleRate, 1)
            }
            lock.unlock()
            return
        }
        let requests = sfRequests
        let currentPumps = pumps
        lock.unlock()
        for request in requests { request.append(buffer) }
        if #available(iOS 26.0, *) { for pump in currentPumps as? [AnalyzerPump] ?? [] { pump.push(buffer) } }
    }

    /// No more audio: end the engines' input so they can deliver their last words, then let the turn close
    /// once every engine has drained or the wait's bound has passed. The bound runs from here even while the
    /// engines are still coming up (`activate` opens the shorter flush window when they get there), so a slow
    /// or never-answering `setUp` cannot hang the turn. A turn that shows the server's text (`flushOnFinish`
    /// false) closes at once, also while the engines are coming up.
    func finish() {
        lock.lock()
        guard !finished else { lock.unlock(); return }
        finished = true
        let setupEver = setupStarted
        let wait = flushOnFinish
        let closing = turnClose.receiveFinish()   // the bounded wait begins; may already be over
        lock.unlock()
        if closing { closeTurn(); return }

        // No buffer ever arrived: no engine is coming and there is nothing to flush, so close now rather than
        // wait on an `activate` that will never run.
        if !setupEver {
            lock.lock(); let done = turnClose.deadlineReached(); lock.unlock()
            if done { closeTurn() }
            return
        }

        maybeStopEngines()   // ready: stop the engines and open the flush window; still coming up: no-op

        if !wait {
            // StreamedCommand shows the server's transcript: close at once, nothing waits on the last words.
            lock.lock(); let done = turnClose.deadlineReached(); lock.unlock()
            if done { closeTurn() }
            return
        }
        // One bound for the whole wait, from now: close by `waitSeconds` even if the engines never come up.
        scheduleWaitDeadline()
    }

    /// A discard (a new turn, or `stop(deliver: false)`): close now and deliver nothing.
    func cancelTurn() {
        lock.lock()
        guard !closed else { lock.unlock(); return }
        finished = true
        let requests = sfRequests
        let currentPumps = pumps
        let closing = turnClose.cancel()
        lock.unlock()
        stopEngineAudio(requests: requests, pumps: currentPumps)
        if closing { closeTurn() }
    }

    /// Once the audio is over (`finished`) and the engines are up (`ready`), end their input exactly once and
    /// open the flush window: `SFSpeechRecognizer` gets `endAudio()` (cancelled only at the close) and each
    /// analyser finalizes after its own start (B1). `turnClose.audioEnded` decides whether the turn is already
    /// over; if not, `flushOnFinish` opens the 1 s window (the 3 s bound from `finish` is the backstop).
    private func maybeStopEngines() {
        lock.lock()
        guard ready, finished, !closed, !enginesStopped else { lock.unlock(); return }
        enginesStopped = true
        let requests = sfRequests
        let currentPumps = pumps
        let closing = turnClose.audioEnded()
        let openWindow = flushOnFinish && !closing
        lock.unlock()

        stopEngineAudio(requests: requests, pumps: currentPumps)
        if closing { closeTurn(); return }
        if openWindow { scheduleFlushDeadline() }
    }

    /// Tells every live engine there is no more input, so it can flush its last words. `SFSpeechRecognizer`
    /// is only `endAudio()`d here; it is cancelled at the close (B2). Safe to call before the engines exist.
    private func stopEngineAudio(requests: [SFSpeechAudioBufferRecognitionRequest], pumps: [AnyObject]) {
        for request in requests { request.endAudio() }
        if #available(iOS 26.0, *) { for pump in pumps as? [AnalyzerPump] ?? [] { pump.finish() } }
    }

    /// The short flush window once the engines are up: close by `flushSeconds` if they have not drained.
    private func scheduleFlushDeadline() {
        let task = Task { [weak self] in
            try? await Task.sleep(for: .seconds(LiveTurnClose.flushSeconds))
            guard !Task.isCancelled else { return }
            self?.deadlineElapsed()
        }
        lock.lock()
        guard !closed else { lock.unlock(); task.cancel(); return }
        flushDeadline = task
        lock.unlock()
    }

    /// The one bound on the whole wait after `finish`: close by `waitSeconds` even if the engines never come
    /// up. The backstop that stops a slow or hanging `setUp` from stalling the turn.
    private func scheduleWaitDeadline() {
        let task = Task { [weak self] in
            try? await Task.sleep(for: .seconds(LiveTurnClose.waitSeconds))
            guard !Task.isCancelled else { return }
            self?.deadlineElapsed()
        }
        lock.lock()
        guard !closed else { lock.unlock(); task.cancel(); return }
        waitDeadline = task
        lock.unlock()
    }

    private func deadlineElapsed() {
        lock.lock()
        let closing = turnClose.deadlineReached()
        lock.unlock()
        if closing { closeTurn() }
    }

    /// The turn is over for good: stop the engines and hand the caller the final text once (a cancelled turn
    /// hands nothing). Every report after this point is dropped. Never holds the lock across a call out.
    private func closeTurn() {
        lock.lock()
        guard !closed else { lock.unlock(); return }
        closed = true
        let tasks = sfTasks
        let currentPumps = pumps
        let delivers = turnClose.delivers
        let finalText = chosenText
        let finalLanguage = chosenLanguage
        let callback = onUpdate
        let flush = flushDeadline
        let wait = waitDeadline
        flushDeadline = nil
        waitDeadline = nil
        lock.unlock()

        flush?.cancel()
        wait?.cancel()
        for task in tasks { task.cancel() }   // B2: `SFSpeechRecognizer` is cancelled only at the close
        // A pump the close caught before its `maybeStopEngines` ran (the wait bound fired while it was still
        // coming up) was never told to finalize; do it now so its analyser and result tasks do not linger.
        // Idempotent: a pump already finished here returns.
        if #available(iOS 26.0, *) { for pump in currentPumps as? [AnalyzerPump] ?? [] { pump.finish() } }
        if delivers { callback(finalText, finalLanguage, true) }   // the one delivery; a cancel delivers nothing
    }

    /// One engine drained its stream, so it can no longer change the text. Closes the turn when it was the
    /// last, ahead of the limit. Called from the engine callbacks, never holding the recogniser lock.
    private func engineFinishedSafe() {
        lock.lock()
        let closing = turnClose.engineFinished()
        lock.unlock()
        if closing { closeTurn() }
    }

    /// Brings the engines up on the microphone's hardware format (held from the first buffer), then
    /// delivers the audio that arrived while we were doing so and lets the caller stream live. Runs once,
    /// off the audio thread, after the first buffer; never holds the lock across an `await`.
    private func setUp() async {
        // Set on the audio thread before this task was scheduled, and never written again: safe to read.
        let sourceFormat = pendingFormat ?? AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48_000, channels: 1, interleaved: false)!
        var fallbackLanguages: [String] = []
        var analyzerEntries: [(language: String, locale: Locale)] = []

        // Split the candidates: the iOS 26 engine where it can hear the language, `SFSpeechRecognizer` otherwise.
        if #available(iOS 26.0, *) {
            for language in candidateOrder {
                if let wanted = VoiceLanguages.locale(for: language),
                   let locale = await SpeechTranscriber.supportedLocale(equivalentTo: wanted) {
                    analyzerEntries.append((language, locale))
                } else {
                    fallbackLanguages.append(language)
                }
            }
        } else {
            fallbackLanguages = candidateOrder
        }

        if #available(iOS 26.0, *) {
            // The iOS 26 engine takes what it can; whatever it cannot is sent to `SFSpeechRecognizer` inside.
            await startAnalyzers(entries: analyzerEntries, sourceFormat: sourceFormat, report: pumpReport, onFailed: pumpFailed)
        }

        // A language the iOS 26 engine could not hear at all (or below iOS 26) is heard by `SFSpeechRecognizer`.
        startFallbacks(fallbackLanguages)

        // Hand the captured audio to the engines and start streaming (a synchronous, locked step; Swift 6
        // forbids calling `lock()` directly from this async function).
        activate()
    }

    /// Flips the recogniser live and delivers the buffers held meanwhile, in order, to every engine, all
    /// under one lock so the held buffers are handed over strictly before any live buffer that arrives
    /// afterwards. Synchronous: it takes the lock, which an `async` function may not do directly.
    private func activate() {
        lock.lock()
        if closed { ready = true; lock.unlock(); return }   // discarded while coming up: nothing to flush
        let ring = drainRingLocked()
        let dropped = ringDroppedSeconds
        let requests = sfRequests
        let currentPumps = pumps
        ready = true
        for buffer in ring {
            for request in requests { request.append(buffer) }
            if #available(iOS 26.0, *) { for pump in currentPumps as? [AnalyzerPump] ?? [] { pump.push(buffer) } }
        }
        lock.unlock()

        // N1: report how much audio was beyond the three-second store while the engines came up (the oldest,
        // the start of the sentence, was kept; the newest was dropped).
        if dropped > 0 {
            log.notice("live speech: dropped \(String(format: "%.1f", dropped), privacy: .public)s beyond the \(String(format: "%.0f", Self.maxPendingSeconds), privacy: .public)s held while the engines came up")
        }

        // The held words go to the engines first, so a `finish` that arrived during the set-up now stops
        // them with everything they were given.
        maybeStopEngines()

        let servedAnalyzer: Set<String> = {
            if #available(iOS 26.0, *) { return Set((currentPumps as? [AnalyzerPump] ?? []).flatMap(\.covered)) }
            return []
        }()
        let uncovered = candidateOrder.filter { !servedAnalyzer.contains($0) && !servedFallbackSafe($0) }
        if !uncovered.isEmpty {
            log.notice("live speech: no on-device engine started for \(uncovered.joined(separator: ","), privacy: .public)")
        }
    }

    /// Builds the iOS 26 engine: one analyser carrying every candidate language, else one analyser per
    /// language if two in one is refused, and any language still refused falls back to `SFSpeechRecognizer`.
    /// Every refusal is logged with the engine and language (never the text).
    @available(iOS 26.0, *)
    private func startAnalyzers(entries: [(language: String, locale: Locale)], sourceFormat: AVAudioFormat,
                               report: @escaping @Sendable (String, LiveSpeechTurn) -> Void,
                               onFailed: @escaping @Sendable ([String]) -> Void) async {
        guard !entries.isEmpty else { return }
        let languages = entries.map(\.language)

        // A model the device lacks is installed in the background, never while the owner waits for a turn;
        // until it lands, this turn hears those languages through `SFSpeechRecognizer`.
        let transcribers = entries.map { SpeechTranscriber(locale: $0.locale, transcriptionOptions: [],
                                                           reportingOptions: [.volatileResults], attributeOptions: [.transcriptionConfidence]) }
        guard await installIfNeeded(transcribers, languages: languages) else { startFallbacks(languages); return }

        let combined = AnalyzerPump(modules: transcribers, languages: languages, report: report,
                                    onStartFailed: onFailed, onDone: { [weak self] in self?.engineFinishedSafe() })
        if await combined.prepare(sourceFormat: sourceFormat) {
            addPump(combined)
            return
        }

        // The analyser refused more than one language: try one per language, on their own transcriber modules.
        for entry in entries {
            let module = SpeechTranscriber(locale: entry.locale, transcriptionOptions: [],
                                           reportingOptions: [.volatileResults], attributeOptions: [.transcriptionConfidence])
            let single = AnalyzerPump(modules: [module], languages: [entry.language], report: report,
                                      onStartFailed: onFailed, onDone: { [weak self] in self?.engineFinishedSafe() })
            if await single.prepare(sourceFormat: sourceFormat) {
                addPump(single)
            } else {
                startFallbacks([entry.language])
            }
        }
    }

    /// Registers an analyser pump with the recogniser as a live engine, unless the turn has already closed
    /// (N3: no engine starts after the close — the pump is shut down instead of added). Still coming up after
    /// a `finish` is allowed: that is how a short turn flushes the audio held before the engines were ready.
    /// Synchronous: it takes the lock.
    private func addPump(_ pump: AnyObject) {
        lock.lock()
        if closed {
            lock.unlock()
            if #available(iOS 26.0, *) { (pump as? AnalyzerPump)?.cancelNow() }
            return
        }
        pumps.append(pump)
        turnClose.engineStarted()
        lock.unlock()
    }

    /// A last-resort fallback used when an analyser came up but then refused to start mid-turn: those
    /// languages move to `SFSpeechRecognizer` for the rest of the turn, so no failure is silent.
    private func fallbackAfterFailure(_ languages: [String]) {
        startFallbacks(languages)
    }

    /// Asks for the iOS 26 speech models and, if any is missing, installs it in the background without
    /// holding up this turn; returns whether the analyser can be used now.
    @available(iOS 26.0, *)
    private func installIfNeeded(_ modules: [any SpeechModule], languages: [String]) async -> Bool {
        // A request is returned only when a model is still missing. It is built again inside the `Task`:
        // an `AssetInstallationRequest` is not `Sendable`, so it must not be captured across the Task boundary.
        let request = try? await AssetInventory.assetInstallationRequest(supporting: modules)
        guard request != nil else { return true }
        Task {
            if let install = try? await AssetInventory.assetInstallationRequest(supporting: modules) {
                try? await install.downloadAndInstall()   // off the critical path; the owner is not waiting
            }
        }
        for language in languages {
            log.notice("live speech: engine=SpeechAnalyzer language=\(language, privacy: .public) — model installing, fallback this turn")
        }
        return false
    }

    private func startFallbacks(_ languages: [String]) {
        for language in languages {
            lock.lock()
            let skip = servedFallback.contains(language) || closed
            lock.unlock()
            guard !skip, let wanted = VoiceLanguages.locale(for: language),
                  let recognizer = SFSpeechRecognizer(locale: wanted), recognizer.isAvailable else {
                if !skip {
                    log.notice("live speech: engine=SFSpeechRecognizer language=\(language, privacy: .public) — no on-device engine")
                }
                continue
            }
            let request = SFSpeechAudioBufferRecognitionRequest()
            request.shouldReportPartialResults = true
            // Keep the audio on the phone whenever the language can be recognised there.
            request.requiresOnDeviceRecognition = recognizer.supportsOnDeviceRecognition
            let done = OnceFlag()   // this engine counts as drained once, whether it ends on a final or on its closing callback
            let task = recognizer.recognitionTask(with: request) { [weak self] result, _ in
                guard let self else { return }
                guard let result else { done.fire { self.engineFinishedSafe() }; return }   // the task errored out: it is done
                let segments = result.bestTranscription.segments
                let text = result.bestTranscription.formattedString
                let turn = LiveSpeechTurn.whole(text, meanConfidence: Self.confidence(of: segments), length: Double(text.count))
                self.report(language: language, turn: turn)
                if result.isFinal { done.fire { self.engineFinishedSafe() } }   // its last words are in; this engine is done
            }
            // N3: re-check under the lock — if the turn closed while the task was being made, cancel what we
            // just made rather than register an engine no one will ever stop.
            lock.lock()
            if closed {
                lock.unlock()
                task.cancel()
                return
            }
            sfRequests.append(request)
            sfTasks.append(task)
            servedFallback.insert(language)
            turnClose.engineStarted()
            lock.unlock()
        }
    }

    private func servedFallbackSafe(_ language: String) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return servedFallback.contains(language)
    }

    /// Takes one engine's report, re-runs the choice over the candidates and delivers the winner. A report
    /// that arrives after `finish` (the last words) still updates the text — the turn has not closed yet, so
    /// only `closed` stops it. The single turn-ending `isFinal` is emitted by `closeTurn`, not here.
    private func report(language: String, turn: LiveSpeechTurn) {
        let text = turn.text
        let confidence = turn.confidence
        lock.lock()
        guard !closed else { lock.unlock(); return }
        heard[language] = LiveHeard(language: language, text: text, confidence: confidence)
        let candidates = candidateOrder.compactMap { heard[$0] }
        guard let winner = LiveSpeechChoice.winner(of: candidates, current: current), let winnerHeard = heard[winner] else {
            chosenLanguage = nil
            lock.unlock()
            return
        }
        chosenText = winnerHeard.text
        chosenLanguage = winner
        current = winner   // the shown language becomes the incumbent (no flicker)
        let callback = onUpdate
        lock.unlock()
        callback(winnerHeard.text, winner, false)
    }

    private var pumpReport: @Sendable (String, LiveSpeechTurn) -> Void {
        { [weak self] language, turn in self?.report(language: language, turn: turn) }
    }

    private var pumpFailed: @Sendable ([String]) -> Void {
        { [weak self] languages in self?.fallbackAfterFailure(languages) }
    }

    private func drainRingLocked() -> [AVAudioPCMBuffer] {
        let buffers = ring
        ring.removeAll()
        ringSeconds = 0
        ringDroppedSeconds = 0
        return buffers
    }

    /// The `SFSpeechRecognizer` engine's own confidence: its per-segment scores, weighted by how long
    /// each segment runs, so a few uncertain words do not swamp a confident turn. Shared with the
    /// on-device file transcription in `AudioTranscriber` so both weigh candidates the same way.
    static func confidence(of segments: [SFTranscriptionSegment]) -> Double? {
        guard !segments.isEmpty else { return nil }
        var weighted = 0.0
        var total = 0.0
        for segment in segments {
            let span = segment.duration > 0 ? segment.duration : 1
            weighted += Double(segment.confidence) * span   // the engine scores each segment in Float
            total += span
        }
        guard total > 0 else { return segments.reduce(0.0) { $0 + Double($1.confidence) } / Double(segments.count) }
        return weighted / total
    }
}

/// Owns one iOS 26 `SpeechAnalyzer` and its transcriber modules, feeding every module the same audio.
/// A class, not an actor: the microphone buffer is pushed straight from the tap in order, and only a
/// `Sendable` `AnalyzerInput` (which the analyser's own actor consumes) crosses into the analyser.
@available(iOS 26.0, *)
private final class AnalyzerPump: @unchecked Sendable {
    private let lock = NSLock()
    private let analyzer: SpeechAnalyzer
    private let modules: [SpeechTranscriber]
    private let languages: [String]
    private let report: @Sendable (String, LiveSpeechTurn) -> Void
    private let onStartFailed: @Sendable ([String]) -> Void
    private let onDone: @Sendable () -> Void
    private let log = Logger(subsystem: "tech.getsecretary.voice", category: "live")

    private let stream: AsyncStream<AnalyzerInput>
    private let continuation: AsyncStream<AnalyzerInput>.Continuation
    private var converter: FormatConverter?          // set when live; nil when the analyser takes the mic format
    private var sourceFormat: AVAudioFormat?         // the microphone format the current converter was built for
    private var targetFormat: AVAudioFormat?         // the analyser's format, fixed at prepare; the converter's output
    private var dropLogged = false                    // an unconvertible buffer is reported once per turn
    private var live = false
    private var closed = false
    private var failed = false
    private var pending: [AVAudioPCMBuffer] = []      // microphone buffers held until live, in order
    private var pendingSeconds = 0.0
    private var resultsTasks: [Task<Void, Never>] = []
    private var startTask: Task<Void, Never>?         // the task that calls `start(inputSequence:)`; finalize waits on it
    private var pendingResults = 0                    // result streams not yet drained; the pump is done at 0
    private var doneFired = false                     // `onDone` fires at most once

    /// The languages this pump covers, for the caller to see which are already heard by an analyser.
    var covered: [String] { languages }

    init(modules: [SpeechTranscriber], languages: [String],
         report: @escaping @Sendable (String, LiveSpeechTurn) -> Void,
         onStartFailed: @escaping @Sendable ([String]) -> Void,
         onDone: @escaping @Sendable () -> Void) {
        let made = AsyncStream.makeStream(of: AnalyzerInput.self)
        self.stream = made.stream
        self.continuation = made.continuation
        self.modules = modules
        self.languages = languages
        self.analyzer = SpeechAnalyzer(modules: modules)
        self.report = report
        self.onStartFailed = onStartFailed
        self.onDone = onDone
        self.pendingResults = modules.count
    }

    /// Brings the analyser up on the microphone's `sourceFormat` and starts it consuming the stream, so
    /// audio can flow. False when it refuses (a missing converter, or two languages in one analyser); the
    /// caller then tries one language at a time and finally `SFSpeechRecognizer`. Never holds the lock
    /// across an `await`.
    func prepare(sourceFormat: AVAudioFormat) async -> Bool {
        let target = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: modules) ?? sourceFormat
        let identical = AnalyzerPump.sameFormat(sourceFormat, target)
        let converter = identical ? nil : FormatConverter(from: sourceFormat, to: target)
        if !identical, converter == nil {
            logFailure("no converter from \(Int(sourceFormat.sampleRate)) to \(Int(target.sampleRate)) Hz")
            return false
        }
        do { try await analyzer.prepareToAnalyze(in: target) }
        catch { logFailure("prepareToAnalyze threw \(error.localizedDescription)"); return false }

        // The results sequences must be read before and while the analyser runs.
        readResults()

        // Go live and take the buffers held meanwhile (a synchronous, locked step; Swift 6 forbids calling
        // `lock()` directly from this async function), then hand them over in order.
        for buffer in goLive(converter, source: sourceFormat, target: target) { push(buffer) }

        let analyzer = self.analyzer
        let stream = self.stream
        startTask = Task { [weak self] in
            do { try await analyzer.start(inputSequence: stream) }
            catch { self?.handleStartFailed(error) }
        }
        return true
    }

    /// Marks the analyser live with its converter and formats, and returns the buffers queued before live, so
    /// the caller can push them in order. Synchronous: it takes the lock, which an `async` function may not
    /// do directly.
    private func goLive(_ converter: FormatConverter?, source: AVAudioFormat, target: AVAudioFormat) -> [AVAudioPCMBuffer] {
        lock.lock()
        live = true
        self.converter = converter
        sourceFormat = source
        targetFormat = target
        let queued = pending
        pending.removeAll()
        pendingSeconds = 0
        lock.unlock()
        return queued
    }

    /// Hands one microphone buffer to the analyser (converted and copied, since a tap may reuse it), or
    /// holds it until the analyser is live. Conversion runs under the lock so the single `AVAudioConverter`
    /// is never used by two threads at once. When the microphone changes format mid-turn the converter is
    /// rebuilt under the lock (one log line); a buffer that cannot be converted is dropped, never passed on
    /// in the wrong format (one log line for the turn).
    func push(_ buffer: AVAudioPCMBuffer) {
        lock.lock()
        guard !closed, !failed else { lock.unlock(); return }
        if live {
            // B3: a route change can switch the tap's format. Rebuild the converter when a buffer arrives in
            // a format other than the one it was built for; recompute the analyser format from it if it now
            // matches, or build a fresh converter if it does not.
            if let target = targetFormat, let source = sourceFormat, !AnalyzerPump.sameFormat(buffer.format, source) {
                rebuildConverterLocked(from: buffer.format, to: target)
            }
            // Only a format that still differs from the analyser's needs a converter; a buffer that must be
            // converted is dropped if there is no working converter, never handed over unconverted.
            let mustConvert: Bool
            if let target = targetFormat, let source = sourceFormat {
                mustConvert = !AnalyzerPump.sameFormat(source, target)
            } else {
                mustConvert = false
            }
            let copy: AVAudioPCMBuffer?
            var dropped = false
            if mustConvert {
                copy = converter?.convert(buffer)
                dropped = copy == nil
            } else {
                copy = buffer.analyzerCopy()
            }
            if dropped { logDropLocked() }
            lock.unlock()
            if let copy { continuation.yield(AnalyzerInput(buffer: copy)) }
        } else {
            guard pendingSeconds < LiveSpeechRecogniser.maxPendingSeconds, let copy = buffer.analyzerCopy() else { lock.unlock(); return }
            pendingSeconds += Double(buffer.frameLength) / max(buffer.format.sampleRate, 1)
            pending.append(copy)
            lock.unlock()
        }
    }

    /// Rebuilds the converter because the microphone changed to `from` (B3). Runs under the lock: it is the
    /// one place the converter is swapped, so two threads never use an old and a new one at once. One log
    /// line per change. When the new format is already the analyser's, no converter is needed.
    private func rebuildConverterLocked(from: AVAudioFormat, to: AVAudioFormat) {
        let oldHz = Int(sourceFormat?.sampleRate ?? 0)
        let newHz = Int(from.sampleRate)
        if AnalyzerPump.sameFormat(from, to) {
            converter = nil
        } else {
            converter = FormatConverter(from: from, to: to)   // nil when it cannot be built; buffers drop until it can
        }
        sourceFormat = from
        log.notice("live speech: engine=SpeechAnalyzer — microphone format changed \(oldHz) to \(newHz) Hz, converter rebuilt")
    }

    /// Reports an unconvertible buffer once per turn (never per buffer, which would flood the log).
    private func logDropLocked() {
        guard !dropLogged else { return }
        dropLogged = true
        log.notice("live speech: engine=SpeechAnalyzer — dropped a buffer it could not convert (once this turn)")
    }

    /// No more audio: end the input stream and let the analyser flush its last words.
    func finish() {
        lock.lock()
        guard !closed else { lock.unlock(); return }
        closed = true
        live = false
        pending.removeAll()
        pendingSeconds = 0
        let analyzer = self.analyzer
        let start = self.startTask
        lock.unlock()
        continuation.finish()
        // B1: `start(inputSequence:)` returns at once and only `finalize` emits the last results, and
        // unstructured tasks have no ordering — so wait for the pump's own start task to reach the analyser
        // before telling it there is no more input. Never rely on the end of the stream alone.
        Task { [analyzer] in
            guard let start else { return }   // never started: nothing to finalise
            _ = await start.value
            try? await analyzer.finalizeAndFinishThroughEndOfInput()
        }
    }

    private func readResults() {
        let report = self.report
        for (module, language) in zip(modules, languages) {
            let results = module.results   // capture the (Sendable) stream, not the module
            resultsTasks.append(Task { [weak self] in
                guard let self else { return }
                defer { self.resultTaskEnded() }   // B2: the pump is done once every result stream has drained
                var turn = LiveSpeechTurn()
                do {
                    for try await result in results {
                        let (text, confidence) = AnalyzerPump.stats(result.text)
                        turn.apply(text: text, confidence: confidence, isFinal: result.isFinal)
                        report(language, turn)
                    }
                } catch {
                    self.handleSegmentFailed(error)
                }
            })
        }
    }

    /// One result stream ended (drained, threw, or was cancelled). The pump is fully drained — and the
    /// recogniser may stop waiting for it — once all of them have. Fires `onDone` at most once.
    private func resultTaskEnded() {
        lock.lock()
        guard !doneFired else { lock.unlock(); return }
        pendingResults -= 1
        let last = pendingResults <= 0
        if last { doneFired = true }
        lock.unlock()
        if last { onDone() }
    }

    private func handleStartFailed(_ error: Error) { failNow("start threw \(error.localizedDescription)") }

    private func handleSegmentFailed(_ error: Error) { failNow("results threw \(error.localizedDescription)") }

    /// The analyser failed (at start or mid-stream): stop it cleanly, then hand these languages to the
    /// caller's `SFSpeechRecognizer` fallback so no failure is silent. N2 — end the input, cancel the
    /// analyser and its result tasks, so nothing keeps running on an input stream that can no longer produce.
    private func failNow(_ reason: String) {
        lock.lock()
        guard !failed, !closed else { lock.unlock(); return }
        failed = true
        live = false
        pending.removeAll()
        pendingSeconds = 0
        let langs = languages
        let analyzer = self.analyzer
        let tasks = resultsTasks
        lock.unlock()
        logFailure(reason)
        continuation.finish()
        for task in tasks { task.cancel() }   // their defers run `resultTaskEnded`, which fires `onDone`
        Task { [analyzer] in try? await analyzer.cancelAndFinishNow() }
        onStartFailed(langs)   // move these languages to SFSpeechRecognizer for the rest of the turn
    }

    /// Shuts a pump that was refused (the turn closed before it registered) down without flushing and without
    /// reporting done — it was never counted as a live engine. N2: stop the analyser and its result tasks.
    func cancelNow() {
        lock.lock()
        guard !failed, !closed else { lock.unlock(); return }
        closed = true
        live = false
        doneFired = true   // suppress `onDone`: an unregistered pump must not decrement the close's count
        pending.removeAll()
        pendingSeconds = 0
        let analyzer = self.analyzer
        let tasks = resultsTasks
        lock.unlock()
        continuation.finish()
        for task in tasks { task.cancel() }
        Task { [analyzer] in try? await analyzer.cancelAndFinishNow() }
    }

    private func logFailure(_ reason: String) {
        for language in languages {
            log.notice("live speech: engine=SpeechAnalyzer language=\(language, privacy: .public) — \(reason, privacy: .public)")
        }
    }

    /// A result covers a range of the turn: its text and the mean of the runs' scores, weighted by how
    /// many characters each scored run covers (nil when no run carries one).
    private static func stats(_ text: AttributedString) -> (String, LiveSpeechTurn.Confidence) {
        var confidence = LiveSpeechTurn.Confidence()
        for run in text.runs {
            guard let score = run.transcriptionConfidence else { continue }
            // A Run has no `characters` view; take the characters over its range.
            confidence.add(Double(score), length: Double(text[run.range].characters.count))
        }
        return (String(text.characters).trimmingCharacters(in: .whitespacesAndNewlines), confidence)
    }

    private static func sameFormat(_ a: AVAudioFormat, _ b: AVAudioFormat) -> Bool {
        a.sampleRate == b.sampleRate && a.channelCount == b.channelCount
            && a.commonFormat == b.commonFormat && a.isInterleaved == b.isInterleaved
    }
}

/// One `AVAudioConverter` kept for a stream, converting a microphone buffer to the analyser's format.
/// A fresh output buffer each call, so it is also the copy the analyser needs.
private final class FormatConverter: @unchecked Sendable {
    private let converter: AVAudioConverter
    private let output: AVAudioFormat
    private let inRate: Double
    private let outRate: Double

    init?(from: AVAudioFormat, to: AVAudioFormat) {
        guard from.sampleRate > 0, to.sampleRate > 0, let converter = AVAudioConverter(from: from, to: to) else { return nil }
        self.converter = converter
        output = to
        inRate = from.sampleRate
        outRate = to.sampleRate
    }

    func convert(_ buffer: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
        guard buffer.frameLength > 0 else { return nil }
        let capacity = AVAudioFrameCount(PCM16.outputCapacity(inFrames: Int(buffer.frameLength), inRate: inRate, outRate: outRate))
        guard capacity > 0, let out = AVAudioPCMBuffer(pcmFormat: output, frameCapacity: capacity) else { return nil }
        var supplied = false
        var failure: NSError?
        let status = converter.convert(to: out, error: &failure) { _, outStatus in
            if supplied {
                outStatus.pointee = .noDataNow
                return nil
            }
            supplied = true
            outStatus.pointee = .haveData
            return buffer
        }
        guard status != .error, failure == nil, out.frameLength > 0 else { return nil }
        return out
    }
}

private extension AVAudioPCMBuffer {
    /// A copy of this buffer's audio that outlives the call. A microphone tap may reuse its buffer as soon
    /// as `append` returns, and the analyser reads the stream later on another thread.
    func analyzerCopy() -> AVAudioPCMBuffer? {
        guard let copy = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frameCapacity) else { return nil }
        copy.frameLength = frameLength
        // Read from the buffer's own AudioBufferList (a value copy of `audioBufferList` carries only the
        // first AudioBuffer inline, so a stereo/non-interleaved tap buffer would be read past its end).
        // `mutableAudioBufferList` is a non-optional pointer, so it is taken directly, not unwrapped.
        guard frameLength > 0 else { return copy }
        let source = mutableAudioBufferList
        let target = copy.mutableAudioBufferList
        let count = Int(source.pointee.mNumberBuffers)
        guard count > 0, count == Int(target.pointee.mNumberBuffers),
              let offset = MemoryLayout<AudioBufferList>.offset(of: \.mBuffers) else { return copy }
        let sourceBuffers = UnsafeRawPointer(source).advanced(by: offset).assumingMemoryBound(to: AudioBuffer.self)
        let targetBuffers = UnsafeMutableRawPointer(target).advanced(by: offset).assumingMemoryBound(to: AudioBuffer.self)
        for index in 0..<count {
            let size = Int(sourceBuffers[index].mDataByteSize)
            guard size > 0, let from = sourceBuffers[index].mData, let to = targetBuffers[index].mData else { continue }
            memcpy(to, from, size)
            targetBuffers[index].mDataByteSize = sourceBuffers[index].mDataByteSize
            targetBuffers[index].mNumberChannels = sourceBuffers[index].mNumberChannels
        }
        return copy
    }
}
