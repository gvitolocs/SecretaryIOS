import Foundation
import XCTest
@testable import Secretary

// The fake LuciMail behind these tests. `mailReply` is a free function on purpose: URLProtocol
// answers on a background thread, so nothing in it may touch the main actor.

private let twoAccounts = """
{"addresses":[
 {"address":"one@test","account":"one","connected":true,"tools":["mail_list","mail_read","mail_send"]},
 {"address":"two@test","account":"two","connected":true,"tools":["mail_list","mail_read"]}
]}
"""

/// Per mailbox, newest first, as a server sends a page. `since_uid` narrows it, the way a refresh asks.
private struct FakeRow {
    var uid: UInt64
    var date: String
    var subject: String
}

private let mailboxRows: [String: [FakeRow]] = [
    "one@test|inbox": [
        FakeRow(uid: 11, date: "2026-12-06T10:00:00Z", subject: "One newer"),
        FakeRow(uid: 9, date: "2026-12-05T09:00:00Z", subject: "One order"),
        FakeRow(uid: 7, date: "2026-12-01T09:00:00Z", subject: "One older"),
    ],
    "two@test|inbox": [
        FakeRow(uid: 8, date: "2026-12-06T08:00:00Z", subject: "Two news"),
        FakeRow(uid: 3, date: "2025-11-11T08:00:00Z", subject: "Two old"),
    ],
    "one@test|sent": [
        FakeRow(uid: 2, date: "2026-12-04T08:00:00Z", subject: "Sent note"),
    ],
]

private let serverFolders = """
{"folders":[{"name":"INBOX"},{"name":"[Gmail]/Sent Mail"},{"name":"Kladde"},{"name":"VIP/Deals"}]}
"""

private let entitiesJSON = """
{"entities":[{"name":"Auction bot","grants":[{"address":"bid@x.test","permission":"read"},
 {"address":"nope@x.test","permission":""}]},{"name":"Empty one","grants":[]}]}
"""

private let notFound = StubURLProtocol.Reply(status: 404, body: #"{"error":{"code":"not_found","message":"no such route"}}"#)

private func requestField(_ request: URLRequest, _ key: String) -> String? {
    guard let json = try? JSONSerialization.jsonObject(with: request.httpBody ?? Data()) as? [String: Any] else { return nil }
    return json[key] as? String
}

private func requestNumber(_ request: URLRequest, _ key: String) -> Double? {
    guard let json = try? JSONSerialization.jsonObject(with: request.httpBody ?? Data()) as? [String: Any] else { return nil }
    return (json[key] as? NSNumber)?.doubleValue
}

private func inboxJSON(account: String, folder: String, sinceUid: Double?) -> String {
    var rows = mailboxRows["\(account)|\(folder)"] ?? []
    if let sinceUid { rows = rows.filter { Double($0.uid) > sinceUid } }
    let encoded = rows.prefix(3).map { row in
        #"{"uid":\#(row.uid),"date":"\#(row.date)","from":"Someone <someone@\#(account)>","subject":"\#(row.subject)"}"#
    }.joined(separator: ",")
    return #"{"account":"\#(account)","messages":[\#(encoded)]}"#
}

private func readJSON(uid: Double, id: String?) -> String {
    let number = Int(uid)
    // A mailbox that names its letters by id gets the id back, the way the server answers.
    var identity = ""
    if let id { identity = "{\"id\":\"\(id)\"," }
    let which = id ?? "\(number)"
    return "{\"account\":\"one@test\",\(identity)\"uid\":\(number),\"text\":\"\","
        + "\"html\":\"<html><body><p>Letter \(which)</p></body></html>\","
        + "\"attachments\":[{\"filename\":\"order.pdf\",\"mime\":\"application/pdf\",\"size\":1234567},"
        + "{\"filename\":\"note.txt\",\"mime\":\"text/plain\",\"size\":2048}]}"
}

/// Rows as Outlook/Graph sends them: an opaque id, no uid at all and no order to keep.
private let graphRows = """
{"account":"student@uni.test","messages":[
 {"id":"AAMkAGI2aaa-3","date":"Fri, 4 Dec 2026 09:00:00 +0100","from":"Aarhus University <no-reply@au.test>","subject":"Third"},
 {"id":"AAMkAGI2aaa-1","date":"Mon, 7 Dec 2026 09:00:00 +0100","from":"Aarhus University <no-reply@au.test>","subject":"First"},
 {"id":"AAMkAGI2aaa-2","date":"Sat, 5 Dec 2026 09:00:00 +0100","from":"Aarhus University <no-reply@au.test>","subject":"Second"}
]}
"""

private func graphReply(to request: URLRequest) -> StubURLProtocol.Reply {
    guard request.url?.path == "/v1/mail/list" else { return mailReply(to: request) }
    return .init(body: graphRows)
}

private func mailReply(to request: URLRequest) -> StubURLProtocol.Reply {
    switch request.url?.path ?? "" {
    case "/v1/mail/accounts": return .init(body: twoAccounts)
    case "/v1/mail/folders": return .init(body: serverFolders)
    case "/v1/mail/entities": return .init(body: entitiesJSON)
    case "/v1/mail/list":
        return .init(body: inboxJSON(
            account: requestField(request, "account") ?? "",
            folder: requestField(request, "folder") ?? "inbox",
            sinceUid: requestNumber(request, "since_uid")
        ))
    case "/v1/mail/read":
        return .init(body: readJSON(uid: requestNumber(request, "uid") ?? 0, id: requestField(request, "id")))
    default: return notFound
    }
}

@MainActor
final class MailTests: XCTestCase {
    private var directory: URL!

    override func setUp() {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent("mail-\(UUID().uuidString)")
        StubURLProtocol.requests = []
        StubURLProtocol.handler = nil
    }

    override func tearDown() {
        try? FileManager.default.removeItem(at: directory)
        StubURLProtocol.handler = nil
        StubURLProtocol.requests = []
    }

    private func makeStore(_ handler: @escaping (URLRequest) -> StubURLProtocol.Reply) -> MailStore {
        StubURLProtocol.handler = handler
        let client = StubURLProtocol.makeClient()
        return MailStore(api: { MailAPI(client: client) }, cacheDirectory: directory)
    }

    private func makeAPI(_ handler: @escaping (URLRequest) -> StubURLProtocol.Reply) -> MailAPI {
        StubURLProtocol.handler = handler
        return MailAPI(client: StubURLProtocol.makeClient())
    }

    private func sentTo(_ path: String) -> [URLRequest] {
        StubURLProtocol.requests.filter { $0.url?.path == path }
    }

    /// One encoded trip and back, which is what the cache on the phone does with every model.
    private func roundTrip<T: Codable & Equatable>(_ value: T) throws {
        XCTAssertEqual(try JSONDecoder().decode(T.self, from: JSONEncoder().encode(value)), value)
    }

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
        XCTAssertEqual(inbox.messages[0].messageId, "12", "a uid is a message id too, as text")
        XCTAssertEqual(inbox.messages[0].id, "12")
        XCTAssertNil(inbox.messages[0].account, "the list carries the account, not every row")
        let body = try Fixtures.decode(MailBody.self, """
        {"account":"flapore1711","uid":12,"text":"Hi"}
        """)
        XCTAssertEqual(body.text, "Hi")
        XCTAssertNil(body.messageId, "IMAP answers with the uid alone")
        XCTAssertNil(body.html)
        XCTAssertNil(body.attachments)
    }

    // MARK: - String message ids

    func testAnOutlookLetterHasAStringIdAndNoUid() throws {
        let inbox = try Fixtures.decode(MailInbox.self, graphRows)
        XCTAssertEqual(inbox.messages.map(\.messageId), ["AAMkAGI2aaa-3", "AAMkAGI2aaa-1", "AAMkAGI2aaa-2"])
        XCTAssertEqual(inbox.messages.map(\.uid), [0, 0, 0], "Graph names a letter, it does not count them")
        XCTAssertEqual(inbox.messages.map(\.id), inbox.messages.map(\.messageId))

        // An "id" that came empty is no id, and a body keeps its id when the server brought one.
        let blank = try Fixtures.decode(MailMessage.self, """
        {"uid":13,"id":"  ","date":"2026-12-06","from":"a@b.c","subject":"Hello"}
        """)
        XCTAssertEqual(blank.messageId, "13")
        let body = try Fixtures.decode(MailBody.self, #"{"account":"one","id":"AAMkAGI2aaa-1","text":"Hi"}"#)
        XCTAssertEqual(body.messageId, "AAMkAGI2aaa-1")
        XCTAssertEqual(body.uid, 0, "a mailbox that names its letters has no uid to give")
    }

    func testHTMLPartDecodesWhenTheServerSendsOne() throws {
        let body = try Fixtures.decode(MailBody.self, """
        {"account":"flapore1711","uid":12,"text":"Hi","html":"<p>Hi</p>"}
        """)
        XCTAssertEqual(body.html, "<p>Hi</p>")
    }

    // MARK: - Folders, attachments and entities

    func testServerFoldersAreClassifiedAndAnInboxIsAlwaysThere() throws {
        let page = try Fixtures.decode(MailFolderPage.self, serverFolders)
        XCTAssertEqual(page.folders.map(\.kind), ["inbox", "sent", "drafts", "other"])
        XCTAssertEqual(page.folders.map(\.displayName), ["Inbox", "Sent", "Drafts", "Deals"],
                       "what the folder is for, in English, not the name the provider gave it")
        XCTAssertEqual(page.folders.map(\.symbol), ["tray.full", "paperplane", "doc.text", "folder"])
        // The name the server took is the name the app sends back.
        XCTAssertEqual(page.folders.map(\.name), ["INBOX", "[Gmail]/Sent Mail", "Kladde", "VIP/Deals"])

        XCTAssertEqual(MailFolder.normalized(page.folders).count, 4, "the inbox is already there, so it is not added twice")
        let onlySent = MailFolder.normalized([MailFolder(name: "Sent", kind: "sent")])
        XCTAssertEqual(onlySent.map(\.name), ["inbox", "Sent"], "a mailbox you cannot open is worse than one you did not ask for")
        XCTAssertEqual(MailFolder.normalized([]).map(\.kind), ["inbox"])
        let twice = MailFolder.normalized([MailFolder(name: "INBOX"), MailFolder(name: "inbox")])
        XCTAssertEqual(twice.map(\.name), ["INBOX"], "one name twice is one folder")
    }

    func testStandardFoldersCoverWhatEveryMailboxHas() {
        XCTAssertEqual(MailFolder.standard.map(\.kind), ["inbox", "sent", "drafts", "junk", "promotions", "trash"])
        XCTAssertEqual(MailFolder.standard.map(\.symbol),
                       ["tray.full", "paperplane", "doc.text", "exclamationmark.octagon", "tag", "trash"])
        // A server that names its folders in Danish still lands in the right bucket.
        XCTAssertEqual(MailFolder(name: "Papirkurv").kind, "trash")
        XCTAssertEqual(MailFolder(name: "Uønsket post").kind, "junk")
        XCTAssertEqual(MailFolder(name: "Post sendt").kind, "sent")
        XCTAssertEqual(MailFolder(name: "").name, "inbox")
        XCTAssertEqual(MailFolder(name: "VIP", kind: "starred").kind, "starred", "a word we do not know is kept, not dropped")
    }

    func testAttachmentsDecodeAndSizeReadsLikeAMailApp() throws {
        let body = try Fixtures.decode(MailBody.self, """
        {"account":"one","uid":12,"text":"Hi","attachments":[
          {"filename":"order.pdf","mime":"application/pdf","size":1234567},
          {"filename":"note.txt","mime":"text/plain","size":2048},
          {"filename":"tiny.txt","mime":"text/plain","size":1},
          {"filename":"no-fields"}]}
        """)
        XCTAssertEqual(body.attachments?.map(\.filename), ["order.pdf", "note.txt", "tiny.txt", "no-fields"])
        XCTAssertEqual(body.attachments?.map(\.formattedSize), ["1.2 MB", "2 KB", "1 byte", "0 bytes"])
        XCTAssertEqual(body.attachments?[0], MailAttachment(filename: "order.pdf", mime: "application/pdf", size: 1234567))
        XCTAssertEqual(body.attachments?[3].mime, "")
        XCTAssertEqual(body.attachments?[3].size, 0)
    }

    func testEntitiesDecodeAndFallBackToNothingToShow() async throws {
        let page = try Fixtures.decode(MailEntityPage.self, entitiesJSON)
        XCTAssertEqual(page.entities.map(\.name), ["Auction bot", "Empty one"])
        XCTAssertEqual(page.entities[0].addresses, ["bid@x.test", "nope@x.test"])
        XCTAssertEqual(page.entities[0].grants.first?.permission, "read")
        XCTAssertTrue(page.entities[1].grants.isEmpty)

        // The route is not on the server yet: no entities to show, and the standard six mailboxes.
        let offline = makeAPI { _ in notFound }
        let six = try await offline.folders(account: "one@test")
        XCTAssertEqual(six.map(\.kind), ["inbox", "sent", "drafts", "junk", "promotions", "trash"])
        let none = try await offline.entities()
        XCTAssertEqual(none, [])
        XCTAssertEqual(sentTo("/v1/mail/folders").count, 1, "it asks once, then falls back")
    }

    func testCachedModelsRoundTripThroughJSON() throws {
        for folder in MailFolder.standard + [MailFolder(name: "VIP/Deals"), MailFolder(name: "x", kind: "starred")] {
            try roundTrip(folder)
        }
        try roundTrip(MailAttachment(filename: "a b.pdf", mime: "application/pdf", size: 10))
        try roundTrip(MailEntityGrant(address: "x@y.test", permission: "read"))
        try roundTrip(MailEntity(name: "Bot", grants: [MailEntityGrant(address: "x@y.test", permission: "read")]))
        try roundTrip(MailMessage(uid: 1, date: "2026-01-01", from: "a@b.c", subject: "s", account: "me@x.test"))
        try roundTrip(MailMessage(uid: 0, messageId: "AAMkAGI2aaa-1", date: "2026-01-01", from: "a@b.c", subject: "s", account: "me@x.test"))
        try roundTrip(MailAccount(address: "a@b.c", account: "a", connected: true, tools: ["mail_list"]))
        try roundTrip(MailBody(account: "a", uid: 1, text: "t", html: "<p>t</p>",
                               attachments: [MailAttachment(filename: "f", mime: "", size: 0)]))
        try roundTrip(MailBody(account: "a", uid: 0, messageId: "AAMkAGI2aaa-1", text: "t"))
    }

    // MARK: - The cache

    func testRowsAreCachedToDiskAndComeBackWithoutARequest() async {
        let first = makeStore(mailReply)
        await first.refreshMessages(account: "one@test", folder: "inbox")
        let rows = first.messages(account: "one@test", folder: "inbox")
        XCTAssertEqual(rows.map(\.uid), [11, 9, 7], "newest uid first")
        XCTAssertEqual(Set(rows.compactMap(\.account)), ["one@test"], "every row knows where it came from")

        // A new store on the same directory: the rows are there before anything is asked.
        let reopened = makeStore { _ in notFound }
        let before = StubURLProtocol.requests.count
        XCTAssertEqual(reopened.messages(account: "one@test", folder: "inbox").map(\.uid), [11, 9, 7],
                       "a mailbox that was open before opens at once")
        XCTAssertEqual(StubURLProtocol.requests.count, before, "reading the cache sends no request")
    }

    func testFoldersAccountsAndEntitiesAreCachedToDiskToo() async {
        let first = makeStore(mailReply)
        await first.load()
        XCTAssertEqual(first.folders(for: "one@test").map(\.name),
                       ["INBOX", "[Gmail]/Sent Mail", "Kladde", "VIP/Deals"])
        XCTAssertEqual(first.entities.map(\.name), ["Auction bot", "Empty one"])

        let reopened = makeStore { _ in .init(status: 500, body: "{}") }
        XCTAssertEqual(reopened.entities.map(\.name), ["Auction bot", "Empty one"])
        XCTAssertEqual(reopened.readable.map(\.address), ["one@test", "two@test"], "the addresses come off the disk first")
        XCTAssertEqual(reopened.folders(for: "one@test").map(\.displayName), ["Inbox", "Sent", "Drafts", "Deals"])
    }

    /// Seven mailboxes signed in are seven mailboxes preloaded. The startup pass used to stop at six,
    /// which left the last one — the Outlook account in practice — without folders until its screen
    /// was opened by hand.
    func testEveryConnectedMailboxIsPreloadedAndNotJustTheFirstSix() async {
        let seven = """
        {"addresses":[
         {"address":"a1@test","account":"a1","connected":true,"tools":["mail_list","mail_read"]},
         {"address":"a2@test","account":"a2","connected":true,"tools":["mail_list","mail_read"]},
         {"address":"a3@test","account":"a3","connected":true,"tools":["mail_list","mail_read"]},
         {"address":"a4@test","account":"a4","connected":true,"tools":["mail_list","mail_read"]},
         {"address":"a5@test","account":"a5","connected":true,"tools":["mail_list","mail_read"]},
         {"address":"a6@test","account":"a6","connected":true,"tools":["mail_list","mail_read"]},
         {"address":"au810677@test","account":"au810677","connected":true,"tools":["mail_list","mail_read"]}
        ]}
        """
        let store = makeStore { request in
            request.url?.path == "/v1/mail/accounts" ? StubURLProtocol.Reply(body: seven) : mailReply(to: request)
        }
        await store.load()
        XCTAssertEqual(store.readable.count, 7)
        XCTAssertEqual(sentTo("/v1/mail/folders").count, 7, "no signed-in mailbox is left out of the startup load")
        XCTAssertEqual(sentTo("/v1/mail/list").count, 7, "and each of them gets its inbox with its folders")
    }

    func testRefreshAsksOnlyForWhatIsNewerAndMergesWithoutDuplicates() async {
        let store = makeStore(mailReply)
        await store.refreshMessages(account: "one@test", folder: "inbox", full: true)
        XCTAssertEqual(store.messages(account: "one@test", folder: "inbox").map(\.uid), [11, 9, 7])
        let full = sentTo("/v1/mail/list")
        XCTAssertEqual(full.count, 1)
        XCTAssertFalse(String(decoding: full[0].httpBody ?? Data(), as: UTF8.self).contains("since_uid"),
                       "pull-to-refresh asks for the page again")
        XCTAssertTrue(String(decoding: full[0].httpBody ?? Data(), as: UTF8.self).contains("\"folder\":\"inbox\""))

        // Now the phone has 11: the next refresh starts there, and nothing new turns up.
        await store.refreshMessages(account: "one@test", folder: "inbox")
        let incremental = sentTo("/v1/mail/list")
        XCTAssertEqual(incremental.count, 2)
        let body = String(decoding: incremental[1].httpBody ?? Data(), as: UTF8.self)
        XCTAssertTrue(body.contains("\"since_uid\":11"), "a quiet refresh asks only for what is newer: \(body)")
        XCTAssertEqual(store.messages(account: "one@test", folder: "inbox").map(\.uid), [11, 9, 7],
                       "nothing arrived, so nothing changed")

        // A page that repeats what is cached cannot double a row.
        StubURLProtocol.handler = { _ in .init(body: inboxJSON(account: "one@test", folder: "inbox", sinceUid: nil)) }
        await store.refreshMessages(account: "one@test", folder: "inbox", full: true)
        XCTAssertEqual(store.messages(account: "one@test", folder: "inbox").map(\.uid), [11, 9, 7])
    }

    func testMergedRowsAreUniqueNewestFirstAndTheFreshCopyWins() {
        func row(_ uid: UInt64, _ subject: String) -> MailMessage {
            MailMessage(uid: uid, date: "2026-12-05", from: "a@b.c", subject: subject, account: "one@test")
        }
        let cached = [row(9, "Order"), row(7, "Older")]
        let fetched = [row(9, "Order (edited)"), row(11, "Newer")]
        let merged = MailStore.merge(cached: cached, fetched: fetched)
        XCTAssertEqual(merged.map(\.uid), [11, 9, 7])
        XCTAssertEqual(merged.first { $0.uid == 9 }?.subject, "Order (edited)")
        XCTAssertEqual(MailStore.newestUid(in: cached), 9)
        XCTAssertNil(MailStore.newestUid(in: []))
        XCTAssertTrue(MailStore.merge(cached: [], fetched: []).isEmpty)
    }

    func testStringIdRowsAreOneRowPerIdNewestFirstAndSendNoCursor() {
        func row(_ id: String, _ date: String, _ subject: String) -> MailMessage {
            MailMessage(messageId: id, date: date, from: "no-reply@au.test", subject: subject, account: "student@uni.test")
        }
        let cached = [row("AAMk-1", "2026-12-07", "First"), row("AAMk-2", "2026-12-06", "Second")]
        let fetched = [row("AAMk-1", "2026-12-07", "First (read)"), row("AAMk-3", "2026-12-05", "Third")]
        let merged = MailStore.merge(cached: cached, fetched: fetched)
        XCTAssertEqual(merged.map(\.messageId), ["AAMk-1", "AAMk-2", "AAMk-3"],
                       "the id is what a row is known by, and the date is what orders them")
        XCTAssertEqual(merged.first?.subject, "First (read)", "the fresh copy wins")
        XCTAssertNil(MailStore.newestUid(in: merged), "a mailbox that counts nothing has no cursor")
    }

    func testStringIdRowsComeOffTheDiskInTheirDateOrder() async {
        let store = makeStore { graphReply(to: $0) }
        await store.refreshMessages(account: "student@uni.test", folder: "inbox", full: true)
        let rows = store.messages(account: "student@uni.test", folder: "inbox")
        XCTAssertEqual(rows.map(\.subject), ["First", "Second", "Third"],
                       "no uid to order by, so the date header says which letter is newest")
        XCTAssertEqual(rows.map(\.messageId), ["AAMkAGI2aaa-1", "AAMkAGI2aaa-2", "AAMkAGI2aaa-3"])

        // The same page again: three rows, not six, even though every uid they carry is 0.
        await store.refreshMessages(account: "student@uni.test", folder: "inbox", full: true)
        XCTAssertEqual(store.messages(account: "student@uni.test", folder: "inbox").count, 3)

        // Nothing numeric on the phone, so a quiet refresh asks for the page instead of "since 0".
        await store.refreshMessages(account: "student@uni.test", folder: "inbox")
        let ask = String(decoding: sentTo("/v1/mail/list").last?.httpBody ?? Data(), as: UTF8.self)
        XCTAssertFalse(ask.contains("since_uid"), "a mailbox of string ids has no cursor to send: \(ask)")

        let reopened = makeStore { _ in notFound }
        XCTAssertEqual(reopened.messages(account: "student@uni.test", folder: "inbox").map(\.subject),
                       ["First", "Second", "Third"], "and the id survives the trip to the disk")
    }

    func testEveryFolderKeepsItsOwnRows() async {
        let store = makeStore(mailReply)
        await store.refreshMessages(account: "one@test", folder: "sent")
        XCTAssertEqual(store.messages(account: "one@test", folder: "sent").map(\.subject), ["Sent note"])
        XCTAssertTrue(store.messages(account: "one@test", folder: "inbox").isEmpty, "one folder is not another")

        let reopened = makeStore { _ in .init(status: 500, body: "{}") }
        XCTAssertEqual(reopened.messages(account: "one@test", folder: "sent").map(\.subject), ["Sent note"])
        XCTAssertTrue(reopened.messages(account: "one@test", folder: "inbox").isEmpty)
    }

    func testABodyIsReadOnceAndNeverFetchedAgain() async {
        let store = makeStore(mailReply)
        let body = await store.loadBody(account: "one@test", folder: "inbox", id: "9", uid: 9)
        XCTAssertEqual(body?.uid, 9)
        XCTAssertEqual(body?.messageId, "9", "the id the list used comes back with the letter")
        XCTAssertEqual(body?.attachments?.map(\.filename), ["order.pdf", "note.txt"])
        XCTAssertEqual(sentTo("/v1/mail/read").count, 1)
        XCTAssertTrue(MailBodyRenderer.isHTML(html: body?.html, text: body?.text))
        XCTAssertTrue(body?.html?.contains("Letter 9") == true)
        let asked = String(decoding: sentTo("/v1/mail/read")[0].httpBody ?? Data(), as: UTF8.self)
        XCTAssertTrue(asked.contains("\"uid\":9"), "an IMAP letter is read by its uid as well: \(asked)")

        // Out of this store's memory, then out of a new store's disk: both without a request.
        XCTAssertEqual(store.body(account: "one@test", folder: "inbox", id: "9")?.html, body?.html)
        let reopened = makeStore { _ in .init(status: 500, body: "{}") }
        let before = StubURLProtocol.requests.count
        let again = await reopened.loadBody(account: "one@test", folder: "inbox", id: "9", uid: 9)
        XCTAssertEqual(again?.attachments?.count, 2, "the files of a letter are cached with it")
        XCTAssertEqual(StubURLProtocol.requests.count, before, "opening a letter again sends no request")
    }

    func testAStringIdLetterIsCachedUnderItsId() async {
        let store = makeStore { graphReply(to: $0) }
        await store.refreshMessages(account: "student@uni.test", folder: "inbox", full: true)
        let rows = store.messages(account: "student@uni.test", folder: "inbox")
        let first = rows[0]
        let body = await store.loadBody(account: "student@uni.test", folder: "inbox", id: first.messageId)
        XCTAssertEqual(body?.html, "<html><body><p>Letter AAMkAGI2aaa-1</p></body></html>")

        // The id, not a uid of 0, is what the letter is kept under — twice over, from disk.
        let asked = String(decoding: sentTo("/v1/mail/read").last?.httpBody ?? Data(), as: UTF8.self)
        XCTAssertTrue(asked.contains("\"id\":\"AAMkAGI2aaa-1\""), "the id is what the server has: \(asked)")
        XCTAssertFalse(asked.contains("\"uid\""), "no uid of 0 goes out pretending to be a cursor: \(asked)")
        let reopened = makeStore { _ in .init(status: 500, body: "{}") }
        XCTAssertEqual(reopened.body(account: "student@uni.test", folder: "inbox", id: "AAMkAGI2aaa-1")?.html, body?.html)
        XCTAssertNil(reopened.body(account: "student@uni.test", folder: "inbox", id: "0"))
    }

    func testAllInboxesMergesEveryAccountNewestFirst() async {
        let store = makeStore(mailReply)
        await store.load()
        let rows = store.allInboxMessages()
        XCTAssertEqual(rows.map(\.subject), ["One newer", "Two news", "One order", "One older", "Two old"],
                       "by date, not by uid: uid 9 is older than uid 8 of the other account")
        XCTAssertEqual(Set(rows.compactMap(\.account)), ["one@test", "two@test"])
    }

    func testAFolderThatCannotBeReadKeepsTheRowsItHad() async {
        let store = makeStore(mailReply)
        await store.refreshMessages(account: "one@test", folder: "inbox")
        let before = store.messages(account: "one@test", folder: "inbox").count
        StubURLProtocol.handler = { _ in
            .init(status: 503, body: #"{"error":{"code":"lucina_unreachable","message":"down"}}"#)
        }
        await store.refreshMessages(account: "one@test", folder: "inbox", full: true)
        XCTAssertEqual(store.messages(account: "one@test", folder: "inbox").count, before, "a failed refresh clears nothing")
        XCTAssertNotNil(store.listError(account: "one@test", folder: "inbox"))
    }

    func testNoSignedInMailboxMeansNoRequestAtAll() async {
        let store = MailStore(api: { nil }, cacheDirectory: directory)
        await store.load()
        XCTAssertEqual(store.loadError, "Sign in to Secretary to read your mail.")
        await store.refreshMessages(account: "one@test", folder: "inbox")
        XCTAssertNotNil(store.listError(account: "one@test", folder: "inbox"))
        let body = await store.loadBody(account: "one@test", folder: "inbox", id: "3", uid: 3)
        XCTAssertNil(body)
        XCTAssertNotNil(store.bodyError(account: "one@test", folder: "inbox", id: "3"))
        XCTAssertEqual(store.folders(for: "one@test").count, 6, "the standard six show anyway")
        XCTAssertTrue(store.readable.isEmpty)
        XCTAssertEqual(StubURLProtocol.requests.count, 0)
    }

    /// The guard the app puts on every store — no access key, no API — proven from the outside: an
    /// unsigned-in phone must not spend a request, a refresh, a folder list or a letter on mail.
    func testRejectsRefreshWithoutAccessKey() async {
        StubURLProtocol.handler = mailReply
        for key in [nil, ""] as [String?] {
            let client = StubURLProtocol.makeClient(key: key)
            let store = MailStore(
                api: { client.accessKey?.isEmpty == false ? MailAPI(client: client) : nil },
                cacheDirectory: directory
            )
            let reason = "an access key of \(String(describing: key)) is no key to read mail with"
            await store.load()
            XCTAssertEqual(store.loadError, "Sign in to Secretary to read your mail.", reason)
            XCTAssertTrue(store.accounts.isEmpty, reason)
            await store.refreshMessages(account: "one@test", folder: "inbox", full: true)
            XCTAssertNotNil(store.listError(account: "one@test", folder: "inbox"), reason)
            XCTAssertTrue(store.messages(account: "one@test", folder: "inbox").isEmpty, reason)
            await store.refreshFolders(account: "one@test")
            await store.refreshAllInboxes()
            let letter = await store.loadBody(account: "one@test", folder: "inbox", id: "9", uid: 9)
            XCTAssertNil(letter, reason)
            XCTAssertTrue(store.readable.isEmpty, reason)
            XCTAssertTrue(store.entities.isEmpty, reason)
            XCTAssertFalse(store.isFetching(account: "one@test", folder: "inbox"), reason)
            XCTAssertEqual(StubURLProtocol.requests.count, 0, "nothing goes out at all: \(reason)")
        }

        // The same wiring with a key does ask, so what stopped the loop above is the key alone.
        let signedIn = makeStore(mailReply)
        await signedIn.refreshMessages(account: "one@test", folder: "inbox")
        XCTAssertEqual(signedIn.messages(account: "one@test", folder: "inbox").map(\.uid), [11, 9, 7])
        XCTAssertFalse(StubURLProtocol.requests.isEmpty)
    }

    func testCacheNamesStayInsideTheCacheDirectory() {
        XCTAssertEqual(MailStore.safeComponent("inbox"), "inbox")
        XCTAssertEqual(MailStore.safeComponent("a/b"), "a%2Fb")
        XCTAssertEqual(MailStore.safeComponent("../etc/passwd"), "%2E%2E%2Fetc%2Fpasswd")
        XCTAssertEqual(MailStore.safeComponent("a__b"), "a%5F%5Fb",
                       "an underscore cannot come out of a name, so a joined file name stays one file")
        XCTAssertEqual(MailStore.safeComponent(""), "none")
        XCTAssertEqual(MailStore.fileName("one@test", "INBOX/Work"), "one%40test__INBOX%2FWork.json")
        XCTAssertTrue(MailStore.fileName(String(repeating: "æ", count: 200)).count < 200,
                      "a name nobody really has still fits one file")
    }

    // MARK: - Sender avatars

    func testAnOrganizationGetsItsLogoAndAPersonTheirLetters() {
        let brand = MailSenderAvatar(from: "Aarhus University <no-reply@au.test>")
        XCTAssertEqual(brand.domain, "au.test")
        XCTAssertEqual(brand.initials, "AU", "a brand without a picture still says who it is")
        XCTAssertEqual(brand.logoURL?.absoluteString, "https://www.google.com/s2/favicons?domain=au.test&sz=128")

        // The providers a letter comes through are not the name the letter comes from.
        for raw in ["flapore1711@gmail.com", "a@googlemail.com", "a@outlook.com", "a@hotmail.com",
                    "a@live.com", "a@icloud.com", "a@me.com", "a@yahoo.com", "a@proton.me",
                    "a@protonmail.com", "hidden@private.icloud.com", "News@Lists.GMAIL.COM"] {
            let avatar = MailSenderAvatar(from: raw)
            XCTAssertNil(avatar.logoURL, "\(raw) is a person, not a brand")
            XCTAssertFalse(avatar.initials.isEmpty, "\(raw) is never an empty circle")
        }
    }

    func testAvatarInitialsComeFromTheNameAndTheAddressBehindIt() {
        XCTAssertEqual(MailSenderAvatar(from: "Giuseppe Vitolo <g@example.com>").initials, "GV")
        XCTAssertEqual(MailSenderAvatar(from: "\"Vitolo, Giuseppe\" <g@example.com>").initials, "VG",
                       "the first word and the last of the name as the server wrote it")
        XCTAssertEqual(MailSenderAvatar(from: "Ann <ann@example.com>").initials, "AN")
        XCTAssertEqual(MailSenderAvatar(from: "flapore1711@gmail.com").initials, "FL",
                       "no name at all: the mailbox part is all there is to show")
        XCTAssertEqual(MailSenderAvatar(from: "").initials, "?")
        XCTAssertEqual(MailSenderAvatar(from: "").domain, "")
        XCTAssertNil(MailSenderAvatar(from: "").logoURL)
    }

    func testAvatarDomainIsTheMailHostAndNothingElse() {
        XCTAssertEqual(MailSenderAvatar.domain(of: "x+tag@WWW.Example.com."), "example.com")
        XCTAssertEqual(MailSenderAvatar.domain(of: "x@example.com:25"), "example.com")
        XCTAssertEqual(MailSenderAvatar.domain(of: "no-reply@au.test"), "au.test")
        XCTAssertNil(MailSenderAvatar.domain(of: "x@localhost"), "a host with no dot is no domain")
        XCTAssertNil(MailSenderAvatar.domain(of: "no address at all"))
        XCTAssertNil(MailSenderAvatar.domain(of: "x@exämple.com"), "nothing the favicon service can be asked about")
        XCTAssertNil(MailSenderAvatar.domain(of: "x@[10.0.0.1]"), "a literal host is not a name")
    }

    func testOneSenderKeepsOneAvatarColor() {
        let letter = MailSenderAvatar(from: "a@x.test")
        XCTAssertTrue((0..<MailSenderAvatar.palette.count).contains(letter.paletteIndex))
        XCTAssertEqual(letter.paletteIndex, MailSenderAvatar(from: "A <a@x.test>").paletteIndex,
                       "the color follows the address, however the name happens to be written")
        let across = Set(["a@x.test", "b@x.test", "c@y.test", "d@y.test", "e@z.test", "f@z.test", "g@w.test", "h@v.test"]
            .map { MailSenderAvatar(from: $0).paletteIndex })
        XCTAssertGreaterThan(across.count, 1, "senders do not all land on the same color")
    }

    // MARK: - Search

    func testSearchMatchesSubjectSenderMailboxAndDate() {
        let rows = [
            MailMessage(uid: 3, date: "2026-12-05", from: "Ann <ann@one.test>", subject: "August order", account: "one@test"),
            MailMessage(uid: 4, date: "2026-12-06", from: "shop@two.test", subject: "Your receipt", account: "two@test"),
        ]
        XCTAssertEqual(MailSearch.filter(rows, query: "receipt").map(\.uid), [4])
        XCTAssertEqual(MailSearch.filter(rows, query: "ANN").map(\.uid), [3], "search does not care about capitals")
        XCTAssertEqual(MailSearch.filter(rows, query: "two@test").map(\.uid), [4])
        XCTAssertEqual(MailSearch.filter(rows, query: "Dec 5").map(\.uid), [3])
        XCTAssertEqual(MailSearch.filter(rows, query: "   ").count, 2, "an empty search is no search")
        XCTAssertTrue(MailSearch.filter(rows, query: "nothing says this").isEmpty)
        XCTAssertEqual(MailSearch.filter([], query: "x").count, 0)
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

    func testDatesOrderAListAndAnUnreadableOneFallsBehind() {
        XCTAssertEqual(MailFormatting.date(from: "2026-12-06T10:00:00Z"),
                       MailFormatting.date(from: "Sun, 6 Dec 2026 11:00:00 +0100"),
                       "two stamps, the same instant")
        XCTAssertNotNil(MailFormatting.date(from: "2026-12-06"))
        XCTAssertNil(MailFormatting.date(from: "sometime after lunch"))
        let rows = [
            MailMessage(uid: 1, date: "sometime after lunch", from: "a@b.c", subject: "Undated", account: "one@test"),
            MailMessage(uid: 2, date: "2026-12-06", from: "a@b.c", subject: "Today", account: "one@test"),
            MailMessage(uid: 3, date: "2024-01-01", from: "x@y.z", subject: "Ancient", account: "two@test"),
        ]
        XCTAssertEqual(MailStore.sortedByDate(rows).map(\.subject), ["Today", "Ancient", "Undated"])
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
        XCTAssertFalse(MailBodyRenderer.isHTML(html: "", text: "Only words."))
        XCTAssertTrue(MailBodyRenderer.isWholeDocument("<!doctype html><p>x</p>"))
        XCTAssertTrue(MailBodyRenderer.isWholeDocument("<html><body>x</body></html>"))
        XCTAssertFalse(MailBodyRenderer.isWholeDocument("<p>x</p>"))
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

    // MARK: - Rendering HTML

    /// A campaign letter, the way Gmail and Outlook write one: a table for layout, spacer rows with
    /// heights, painted cells, a remote hero and an inline pixel.
    private let campaign = """
    <!doctype html>
    <html><head><meta charset="utf-8"><title>Deal</title><style>body{background-color:#eeeeee}</style></head>
    <body bgcolor="#f2f2f2" style="margin:0;padding:0">
    <table role="presentation" width="600" cellpadding="0" cellspacing="0" border="0" style="width:600px;background-color:#ffffff">
      <tr><td height="24" style="height:24px;line-height:24px">&nbsp;</td></tr>
      <tr><td align="center"><img src="https://cdn.example.com/hero.png" width="600" height="200" alt="Hero"></td></tr>
      <tr><td><img src="//cdn.example.com/relative.png" width="48" height="48"></td></tr>
      <tr><td><img src="data:image/gif;base64,R0lGODlhAQABAAAAACw=" width="1" height="1"></td></tr>
      <tr><td style="color:#1a1a1a;font-family:Georgia,serif;font-size:18px">Half price today <img src="https://cdn.example.com/lock.svg"></td></tr>
    </table>
    </body></html>
    """

    func testAWholeLetterKeepsItsOwnLayoutColorsAndImages() {
        let doc = MailBodyRenderer.document(forHTML: campaign)
        // Only the two things an iPhone needs and an email never brings.
        XCTAssertTrue(doc.contains("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">"))
        XCTAssertTrue(doc.contains("img { max-width: 100%; height: auto; }"))
        // Nothing of ours touches the tables, the colors or the fonts it arrived with.
        XCTAssertFalse(doc.contains("table {"), "a table rule undoes every spacer row in the letter")
        XCTAssertFalse(doc.contains("border-collapse"))
        XCTAssertFalse(doc.contains("-apple-system"))
        XCTAssertFalse(doc.contains("prefers-color-scheme"))
        XCTAssertFalse(doc.contains("word-break"))
        // Everything of the letter survives, the images with it.
        XCTAssertTrue(doc.contains("<title>Deal</title>"))
        XCTAssertTrue(doc.contains("width=\"600\" height=\"200\""))
        XCTAssertTrue(doc.contains("height=\"24\" style=\"height:24px;line-height:24px\""))
        XCTAssertTrue(doc.contains("bgcolor=\"#f2f2f2\""))
        XCTAssertTrue(doc.contains("font-family:Georgia,serif"))
        XCTAssertTrue(doc.contains("src=\"https://cdn.example.com/hero.png\""))
        XCTAssertTrue(doc.contains("src=\"data:image/gif;base64,R0lGODlhAQABAAAAACw=\""))
        // The rules that keep a picture of the letter drawn at all, and one of a sentence inline.
        XCTAssertTrue(doc.contains("img { max-width: 100%; height: auto; }"))
        XCTAssertTrue(doc.contains("img { min-width: 1px; min-height: 1px; }"))
        XCTAssertTrue(doc.contains("img:not([width]):not([height]) { display: inline-block; vertical-align: middle; }"))
        // Ours comes first in the head, so the letter's own rules still win.
        guard let opened = doc.range(of: "<head"), let viewport = doc.range(of: "viewport"),
              let theirs = doc.range(of: "background-color:#eeeeee") else {
            return XCTFail("the viewport belongs at the front of the head")
        }
        XCTAssertGreaterThan(viewport.lowerBound, opened.lowerBound)
        XCTAssertLessThan(viewport.upperBound, theirs.lowerBound)
    }

    /// `<img src="//cdn.example.com/a.png">` is a whole letter's worth of pictures — Gmail and Outlook
    /// write them by the hundred — and they are resolved against the page they are loaded into.
    func testThePageHasAnAddressSoItsProtocolRelativePicturesHaveOneToo() {
        XCTAssertEqual(MailBodyWebView.pageBase?.absoluteString, "https://mail.getsecretary.tech/",
                       "with no base at all, WebKit resolves //host/x.png against about:blank and drops it")
        let doc = MailBodyRenderer.document(forHTML: campaign)
        XCTAssertTrue(doc.contains("src=\"//cdn.example.com/relative.png\""),
                      "the markup is left alone; it is the base that makes it work")
    }

    func testADocumentWithoutAHeadStillGetsItsViewportInOne() {
        let doc = MailBodyRenderer.document(forHTML: "<!doctype html><body style=\"color:#333\"><div>Hi</div></body>")
        XCTAssertTrue(doc.contains("<head>"), "a head is made for it")
        guard let viewport = doc.range(of: "viewport"), let body = doc.range(of: "<body") else {
            return XCTFail("the viewport must not be buried in the body")
        }
        XCTAssertLessThan(viewport.upperBound, body.lowerBound)
        XCTAssertTrue(doc.contains("color:#333"))
    }

    func testAFragmentGetsAPlainPageRatherThanARestyledOne() {
        let doc = MailBodyRenderer.document(forHTML: "<p>Hi<br>there</p>")
        XCTAssertTrue(doc.hasPrefix("<!doctype html>"))
        XCTAssertTrue(doc.contains("width=device-width"))
        XCTAssertTrue(doc.contains("img { max-width: 100%; height: auto; }"))
        XCTAssertTrue(doc.contains("<p>Hi<br>there</p>"))
        XCTAssertFalse(doc.contains("table {"), "even a fragment keeps the tables it was written with")
    }

    // MARK: - Outlook rendering

    /// The letter is preprocessed the way Outlook Mobile preprocesses it: a sender's viewport is written
    /// for a desk and would decide the scale for the phone, and Word wraps a whole style sheet in comment
    /// markers that WebKit reads as rules that never end.
    func testTheSenderViewPortIsReplacedByOursAndAStyleCommentWrapperIsTakenOff() {
        let doc = MailBodyRenderer.document(forHTML: """
        <!doctype html><html><head>
        <meta name="viewport" content="width=1024">
        <META NAME='VIEWPORT' CONTENT='initial-scale=0.5' />
        <style type="text/css"><!--
        @font-face { font-family:Agenda-Head; }
        p.MsoNormal { font-size:11.0pt; }
        --></style>
        </head><body><p>Order confirmed</p></body></html>
        """)
        XCTAssertFalse(doc.contains("width=1024"), "the sender does not decide how the phone scales a letter")
        XCTAssertFalse(doc.contains("initial-scale=0.5"))
        XCTAssertEqual(doc.components(separatedBy: "viewport").count - 1, 1, "only our own viewport is left")
        XCTAssertTrue(doc.contains("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">"))
        XCTAssertFalse(doc.contains("<!--"), "the wrappers go, the rules between them stay")
        XCTAssertFalse(doc.contains("-->"))
        XCTAssertTrue(doc.contains("@font-face { font-family:Agenda-Head; }"))
        XCTAssertTrue(doc.contains("p.MsoNormal { font-size:11.0pt; }"))
        XCTAssertTrue(doc.contains("<p>Order confirmed</p>"))
    }

    /// A letter out of Word or Outlook on a computer carries the desktop half of itself along: Office XML,
    /// `<!--[if mso]>` blocks a phone must not read and `<!--[if !mso]><!-->` branches that are precisely
    /// the part written for the phone.
    func testTheWordHalfOfALetterGoesAndThePhoneHalfStays() {
        let doc = MailBodyRenderer.document(forHTML: """
        <!doctype html><html><head>
        <style><!-- p { margin:0 } --></style>
        <!--[if gte mso 9]><xml><o:OfficeDocumentSettings><o:AllowPNG/></o:OfficeDocumentSettings></xml><![endif]-->
        <!--[if mso]><style>p { font-family:Calibri; }</style><![endif]-->
        <style><w:WordDocument><w:View>Print</w:View></w:WordDocument></style>
        </head><body lang=DA>
        <!--[if !mso]><!--><div class="phone">Læs brevet her</div><!--<![endif]-->
        <p class=MsoNormal>Hej<o:p>&nbsp;</o:p> nez <w:p></w:p></p>
        <!--[if (gte mso 9)|(IE)]><table width="600"><tr><td><![endif]-->
        <p>Words the phone has to read</p>
        <!--[if (gte mso 9)|(IE)]></td></tr></table><![endif]-->
        </body></html>
        """)
        XCTAssertFalse(doc.contains("<xml"), "the Office XML namespace is not markup a phone reads")
        XCTAssertFalse(doc.contains("OfficeDocumentSettings"))
        XCTAssertFalse(doc.contains("WordDocument"))
        XCTAssertFalse(doc.contains("Calibri"), "that rule is written for a desktop client only")
        XCTAssertFalse(doc.contains("<o:p>"), "Word's paragraph markers say nothing")
        XCTAssertFalse(doc.contains("</o:p>"))
        XCTAssertFalse(doc.contains("<w:p>"))
        XCTAssertFalse(doc.contains("[if"), "and no conditional guard survives to be read as text")
        XCTAssertTrue(doc.contains("p { margin:0 }"), "the letter's own rules are untouched by it")
        XCTAssertTrue(doc.contains("Læs brevet her"), "the !mso branch is the half written for us")
        XCTAssertTrue(doc.contains("Words the phone has to read"), "between two mso guards the words stay")
        XCTAssertTrue(doc.contains("Hej"), "and a sentence that carried an o:p in the middle still reads")
        XCTAssertTrue(doc.contains("nez"))
        XCTAssertTrue(doc.contains("lang=DA"))
    }

    /// The base styles Outlook hands a letter to its web view. Ours are first, so a letter that paints its
    /// own page wins, and a letter that says nothing about ink or paper — the plain Word mail, the
    /// Exchange automatic reply — arrives readable in dark mode instead of dark ink on a dark page.
    func testTheLetterIsGivenOutlooksOwnBaseStyles() {
        let doc = MailBodyRenderer.document(forHTML: "<!doctype html><html><body><p>Invoice for December</p></body></html>")
        XCTAssertTrue(doc.contains("html { background-color: #ffffff; color-scheme: light; -webkit-text-size-adjust: 100%; }"))
        XCTAssertTrue(doc.contains("margin: 0; padding: 12px 14px;"))
        XCTAssertTrue(doc.contains("background-color: #ffffff; color: #212121;"))
        XCTAssertTrue(doc.contains("font-family: \"Helvetica Neue\", Helvetica, sans-serif;"))
        XCTAssertTrue(doc.contains("font-size: 12pt; line-height: 1.5;"))
        XCTAssertTrue(doc.contains("a[href], p { overflow-wrap: break-word; }"))
        XCTAssertTrue(doc.contains("pre { white-space: pre-wrap; overflow-x: auto; }"))
        XCTAssertTrue(doc.contains("blockquote { margin: 0px 10px !important; }"))
        XCTAssertTrue(doc.contains("hr { width: 100% !important; }"))
        XCTAssertTrue(doc.contains("ol { padding-inline-start: 2.5em; }"))
        XCTAssertTrue(doc.contains("table[align=\"center\"] { margin-left: auto; margin-right: auto; }"))
        XCTAssertTrue(doc.contains("<p>Invoice for December</p>"))

        guard let ours = doc.range(of: "color-scheme: light"), let letter = doc.range(of: "<body") else {
            return XCTFail("the base styles belong in the head, before the letter")
        }
        XCTAssertLessThan(ours.upperBound, letter.lowerBound)

        let painted = MailBodyRenderer.document(forHTML: campaign)
        guard let ourPaper = painted.range(of: "background-color: #ffffff"),
              let theirs = painted.range(of: "background-color:#eeeeee") else {
            return XCTFail("a letter that paints its own page still wins")
        }
        XCTAssertLessThan(ourPaper.lowerBound, theirs.lowerBound)
    }

    /// The wide-table pass runs in the app's own content world, which is what lets it work at all on a
    /// page whose JavaScript is switched off — and switched off it stays.
    func testTheLayoutPassLaysTablesOutWithoutEverRunningTheLettersScript() {
        let script = MailBodyWebView.Coordinator.outlookLayoutScript
        XCTAssertTrue(script.contains("'table-layout'"), "a fixed table with colspan cells cannot keep its widths")
        XCTAssertTrue(script.contains("data-mail-scaled"), "a wrapped table is marked, so a second pass does not wrap it twice")
        XCTAssertTrue(script.contains("'transform'"))
        XCTAssertTrue(script.contains("transform-origin"))
        XCTAssertTrue(script.contains("box-sizing"))
        XCTAssertFalse(script.contains("innerHTML"), "the pass measures and scales, it does not rewrite the letter")
        XCTAssertFalse(script.contains("document.write"))
        XCTAssertFalse(script.contains("eval("))
    }

    func testQuotingAnHTMLLetterKeepsTheWordsAndDropsTheMarkup() {
        let quoted = MailBodyRenderer.plainText(fromHTML: """
        <html><head><style>td{color:#111}</style><title>x</title></head>
        <body><table><tr><td>Hello &amp; welcome</td></tr><tr><td>Second line</td></tr></table>
        <p>See <a href="https://example.com/deal">the deal</a></p><br><img src="https://x.test/a.png"></body></html>
        """)
        XCTAssertTrue(quoted.contains("Hello & welcome"), "entities come back and the markup goes: \(quoted)")
        XCTAssertTrue(quoted.contains("Second line"))
        XCTAssertTrue(quoted.contains("See the deal"))
        XCTAssertFalse(quoted.contains("<td"))
        XCTAssertFalse(quoted.contains("color:#111"))
        XCTAssertFalse(quoted.contains("x.test/a.png"), "an image has no words to quote")
        XCTAssertEqual(MailBodyRenderer.plainText(fromHTML: ""), "")
    }

    // MARK: - Reply and forward

    func testReplyAndForwardPrefillTheComposer() {
        let message = MailMessage(uid: 9, date: "Fri, 19 Jun 2026 14:30:00", from: "Lucina <mail@getsecretary.tech>",
                                  subject: "Re: August order", account: "one@test")
        let body = MailBody(
            account: "one@test", uid: 9, text: "Hi there\nBring the invoice",
            html: nil, attachments: [MailAttachment(filename: "order.pdf", mime: "application/pdf", size: 1234567)]
        )

        let reply = MailCompose.draft(for: .reply, message: message, body: body)
        XCTAssertEqual(reply.to, "mail@getsecretary.tech", "a reply answers whoever wrote")
        XCTAssertEqual(reply.subject, "Re: August order", "Re: is not stacked twice")
        XCTAssertTrue(reply.text.contains("On Jun 19, 2026 at 14:30, Lucina <mail@getsecretary.tech> wrote:"))
        XCTAssertTrue(reply.text.contains("> Hi there"))
        XCTAssertTrue(reply.text.contains("> Bring the invoice"))

        let forward = MailCompose.draft(for: .forward, message: message, body: body)
        XCTAssertEqual(forward.subject, "Fwd: Re: August order")
        XCTAssertTrue(forward.to.isEmpty, "a forward goes to nobody until the owner says who")
        XCTAssertTrue(forward.text.contains("---------- Forwarded message ----------"))
        XCTAssertTrue(forward.text.contains("From: Lucina <mail@getsecretary.tech>"))
        XCTAssertTrue(forward.text.contains("Subject: Re: August order"))
        XCTAssertTrue(forward.text.contains("Account: one@test"))
        XCTAssertTrue(forward.text.contains("Attachment: order.pdf (1.2 MB)"))
        XCTAssertTrue(forward.text.contains("Hi there"))
        XCTAssertFalse(forward.text.contains("> Hi there"), "a forward quotes, it does not answer")

        // A letter the phone has never held still prefills from what the list knows.
        let blind = MailCompose.draft(for: .reply, message: message, body: nil)
        XCTAssertEqual(blind.subject, "Re: August order")
        XCTAssertEqual(blind.to, "mail@getsecretary.tech")
        XCTAssertTrue(blind.text.contains("wrote:"))
        XCTAssertFalse(blind.text.contains("wrote:\n>"), "there is nothing to quote, so nothing is quoted")
        XCTAssertEqual(MailCompose.draft(for: .new, message: message, body: body), MailCompose.Draft(),
                       "writing a new letter is not an answer to anything")
    }

    func testSubjectPrefixesAreNotStacked() {
        XCTAssertEqual(MailCompose.subject(for: .reply, of: "Re: hello"), "Re: hello")
        XCTAssertEqual(MailCompose.subject(for: .reply, of: "RE: hello"), "RE: hello")
        XCTAssertEqual(MailCompose.subject(for: .reply, of: "  hello  "), "Re: hello")
        XCTAssertEqual(MailCompose.subject(for: .forward, of: "Fwd: hello"), "Fwd: hello")
        XCTAssertEqual(MailCompose.subject(for: .forward, of: "FW: hello"), "FW: hello")
        XCTAssertEqual(MailCompose.subject(for: .new, of: "Re: hello"), "Re: hello")
        XCTAssertEqual(MailCompose.subject(for: .forward, of: "Re: hello"), "Fwd: Re: hello")
        XCTAssertEqual(MailCompose.subject(for: .reply, of: ""), "Re: ")
    }

    func testQuotedTextPrefersThePlainPartAndFallsBackToTheWordsOfTheHTML() {
        let plainFirst = MailBody(account: "one", uid: 1, text: "Plain &amp; simple", html: "<p>Rich</p>", attachments: nil)
        let words = MailCompose.quotedText(of: plainFirst)
        XCTAssertTrue(words.contains("Plain & simple"))
        XCTAssertFalse(words.contains("Rich"), "the plain part is what the sender meant to say")
        let htmlOnly = MailBody(account: "one", uid: 1, text: "   ", html: "<div>Only <b>HTML</b><br>two lines</div>", attachments: nil)
        XCTAssertEqual(MailCompose.quotedText(of: htmlOnly), "Only HTML\ntwo lines")
        XCTAssertEqual(MailCompose.quotedText(of: nil), "")
        XCTAssertEqual(MailCompose.indented("a\nb", with: "> "), "> a\n> b")
        XCTAssertEqual(MailCompose.indented("", with: "> "), "")
    }

    // MARK: - Performance and sync state

    func testUnifiedInboxCacheTracksCountAndStaysSortedAcrossRefreshes() async {
        let store = makeStore(mailReply)
        XCTAssertEqual(store.allInboxCount, 0)
        XCTAssertFalse(store.isSyncingAny)

        await store.load()
        XCTAssertEqual(store.allInboxCount, 5)
        XCTAssertEqual(store.allInboxMessages().count, 5)
        XCTAssertEqual(store.allInboxMessages().map(\.subject),
                       ["One newer", "Two news", "One order", "One older", "Two old"])
        XCTAssertFalse(store.isSyncingAny, "syncing flags clear once load completes")
        XCTAssertEqual(store.syncingAccountsCount, 0)

        // Cached store restores unifiedInbox immediately on init without any network call.
        let reopened = makeStore { _ in notFound }
        XCTAssertEqual(reopened.allInboxCount, 5)
        XCTAssertEqual(reopened.allInboxMessages().map(\.subject),
                       ["One newer", "Two news", "One order", "One older", "Two old"])
    }

    func testSortedByDateWithManyRowsAndRepeatedFormattingIsFast() {
        let dates = [
            "Mon, 7 Dec 2026 09:00:00 +0100",
            "2026-12-06T10:00:00Z",
            "Fri, 4 Dec 2026 14:30:00 +0100 (CET)",
            "2025-11-11 08:00:00",
            "Ven, 6 Dec 2024 12:00:00 +0000",
        ]
        let rows: [MailMessage] = (0..<300).map { i in
            MailMessage(
                uid: UInt64(i + 1),
                date: dates[i % dates.count],
                from: "Sender \(i) <s\(i)@example.com>",
                subject: "Subject \(i)",
                account: "a\(i % 9)@test"
            )
        }
        let start = CFAbsoluteTimeGetCurrent()
        let sorted = MailStore.sortedByDate(rows)
        let formatted = sorted.map { MailFormatting.conciseDate(from: $0.date) }
        let elapsed = CFAbsoluteTimeGetCurrent() - start
        XCTAssertEqual(sorted.count, 300)
        XCTAssertEqual(formatted.count, 300)
        XCTAssertLessThan(elapsed, 0.5, "sorting + formatting 300 rows must stay sub-500ms (was \(elapsed)s)")
    }
}
