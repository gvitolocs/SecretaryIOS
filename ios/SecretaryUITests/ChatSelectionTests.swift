import XCTest

/// A double tap on a chat bubble selects its text (LA-C120, fixes IOSCH-01), and a single tap or a long
/// press still do what they did before. Against the local mock (`ios/scripts/run-mock.sh start`), signed in
/// as owner@example.test / dev-password-123. The app is never left: no springboard, no other app.
@MainActor
final class ChatSelectionTests: XCTestCase {
    static let baseURL = ProcessInfo.processInfo.environment["SECRETARY_MOCK_URL"] ?? "http://localhost:8791"

    override func setUp() {
        continueAfterFailure = false
    }

    private func launch() -> XCUIApplication {
        let app = XCUIApplication()
        // The assertions are in English; the simulator may be set to Danish or Italian.
        app.launchArguments = ["-SecretaryBaseURL", Self.baseURL, "-AppleLanguages", "(en)", "-AppleLocale", "en_US"]
        app.launchArguments += ["-SecretaryResetState", "YES"]
        app.launch()
        return app
    }

    private func signIn(_ app: XCUIApplication) {
        let email = app.textFields["loginEmail"]
        XCTAssertTrue(email.waitForExistence(timeout: 15), "login screen")
        email.tap()
        email.typeText("owner@example.test")
        let password = app.secureTextFields["loginPassword"]
        password.tap()
        password.typeText("dev-password-123")
        app.buttons["signIn"].tap()
        XCTAssertTrue(app.tabBars.buttons["Chat"].waitForExistence(timeout: 15), "signed in")
    }

    /// Lucina's answer to "hello Lucina", the bubble every tap here lands on.
    private func reply(_ app: XCUIApplication) -> XCUIElement {
        let composer = app.textViews["chatComposer"]
        XCTAssertTrue(composer.waitForExistence(timeout: 5), "the composer")
        composer.tap()
        composer.typeText("hello Lucina\n")
        let bubble = app.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier == %@ AND label CONTAINS %@", "lucinaMessage", "Good day"))
            .firstMatch
        XCTAssertTrue(bubble.waitForExistence(timeout: 20), "Lucina's reply")
        return bubble
    }

    /// The bubble once it is a text view. Its own identifier is the one the text view sets; the bubble's
    /// call-site identifier is the one the platform hands out when the row keeps its accessibility label.
    private func selectableBubble(_ app: XCUIApplication) -> XCUIElement {
        app.textViews.matching(NSPredicate(format: "identifier IN %@",
                                           ["selectableBubbleText", "lucinaMessage", "userMessage"])).firstMatch
    }

    /// Something the system's edit menu offers and the bubble's own long-press menu never does: with a word
    /// selected there is a "Copy", with a bare caret there is none.
    private func systemCopy(_ app: XCUIApplication) -> XCUIElement {
        app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "Copy")).firstMatch
    }

    private func attach(_ app: XCUIApplication, _ name: String) {
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    // MARK: - The double tap

    func testDoubleTapOnABubbleSelectsItsText() {
        let app = launch()
        signIn(app)
        let bubble = reply(app)

        bubble.doubleTap()

        let text = selectableBubble(app)
        XCTAssertTrue(text.waitForExistence(timeout: 5), "the bubble became a text view")
        XCTAssertTrue(systemCopy(app).waitForExistence(timeout: 5),
                      "the system's menu offers Copy, so a word is selected")
        attach(app, "Double tap selects a word")
    }

    func testTapElsewhereEndsTheSelection() {
        let app = launch()
        signIn(app)
        let bubble = reply(app)
        bubble.doubleTap()
        XCTAssertTrue(selectableBubble(app).waitForExistence(timeout: 5), "the bubble became a text view")

        // The composer takes the first responder; the bubble goes back to being a Text.
        app.textViews["chatComposer"].tap()
        XCTAssertFalse(selectableBubble(app).waitForExistence(timeout: 3), "back to plain text")
        XCTAssertTrue(app.textViews["chatComposer"].exists, "still in the chat, and the composer took it")
        attach(app, "Selection ended")
    }

    // MARK: - What stayed as it was

    func testSingleTapOnABubbleSelectsNothing() {
        let app = launch()
        signIn(app)
        let bubble = reply(app)

        bubble.tap()

        XCTAssertFalse(selectableBubble(app).waitForExistence(timeout: 2), "a single tap swaps nothing")
        XCTAssertFalse(systemCopy(app).waitForExistence(timeout: 2), "and opens the system's menu")
        XCTAssertFalse(app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "Copy text"))
            .firstMatch.exists, "nor the bubble's own menu")
        XCTAssertTrue(app.textViews["chatComposer"].exists, "the composer is where it was")
    }

    func testLongPressStillShowsTheBubblesOwnMenu() {
        let app = launch()
        signIn(app)
        let bubble = reply(app)

        bubble.press(forDuration: 1.0)

        let menu = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label == %@ OR label == %@", "Hide", "Copy text"))
            .firstMatch
        XCTAssertTrue(menu.waitForExistence(timeout: 10), "the long-press menu is still the bubble's")
        attach(app, "Long press menu")
    }
}
