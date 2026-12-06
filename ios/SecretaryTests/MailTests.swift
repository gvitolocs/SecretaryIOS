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

private func readJSON(uid: Double) -> String {
    let number = Int(uid)
    return "{\"account\":\"one@test\",\"uid\":\(number),\"text\":\"\","
        + "\"html\":\"<html><body><p>Letter \(number)</p></body></html>\","
        + "\"attachments\":[{\"filename\":\"order.pdf\",\"mime\":\"application/pdf\",\"size\":1234567},"
        + "{\"filename\":\"note.txt\",\"mime\":\"text/plain\",\"size\":2048}]}"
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
    case "/v1/mail/read": return .init(body: readJSON(uid: requestNumber(request, "uid") ?? 0))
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
        XCTAssertNil(inbox.messages[0].account, "the list carries the account, not every row")
        let body = try Fixtures.decode(MailBody.self, """
        {"account":"flapore1711","uid":12,"text":"Hi"}
        """)
        XCTAssertEqual(body.text, "Hi")
        XCTAssertNil(body.html)
        XCTAssertNil(body.attachments)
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
        XCTAssertEqual(body.attachments?[3]?.mime, "")
        XCTAssertEqual(body.attachments?[3]?.size, 0)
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
        try roundTrip(MailAccount(address: "a@b.c", account: "a", connected: true, tools: ["mail_list"]))
        try roundTrip(MailBody(account: "a", uid: 1, text: "t", html: "<p>t</p>",
                               attachments: [MailAttachment(filename: "f", mime: "", size: 0)]))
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
        let body = await store.loadBody(account: "one@test", folder: "inbox", uid: 9)
        XCTAssertEqual(body?.uid, 9)
        XCTAssertEqual(body?.attachments?.map(\.filename), ["order.pdf", "note.txt"])
        XCTAssertEqual(sentTo("/v1/mail/read").count, 1)
        XCTAssertTrue(MailBodyRenderer.isHTML(html: body?.html, text: body?.text))
        XCTAssertTrue(body?.html?.contains("Letter 9") == true)

        // Out of this store's memory, then out of a new store's disk: both without a request.
        XCTAssertEqual(store.body(account: "one@test", folder: "inbox", uid: 9)?.html, body?.html)
        let reopened = makeStore { _ in .init(status: 500, body: "{}") }
        let asked = StubURLProtocol.requests.count
        let again = await reopened.loadBody(account: "one@test", folder: "inbox", uid: 9)
        XCTAssertEqual(again?.attachments?.count, 2, "the files of a letter are cached with it")
        XCTAssertEqual(StubURLProtocol.requests.count, asked, "opening a letter again sends no request")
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
        let body = await store.loadBody(account: "one@test", folder: "inbox", uid: 3)
        XCTAssertNil(body)
        XCTAssertNotNil(store.bodyError(account: "one@test", folder: "inbox", uid: 3))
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
            let letter = await store.loadBody(account: "one@test", folder: "inbox", uid: 9)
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
      <tr><td><img src="data:image/gif;base64,R0lGODlhAQABAAAAACw=" width="1" height="1"></td></tr>
      <tr><td style="color:#1a1a1a;font-family:Georgia,serif;font-size:18px">Half price today</td></tr>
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
        // Ours comes first in the head, so the letter's own rules still win.
        guard let opened = doc.range(of: "<head"), let viewport = doc.range(of: "viewport"),
              let theirs = doc.range(of: "background-color:#eeeeee") else {
            return XCTFail("the viewport belongs at the front of the head")
        }
        XCTAssertGreaterThan(viewport.lowerBound, opened.lowerBound)
        XCTAssertLessThan(viewport.upperBound, theirs.lowerBound)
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
}
