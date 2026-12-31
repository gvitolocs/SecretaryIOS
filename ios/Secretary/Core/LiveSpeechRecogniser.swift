import AVFoundation
import Foundation
import Speech

// One on-device recogniser for live speech, used by the Lucina tab's on-screen words (`LivePartials`)
// and its offline fallback (`VoiceInput`). The owner speaks Italian and English to Lucina, so the
// same audio is listened to in more than one language at once and the text shown and delivered is
// the candidate the engine is most sure of.
//
// On iOS 26 and later a candidate is heard by Apple's `SpeechAnalyzer` / `SpeechTranscriber`, the
// engine `MemoOnDeviceTranscriber` already uses, with volatile results for the live text; below iOS
// 26, or when that engine has no model for a language, the candidate falls back to `SFSpeechRecognizer`.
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
        return String(language.lowercased().split(omittingEmptySubsequences: true, whereSeparator: separators.contains(_:)).first ?? "").prefix(2)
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

/// One recogniser for live speech over several languages: it listens to the same microphone buffers in
/// each candidate and hands the winning candidate's text to `onUpdate`, seeded with the language last
/// delivered. Lives off the main thread (the audio tap appends to it) but holds no actor state.
final class LiveSpeechRecogniser: @unchecked Sendable {
    /// A spoken update: the winning candidate's text, its language, and whether an engine just finalised.
    typealias Update = @Sendable (_ text: String, _ language: String?, _ isFinal: Bool) -> Void

    private let lock = NSLock()
    private let candidateOrder: [String]
    private let onUpdate: Update

    private var heard: [String: LiveHeard] = [:]
    private var current: String?
    private var chosenText = ""
    private var chosenLanguage: String?
    private var finished = false

    // The `SFSpeechRecognizer` candidates (below iOS 26, no iOS 26 model, or model still downloading).
    private var sfRequests: [SFSpeechAudioBufferRecognitionRequest] = []
    private var sfTasks: [SFSpeechRecognitionTask] = []
    // The iOS 26 `SpeechAnalyzer` candidates, behind a version gate so the rest of the file compiles below 26.
    private var analyzerBox: AnyObject?

    /// The language last chosen: the caller may seed the next turn with it so ties keep holding.
    var chosen: (text: String, language: String?) {
        lock.lock()
        defer { lock.unlock() }
        return (chosenText, chosenLanguage)
    }

    /// Starts listening in every candidate language. Nil when speech recognition is not already
    /// allowed (it never prompts, matching the old `LivePartials`) or no candidate can run, so the
    /// caller keeps its own behaviour. `current` seeds the incumbent with the language last delivered.
    static func make(current: String? = nil, onUpdate: @escaping Update) async -> LiveSpeechRecogniser? {
        guard SFSpeechRecognizer.authorizationStatus() == .authorized else { return nil }
        let recogniser = LiveSpeechRecogniser(order: VoiceLanguages.candidates(), current: current, onUpdate: onUpdate)

        // Split the candidates: the iOS 26 engine where it has a model, `SFSpeechRecognizer` otherwise.
        var analyzerModules: [String: Locale] = [:]
        var fallbackLanguages: [String] = []
        if #available(iOS 26.0, *) {
            for language in recogniser.candidateOrder {
                guard let wanted = VoiceLanguages.locale(for: language),
                      let locale = await SpeechTranscriber.supportedLocale(equivalentTo: wanted) else {
                    fallbackLanguages.append(language); continue
                }
                analyzerModules[language] = locale
            }
        } else {
            fallbackLanguages = recogniser.candidateOrder
        }

        // Build the iOS 26 engine over the languages it can hear (candidate order, Italian first). A
        // missing model is installed in the background for the next turn; this turn falls back instead.
        if #available(iOS 26.0, *) {
            let ordered = recogniser.candidateOrder.compactMap { language -> (String, Locale)? in
                analyzerModules[language].map { (language, $0) }
            }
            if !ordered.isEmpty {
                let modules = ordered.map { (_, locale) in
                    SpeechTranscriber(locale: locale, transcriptionOptions: [], reportingOptions: [.volatileResults],
                                      attributeScoringOptions: [.confidence], attributeOptions: [])
                }
                let needsInstall = (try? await AssetInventory.assetInstallationRequest(supporting: modules)) != nil
                if needsInstall {
                    Task { await installModels(modules) }   // off the critical path; the owner is not waiting
                    fallbackLanguages.append(contentsOf: ordered.map(\.0))
                } else if let box = recogniser.startAnalyzer(modules: modules, languages: ordered.map(\.0)) {
                    recogniser.analyzerBox = box
                }
            }
        }

        // The `SFSpeechRecognizer` candidates, each listening to the same audio.
        recogniser.startFallbacks(fallbackLanguages)
        guard !recogniser.sfRequests.isEmpty || recogniser.analyzerBox != nil else { return nil }
        return recogniser
    }

    private init(order: [String], current: String?, onUpdate: @escaping Update) {
        self.candidateOrder = order
        self.current = current
        self.onUpdate = onUpdate
    }

    /// Feeds the same microphone buffer to every engine. Safe on the audio thread.
    func append(_ buffer: AVAudioPCMBuffer) {
        lock.lock()
        guard !finished else { lock.unlock(); return }
        let requests = sfRequests
        let box = analyzerBox
        lock.unlock()
        for request in requests { request.append(buffer) }
        if #available(iOS 26.0, *), let box = box as? AnalyzerPump { Task { await box.append(buffer) } }
    }

    /// No more audio: end every engine's stream so it can deliver its last words.
    func finish() {
        lock.lock()
        guard !finished else { lock.unlock(); return }
        finished = true
        let requests = sfRequests
        let tasks = sfTasks
        let box = analyzerBox
        lock.unlock()
        for request in requests { request.endAudio() }
        for task in tasks { task.cancel() }
        if #available(iOS 26.0, *), let box = box as? AnalyzerPump { Task { await box.end() } }
    }

    private func startFallbacks(_ languages: [String]) {
        for language in languages {
            guard let wanted = VoiceLanguages.locale(for: language),
                  let recognizer = SFSpeechRecognizer(locale: wanted), recognizer.isAvailable else { continue }
            let request = SFSpeechAudioBufferRecognitionRequest()
            request.shouldReportPartialResults = true
            // Keep the audio on the phone whenever the language can be recognised there.
            request.requiresOnDeviceRecognition = recognizer.supportsOnDeviceRecognition
            lock.lock()
            sfRequests.append(request)
            lock.unlock()
            let task = recognizer.recognitionTask(with: request) { [weak self] result, _ in
                guard let self, let result else { return }
                self.report(language: language, text: result.bestTranscription.formattedString,
                            confidence: Self.confidence(of: result.bestTranscription.segments), isFinal: result.isFinal)
            }
            lock.lock()
            sfTasks.append(task)
            lock.unlock()
        }
    }

    @available(iOS 26.0, *)
    private func startAnalyzer(modules: [SpeechTranscriber], languages: [String]) -> AnyObject? {
        guard !modules.isEmpty else { return nil }
        let pump = AnalyzerPump(modules: modules, languages: languages, report: { [weak self] language, text, confidence, isFinal in
            self?.report(language: language, text: text, confidence: confidence, isFinal: isFinal)
        })
        Task { await pump.start() }
        return pump
    }

    /// Takes one engine's report, re-runs the choice over the candidates and delivers the winner.
    private func report(language: String, text: String, confidence: Double?, isFinal: Bool) {
        lock.lock()
        guard !finished else { lock.unlock(); return }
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
        callback(winnerHeard.text, winner, isFinal)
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
            weighted += segment.confidence * span
            total += span
        }
        guard total > 0 else { return segments.map(\.confidence).reduce(0, +) / Double(segments.count) }
        return weighted / total
    }
}

/// Installs missing iOS 26 speech models in the background (the owner is not waiting on this).
@available(iOS 26.0, *)
private func installModels(_ modules: [any SpeechModule]) async {
    guard let install = try? await AssetInventory.assetInstallationRequest(supporting: modules) else { return }
    try? await install.downloadAndInstall()
}

/// Owns one iOS 26 `SpeechAnalyzer` and its transcriber modules, feeding every module the same audio.
///
/// VERIFIED ONLY ON A MAC: the live streaming surface used here — `startTransaction`, `append`,
/// `endAndCommitTransaction`, `reportingOptions: [.volatileResults]`, `attributeScoringOptions: [.confidence]`
/// and `SpeechTranscriber.Transcription.confidence` — follows how `MemoOnDeviceTranscriber` drives the same
/// engine for files; the microphone variants are not built on this host and must be checked against the SDK.
@available(iOS 26.0, *)
private actor AnalyzerPump {
    private let analyzer: SpeechAnalyzer
    private let modules: [SpeechTranscriber]
    private let languages: [String]
    private let report: @Sendable (String, String, Double?, Bool) -> Void
    private var started = false
    private var drained: [Task<Void, Never>] = []

    init(modules: [SpeechTranscriber], languages: [String], report: @escaping @Sendable (String, String, Double?, Bool) -> Void) {
        self.analyzer = SpeechAnalyzer(modules: modules)
        self.modules = modules
        self.languages = languages
        self.report = report
    }

    func start() {
        guard !started else { return }
        started = true
        let analyzer = self.analyzer
        let report = self.report
        for (module, language) in zip(modules, languages) {
            drained.append(Task {
                do {
                    for try await partial in module.results {
                        let text = String(partial.transcript.characters).trimmingCharacters(in: .whitespacesAndNewlines)
                        report(language, text, partial.confidence, partial.isFinal)
                    }
                } catch { await analyzer.cancelAndFinishNow() }
            })
        }
        analyzer.startTransaction(queue: .main)
    }

    func append(_ buffer: AVAudioPCMBuffer) {
        guard started else { return }
        try? await analyzer.append(buffer)
    }

    func end() {
        guard started else { return }
        analyzer.endAndCommitTransaction()
    }
}
