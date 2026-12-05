import XCTest
import UIKit
@testable import Secretary

/// The bubble's SwiftUI attributed string as the selectable text view needs it (LA-C120): the words
/// unchanged, and the bold, the italics, the code and the links still there. Plus the one-bubble rule of
/// the chat's state.
@MainActor
final class ChatBubbleSelectionTests: XCTestCase {
    /// Computed, so no `UIFont` is built from a stored property's initialiser (which runs off the main actor).
    private var base: UIFont { UIFont.systemFont(ofSize: 17) }

    /// The converted string, and the words the `Text` shows (markdown's markers gone, list bullets drawn).
    private func ui(_ text: String) -> (result: NSAttributedString, words: String) {
        let source = ChatMarkdown.inline(text)
        return (BubbleTextUI.attributed(from: source, base: base, color: .label), String(source.characters))
    }

    private func font(_ result: NSAttributedString, _ words: String, _ needle: String) -> UIFont? {
        let range = (words as NSString).range(of: needle)
        guard range.location != NSNotFound else { return nil }
        return result.attribute(.font, at: range.location, effectiveRange: nil) as? UIFont
    }

    func testWordsAreUnchanged() {
        let (result, words) = ui("**Bold** and *italic*, `code`, [a link](https://example.com/a) and - a bullet")
        XCTAssertEqual(result.string, words)
        XCTAssertFalse(result.string.contains("**"), "the markers render, they are not shown")
        XCTAssertFalse(words.isEmpty)
    }

    func testBoldStaysBold() {
        let (result, words) = ui("**Start** and *end*.")
        let bold = font(result, words, "Start")
        XCTAssertTrue(bold?.fontDescriptor.symbolicTraits.contains(.traitBold) == true)
        XCTAssertEqual(bold?.pointSize, base.pointSize)
        let italic = font(result, words, "end")
        XCTAssertTrue(italic?.fontDescriptor.symbolicTraits.contains(.traitItalic) == true)
        // The words between them keep the bubble's own font.
        let plain = font(result, words, "and")
        XCTAssertTrue(plain?.fontDescriptor.symbolicTraits.isDisjoint(with: [.traitBold, .traitItalic]) == true)
    }

    func testCodeStaysMonospaced() {
        let (result, words) = ui("run `swift build` now")
        let code = font(result, words, "swift")
        // `UIFontDescriptor` has no `design`, so the face is compared to the one the conversion builds for a
        // code span, and to the body face it must not be.
        let monospaced = UIFont.monospacedSystemFont(ofSize: base.pointSize, weight: .regular)
        XCTAssertEqual(code?.fontName, monospaced.fontName, "a code span keeps the monospaced face")
        XCTAssertNotEqual(code?.fontName, base.fontName, "never the proportional body face")
        XCTAssertEqual(code?.pointSize, base.pointSize, "at the size the Text shows")
    }

    /// Both producers of a bubble's text: markdown's `[text](url)` and the bare URL `LinkText` finds.
    func testLinkKeepsItsURL() {
        let markdown = ChatMarkdown.inline("see [the recipe](https://example.com/recipes) now")
        let fromMarkdown = BubbleTextUI.attributed(from: markdown, base: base, color: .label)
        let linkRange = (fromMarkdown.string as NSString).range(of: "the recipe")
        XCTAssertEqual(fromMarkdown.attribute(.link, at: linkRange.location, effectiveRange: nil) as? URL,
                       URL(string: "https://example.com/recipes"))
        XCTAssertNil(fromMarkdown.attribute(.link, at: 0, effectiveRange: nil), "only the link is one")

        let plain = BubbleTextUI.attributed(from: LinkText.attributed("write to www.example.org please"),
                                            base: base, color: .label)
        let at = (plain.string as NSString).range(of: "www.example.org")
        XCTAssertNotNil(plain.attribute(.link, at: at.location, effectiveRange: nil), "the detected link survives")
    }

    func testColorAppliesThroughout() {
        let (result, _) = ui("**Bold** words")
        let length = (result.string as NSString).length
        var missing = 0
        result.enumerateAttribute(.foregroundColor, in: NSRange(location: 0, length: length)) { value, _, _ in
            if (value as? UIColor) != .label { missing += 1 }
        }
        XCTAssertEqual(missing, 0, "every word carries the colour, the bold ones too")
    }

    /// A late ending from a bubble that no longer holds the id must not clear the new one (LA-C120).
    func testOnlyOneBubbleIsSelectableAtATime() {
        let actions = ChatActions()
        XCTAssertNil(actions.selectingTextId)
        actions.selectText(in: "a")
        XCTAssertEqual(actions.selectingTextId, "a")
        actions.selectText(in: "b")
        XCTAssertEqual(actions.selectingTextId, "b", "another double tap moves it")
        actions.endTextSelection(on: "a")
        XCTAssertEqual(actions.selectingTextId, "b", "the first bubble cannot end the second")
        actions.endTextSelection(on: "b")
        XCTAssertNil(actions.selectingTextId)
    }
}
