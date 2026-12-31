import XCTest
@testable import Secretary

/// The candidate list: one place, Italian and English always, the app's own language when it is another
/// speech language.
final class VoiceLanguagesTests: XCTestCase {
    func testBasePairIsItalianAndEnglish() {
        XCTAssertEqual(VoiceLanguages.base, ["it", "en"])
    }

    func testAppLanguageAlreadyInThePairDoesNotRepeat() {
        XCTAssertEqual(VoiceLanguages.candidates(appLanguage: "it"), ["it", "en"])
        XCTAssertEqual(VoiceLanguages.candidates(appLanguage: "en"), ["it", "en"])
    }

    func testAnotherSupportedLanguageJoinsTheList() {
        XCTAssertEqual(VoiceLanguages.candidates(appLanguage: "da"), ["it", "en", "da"])
        XCTAssertEqual(VoiceLanguages.candidates(appLanguage: "de"), ["it", "en", "de"])
        XCTAssertEqual(VoiceLanguages.candidates(appLanguage: "fr"), ["it", "en", "fr"])
        XCTAssertEqual(VoiceLanguages.candidates(appLanguage: "es"), ["it", "en", "es"])
    }

    func testAnUnsupportedOrEmptyLanguageLeavesThePairAlone() {
        XCTAssertEqual(VoiceLanguages.candidates(appLanguage: "zz"), ["it", "en"])
        XCTAssertEqual(VoiceLanguages.candidates(appLanguage: ""), ["it", "en"])
    }

    func testATagNormalizesToItsCode() {
        XCTAssertEqual(VoiceLanguages.normalize("it-IT"), "it")
        XCTAssertEqual(VoiceLanguages.normalize("en_US"), "en")
        XCTAssertEqual(VoiceLanguages.normalize("DA"), "da")
        XCTAssertEqual(VoiceLanguages.candidates(appLanguage: "da-DK"), ["it", "en", "da"])
    }
}

/// The choice over the candidates: a pure function, tested on its own.
final class LiveSpeechChoiceTests: XCTestCase {
    private func heard(_ language: String, _ text: String, _ confidence: Double?) -> LiveHeard {
        LiveHeard(language: language, text: text, confidence: confidence)
    }

    func testClearWinnerIsTheMoreConfidentCandidate() {
        let candidates = [heard("it", "ciao", 0.40), heard("en", "hello", 0.90)]
        XCTAssertEqual(LiveSpeechChoice.winner(of: candidates, current: nil), "en")
        // A confident challenger overtakes the incumbent too.
        XCTAssertEqual(LiveSpeechChoice.winner(of: candidates, current: "it"), "en")
    }

    func testTieKeepsTheIncumbentAndElseFallsBackToOrder() {
        let candidates = [heard("it", "ciao", 0.70), heard("en", "hello", 0.70)]
        XCTAssertEqual(LiveSpeechChoice.winner(of: candidates, current: nil), "it", "no incumbent: list order, Italian first")
        XCTAssertEqual(LiveSpeechChoice.winner(of: candidates, current: "en"), "en", "a tie does not move off the incumbent")
    }

    func testSilentCandidateCannotWinEvenWithHighConfidence() {
        let candidates = [heard("it", "   ", 0.99), heard("en", "hello", 0.40)]
        XCTAssertEqual(LiveSpeechChoice.winner(of: candidates, current: "it"), "en", "words are the only thing that can be shown")
    }

    func testLateChangeOfLeaderDoesNotFlicker() {
        // The rule: the shown language holds until another beats it by `takeoverMargin`.
        let leader = LiveSpeechChoice.takeoverMargin
        let narrow = [heard("it", "quanto e", 0.60), heard("en", "what time", 0.60 + leader / 2)]
        XCTAssertEqual(LiveSpeechChoice.winner(of: narrow, current: "it"), "it", "a narrow gain leaves the leader alone")
        let clear = [heard("it", "quanto e", 0.60), heard("en", "what time", 0.60 + leader * 3)]
        XCTAssertEqual(LiveSpeechChoice.winner(of: clear, current: "it"), "en", "a clear gain changes the leader once")
    }

    func testBeforeAnyConfidenceTheLastDeliveredLanguageHolds() {
        let candidates = [heard("it", "ciao", nil), heard("en", "hello", nil)]
        XCTAssertEqual(LiveSpeechChoice.winner(of: candidates, current: "en"), "en", "no engine score yet: keep the last turn's language")
        XCTAssertEqual(LiveSpeechChoice.winner(of: candidates, current: nil), "it", "no turn yet: list order")
    }

    func testNothingSpokenIsNoWinner() {
        let candidates = [heard("it", "", nil), heard("en", "  ", 0.9)]
        XCTAssertNil(LiveSpeechChoice.winner(of: candidates, current: nil))
    }
}

/// The turn accumulator both live engines feed: the text is finals plus the volatile tail, a volatile
/// result replaces only the tail, and the confidence is the length-weighted mean of the scored stretches.
final class LiveSpeechTurnTests: XCTestCase {
    /// A Confidence over stretches built from `(score, length)` pairs.
    private func confidence(_ pairs: [(Double, Double)]) -> LiveSpeechTurn.Confidence {
        var confidence = LiveSpeechTurn.Confidence()
        for (score, length) in pairs { confidence.add(score, length: length) }
        return confidence
    }

    func testFinalsAccumulateAndTheTailSitsAfterThem() {
        var turn = LiveSpeechTurn()
        turn.apply(text: "ciao", confidence: confidence([(0.9, 4)]), isFinal: true)
        turn.apply(text: "come", confidence: confidence([(0.6, 4)]), isFinal: false)
        XCTAssertEqual(turn.text, "ciao come", "the words are the finals then the tail")
        XCTAssertEqual(turn.finals, ["ciao"])
        XCTAssertEqual(turn.tail, "come")
    }

    func testAVolatileResultReplacesOnlyTheTailNotTheFinals() {
        var turn = LiveSpeechTurn()
        turn.apply(text: "ciao", confidence: confidence([(0.9, 4)]), isFinal: true)
        turn.apply(text: "m", confidence: confidence([(0.2, 1)]), isFinal: false)
        turn.apply(text: "mondo", confidence: confidence([(0.7, 5)]), isFinal: false)
        XCTAssertEqual(turn.tail, "mondo", "the newest volatile tail supersedes the previous one")
        XCTAssertEqual(turn.finals, ["ciao"], "the tail being revised never disturbs the finals")
        XCTAssertEqual(turn.text, "ciao mondo")
    }

    func testAFinalResultMovesTheTailIntoTheFinals() {
        var turn = LiveSpeechTurn()
        turn.apply(text: "ciao", confidence: confidence([(0.5, 4)]), isFinal: false)
        turn.apply(text: "ciao", confidence: confidence([(0.5, 4)]), isFinal: true)
        XCTAssertEqual(turn.finals, ["ciao"], "the tail is finalised once, not kept twice")
        XCTAssertEqual(turn.tail, "")
    }

    func testConfidenceIsWeightedByLengthNotASimpleAverage() {
        var turn = LiveSpeechTurn()
        turn.apply(text: "x", confidence: confidence([(1.0, 1)]), isFinal: true)      // short, very sure
        turn.apply(text: "yyyy", confidence: confidence([(0.5, 4)]), isFinal: true)   // long, less sure
        // (1.0*1 + 0.5*4) / 5 = 0.6, where an unweighted average of the scores would be 0.75.
        XCTAssertEqual(turn.confidence ?? -1, 0.6, accuracy: 0.0001)
    }

    func testConfidenceIsNilWhenNothingWasScored() {
        var turn = LiveSpeechTurn()
        turn.apply(text: "ciao", confidence: LiveSpeechTurn.Confidence(), isFinal: false)
        XCTAssertEqual(turn.text, "ciao", "the words are still there")
        XCTAssertNil(turn.confidence, "no run carried a score, so no confidence is claimed")
    }

    func testWholeTurnSnapshotFromTheSFSpeechEngine() {
        let turn = LiveSpeechTurn.whole("hello there", meanConfidence: 0.8, length: 11)
        XCTAssertEqual(turn.text, "hello there")
        XCTAssertEqual(turn.confidence ?? -1, 0.8, accuracy: 0.0001)

        let unscored = LiveSpeechTurn.whole("ciao", meanConfidence: nil, length: 4)
        XCTAssertEqual(unscored.text, "ciao")
        XCTAssertNil(unscored.confidence)
    }
}

/// The last-second rule after `finish`: the turn closes — delivering once — when every engine has drained
/// or the limit has passed (whichever is first); a cancel delivers nothing; nothing changes after a close.
final class LiveTurnCloseTests: XCTestCase {
    func testClosesWhenEveryEngineIsDone() {
        var close = LiveTurnClose()
        close.engineStarted(); close.engineStarted()
        XCTAssertFalse(close.audioEnded(), "two engines may still report their last words")
        XCTAssertFalse(close.engineFinished(), "one engine left")
        XCTAssertTrue(close.engineFinished(), "the last engine drained: the turn closes now")
        XCTAssertTrue(close.isClosed)
        XCTAssertTrue(close.delivers, "a normal close carries the text")
    }

    func testClosesAtTheLimitWhenAnEngineIsSilent() {
        var close = LiveTurnClose()
        close.engineStarted(); close.engineStarted()
        XCTAssertFalse(close.audioEnded())
        XCTAssertFalse(close.engineFinished(), "one engine is still quiet")
        XCTAssertTrue(close.deadlineReached(), "the limit passed with an engine silent: close anyway")
        XCTAssertTrue(close.delivers)
    }

    func testDeliversOnceNeverTwice() {
        var close = LiveTurnClose()
        close.engineStarted()
        _ = close.audioEnded()
        XCTAssertTrue(close.engineFinished(), "the turn closed on the last engine")
        XCTAssertFalse(close.engineFinished(), "a stray second report does not close again")
        XCTAssertFalse(close.deadlineReached(), "the limit firing later does not deliver a second time")
    }

    func testNothingAfterACancel() {
        var close = LiveTurnClose()
        close.engineStarted()
        _ = close.audioEnded()
        XCTAssertTrue(close.cancel(), "a new turn or a discard closes here")
        XCTAssertFalse(close.delivers, "a cancel delivers nothing")
        XCTAssertFalse(close.engineFinished(), "the engine draining afterwards changes nothing")
        XCTAssertFalse(close.deadlineReached(), "nor does the limit")
        XCTAssertFalse(close.cancel(), "a second cancel is a no-op")
    }

    func testNoEnginesClosesImmediately() {
        var close = LiveTurnClose()
        XCTAssertTrue(close.audioEnded(), "nothing was running, so there is nothing to wait for")
        XCTAssertTrue(close.delivers)
    }

    func testAnEngineStartedAfterTheAudioEndedIsIgnored() {
        var close = LiveTurnClose()
        _ = close.audioEnded()          // no engines: closed already
        close.engineStarted()           // a late engine must not reopen a finished turn
        XCTAssertTrue(close.isClosed)
        XCTAssertFalse(close.engineFinished())
    }
}
