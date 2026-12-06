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
    }
}
