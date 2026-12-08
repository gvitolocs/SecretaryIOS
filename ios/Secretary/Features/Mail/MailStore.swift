import Foundation
import Observation

/// The owner's mailboxes on LuciMail, and the cache in front of them.
///
/// Everything that comes from the server is kept in memory and written to `Caches/LuciMail/`, and
/// the cache is read back before the first frame. A mailbox, a folder or a letter that was open
/// before therefore shows at once — no spinner and no reload — while newer mail merges in behind
/// it. The dictionaries of rows and bodies are the whole truth for the screens.
@Observable
@MainActor
final class MailStore {
    private(set) var accounts: [MailAccount] = []
    private(set) var entities: [MailEntity] = []
    /// By account address.
    private(set) var folders: [String: [MailFolder]] = [:]
    /// By `account␟folder`, newest first.
    private(set) var messages: [String: [MailMessage]] = [:]
    /// By `account␟folder␟message id`. Filled as letters are opened, from disk or from the server.
    private(set) var bodies: [String: MailBody] = [:]
    private(set) var isLoading = false
    private(set) var hasLoaded = false
    private(set) var loadError: String?
    private(set) var listErrors: [String: String] = [:]
    private(set) var bodyErrors: [String: String] = [:]
    /// Which folder or letter is on the network right now, so a screen can wait without clearing.
    private(set) var fetching: Set<String> = []

    @ObservationIgnored private let api: () -> MailAPI?
    @ObservationIgnored private let cacheRoot: URL
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var bodiesWritten = 0

    /// Cached letters kept on disk before the oldest go (a folder of them is well under a megabyte).
    static let bodyLimit = 400

    init(api: @escaping () -> MailAPI?, cacheDirectory: URL? = nil) {
        self.api = api
        self.cacheRoot = cacheDirectory
            ?? FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
                .appendingPathComponent("LuciMail", isDirectory: true)
        // Before anything reaches the screen: everything already on the phone comes back.
        accounts = readCache([MailAccount].self, "accounts.json") ?? []
        entities = readCache([MailEntity].self, "entities.json") ?? []
        for cached in scanCache(CachedFolders.self, directory: "folders") {
            folders[cached.account] = cached.folders
        }
        for cached in scanCache(CachedList.self, directory: "messages") {
            messages[Self.key(account: cached.account, folder: cached.folder)] = Self.sortedByDate(cached.messages)
        }
    }

    var readable: [MailAccount] { accounts.filter(\.canList) }

    // MARK: - Out of the cache

    func folders(for account: String) -> [MailFolder] { folders[account] ?? MailFolder.standard }

    func messages(account: String, folder: String) -> [MailMessage] {
        messages[Self.key(account: account, folder: folder)] ?? []
    }

    /// A letter already on the phone, taken into memory the first time it is asked for.
    func body(account: String, folder: String, id: String) -> MailBody? {
        let key = Self.key(account: account, folder: folder, id: id)
        if let cached = bodies[key] { return cached }
        let file = Self.fileName(account, folder, id)
        guard let loaded = readCache(MailBody.self, "bodies", file) else { return nil }
        bodies[key] = loaded
        // Opened again: the letter earns its place in the cache once more.
        try? FileManager.default.setAttributes(
            [.modificationDate: Date()],
            ofItemAtPath: cacheURL(["bodies", file]).path
        )
        return loaded
    }

    func listError(account: String, folder: String) -> String? { listErrors[Self.key(account: account, folder: folder)] }

    func bodyError(account: String, folder: String, id: String) -> String? {
        bodyErrors[Self.key(account: account, folder: folder, id: id)]
    }

    func isFetching(account: String, folder: String) -> Bool { fetching.contains(Self.key(account: account, folder: folder)) }

    /// Every inbox the phone has rows for, newest first, each row tagged with its account.
    func allInboxMessages() -> [MailMessage] {
        var rows: [MailMessage] = []
        for account in readable {
            rows.append(contentsOf: Self.tag(
                messages(account: account.address, folder: MailFolder.inbox.name),
                account: account.address
            ))
        }
        return Self.sortedByDate(rows)
    }

    // MARK: - Off to the server

    func load() async {
        guard let api = api() else {
            loadError = String(localized: "Sign in to Secretary to read your mail.")
            return
        }
        generation += 1
        let generation = generation
        if !hasLoaded { isLoading = true }
        defer { if generation == self.generation { isLoading = false } }
        do {
            let fetched = try await api.accounts()
            guard generation == self.generation else { return }
            accounts = fetched
            hasLoaded = true
            loadError = nil
            writeCache(fetched, "accounts.json")
        } catch {
            guard generation == self.generation else { return }
            loadError = (error as? APIError)?.userMessage ?? String(localized: "Couldn't load your mail.")
        }
        guard generation == self.generation else { return }
        do {
            let fetchedEntities = try await api.entities()
            guard generation == self.generation else { return }
            entities = fetchedEntities
            writeCache(fetchedEntities, "entities.json")
        } catch {
            return // Cancelled: the cached entities stay, and the folders below are not worth asking.
        }
        // The mailboxes and the inbox of each, so the unified inbox has something next time too.
        // Every account connected, not the first handful: the seventh one is the one that was missing.
        for account in readable {
            guard generation == self.generation else { return }
            await refreshFolders(account: account.address)
        }
    }

    /// The folder list of one account, then its inbox. A server without the route keeps the six.
    func refreshFolders(account: String) async {
        let marker = "folders\u{1F}\(account)"
        guard !fetching.contains(marker), let api = api() else { return }
        fetching.insert(marker)
        defer { fetching.remove(marker) }
        let fetched: [MailFolder]
        do {
            fetched = try await api.folders(account: account)
        } catch is CancellationError {
            return
        } catch {
            fetched = MailFolder.standard
        }
        folders[account] = fetched
        writeCache(CachedFolders(account: account, folders: fetched), "folders", Self.fileName(account))
        await refreshMessages(account: account, folder: MailFolder.inbox.name)
    }

    /// New mail into what is cached. `full` (pull-to-refresh) asks for a page again; otherwise the
    /// newest numeric uid already on the phone says where to start.
    func refreshMessages(account: String, folder: String = MailFolder.inbox.name, full: Bool = false) async {
        let key = Self.key(account: account, folder: folder)
        guard let api = api() else {
            listErrors[key] = String(localized: "Sign in to Secretary to read your mail.")
            return
        }
        guard !fetching.contains(key) else { return }
        let cached = messages[key] ?? []
        let sinceUid = full ? nil : Self.newestUid(in: cached)
        fetching.insert(key)
        defer { fetching.remove(key) }
        do {
            let inbox = try await api.list(account: account, folder: folder, sinceUid: sinceUid)
            let merged = Self.merge(cached: cached, fetched: Self.tag(inbox.messages, account: account))
            messages[key] = merged
            listErrors[key] = nil
            writeCache(CachedList(account: account, folder: folder, messages: merged), "messages", Self.fileName(account, folder))
        } catch is CancellationError {
            return
        } catch {
            // Rows already on screen stay: an error is only worth saying when there is nothing else.
            listErrors[key] = (error as? APIError)?.userMessage ?? String(localized: "Couldn't load this inbox.")
        }
    }

    func refreshAllInboxes(full: Bool = true) async {
        for account in readable {
            await refreshMessages(account: account.address, folder: MailFolder.inbox.name, full: full)
        }
    }

    /// The letter: straight out of the cache when it is there, off to the server only when it is not.
    /// `uid` travels along for a mailbox that counts its letters, and says nothing for one that does not.
    @discardableResult
    func loadBody(account: String, folder: String, id: String, uid: UInt64 = 0) async -> MailBody? {
        if let cached = body(account: account, folder: folder, id: id) { return cached }
        let key = Self.key(account: account, folder: folder, id: id)
        guard let api = api() else {
            bodyErrors[key] = String(localized: "Sign in to Secretary to read your mail.")
            return nil
        }
        guard !fetching.contains(key) else { return bodies[key] }
        fetching.insert(key)
        defer { fetching.remove(key) }
        do {
            let fetched = try await api.read(account: account, id: id, uid: uid, folder: folder)
            bodies[key] = fetched
            bodyErrors[key] = nil
            writeCache(fetched, "bodies", Self.fileName(account, folder, id))
            pruneBodies()
            return fetched
        } catch is CancellationError {
            return bodies[key]
        } catch {
            bodyErrors[key] = (error as? APIError)?.userMessage ?? String(localized: "Couldn't open this message.")
            return nil
        }
    }

    // MARK: - The rules, so they can be tested without a mailbox

    /// Rows merged into one list, one per message id with the fresh copy winning, newest first.
    static func merge(cached: [MailMessage], fetched: [MailMessage]) -> [MailMessage] {
        var byId: [String: MailMessage] = [:]
        byId.reserveCapacity(cached.count + fetched.count)
        for row in cached { byId[row.messageId] = row }
        for row in fetched { byId[row.messageId] = row }
        return sortedByDate(Array(byId.values))
    }

    /// Newest first, in one mailbox and across several, where a uid means nothing between accounts
    /// and often nothing at all inside an Outlook one. A header that will not parse falls behind one
    /// that will instead of scrambling the list it is in; letters of one instant stay in uid order,
    /// and the id decides last, so the same rows never appear in two different orders.
    static func sortedByDate(_ rows: [MailMessage]) -> [MailMessage] {
        rows.sorted { left, right in
            (MailFormatting.date(from: left.date) ?? .distantPast, left.account ?? "", left.uid, left.messageId)
                >
            (MailFormatting.date(from: right.date) ?? .distantPast, right.account ?? "", right.uid, right.messageId)
        }
    }

    /// The newest uid on the phone. Rows a mailbox only names by an id carry 0, and `since_uid: 0`
    /// is a cursor that has not moved: the server answers with the same page, or with nothing.
    static func newestUid(in rows: [MailMessage]) -> UInt64? {
        rows.map(\.uid).filter { $0 > 0 }.max()
    }

    static func tag(_ rows: [MailMessage], account: String) -> [MailMessage] {
        rows.map { row in
            var tagged = row
            tagged.account = account
            return tagged
        }
    }

    // MARK: - Files

    private struct CachedList: Codable {
        var account: String
        var folder: String
        var messages: [MailMessage]
    }

    private struct CachedFolders: Codable {
        var account: String
        var folders: [MailFolder]
    }

    /// One underscore cannot come out of `fileName` of itself, so a joined name is never ambiguous.
    private static let fileSeparator = "__"

    static func key(account: String, folder: String) -> String { "\(account)\u{1F}\(folder)" }
    static func key(account: String, folder: String, id: String) -> String { "\(account)\u{1F}\(folder)\u{1F}\(id)" }

    /// The JSON name of a cached thing, one safe component per part.
    static func fileName(_ parts: String...) -> String {
        parts.map { safeComponent($0) }.joined(separator: fileSeparator) + ".json"
    }

    /// Safe as a path component, and one name can never become another: everything a path means
    /// anything by (`/`, `.`, `:`, `_`) leaves percent-encoded, so nothing walks out of the cache.
    static func safeComponent(_ raw: String) -> String {
        guard let encoded = raw.addingPercentEncoding(withAllowedCharacters: .alphanumerics), !encoded.isEmpty else { return "none" }
        guard encoded.utf8.count <= 160 else {
            // A name nobody really has: a prefix and a stable tail, so it stays one file.
            var hash: UInt64 = 5381
            for scalar in raw.unicodeScalars { hash = hash &* 33 &+ UInt64(scalar.value) }
            return String(encoded.prefix(120)) + "-" + String(hash, radix: 36)
        }
        return encoded
    }

    private func cacheURL(_ parts: [String]) -> URL {
        parts.reduce(cacheRoot) { url, part in url.appendingPathComponent(part, isDirectory: false) }
    }

    private func readCache<T: Decodable>(_ type: T.Type, _ parts: String...) -> T? {
        guard let data = try? Data(contentsOf: cacheURL(parts)) else { return nil }
        return try? JSONDecoder().decode(type, from: data)
    }

    private func writeCache<T: Encodable>(_ value: T, _ parts: String...) {
        let url = cacheURL(parts)
        let directory = url.deletingLastPathComponent()
        if !FileManager.default.fileExists(atPath: directory.path) {
            try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        }
        guard let data = try? JSONEncoder().encode(value) else { return }
        try? data.write(to: url, options: .atomic)
    }

    /// What is in one cache subdirectory, oldest first.
    private func cachedURLs(directory: String) -> [URL] {
        let dir = cacheRoot.appendingPathComponent(directory, isDirectory: true)
        guard let urls = try? FileManager.default.contentsOfDirectory(
            at: dir, includingPropertiesForKeys: [.contentModificationDateKey]
        ) else { return [] }
        return urls
            .map { url -> (URL, Date) in
                (url, (try? url.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast)
            }
            .sorted { $0.1 < $1.1 }
            .map(\.0)
    }

    private func scanCache<T: Decodable>(_ type: T.Type, directory: String) -> [T] {
        cachedURLs(directory: directory).compactMap { url in
            guard let data = try? Data(contentsOf: url) else { return nil }
            return try? JSONDecoder().decode(type, from: data)
        }
    }

    /// The letters nobody opened lately go first, so the cache cannot grow without end.
    private func pruneBodies() {
        bodiesWritten += 1
        guard bodiesWritten >= 32 else { return }
        bodiesWritten = 0
        let urls = cachedURLs(directory: "bodies") // oldest first
        guard urls.count > Self.bodyLimit else { return }
        for url in urls.prefix(urls.count - Self.bodyLimit) {
            try? FileManager.default.removeItem(at: url)
        }
    }
}
