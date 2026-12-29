import SwiftUI

// Mail through LuciMail, arranged the way Gmail and Outlook arrange it: a mailbox list, a folder
// per account, the entities allowed to write in, and a letter that opens the moment it was read
// before. Every row on every screen here comes out of `MailStore` — the cache, not the network —
// so nothing waits for a request or clears itself while one is on its way.

// MARK: - Search

enum MailSearch {
    /// Subject, sender (the name and the address), the mailbox it came from, or the date as shown.
    static func matches(_ message: MailMessage, query: String) -> Bool {
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !needle.isEmpty else { return true }
        let sender = MailFormatting.sender(from: message.from)
        let haystack = [
            message.subject,
            sender.display,
            sender.address,
            message.account ?? "",
            MailFormatting.conciseDate(from: message.date),
            MailFormatting.fullDate(from: message.date),
        ]
        .joined(separator: " ")
        .lowercased()
        return haystack.contains(needle)
    }

    static func filter(_ rows: [MailMessage], query: String) -> [MailMessage] {
        guard !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return rows }
        return rows.filter { matches($0, query: query) }
    }
}

// MARK: - Reply and forward

enum MailCompose {
    enum Kind: String, Identifiable, Sendable {
        case new, reply, forward
        var id: String { rawValue }
    }

    struct Draft: Equatable, Sendable {
        var to = ""
        var subject = ""
        var text = ""
    }

    /// "Re:" and "Fwd:" once only, however many times a letter has been answered.
    static func subject(for kind: Kind, of subject: String) -> String {
        let base = subject.trimmingCharacters(in: .whitespacesAndNewlines)
        switch kind {
        case .new: return base
        case .reply: return startsWith(base, ["re:"]) ? base : "Re: " + base
        case .forward: return startsWith(base, ["fwd:", "fw:"]) ? base : "Fwd: " + base
        }
    }

    private static func startsWith(_ subject: String, _ prefixes: [String]) -> Bool {
        let lower = subject.lowercased()
        return prefixes.contains { lower.hasPrefix($0) }
    }

    /// Who a reply goes to: whoever wrote the letter.
    static func recipient(of message: MailMessage) -> String {
        MailFormatting.sender(from: message.from).address
    }

    /// The letter as it can be quoted: the plain part, or the words of the HTML when there is none.
    static func quotedText(of body: MailBody?) -> String {
        guard let body else { return "" }
        let plain = body.text.trimmingCharacters(in: .whitespacesAndNewlines)
        if !plain.isEmpty { return MailBodyRenderer.clean(body.text) }
        return MailBodyRenderer.plainText(fromHTML: body.html ?? "")
    }

    static func draft(for kind: Kind, message: MailMessage, body: MailBody?) -> Draft {
        let header = subject(for: kind, of: message.subject)
        let quoted = quotedText(of: body)
        switch kind {
        case .new:
            return Draft()
        case .reply:
            let lines = [
                "", "",
                "On \(MailFormatting.fullDate(from: message.date)), \(message.from) wrote:",
                indented(quoted, with: "> "),
            ]
            return Draft(to: recipient(of: message), subject: header, text: lines.joined(separator: "\n"))
        case .forward:
            var lines = [
                "", "",
                "---------- Forwarded message ----------",
                "From: \(message.from)",
                "Date: \(MailFormatting.fullDate(from: message.date))",
                "Subject: \(message.subject)",
            ]
            if let account = body?.account ?? message.account { lines.append("Account: \(account)") }
            for file in body?.attachments ?? [] {
                lines.append("Attachment: \(file.filename) (\(file.formattedSize))")
            }
            lines.append("")
            lines.append(quoted)
            return Draft(to: "", subject: header, text: lines.joined(separator: "\n"))
        }
    }

    static func indented(_ text: String, with marker: String) -> String {
        guard !text.isEmpty else { return "" }
        return text.components(separatedBy: "\n").map { marker + $0 }.joined(separator: "\n")
    }
}

// MARK: - Which mailbox a list shows

/// Either one folder of one account, or every inbox the phone knows at once.
/// Main actor because everything it reads and asks is the store's own state.
@MainActor
enum MailBox {
    case folder(MailAccount, MailFolder)
    case allInboxes

    var title: String {
        switch self {
        case .folder(_, let folder): return folder.displayName
        case .allInboxes: return "All Inboxes"
        }
    }

    var showsAccount: Bool {
        if case .allInboxes = self { return true }
        return false
    }

    func rows(from store: MailStore) -> [MailMessage] {
        switch self {
        case .folder(let account, let folder): return store.messages(account: account.address, folder: folder.name)
        case .allInboxes: return store.allInboxMessages()
        }
    }

    func refresh(_ store: MailStore, full: Bool) async {
        switch self {
        case .folder(let account, let folder):
            await store.refreshMessages(account: account.address, folder: folder.name, full: full)
        case .allInboxes:
            await store.refreshAllInboxes(full: full)
        }
    }

    func error(from store: MailStore) -> String? {
        switch self {
        case .folder(let account, let folder): return store.listError(account: account.address, folder: folder.name)
        case .allInboxes: return store.accounts.isEmpty ? store.loadError : nil
        }
    }

    func isFetching(from store: MailStore) -> Bool {
        switch self {
        case .folder(let account, let folder):
            return store.isFetching(account: account.address, folder: folder.name)
        case .allInboxes:
            return store.isLoading
                || store.accounts.contains {
                    store.isFetching(account: $0.address, folder: MailFolder.inbox.name)
                        || store.isFetchingFolders(account: $0.address)
                }
        }
    }

    /// Where a letter of this list is opened from: the unified inbox holds the inboxes of every account.
    func target(for message: MailMessage) -> MailTarget {
        switch self {
        case .folder(let account, let folder):
            return MailTarget(address: account.address, folder: folder.name)
        case .allInboxes:
            return MailTarget(address: message.account ?? "", folder: MailFolder.inbox.name)
        }
    }

    /// The addresses a new letter can go out from.
    func sendable(from store: MailStore) -> [MailAccount] {
        switch self {
        case .folder(let account, _): return account.canSend ? [account] : []
        case .allInboxes: return store.accounts.filter(\.canSend)
        }
    }
}

/// Which mailbox a letter belongs to, once it has left the list that showed it.
struct MailTarget: Hashable, Sendable {
    var address: String
    var folder: String
}

// MARK: - The root

/// Mail through LuciMail. The Secretary sign-in is the only login on this phone.
struct MailView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        let store = app.mail
        let syncingCount = store.syncingAccountsCount
        List {
            if let error = store.loadError, store.accounts.isEmpty {
                Section { Text(error).foregroundStyle(.secondary) }
            }
            if store.isSyncingAny, !store.accounts.isEmpty {
                Section {
                    MailSyncBanner(
                        text: syncingCount > 0
                            ? "Syncing \(syncingCount) mailbox\(syncingCount == 1 ? "" : "es")…"
                            : "Updating mail…"
                    )
                }
            }
            Section("Mailboxes") {
                NavigationLink { AllInboxesView() } label: {
                    MailBoxRow(
                        title: "All Inboxes",
                        symbol: "tray.full",
                        count: store.allInboxCount,
                        subtitle: store.readable.isEmpty ? nil : "\(store.readable.count) mailbox\(store.readable.count == 1 ? "" : "es")",
                        isLoading: store.isSyncingAny && store.allInboxCount == 0
                    )
                }
                .accessibilityIdentifier("mailAllInboxes")
            }
            Section("Accounts") {
                if store.readable.isEmpty, store.isLoading {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Loading mailboxes…")
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.vertical, 4)
                } else if store.readable.isEmpty, store.loadError == nil {
                    Text("No mailbox yet. Add an address on the LuciMail desk — this phone stays signed in with Secretary.")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                }
                ForEach(store.readable) { account in
                    let accountSyncing = store.isFetching(account: account.address, folder: MailFolder.inbox.name)
                        || store.isFetchingFolders(account: account.address)
                    let inboxError = store.listError(account: account.address, folder: MailFolder.inbox.name)
                    NavigationLink { MailFoldersView(account: account) } label: {
                        MailBoxRow(
                            title: account.address,
                            symbol: "envelope",
                            count: store.messages(account: account.address, folder: MailFolder.inbox.name).count,
                            subtitle: inboxError ?? (account.canSend ? "Can send" : "Read only"),
                            subtitleIsWarning: inboxError != nil,
                            isLoading: accountSyncing
                        )
                    }
                    .accessibilityIdentifier("mailAccount-\(account.address)")
                }
            }
            if !store.entities.isEmpty {
                Section("Entities") {
                    ForEach(store.entities) { entity in
                        MailEntityRow(entity: entity)
                    }
                }
            }
        }
        .lucinaList()
        .navigationTitle("Mail")
        .toolbar {
            if store.isSyncingAny {
                ToolbarItem(placement: .topBarTrailing) {
                    ProgressView()
                        .controlSize(.small)
                        .accessibilityLabel("Syncing mail")
                }
            }
        }
        .refreshable { await store.load() }
        .task { await store.load() }
    }
}

// MARK: - Folders

/// The mailboxes of one account: the six every provider has, plus whatever else the server reports.
struct MailFoldersView: View {
    @Environment(AppModel.self) private var app
    let account: MailAccount

    var body: some View {
        let store = app.mail
        let foldersBusy = store.isFetchingFolders(account: account.address)
            || store.isFetching(account: account.address, folder: MailFolder.inbox.name)
        List {
            if foldersBusy {
                Section { MailSyncBanner(text: "Updating folders…") }
            }
            Section {
                ForEach(store.folders(for: account.address)) { folder in
                    NavigationLink { MailInboxView(account: account, folder: folder) } label: {
                        MailBoxRow(
                            title: folder.displayName,
                            symbol: folder.symbol,
                            count: store.messages(account: account.address, folder: folder.name).count,
                            subtitle: folder.kind == "other" ? folder.name : nil,
                            isLoading: store.isFetching(account: account.address, folder: folder.name)
                        )
                    }
                    .accessibilityIdentifier("mailFolder-\(folder.name)")
                }
            }
            if let error = store.loadError, store.folders(for: account.address).isEmpty {
                Section { Text(error).foregroundStyle(.secondary) }
            }
        }
        .lucinaList()
        .navigationTitle(account.address)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if foldersBusy {
                ToolbarItem(placement: .topBarTrailing) {
                    ProgressView()
                        .controlSize(.small)
                        .accessibilityLabel("Updating folders")
                }
            }
        }
        .refreshable { await store.refreshFolders(account: account.address) }
        .task { await store.refreshFolders(account: account.address) }
    }
}

// MARK: - The lists

/// One folder of one account.
struct MailInboxView: View {
    let account: MailAccount
    let folder: MailFolder

    var body: some View {
        MailListView(mailbox: .folder(account, folder))
    }
}

/// Every inbox together.
struct AllInboxesView: View {
    var body: some View {
        MailListView(mailbox: .allInboxes)
    }
}

/// The letters of a mailbox, straight out of the cache, with a search over them.
private struct MailListView: View {
    @Environment(AppModel.self) private var app
    let mailbox: MailBox
    @State private var query = ""
    @State private var composing: MailAccount?

    var body: some View {
        let store = app.mail
        let rows = MailSearch.filter(mailbox.rows(from: store), query: query)
        let fetching = mailbox.isFetching(from: store)
        let searching = !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        List {
            if fetching, !rows.isEmpty {
                Section {
                    MailSyncBanner(text: mailbox.showsAccount ? "Syncing inboxes…" : "Checking for new mail…")
                }
            }
            if let error = mailbox.error(from: store), rows.isEmpty {
                Section { Text(error).foregroundStyle(.secondary) }
            }
            ForEach(rows) { message in
                NavigationLink {
                    MailMessageView(target: mailbox.target(for: message), message: message)
                } label: {
                    MailRow(message: message, showsAccount: mailbox.showsAccount)
                }
                .accessibilityIdentifier("mailMessage-\(message.account ?? "")-\(message.messageId)")
            }
            if rows.isEmpty, !fetching {
                Section {
                    ContentUnavailableView(
                        searching ? "No match" : "Empty",
                        systemImage: searching ? "magnifyingglass" : "tray",
                        description: searching
                            ? Text(verbatim: "Nothing here says “\(query)”.")
                            : Text("No letters in this mailbox.")
                    )
                }
            }
        }
        .lucinaList()
        .navigationTitle(Text(verbatim: mailbox.title))
        .navigationBarTitleDisplayMode(.inline)
        .searchable(text: $query, prompt: Text(verbatim: "Search mail"))
        .overlay {
            if rows.isEmpty, fetching {
                VStack(spacing: 10) {
                    ProgressView()
                    Text("Loading messages…")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity)
            }
        }
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if fetching {
                    ProgressView()
                        .controlSize(.small)
                        .accessibilityLabel("Checking for new mail")
                }
                composeButton(from: store)
            }
        }
        .refreshable { await mailbox.refresh(store, full: true) }
        .task { await mailbox.refresh(store, full: false) }
        .sheet(item: $composing) { account in
            MailComposeView(account: account)
        }
    }

    /// Only where a letter can be sent from, and picked from a menu when the mailbox holds several.
    @ViewBuilder private func composeButton(from store: MailStore) -> some View {
        let sendable = mailbox.sendable(from: store)
        if sendable.count == 1 {
            Button { composing = sendable[0] } label: { Image(systemName: "square.and.pencil") }
                .accessibilityLabel("New message")
        } else if sendable.count > 1 {
            Menu {
                ForEach(sendable) { account in
                    Button(account.address) { composing = account }
                }
            } label: { Image(systemName: "square.and.pencil") }
                .accessibilityLabel("New message")
        }
    }
}

// MARK: - A letter

struct MailMessageView: View {
    @Environment(AppModel.self) private var app
    let target: MailTarget
    let message: MailMessage
    @State private var composing: MailCompose.Kind?
    @State private var renderedHTML: String?
    @State private var renderedText: AttributedString?
    @State private var renderedBodyKey: MailBody?
    @State private var webLoading = true

    /// Straight out of the store: already there when the letter was read before, and the screen
    /// updates the moment a first download lands. Never reloaded on the way back.
    private var detail: MailBody? {
        app.mail.body(account: target.address, folder: target.folder, id: message.messageId)
    }

    var body: some View {
        // An HTML letter is not put inside a `ScrollView`: WebKit paints nothing for a web view that
        // is nested and resized from the outside, so the page keeps its own scroller and the header
        // is fixed above it. Everything else — plain text, an error, the wait — is still one column.
        let currentDetail = detail
        let isHTMLMessage = currentDetail.map { MailBodyRenderer.isHTML(html: $0.html, text: $0.text) } ?? false
        Group {
            if currentDetail != nil, isHTMLMessage {
                VStack(alignment: .leading, spacing: 0) {
                    header
                        .padding([.horizontal, .top])
                        .padding(.bottom, 10)
                    Divider()
                    ZStack {
                        if let doc = renderedHTML {
                            MailBodyWebView(document: doc) { loading in
                                webLoading = loading
                            }
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .accessibilityIdentifier("mailBody")
                        }
                        if renderedHTML == nil || webLoading {
                            VStack(spacing: 8) {
                                ProgressView()
                                Text("Loading message…")
                                    .font(.footnote)
                                    .foregroundStyle(.secondary)
                            }
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .background(Color(.systemBackground).opacity(renderedHTML == nil ? 1 : 0.72))
                            .allowsHitTesting(false)
                        }
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 12) {
                        header
                        Divider()
                        plainContent(currentDetail)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding()
                }
            }
        }
        .navigationTitle(Text(verbatim: message.subject.isEmpty ? "Message" : message.subject))
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Button { composing = .reply } label: { Image(systemName: "arrowshape.turn.up.left") }
                    .accessibilityLabel("Reply")
                Button { composing = .forward } label: { Image(systemName: "arrowshape.turn.up.right") }
                    .accessibilityLabel("Forward")
            }
        }
        .task(id: currentDetail) {
            guard let body = currentDetail, renderedBodyKey != body else { return }
            renderedBodyKey = body
            if MailBodyRenderer.isHTML(html: body.html, text: body.text) {
                let raw = body.html ?? body.text
                let doc = await Task.detached(priority: .userInitiated) {
                    MailBodyRenderer.document(forHTML: raw)
                }.value
                renderedHTML = doc
            } else {
                let raw = body.text
                let attr = await Task.detached(priority: .userInitiated) {
                    MailBodyRenderer.attributed(raw)
                }.value
                renderedText = attr
            }
        }
        .task { await app.mail.loadBody(account: target.address, folder: target.folder, id: message.messageId, uid: message.uid) }
        .sheet(item: $composing) { kind in
            Group {
                if let account = app.mail.accounts.first(where: { $0.address == target.address }) {
                    MailComposeView(account: account, kind: kind,
                                    draft: MailCompose.draft(for: kind, message: message, body: currentDetail))
                }
            }
        }
    }

    private var header: some View {
        let sender = MailFormatting.sender(from: message.from)
        return Card(spacing: 6) {
            Text(message.subject.isEmpty ? "(no subject)" : message.subject)
                .font(.title3.weight(.semibold))
            HStack(alignment: .center, spacing: 10) {
                MailSenderAvatarView(from: message.from, size: 36)
                VStack(alignment: .leading, spacing: 1) {
                    Text(sender.display.isEmpty ? "(no sender)" : sender.display).font(.subheadline)
                    if !sender.address.isEmpty, sender.address != sender.display {
                        Text(sender.address)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .textSelection(.enabled)
                    }
                }
                Spacer(minLength: 6)
                Text(message.account ?? target.address)
                    .font(.caption2)
                    .foregroundStyle(Theme.accent)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 3)
                    .background(Theme.accentSoft, in: Capsule())
                    .lineLimit(1)
            }
            Text(MailFormatting.fullDate(from: message.date))
                .font(.footnote)
                .foregroundStyle(.secondary)
            if let attachments = detail?.attachments, !attachments.isEmpty {
                Divider()
                MailAttachmentsStrip(attachments: attachments)
            }
        }
    }

    /// What is read where the web view does not take over: the letter's own text, the error that kept
    /// it from arriving, or the wait for a letter this phone has never held.
    @ViewBuilder private func plainContent(_ detail: MailBody?) -> some View {
        let store = app.mail
        if detail != nil {
            if let renderedText {
                Text(renderedText)
                    .font(.body)
                    .lineSpacing(4)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("mailBody")
            } else {
                HStack(spacing: 10) {
                    ProgressView()
                    Text("Preparing message…")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, alignment: .center)
                .padding(.vertical, 24)
            }
        } else if let error = store.bodyError(account: target.address, folder: target.folder, id: message.messageId) {
            Text(error).foregroundStyle(.secondary)
        } else {
            // Only a letter the phone has never held waits here: anything cached is already above.
            VStack(spacing: 10) {
                ProgressView()
                Text("Loading message…")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 32)
        }
    }
}

/// The files a letter carries. Names and sizes; the bytes themselves stay on LuciMail.
private struct MailAttachmentsStrip: View {
    let attachments: [MailAttachment]

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(attachments) { file in
                    HStack(spacing: 6) {
                        Image(systemName: "paperclip").font(.caption)
                        VStack(alignment: .leading, spacing: 1) {
                            Text(file.filename).font(.caption).lineLimit(1)
                            Text(file.formattedSize).font(.caption2).foregroundStyle(.secondary)
                        }
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Theme.field, in: RoundedRectangle(cornerRadius: LucinaTokens.Radius.field, style: .continuous))
                }
            }
        }
        .accessibilityIdentifier("mailAttachments")
    }
}

// MARK: - Who wrote it

/// The sender the way Gmail and Outlook draw them: the logo of the organisation that wrote to you,
/// and a colored monogram for everybody else. The rules live apart from the view, so they can be
/// read — and tested — without a screen.
struct MailSenderAvatar: Equatable, Sendable {
    /// One or two uppercase letters.
    var initials: String
    /// The domain of the address, lowercased and bare of "www.". Empty when there was none to read.
    var domain: String
    /// The logo of an organisation's mail domain. Nil for a personal mailbox, where a logo would say
    /// "gmail" about every sender and nothing about who they are — and where the hundred addresses
    /// with no icon would leave a grey hole in the list.
    var logoURL: URL?
    /// Which of the palette colors the monogram wears, so one sender keeps one color.
    var paletteIndex: Int

    /// The providers a letter comes through, rather than the name a letter comes from.
    static let personalDomains: Set<String> = [
        "gmail.com", "googlemail.com", "outlook.com", "hotmail.com", "live.com",
        "icloud.com", "me.com", "yahoo.com", "proton.me", "protonmail.com",
    ]

    /// Grounds dark enough to carry white letters.
    static let palette: [UInt32] = [
        0x1e88e5, 0x7b1fa2, 0xd81b60, 0xe64a19, 0x00897b, 0x3949ab, 0x558b2f, 0x6d4c41,
    ]

    init(from raw: String) {
        let sender = MailFormatting.sender(from: raw)
        initials = Self.initials(display: sender.display, address: sender.address)
        let host = Self.domain(of: sender.address)
        domain = host ?? ""
        logoURL = host.flatMap { host in
            Self.isPersonal(host) ? nil : URL(string: "https://www.google.com/s2/favicons?domain=\(host)&sz=128")
        }
        paletteIndex = Self.colorIndex(for: sender.address.isEmpty ? sender.display : sender.address)
    }

    /// A private relay address is still an iCloud address.
    static func isPersonal(_ domain: String) -> Bool {
        personalDomains.contains(domain) || personalDomains.contains { domain.hasSuffix(".\($0)") }
    }

    /// The mail host of an address: what a letter is really sent from, once the display name, the
    /// route part, the port and a bracketed literal are off it. Nil for anything that does not read
    /// as a domain, because a monogram always says more than a broken logo.
    static func domain(of address: String) -> String? {
        let text = address.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard let at = text.lastIndex(of: "@") else { return nil }
        var host = String(text[text.index(after: at)...])
        if let slash = host.firstIndex(of: "/") { host = String(host[..<slash]) }
        if let bracket = host.lastIndex(of: "]") { host = String(host[host.index(after: bracket)...]) }
        if let colon = host.firstIndex(of: ":") { host = String(host[..<colon]) }
        if host.hasPrefix("www.") { host = String(host.dropFirst(4)) }
        while host.hasSuffix(".") { host.removeLast() }
        // Percent-escaped or non-Latin: something this list cannot draw, and a query string must
        // never reach a URL built by hand.
        let allowed = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyz0123456789.-_")
        guard host.unicodeScalars.allSatisfy({ allowed.contains($0) }) else { return nil }
        guard host.contains("."), !host.hasPrefix("."), !host.hasSuffix("."), !host.contains("..") else { return nil }
        return host
    }

    /// The letters a client shows for a sender it has no picture of: the first word and the last of
    /// a name, or the front of the mailbox part when the name is only the address again.
    static func initials(display: String, address: String) -> String {
        let name = display.trimmingCharacters(in: .whitespacesAndNewlines)
        let source = name.isEmpty || name.lowercased() == address.lowercased() ? mailbox(of: address) : name
        let words = source.uppercased().split(whereSeparator: { !$0.isLetter && !$0.isNumber })
        guard let first = words.first, let lead = first.first else { return "?" }
        if words.count > 1, let tail = words.last?.first { return String(lead) + String(tail) }
        return String(first.prefix(2))
    }

    private static func mailbox(of address: String) -> String {
        guard let at = address.firstIndex(of: "@") else { return address }
        return String(address[address.startIndex..<at])
    }

    /// `hashValue` changes with every launch, so the color comes from a hash of the address itself.
    static func colorIndex(for text: String) -> Int {
        var hash: UInt32 = 2_166_136_261
        for unit in text.utf16 { hash = (hash ^ UInt32(unit)) &* 16_777_619 }
        return Int(hash % UInt32(palette.count))
    }
}

/// A sender drawn in a circle of `size`: 40 in a list row, 36 above a letter. A logo page carries the
/// monogram until its picture arrives, so the circle is never empty and never swaps itself for a box.
struct MailSenderAvatarView: View {
    let avatar: MailSenderAvatar
    var size: CGFloat = 40

    init(from: String, size: CGFloat = 40) {
        avatar = MailSenderAvatar(from: from)
        self.size = size
    }

    var body: some View {
        ZStack {
            monogram
            if let url = avatar.logoURL {
                AsyncImage(url: url) { phase in
                    if let image = phase.image {
                        image
                            .resizable()
                            .interpolation(.high)
                            .aspectRatio(contentMode: .fit)
                            .padding(size * 0.16)
                            .frame(width: size, height: size)
                            // A logo comes on transparency: the white it was drawn for has to sit
                            // under the whole circle, or the letters show through its holes.
                            .background(Circle().fill(Color.white))
                    }
                }
            }
        }
        .frame(width: size, height: size)
        .clipShape(Circle())
        .overlay(Circle().strokeBorder(Color.primary.opacity(0.08), lineWidth: 0.5))
        .accessibilityHidden(true)   // the row says the name in words
    }

    private var monogram: some View {
        Circle()
            .fill(Self.color(for: avatar))
            .overlay(
                Text(avatar.initials)
                    .font(.system(size: monogramSize, weight: .semibold, design: .rounded))
                    .foregroundStyle(.white)
            )
    }

    /// Two letters have to fit where one has room to be big.
    private var monogramSize: CGFloat {
        max(9, size * (avatar.initials.count > 1 ? 0.34 : 0.44))
    }

    static func color(for avatar: MailSenderAvatar) -> Color {
        let hex = MailSenderAvatar.palette[avatar.paletteIndex]
        return Color(
            red: Double((hex >> 16) & 0xff) / 255,
            green: Double((hex >> 8) & 0xff) / 255,
            blue: Double(hex & 0xff) / 255
        )
    }
}

// MARK: - Rows

private struct MailRow: View {
    let message: MailMessage
    var showsAccount = false

    var body: some View {
        let sender = MailFormatting.sender(from: message.from)
        HStack(spacing: 11) {
            MailSenderAvatarView(from: message.from, size: 40)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    if showsAccount, let account = message.account {
                        Text(account).font(.caption2).foregroundStyle(Theme.accent).lineLimit(1)
                    }
                    Spacer(minLength: 4)
                    Text(MailFormatting.conciseDate(from: message.date))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .layoutPriority(1)
                }
                Text(sender.display.isEmpty ? "(no sender)" : sender.display)
                    .font(.subheadline.weight(.medium))
                    .lineLimit(1)
                Text(message.subject.isEmpty ? "(no subject)" : message.subject)
                    .font(.body)
                    .lineLimit(2)
            }
        }
        .padding(.vertical, 2)
    }
}

private struct MailSyncBanner: View {
    let text: String

    var body: some View {
        HStack(spacing: 8) {
            ProgressView()
                .controlSize(.small)
            Text(verbatim: text)
                .font(.footnote)
                .foregroundStyle(.secondary)
            Spacer(minLength: 0)
        }
        .padding(.vertical, 2)
    }
}

private struct MailBoxRow: View {
    let title: String
    let symbol: String
    var count: Int?
    var subtitle: String?
    var subtitleIsWarning = false
    var isLoading = false

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: symbol)
                .frame(width: 22, alignment: .center)
                .foregroundStyle(Theme.accent)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 1) {
                Text(verbatim: title)
                if let subtitle, !subtitle.isEmpty {
                    Text(verbatim: subtitle)
                        .font(.footnote)
                        .foregroundStyle(subtitleIsWarning ? Color.orange : Color.secondary)
                        .lineLimit(1)
                }
            }
            Spacer(minLength: 6)
            if isLoading {
                ProgressView()
                    .controlSize(.small)
                    .accessibilityLabel("Loading")
            }
            if let count, count > 0 {
                Text(verbatim: "\(count)")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .accessibilityLabel("\(count) letters")
            }
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
    }
}

private struct MailEntityRow: View {
    let entity: MailEntity

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 8) {
                Image(systemName: "person.crop.circle.badge.checkmark").foregroundStyle(Theme.accent)
                    .accessibilityHidden(true)
                Text(entity.name)
            }
            if entity.grants.isEmpty {
                Text("No address granted.").font(.footnote).foregroundStyle(.secondary)
            }
            ForEach(entity.grants) { grant in
                HStack(spacing: 6) {
                    Text(grant.address.isEmpty ? "(no address)" : grant.address)
                        .font(.footnote)
                    if !grant.permission.isEmpty {
                        Text("·").foregroundStyle(.secondary)
                        Text(grant.permission).font(.footnote).foregroundStyle(.secondary)
                    }
                }
            }
        }
        .padding(.vertical, 2)
    }
}

// MARK: - Composing

private struct MailComposeView: View {
    @Environment(\.dismiss) private var dismiss
    let account: MailAccount
    let kind: MailCompose.Kind
    @State private var to: String
    @State private var subject: String
    @State private var text: String
    @State private var sending = false
    @State private var error: String?

    init(account: MailAccount, kind: MailCompose.Kind = .new, draft: MailCompose.Draft = MailCompose.Draft()) {
        self.account = account
        self.kind = kind
        _to = State(initialValue: draft.to)
        _subject = State(initialValue: draft.subject)
        _text = State(initialValue: draft.text)
    }

    var body: some View {
        NavigationStack {
            Form {
                TextField("To", text: $to)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .keyboardType(.emailAddress)
                TextField("Subject", text: $subject)
                TextField("Message", text: $text, axis: .vertical)
                    .lineLimit(6...16)
                if let error { Text(error).foregroundStyle(.secondary) }
            }
            .navigationTitle(kind == .new ? "New message" : (kind == .reply ? "Reply" : "Forward"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Send") { Task { await send() } }
                        .disabled(sending || to.trimmingCharacters(in: .whitespaces).isEmpty || text.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
        }
    }

    private func send() async {
        sending = true
        defer { sending = false }
        do {
            try await MailAPI(client: AppModel.shared.client).send(MailSendRequest(
                to: to.trimmingCharacters(in: .whitespaces),
                subject: subject.trimmingCharacters(in: .whitespaces),
                text: text,
                account: account.address
            ))
            dismiss()
        } catch {
            self.error = (error as? APIError)?.userMessage ?? String(localized: "Couldn't send.")
        }
    }
}
