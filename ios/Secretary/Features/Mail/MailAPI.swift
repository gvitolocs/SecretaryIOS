import Foundation

// Mail on the phone: LuciMail on Juno, through the Secretary sign-in (`POST /v1/mail/*`).
// The phone does not sign in to Gmail or Outlook. The addresses are the ones already
// signed in on the LuciMail desk. Field names are the server's.

struct MailAccount: Decodable, Identifiable, Equatable, Sendable {
    var address: String
    var account: String
    var connected: Bool
    var tools: [String]

    var id: String { address }
    var canList: Bool { connected && tools.contains("mail_list") }
    var canSend: Bool { connected && tools.contains("mail_send") }
}

struct MailMessage: Decodable, Identifiable, Equatable, Sendable {
    var uid: UInt64
    var date: String
    var from: String
    var subject: String

    var id: UInt64 { uid }
}

struct MailPage: Decodable, Equatable, Sendable {
    var addresses: [MailAccount]
}

struct MailInbox: Decodable, Equatable, Sendable {
    var account: String
    var messages: [MailMessage]
}

struct MailBody: Decodable, Equatable, Sendable {
    var account: String
    var uid: UInt64
    var text: String
    /// A letter can arrive as HTML too. Absent, empty or nil means the plain part is all there is.
    var html: String?
}

private struct MailCount: Encodable {
    var count: Int
    var account: String
}

private struct MailReadRequest: Encodable {
    var uid: UInt64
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

    func accounts() async throws -> [MailAccount] {
        let page: MailPage = try await client.send("POST", "/v1/mail/accounts", body: EmptyJSON(), timeout: Self.timeout, idempotent: true)
        return page.addresses
    }

    func list(account: String, count: Int = 20) async throws -> MailInbox {
        try await client.send("POST", "/v1/mail/list", body: MailCount(count: count, account: account), timeout: Self.timeout, idempotent: true)
    }

    func read(account: String, uid: UInt64) async throws -> MailBody {
        try await client.send("POST", "/v1/mail/read", body: MailReadRequest(uid: uid, account: account), timeout: Self.timeout, idempotent: true)
    }

    func send(_ message: MailSendRequest) async throws {
        let _: MailSendAck = try await client.send("POST", "/v1/mail/send", body: message, timeout: Self.timeout, idempotent: false)
    }
}

private struct MailSendAck: Decodable {
    var sent: Bool?
}
