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
