import Foundation
import XCTest
@testable import Secretary

final class MailTests: XCTestCase {
    func testAccountsDecodeAndOnlyASignedInMailboxCanBeRead() throws {
        let page = try Fixtures.decode(MailPage.self, """
        {"addresses":[
          {"address":"flapore1711@gmail.com","account":"flapore1711","connected":true,"tools":["mail_list","mail_read","mail_send"]},
          {"address":"old@example.com","account":"old","connected":false,"tools":["mail_list"]}
        ]}
        """)
        XCTAssertEqual(page.addresses.filter(\.canList).map(\.address), ["flapore1711@gmail.com"])
        XCTAssertTrue(page.addresses[0].canSend)
        XCTAssertFalse(page.addresses[1].canList)
    }

    func testInboxAndMessageDecode() throws {
        let inbox = try Fixtures.decode(MailInbox.self, """
        {"account":"flapore1711","messages":[{"uid":12,"date":"2026-12-06","from":"a@b.c","subject":"Hello"}]}
        """)
        XCTAssertEqual(inbox.messages[0].uid, 12)
        let body = try Fixtures.decode(MailBody.self, """
        {"account":"flapore1711","uid":12,"text":"Hi"}
        """)
        XCTAssertEqual(body.text, "Hi")
        XCTAssertNil(body.html)
    }

    func testHTMLPartDecodesWhenTheServerSendsOne() throws {
        let body = try Fixtures.decode(MailBody.self, """
        {"account":"flapore1711","uid":12,"text":"Hi","html":"<p>Hi</p>"}
        """)
        XCTAssertEqual(body.html, "<p>Hi</p>")
    }

    // MARK: - Sender and date

    func testSenderSplitsNameAndAddress() {
        XCTAssertEqual(
            MailFormatting.sender(from: "Lucina <mail@getsecretary.tech>"),
            MailFormatting.Sender(display: "Lucina", address: "mail@getsecretary.tech")
        )
        XCTAssertEqual(
            MailFormatting.sender(from: "\"Vitolo, Giuseppe\" <g@example.com>"),
            MailFormatting.Sender(display: "Vitolo, Giuseppe", address: "g@example.com")
        )
        XCTAssertEqual(
            MailFormatting.sender(from: "flapore1711@gmail.com"),
            MailFormatting.Sender(display: "flapore1711@gmail.com", address: "flapore1711@gmail.com")
        )
        XCTAssertEqual(
            MailFormatting.sender(from: "  <only@address.test>  "),
            MailFormatting.Sender(display: "only@address.test", address: "only@address.test")
        )
    }

    func testDatesBecomeConciseLocalStrings() {
        // Today gets the time only. Built from the clock of this run, so no zone can be wrong here.
        let stamp = DateFormatter()
        stamp.locale = Locale(identifier: "en_US_POSIX")
        stamp.dateFormat = "EEE, d MMM yyyy HH:mm:ss"
        let clock = DateFormatter()
        clock.locale = Locale(identifier: "en_US_POSIX")
        clock.dateFormat = "HH:mm"
        let now = Date()
        XCTAssertEqual(MailFormatting.conciseDate(from: stamp.string(from: now)), clock.string(from: now))
        XCTAssertEqual(MailFormatting.conciseDate(from: "2024-03-07"), "Mar 7, 2024")
        XCTAssertEqual(MailFormatting.fullDate(from: "Fri, 19 Jun 2026 14:30:00"), "Jun 19, 2026 at 14:30")
        XCTAssertEqual(MailFormatting.fullDate(from: "2026-01-02"), "Jan 2, 2026")
        XCTAssertTrue(MailFormatting.fullDate(from: "Mon, 8 Dec 2025 12:05:00 +0000").contains("Dec 8, 2025"))
        // Something the server wrote in no format at all stays exactly as it came.
        XCTAssertEqual(MailFormatting.conciseDate(from: "sometime after lunch"), "sometime after lunch")
    }

    // MARK: - Body

    func testHTMLIsRecognisedInDocumentsAndFragments() {
        XCTAssertTrue(MailBodyRenderer.looksLikeHTML("<!DOCTYPE html><html><body><p>Ciao</p></body></html>"))
        XCTAssertTrue(MailBodyRenderer.looksLikeHTML("<div style=\"color:#111\">Ciao<br>ciao</div>"))
        XCTAssertTrue(MailBodyRenderer.looksLikeHTML("<table><tr><td>1</td></tr></table>"))
        XCTAssertFalse(MailBodyRenderer.looksLikeHTML("Ciao,\nla riunione è alle 9. Vedi https://example.com/ordine"))
        XCTAssertFalse(MailBodyRenderer.looksLikeHTML("5 < 7 and 3 > 2, a < b"))
        XCTAssertTrue(MailBodyRenderer.isHTML(html: "<p>x</p>", text: nil))
        XCTAssertTrue(MailBodyRenderer.isHTML(html: nil, text: "<p>x</p>"))
        XCTAssertFalse(MailBodyRenderer.isHTML(html: "   ", text: "Ciao"))
    }

    func testEntitiesInvisiblePaddingAndBlankLinesAreCleaned() {
        let preheader = "Hi\u{200B}\u{200C}&nbsp;there &#8212; welcome &amp; goodbye\u{FEFF}\n\n\n\n\nSee you"
        XCTAssertEqual(MailBodyRenderer.clean(preheader), "Hi there — welcome & goodbye\n\nSee you")
        XCTAssertEqual(MailBodyRenderer.clean("It&#39;s &apos;fine&#x27;"), "It's 'fine'")
        // One pass only, and an unknown entity is left alone rather than guessed at.
        XCTAssertEqual(MailBodyRenderer.clean("A &amp;amp; B &notanentity;"), "A &amp; B &notanentity;")
        XCTAssertEqual(MailBodyRenderer.clean("bad\u{034F}\u{2060}combining"), "badcombining")
    }

    func testBlankLinesCollapseAndTrailingSpacesGo() {
        XCTAssertEqual(MailBodyRenderer.tidyLines("a   \n\n\n\n\nb"), "a\n\nb")
        XCTAssertEqual(MailBodyRenderer.tidyLines("a\n\nb"), "a\n\nb")
        XCTAssertEqual(MailBodyRenderer.tidyLines("\n\na\n"), "a")
    }

    func testLeakedCssBlocksAreStripped() {
        let cleaned = MailBodyRenderer.clean("""
        Hi there.

        @media only screen and (max-width: 600px) {
          .wrapper { padding: 4px; background-color: #ffffff; }
        }

        body { color: #111111; font-family: Arial, sans-serif; }

        Please visit us.
        """)
        XCTAssertFalse(cleaned.contains("max-width"))
        XCTAssertFalse(cleaned.contains("padding"))
        XCTAssertFalse(cleaned.contains("font-family"))
        XCTAssertTrue(cleaned.contains("Hi there."))
        XCTAssertTrue(cleaned.contains("Please visit us."))
    }

    func testBracesThatAreNotCssStayInTheText() {
        let kept = MailBodyRenderer.clean("Turn {see the attached settings} and reply.")
        XCTAssertTrue(kept.contains("{see the attached settings}"))
    }

    func testLongTrackingLinksStayTappableAndShortOnScreen() {
        let url = "https://click.email.example.com/?utm_campaign=welcome&email=flapore1711%40gmail.com&id=99887766&utm_source=bl&mid=222201&rid=444"
        let wrapped = MailBodyRenderer.attributed("Welcome! Click [\(url)] to finish.")
        XCTAssertEqual(String(wrapped.characters), "Welcome! Click click.email.example.com/… to finish.")
        XCTAssertEqual(wrapped.runs.compactMap { $0.attributes.link }.map(\.absoluteString), [url])

        let bare = MailBodyRenderer.attributed("See https://example.com/prices for more.")
        XCTAssertEqual(String(bare.characters), "See example.com/prices for more.")
        XCTAssertEqual(bare.runs.compactMap { $0.attributes.link }.map(\.absoluteString), ["https://example.com/prices"])
    }

    func testHTMLPartBecomesACompletePage() {
        let fragment = MailBodyRenderer.document(forHTML: "<p>Hi<br>there</p>")
        XCTAssertTrue(fragment.hasPrefix("<!doctype html>"))
        XCTAssertTrue(fragment.contains("width=device-width"))
        XCTAssertTrue(fragment.contains("color-scheme: light dark"))
        XCTAssertTrue(fragment.contains("<p>Hi<br>there</p>"))

        let whole = MailBodyRenderer.document(forHTML: "<html><head><title>x</title></head><body><div>Hi</div></body></html>")
        XCTAssertTrue(whole.contains("<title>x</title>"))
        XCTAssertTrue(whole.contains("<div>Hi</div>"))
        guard let opened = whole.range(of: "<head"), let closed = whole.range(of: "</head>") else {
            return XCTFail("the viewport belongs in the head")
        }
        XCTAssertTrue(whole[opened..<closed.lowerBound].contains("viewport"))
    }
}
