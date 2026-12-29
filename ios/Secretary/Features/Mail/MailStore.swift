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
    /// Cached unified inbox across all readable accounts, newest first. Maintained incrementally
    /// when `accounts` or an inbox message list changes so SwiftUI renders in O(1).
    private(set) var unifiedInbox: [MailMessage] = []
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
    /// Bodies lazily hydrated from disk during a read; kept outside `@Observable` so reading a
    /// cached letter in a SwiftUI view body never triggers a redundant state mutation.
    @ObservationIgnored private var diskBodies: [String: MailBody] = [:]

    /// Cached letters kept on disk before the oldest go (a folder of them is well under a megabyte).
    static let bodyLimit = 400
    /// Maximum accounts refreshed in parallel so LuciMail / SSH stays fast without saturating startups.
    static let maxConcurrentAccounts = 4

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
        rebuildUnifiedInbox()
    }

    var readable: [MailAccount] { accounts.filter(\.canList) }
    var allInboxCount: Int { unifiedInbox.count }
    var isSyncingAny: Bool { isLoading || !fetching.isEmpty }

    var syncingAccountsCount: Int {
        readable.filter { account in
            isFetching(account: account.address, folder: MailFolder.inbox.name)
                || isFetchingFolders(account: account.address)
        }.count
    }

    // MARK: - Out of the cache

    func folders(for account: String) -> [MailFolder] { folders[account] ?? MailFolder.standard }

    func messages(account: String, folder: String) -> [MailMessage] {
        messages[Self.key(account: account, folder: folder)] ?? []
    }

    /// A letter already on the phone, taken into memory the first time it is asked for.
    func body(account: String, folder: String, id: String) -> MailBody? {
        let key = Self.key(account: account, folder: folder, id: id)
        if let cached = bodies[key] ?? diskBodies[key] { return cached }
        let file = Self.fileName(account, folder, id)
        guard let loaded = readCache(MailBody.self, "bodies", file) else { return nil }
        diskBodies[key] = loaded
        // Opened again: touch modification date off the main thread so LRU pruning keeps it.
        let path = cacheURL(["bodies", file]).path
        Task.detached(priority: .utility) {
            try? FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: path)
        }
        return loaded
    }

    func listError(account: String, folder: String) -> String? { listErrors[Self.key(account: account, folder: folder)] }

    func bodyError(account: String, folder: String, id: String) -> String? {
        bodyErrors[Self.key(account: account, folder: folder, id: id)]
    }

    func isFetching(account: String, folder: String) -> Bool { fetching.contains(Self.key(account: account, folder: folder)) }

    func isFetchingFolders(account: String) -> Bool { fetching.contains(Self.foldersMarker(account: account)) }

    func isFetchingBody(account: String, folder: String, id: String) -> Bool {
        fetching.contains(Self.key(account: account, folder: folder, id: id))
    }

    /// Every inbox the phone has rows for, newest first, each row tagged with its account.
    func allInboxMessages() -> [MailMessage] { unifiedInbox }

    private func rebuildUnifiedInbox() {
        var rows: [MailMessage] = []
        for account in readable {
            rows.append(contentsOf: Self.tag(
                messages(account: account.address, folder: MailFolder.inbox.name),
                account: account.address
            ))
        }
        unifiedInbox = Self.sortedByDate(rows)
    }

    // MARK: - Off to the server

    func load() async {
        guard let api = api() else {
            loadError = String(localized: "Sign in to Secretary to read your mail.")
            return
        }
        generation += 1
        let generation = generation
        isLoading = true
        defer { if generation == self.generation { isLoading = false } }

        // Fetch accounts and entities concurrently instead of waiting sequentially.
        async let accountsTask: Result<[MailAccount], Error> = {
            do { return .success(try await api.accounts()) }
            catch { return .failure(error) }
        }()
        async let entitiesTask: Result<[MailEntity], Error> = {
            do { return .success(try await api.entities()) }
            catch { return .failure(error) }
        }()

        switch await accountsTask {
        case .success(let fetched):
            guard generation == self.generation else { return }
            accounts = fetched
            hasLoaded = true
            loadError = nil
            rebuildUnifiedInbox()
            await writeCacheAsync(fetched, "accounts.json")
        case .failure(let error):
            guard generation == self.generation else { return }
            loadError = (error as? APIError)?.userMessage ?? String(localized: "Couldn't load your mail.")
        }

        guard generation == self.generation else { return }
        switch await entitiesTask {
        case .success(let fetchedEntities):
            guard generation == self.generation else { return }
            entities = fetchedEntities
            await writeCacheAsync(fetchedEntities, "entities.json")
        case .failure:
            return // Cancelled: the cached entities stay, and the folders below are not worth asking.
        }

        // Refresh every connected mailbox concurrently (bounded so SSH/server stays responsive).
        // Every account connected, not the first handful: the seventh one is the one that was missing.
        let targets = readable.map(\.address)
        await withTaskGroup(of: Void.self) { group in
            var next = 0
            let limit = min(Self.maxConcurrentAccounts, targets.count)
            while next < limit {
                let address = targets[next]
                next += 1
                group.addTask { [weak self] in
                    await self?.refreshFoldersAndInbox(account: address, generation: generation)
                }
            }
            while await group.next() != nil {
                guard generation == self.generation else {
                    group.cancelAll()
                    return
                }
                if next < targets.count {
                    let address = targets[next]
                    next += 1
                    group.addTask { [weak self] in
                        await self?.refreshFoldersAndInbox(account: address, generation: generation)
                    }
                }
            }
        }
    }

    /// Fetches an account's folders and inbox concurrently so neither waits on the other.
    private func refreshFoldersAndInbox(account: String, generation: Int) async {
        guard generation == self.generation else { return }
        await withTaskGroup(of: Void.self) { group in
            group.addTask { [weak self] in
                await self?.fetchFoldersOnly(account: account)
            }
            group.addTask { [weak self] in
                await self?.refreshMessages(account: account, folder: MailFolder.inbox.name)
            }
        }
    }

    private func fetchFoldersOnly(account: String) async {
        let marker = Self.foldersMarker(account: account)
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
        await writeCacheAsync(CachedFolders(account: account, folders: fetched), "folders", Self.fileName(account))
    }

    /// The folder list of one account, and its inbox in parallel. A server without the route keeps the six.
    func refreshFolders(account: String) async {
        await withTaskGroup(of: Void.self) { group in
            group.addTask { [weak self] in
                await self?.fetchFoldersOnly(account: account)
            }
            group.addTask { [weak self] in
                await self?.refreshMessages(account: account, folder: MailFolder.inbox.name)
            }
        }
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
            if folder.lowercased() == MailFolder.inbox.name {
                rebuildUnifiedInbox()
            }
            await writeCacheAsync(CachedList(account: account, folder: folder, messages: merged), "messages", Self.fileName(account, folder))
        } catch is CancellationError {
            return
        } catch {
            // Rows already on screen stay: an error is only worth saying when there is nothing else.
            listErrors[key] = (error as? APIError)?.userMessage ?? String(localized: "Couldn't load this inbox.")
        }
    }

    func refreshAllInboxes(full: Bool = true) async {
        let targets = readable.map(\.address)
        await withTaskGroup(of: Void.self) { group in
            var next = 0
            let limit = min(Self.maxConcurrentAccounts, targets.count)
            while next < limit {
                let address = targets[next]
                next += 1
                group.addTask { [weak self] in
                    await self?.refreshMessages(account: address, folder: MailFolder.inbox.name, full: full)
                }
            }
            while await group.next() != nil {
                if next < targets.count {
                    let address = targets[next]
                    next += 1
                    group.addTask { [weak self] in
                        await self?.refreshMessages(account: address, folder: MailFolder.inbox.name, full: full)
                    }
                }
            }
        }
    }

    /// The letter: straight out of the cache when it is there, off to the server only when it is not.
    /// `uid` travels along for a mailbox that counts its letters, and says nothing for one that does not.
    @discardableResult
    func loadBody(account: String, folder: String, id: String, uid: UInt64 = 0) async -> MailBody? {
        let key = Self.key(account: account, folder: folder, id: id)
        if let cached = bodies[key] { return cached }
        if let cached = diskBodies[key] {
            bodies[key] = cached
            return cached
        }
        let file = Self.fileName(account, folder, id)
        let url = cacheURL(["bodies", file])
        if let fromDisk: MailBody = await Task.detached(priority: .userInitiated, operation: {
            guard let data = try? Data(contentsOf: url),
                  let decoded = try? JSONDecoder().decode(MailBody.self, from: data)
            else { return nil }
            try? FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: url.path)
            return decoded
        }).value {
            diskBodies[key] = fromDisk
            bodies[key] = fromDisk
            return fromDisk
        }
        guard let api = api() else {
            bodyErrors[key] = String(localized: "Sign in to Secretary to read your mail.")
            return nil
        }
        guard !fetching.contains(key) else { return bodies[key] }
        fetching.insert(key)
        defer { fetching.remove(key) }
        do {
            let fetched = try await api.read(account: account, id: id, uid: uid, folder: folder)
            diskBodies[key] = fetched
            bodies[key] = fetched
            bodyErrors[key] = nil
            await writeCacheAsync(fetched, "bodies", file)
            pruneBodiesInBackground()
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
        // Compute each row's parsed date once (O(N)) rather than on every O(N log N) comparator call.
        let keyed = rows.map { row in
            (row, MailFormatting.date(from: row.date) ?? .distantPast)
        }
        return keyed.sorted { left, right in
            (left.1, left.0.account ?? "", left.0.uid, left.0.messageId)
                >
            (right.1, right.0.account ?? "", right.0.uid, right.0.messageId)
        }.map(\.0)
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

    private struct CachedList: Codable, Sendable {
        var account: String
        var folder: String
        var messages: [MailMessage]
    }

    private struct CachedFolders: Codable, Sendable {
        var account: String
        var folders: [MailFolder]
    }

    /// One underscore cannot come out of `fileName` of itself, so a joined name is never ambiguous.
    private static let fileSeparator = "__"

    static func key(account: String, folder: String) -> String { "\(account)\u{1F}\(folder)" }
    static func key(account: String, folder: String, id: String) -> String { "\(account)\u{1F}\(folder)\u{1F}\(id)" }
    static func foldersMarker(account: String) -> String { "folders\u{1F}\(account)" }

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

    private func writeCacheAsync<T: Encodable & Sendable>(_ value: T, _ parts: String...) async {
        let url = cacheURL(parts)
        await Task.detached(priority: .utility) {
            let directory = url.deletingLastPathComponent()
            if !FileManager.default.fileExists(atPath: directory.path) {
                try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            }
            guard let data = try? JSONEncoder().encode(value) else { return }
            try? data.write(to: url, options: .atomic)
        }.value
    }

    /// What is in one cache subdirectory, oldest first.
    private nonisolated static func cachedURLs(in cacheRoot: URL, directory: String) -> [URL] {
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
        Self.cachedURLs(in: cacheRoot, directory: directory).compactMap { url in
            guard let data = try? Data(contentsOf: url) else { return nil }
            return try? JSONDecoder().decode(type, from: data)
        }
    }

    /// The letters nobody opened lately go first, so the cache cannot grow without end.
    private func pruneBodiesInBackground() {
        bodiesWritten += 1
        guard bodiesWritten >= 32 else { return }
        bodiesWritten = 0
        let root = cacheRoot
        let limit = Self.bodyLimit
        Task.detached(priority: .utility) {
            let urls = Self.cachedURLs(in: root, directory: "bodies") // oldest first
            guard urls.count > limit else { return }
            for url in urls.prefix(urls.count - limit) {
                try? FileManager.default.removeItem(at: url)
            }
        }
    }
}
