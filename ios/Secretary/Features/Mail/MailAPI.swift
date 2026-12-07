import Foundation

// Mail on the phone: LuciMail on Juno, through the Secretary sign-in (`POST /v1/mail/*`).
// The phone does not sign in to Gmail or Outlook. The addresses are the ones already
// signed in on the LuciMail desk. Field names are the server's.
//
// `folders` and `entities` are not on the server yet: they answer 404, and both calls fall back
// to what every mailbox has anyway, so the screen is a real mail client either way.

struct MailAccount: Codable, Identifiable, Equatable, Sendable {
    var address: String
    var account: String
    var connected: Bool
    var tools: [String]

    var id: String { address }
    var canList: Bool { connected && tools.contains("mail_list") }
    var canSend: Bool { connected && tools.contains("mail_send") }
}

struct MailMessage: Codable, Identifiable, Equatable, Sendable {
    /// The IMAP uid, for a mailbox that counts its letters. Zero for one that answers with ids of
    /// its own (Outlook/Graph sends `AAMkAGI2…` and no uid at all).
    var uid: UInt64
    /// What this letter is known by: the server's `id` when it sends one, the uid as text otherwise.
    /// One field on the phone, because the two kinds arrive from the same route.
    var messageId: String
    var date: String
    var from: String
    var subject: String
    /// Which mailbox it came from. The server sends the account next to the list, not in every
    /// row; the store tags the cached rows so the unified inbox can say where a letter is from.
    var account: String?

    var id: String { messageId }

    init(uid: UInt64 = 0, messageId: String? = nil, date: String, from: String, subject: String, account: String? = nil) {
        self.uid = uid
        self.messageId = MailMessage.serverId(messageId, uid: uid)
        self.date = date
        self.from = from
        self.subject = subject
        self.account = account
    }

    private enum CodingKeys: String, CodingKey {
        case uid, id, date, from, subject, account
    }

    init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        uid = try box.decodeIfPresent(UInt64.self, forKey: .uid) ?? 0
        date = try box.decode(String.self, forKey: .date)
        from = try box.decode(String.self, forKey: .from)
        subject = try box.decode(String.self, forKey: .subject)
        account = try box.decodeIfPresent(String.self, forKey: .account)
        messageId = MailMessage.serverId(try box.decodeIfPresent(String.self, forKey: .id), uid: uid)
    }

    /// Both the id and the uid go out, so a row written before ids existed — and one read after —
    /// come back as the same letter.
    func encode(to encoder: Encoder) throws {
        var box = encoder.container(keyedBy: CodingKeys.self)
        try box.encode(uid, forKey: .uid)
        try box.encode(messageId, forKey: .id)
        try box.encode(date, forKey: .date)
        try box.encode(from, forKey: .from)
        try box.encode(subject, forKey: .subject)
        try box.encodeIfPresent(account, forKey: .account)
    }

    /// The server's word for a letter, or its uid as text for a server that sends no `id` of its own.
    static func serverId(_ raw: String?, uid: UInt64) -> String {
        guard let text = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty else { return String(uid) }
        return text
    }
}

struct MailPage: Codable, Equatable, Sendable {
    var addresses: [MailAccount]
}

struct MailInbox: Codable, Equatable, Sendable {
    var account: String
    var messages: [MailMessage]
}

/// A file carried by a letter. `size` is in bytes, `mime` the type the server reported.
struct MailAttachment: Codable, Identifiable, Equatable, Sendable {
    var filename: String
    var mime: String
    var size: Int

    var id: String { "\(filename)|\(mime)|\(size)" }

    init(filename: String, mime: String = "", size: Int = 0) {
        self.filename = filename
        self.mime = mime
        self.size = size
    }

    private enum CodingKeys: String, CodingKey {
        case filename, mime, size
    }

    init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        filename = try box.decodeIfPresent(String.self, forKey: .filename) ?? "attachment"
        mime = try box.decodeIfPresent(String.self, forKey: .mime) ?? ""
        size = try box.decodeIfPresent(Int.self, forKey: .size) ?? 0
    }

    /// "482 KB" or "1.2 MB", the way a mail app writes the size of a file.
    var formattedSize: String {
        guard size >= 1024 else { return "\(size) \(size == 1 ? "byte" : "bytes")" }
        let units = ["KB", "MB", "GB"]
        var value = Double(size) / 1024
        var unit = 0
        while value >= 1024, unit < units.count - 1 {
            value /= 1024
            unit += 1
        }
        return String(format: unit == 0 ? "%.0f %@" : "%.1f %@", value, units[unit])
    }
}

/// One mailbox of an account: what the server calls in `folder`, and what it holds.
struct MailFolder: Codable, Identifiable, Equatable, Sendable {
    /// The name to send in `folder`.
    var name: String
    /// What it holds: inbox, sent, drafts, junk, promotions, archive, trash or the server's own word.
    var kind: String

    var id: String { name }

    init(name: String, kind: String? = nil) {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let folderName = trimmed.isEmpty ? "inbox" : trimmed
        let given = (kind ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        self.name = folderName
        if given.isEmpty {
            self.kind = MailFolder.classify(folderName) ?? "other"
        } else {
            self.kind = MailFolder.classify(given) ?? given.lowercased()
        }
    }

    private enum CodingKeys: String, CodingKey {
        case name, kind
    }

    init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        self.init(
            name: try box.decodeIfPresent(String.self, forKey: .name) ?? "",
            kind: try box.decodeIfPresent(String.self, forKey: .kind)
        )
    }

    var isInbox: Bool { kind == "inbox" }

    /// What the folder is called on screen: the last part of a nested name, brackets off, in English
    /// when the mailbox is one of the six the app knows.
    var displayName: String {
        var text = name
        if let slash = text.lastIndex(of: "/") { text = String(text[text.index(after: slash)...]) }
        text = text
            .replacingOccurrences(of: "[", with: "")
            .replacingOccurrences(of: "]", with: "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if let classified = MailFolder.classify(text) { return classified.capitalized }
        guard let first = text.first else { return name }
        return String(first).uppercased() + String(text.dropFirst())
    }

    /// The six every provider has, for a server that has no folder list.
    static let standard: [MailFolder] = ["inbox", "sent", "drafts", "junk", "promotions", "trash"]
        .map { name in MailFolder(name: name) }

    static let inbox = MailFolder(name: "inbox")

    /// What the server reported, kept whole but with an inbox that is always there and no
    /// name twice: a folder the screen cannot open is worse than one it does not show.
    static func normalized(_ folders: [MailFolder]) -> [MailFolder] {
        var seen = Set<String>()
        var out: [MailFolder] = []
        for folder in folders where seen.insert(folder.name.lowercased()).inserted {
            out.append(folder)
        }
        if !out.contains(where: { $0.isInbox }) { out.insert(MailFolder.inbox, at: 0) }
        return out
    }

    var symbol: String {
        switch kind {
        case "inbox": return "tray.full"
        case "sent": return "paperplane"
        case "drafts": return "doc.text"
        case "junk": return "exclamationmark.octagon"
        case "promotions": return "tag"
        case "archive": return "archivebox"
        case "trash": return "trash"
        default: return "folder"
        }
    }

    /// The word for a folder a server names in its own language, or nests under "[Gmail]/".
    static func classify(_ raw: String) -> String? {
        var text = raw.lowercased()
        if let slash = text.lastIndex(of: "/") { text = String(text[text.index(after: slash)...]) }
        text = text
            .replacingOccurrences(of: "[", with: "")
            .replacingOccurrences(of: "]", with: "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        switch text {
        case "inbox", "in", "post", "brevkasse": return "inbox"
        case "sent", "sent mail", "sent items", "sent messages", "post sendt", "sendt": return "sent"
        case "drafts", "draft", "kladder", "kladde": return "drafts"
        case "junk", "junk mail", "spam", "uønsket post", "uønsket": return "junk"
        case "promotions", "updates", "social", "forums": return "promotions"
        case "archive", "all mail", "samlet": return "archive"
        case "trash", "bin", "deleted", "deleted items", "deleted messages", "papirkurv", "slettet": return "trash"
        default: return nil
        }
    }
}

/// Someone the owner lets write in, and what they were granted (LuciMail entities).
struct MailEntityGrant: Codable, Identifiable, Equatable, Sendable {
    var address: String
    var permission: String

    var id: String { "\(address)|\(permission)" }

    init(address: String, permission: String = "") {
        self.address = address
        self.permission = permission
    }

    private enum CodingKeys: String, CodingKey {
        case address, permission
    }

    init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        address = try box.decodeIfPresent(String.self, forKey: .address) ?? ""
        permission = try box.decodeIfPresent(String.self, forKey: .permission) ?? ""
    }
}

struct MailEntity: Codable, Identifiable, Equatable, Sendable {
    var name: String
    var grants: [MailEntityGrant]

    var id: String { name }

    init(name: String, grants: [MailEntityGrant] = []) {
        self.name = name
        self.grants = grants
    }

    private enum CodingKeys: String, CodingKey {
        case name, grants
    }

    init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        name = try box.decodeIfPresent(String.self, forKey: .name) ?? ""
        grants = try box.decodeIfPresent([MailEntityGrant].self, forKey: .grants) ?? []
    }

    var addresses: [String] { grants.map(\.address).filter { !$0.isEmpty } }
}

struct MailBody: Codable, Equatable, Sendable {
    var account: String
    /// The IMAP uid, 0 for a mailbox that knows its letters by id alone.
    var uid: UInt64
    /// The server's own id for the letter, when it brought one.
    var messageId: String?
    var text: String
    /// A letter can arrive as HTML too. Absent, empty or nil means the plain part is all there is.
    var html: String?
    var attachments: [MailAttachment]?

    init(account: String, uid: UInt64 = 0, messageId: String? = nil, text: String,
         html: String? = nil, attachments: [MailAttachment]? = nil) {
        self.account = account
        self.uid = uid
        self.messageId = messageId
        self.text = text
        self.html = html
        self.attachments = attachments
    }

    private enum CodingKeys: String, CodingKey {
        case account, uid, id, text, html, attachments
    }

    init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        account = try box.decode(String.self, forKey: .account)
        uid = try box.decodeIfPresent(UInt64.self, forKey: .uid) ?? 0
        let given = try box.decodeIfPresent(String.self, forKey: .id)
        messageId = (given?.isEmpty == true) ? nil : given
        text = try box.decode(String.self, forKey: .text)
        html = try box.decodeIfPresent(String.self, forKey: .html)
        attachments = try box.decodeIfPresent([MailAttachment].self, forKey: .attachments)
    }

    func encode(to encoder: Encoder) throws {
        var box = encoder.container(keyedBy: CodingKeys.self)
        try box.encode(account, forKey: .account)
        try box.encode(uid, forKey: .uid)
        try box.encodeIfPresent(messageId, forKey: .id)
        try box.encode(text, forKey: .text)
        try box.encodeIfPresent(html, forKey: .html)
        try box.encodeIfPresent(attachments, forKey: .attachments)
    }
}

private struct MailCount: Encodable {
    var count: Int
    var account: String
}

struct MailFolderPage: Codable, Equatable, Sendable {
    var folders: [MailFolder]
}

struct MailEntityPage: Codable, Equatable, Sendable {
    var entities: [MailEntity]
}

private struct MailListRequest: Encodable {
    var count: Int
    var account: String
    var folder: String
    /// Only what is newer than this. The store sends the newest numeric uid it already has, and
    /// nothing at all for a mailbox whose letters are known by id.
    var sinceUid: UInt64?

    private enum CodingKeys: String, CodingKey {
        case count, account, folder, sinceUid = "since_uid"
    }

    func encode(to encoder: Encoder) throws {
        var box = encoder.container(keyedBy: CodingKeys.self)
        try box.encode(count, forKey: .count)
        try box.encode(account, forKey: .account)
        try box.encode(folder, forKey: .folder)
        try box.encodeIfPresent(sinceUid, forKey: .sinceUid)
    }
}

private struct MailReadRequest: Encodable {
    /// The id the list gave for this letter.
    var id: String
    /// Its IMAP uid, 0 when the mailbox counts its letters by id instead.
    var uid: UInt64
    var account: String
    var folder: String

    private enum CodingKeys: String, CodingKey {
        case id, uid, account, folder
    }

    func encode(to encoder: Encoder) throws {
        var box = encoder.container(keyedBy: CodingKeys.self)
        try box.encode(id, forKey: .id)
        // A uid of 0 is no uid: saying so would ask the server for the first letter of the mailbox.
        if uid > 0 { try box.encode(uid, forKey: .uid) }
        try box.encode(account, forKey: .account)
        try box.encode(folder, forKey: .folder)
    }
}

private struct MailAccountRequest: Encodable {
    var account: String
}

struct MailSendRequest: Encodable, Equatable, Sendable {
    var to: String
    var subject: String
    var text: String
    var account: String
}

private struct EmptyJSON: Encodable {}

struct MailAPI: Sendable {
    var client: APIClient

    /// LuciMail over SSH can take longer than a normal request.
    static let timeout: TimeInterval = 40
    /// A folder list is the whole screen at once; the inbox the owner reads most gets the most rows.
    static let pageCount = 30

    func accounts() async throws -> [MailAccount] {
        let page: MailPage = try await client.send("POST", "/v1/mail/accounts", body: EmptyJSON(), timeout: Self.timeout, idempotent: true)
        return page.addresses
    }

    func list(account: String, count: Int = MailAPI.pageCount, folder: String = "inbox",
             sinceUid: UInt64? = nil) async throws -> MailInbox {
        try await client.send("POST", "/v1/mail/list",
                              body: MailListRequest(count: count, account: account, folder: folder, sinceUid: sinceUid),
                              timeout: Self.timeout, idempotent: true)
    }

    func read(account: String, id: String, uid: UInt64 = 0, folder: String = "inbox") async throws -> MailBody {
        try await client.send("POST", "/v1/mail/read",
                              body: MailReadRequest(id: id, uid: uid, account: account, folder: folder),
                              timeout: Self.timeout, idempotent: true)
    }

    /// The mailboxes of an account. A server without the route gives back the standard six.
    func folders(account: String) async throws -> [MailFolder] {
        let page: MailFolderPage
        do {
            page = try await client.send("POST", "/v1/mail/folders", body: MailAccountRequest(account: account),
                                         timeout: Self.timeout, idempotent: true)
        } catch let cancelled as CancellationError {
            throw cancelled
        } catch {
            return MailFolder.standard
        }
        return MailFolder.normalized(page.folders)
    }

    /// The entities allowed to write in. A server without the route has none to show.
    func entities() async throws -> [MailEntity] {
        let page: MailEntityPage
        do {
            page = try await client.send("POST", "/v1/mail/entities", body: EmptyJSON(),
                                         timeout: Self.timeout, idempotent: true)
        } catch let cancelled as CancellationError {
            throw cancelled
        } catch {
            return []
        }
        return page.entities.filter { !$0.name.isEmpty }
    }

    func send(_ message: MailSendRequest) async throws {
        let _: MailSendAck = try await client.send("POST", "/v1/mail/send", body: message, timeout: Self.timeout, idempotent: false)
    }
}

private struct MailSendAck: Decodable {
    var sent: Bool?
}
