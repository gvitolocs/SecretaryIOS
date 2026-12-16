import Foundation
import Observation

enum IgTab: String, CaseIterable, Identifiable, Sendable {
    case stories, highlights, posts, reels, archive
    var id: String { rawValue }
    var title: String {
        switch self {
        case .stories: return String(localized: "Stories")
        case .highlights: return String(localized: "Highlights")
        case .posts: return String(localized: "Posts")
        case .reels: return String(localized: "Reels")
        case .archive: return String(localized: "Archive")
        }
    }
}

/// Search and display helpers have explicit locale and time zone inputs for reproducible tests.
enum InstagramText {
    enum Target: Equatable { case profile(String), resolve(String, username: String?) }
    static func parse(_ raw: String) -> Target? {
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        let reserved: Set<String> = ["p", "reel", "reels", "tv", "stories", "explore", "accounts", "direct"]
        if text.contains("/") || text.lowercased().hasPrefix("instagram.com") || text.lowercased().hasPrefix("www.instagram.com") {
            guard let url = URL(string: text.contains("://") ? text : "https://" + text),
                  ["http", "https"].contains(url.scheme?.lowercased() ?? ""),
                  let host = url.host?.lowercased(),
                  host == "instagram.com" || host.hasSuffix(".instagram.com") || host == "instagr.am",
                  url.user == nil, url.password == nil else { return nil }
            let parts = url.path.split(separator: "/").map(String.init)
            if let index = parts.firstIndex(where: { ["p", "reel", "reels", "tv"].contains($0) }), parts.count > index + 1 {
                let name = index > 0 && validUsername(parts[0]) ? parts[0].lowercased() : nil
                return .resolve(url.absoluteString, username: name)
            }
            guard let name = parts.first?.lowercased(), validUsername(name), !reserved.contains(name) else { return nil }
            return .profile(name)
        }
        let name = text.hasPrefix("@") ? String(text.dropFirst()) : text
        return validUsername(name) ? .profile(name.lowercased()) : nil
    }
    static func validUsername(_ name: String) -> Bool {
        name.range(of: "^[A-Za-z0-9._]{1,30}$", options: .regularExpression) != nil
    }
    static func profileLink(_ username: String) -> URL? {
        guard validUsername(username) else { return nil }
        return URL(string: "https://www.instagram.com/\(username)/")
    }
    static func compact(_ count: Int, locale: Locale = .current) -> String {
        let n = Double(count)
        let magnitude = abs(n)
        let divisor: Double
        let suffix: String
        if magnitude >= 1_000_000_000 { divisor = 1_000_000_000; suffix = "B" }
        else if magnitude >= 1_000_000 { divisor = 1_000_000; suffix = "M" }
        else if magnitude >= 10_000 { divisor = 1_000; suffix = "K" }
        else { return String(count) }
        let formatter = NumberFormatter()
        formatter.locale = locale
        formatter.numberStyle = .decimal
        formatter.usesGroupingSeparator = false
        formatter.maximumFractionDigits = magnitude / divisor >= 100 ? 0 : 1
        return (formatter.string(from: NSNumber(value: n / divisor)) ?? String(count)) + suffix
    }
    static func monthChips(_ items: [IgItem], timeZone: TimeZone = .current, locale: Locale = .current) -> [String?] {
        let formatter = DateFormatter()
        formatter.locale = locale
        formatter.calendar = Calendar(identifier: .gregorian)
        formatter.timeZone = timeZone
        formatter.setLocalizedDateFormatFromTemplate("MMM yyyy")
        var last = ""
        return items.map { item in
            guard let seconds = item.takenAt, seconds.isFinite else { return nil }
            let month = formatter.string(from: Date(timeIntervalSince1970: seconds))
            guard month != last else { return nil }
            last = month
            return month
        }
    }
    static func saveItems(_ item: IgItem, username: String, child: IgChild? = nil) -> [IgSaveItem] {
        let children = child.map { [$0] } ?? (item.children.isEmpty ? [IgChild(id: item.id, kind: item.kind == "video" ? "video" : "image", url: item.url, thumbUrl: item.thumbUrl)] : item.children)
        return children.map { IgSaveItem(url: $0.url, kind: $0.kind == "video" ? "video" : "image", username: username, takenAt: item.takenAt, caption: item.caption) }
    }
    static func error(_ error: APIError) -> String {
        if case let .rateLimited(_, seconds, _) = error {
            return String(localized: "Instagram is busy, try again in \(seconds ?? 60) s")
        }
        if error.status == 404 { return String(localized: "No account with that name.") }
        return error.userMessage
    }
}

@Observable @MainActor
final class InstagramStore {
    private(set) var recent: [IgRecent] = []
    private(set) var watched: [IgWatch] = []
    private(set) var badges = IgBadges()
    private(set) var settings = IgWatchSettings()
    private(set) var bundle: IgProfileBundle?
    private(set) var pages: [String: IgPage] = [:]
    private(set) var loading: Set<String> = []
    private(set) var errors: [String: String] = [:]
    private(set) var changingWatch = false
    private(set) var saving = false
    /// The server is still filling this profile in: what it finds lands as it arrives (`settle`).
    private(set) var refreshingProfile = false
    var notice: String?
    @ObservationIgnored private let api: () -> InstagramAPI?
    @ObservationIgnored private let onSessionEnded: (APIError) -> Void
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var hasLoadedWatch = false
    /// Stamps on the reads whose answers could write `badges` and `watched`. An answer is applied only while its stamp
    /// is still the current one, so a read that started before an authoritative write cannot land after it.
    @ObservationIgnored private var badgeSeq = 0
    @ObservationIgnored private var watchSeq = 0
    /// The load working a key now. A new load takes the key over instead of being dropped: a task that is cancelled
    /// (or never answers) used to strand its tab empty (IGI-03).
    @ObservationIgnored private var loadTokens: [String: UUID] = [:]
    @ObservationIgnored private var refreshingWatch = false
    @ObservationIgnored private var settleTask: Task<Void, Never>?
    @ObservationIgnored private var settleTicket = 0
    @ObservationIgnored private let settleInterval: Duration
    @ObservationIgnored private let settleMaxAttempts: Int
    /// The tiles' expired links, collected for one window and sent as a single batch (IGI-08).
    @ObservationIgnored private var resignWaiters: [String: [CheckedContinuation<String?, Never>]] = [:]
    @ObservationIgnored private var resignFlush: Task<Void, Never>?
    @ObservationIgnored private var resignedFresh: [String: (path: String, at: Date)] = [:]
    @ObservationIgnored private let resignWindow: Duration
    private let resignReuseSeconds: TimeInterval = 900

    /// `settleInterval`/`settleMaxAttempts` and `resignWindow` are the waiting a test shortens; the defaults are what
    /// the screens run with.
    init(api: @escaping () -> InstagramAPI?, onSessionEnded: @escaping (APIError) -> Void = { _ in },
         settleInterval: Duration = .seconds(3), settleMaxAttempts: Int = 30, resignWindow: Duration = .milliseconds(50)) {
        self.api = api; self.onSessionEnded = onSessionEnded
        self.settleInterval = settleInterval; self.settleMaxAttempts = settleMaxAttempts; self.resignWindow = resignWindow
    }
    func absolute(_ path: String?) -> URL? { api()?.client.absolute(path) }
    var client: APIClient? { api()?.client }
    func entry(_ username: String) -> IgWatch? { watched.first { $0.username == username } }
    private func failed(_ error: Error, key: String) {
        guard !(error is CancellationError), !Task.isCancelled else { return }
        let wrapped = APIError.wrap(error)
        if wrapped.endsSession { onSessionEnded(wrapped) }
        errors[key] = InstagramText.error(wrapped)
    }

    /// Takes `key` over from whatever was working it, so a cancelled or hung load cannot keep a tab from loading again.
    private func startLoad(_ key: String) -> UUID {
        let token = UUID()
        loadTokens[key] = token
        loading.insert(key)
        return token
    }
    /// Lets go of `key` only while this load still owns it: a newer one has the spinner now.
    private func finishLoad(_ key: String, _ token: UUID) {
        guard loadTokens[key] == token else { return }
        loadTokens[key] = nil
        loading.remove(key)
    }
    private func ownsLoad(_ key: String, _ token: UUID) -> Bool { loadTokens[key] == token }
    /// The answer to a read issued before `seq` is too old to write (IGI-01).
    private func applyBadges(_ fresh: IgBadges, issued seq: Int) -> Bool {
        guard seq == badgeSeq else { return false }
        badges = fresh
        return true
    }
    private func applyWatch(_ fresh: [IgWatch], issued seq: Int) -> Bool {
        guard seq == watchSeq else { return false }
        watched = fresh
        return true
    }

    func loadHome() async {
        guard let api = api() else { return }
        let token = startLoad("home")
        defer { finishLoad("home", token) }
        do { recent = try await api.recent(); errors["home"] = nil } catch { failed(error, key: "home") }
        await refreshWatching()
    }
    func refreshWatching() async {
        guard api() != nil, !refreshingWatch else { return }
        refreshingWatch = true
        defer { refreshingWatch = false }
        await performRefreshWatching()
    }
    private func performRefreshWatching() async {
        guard let api = api() else { return }
        let watchIssued = watchSeq
        do {
            let list = try await api.watchList()
            if applyWatch(list, issued: watchIssued) { hasLoadedWatch = true; errors["watch"] = nil }
        } catch { failed(error, key: "watch") }
        let badgeIssued = badgeSeq
        do { if applyBadges(try await api.badges(), issued: badgeIssued) { errors["badges"] = nil } }
        catch { failed(error, key: "badges") }
        do { settings = try await api.watchSettings(); errors["settings"] = nil } catch { failed(error, key: "settings") }
    }
    func open(_ username: String) async {
        guard let api = api() else { return }
        generation += 1
        let mine = generation
        // The settling of the profile before this one is over, whatever follows: its ticket is retired here so its
        // cleanup cannot touch this state, and the flag is cleared in case it never started again (IGI-04).
        settleTask?.cancel()
        settleTask = nil
        settleTicket += 1
        refreshingProfile = false
        if bundle?.profile.username != username { bundle = nil; pages = [:]; errors = [:]; loadTokens = [:] }
        let token = startLoad("profile")
        defer { if mine == generation { finishLoad("profile", token) } }
        do {
            let result = try await api.profile(username)
            guard mine == generation, !Task.isCancelled else { return }
            // Page 1 over what the tab holds: reopening a profile while its pages are paged in must not throw the
            // scrolled-to ones away with a first page and an older cursor (IGI-05).
            bundle = result
            pages[IgTab.posts.rawValue] = IgPage.mergeFirstPage(fresh: result.posts, existing: pages[IgTab.posts.rawValue])
            errors["profile"] = nil
            let profile = result.profile
            recent.removeAll { $0.username == profile.username }
            recent.insert(IgRecent(username: profile.username, fullName: profile.fullName, isVerified: profile.isVerified,
                                   picUrl: profile.picUrl, openedAt: Date().timeIntervalSince1970), at: 0)
            recent = Array(recent.prefix(30))
            if !hasLoadedWatch {
                let issued = watchSeq
                if applyWatch(try await api.watchList(), issued: issued) { hasLoadedWatch = true }
            }
            guard mine == generation, !Task.isCancelled else { return }
            if entry(username) != nil {
                // Nothing an earlier GET /badges was still waiting to write may land after this (IGI-01).
                badgeSeq += 1
                let issued = badgeSeq
                let fresh = try await api.opened(username)
                applyBadges(fresh, issued: issued)
            }
            // Settling runs on its own: waiting out its 90 seconds used to starve every tab load behind it (IGI-04).
            if result.refreshing { startSettle(username, generation: mine) }
        } catch { if mine == generation { failed(error, key: "profile") } }
    }
    private func startSettle(_ username: String, generation mine: Int) {
        settleTask?.cancel()
        settleTicket += 1
        let ticket = settleTicket
        refreshingProfile = true
        let interval = settleInterval
        let attempts = settleMaxAttempts
        let task = Task { [weak self] in
            await self?.settle(username, generation: mine, interval: interval, maxAttempts: attempts)
            guard let self, self.settleTicket == ticket else { return }
            self.refreshingProfile = false
            self.settleTask = nil
        }
        settleTask = task
    }
    /// The server answered from its store and refreshes behind it: what it finds comes in as it lands, with nothing on
    /// screen saying so. A failure here leaves what is shown.
    private func settle(_ username: String, generation mine: Int, interval: Duration, maxAttempts: Int) async {
        guard let api = api() else { return }
        for _ in 0..<maxAttempts {
            do { try await Task.sleep(for: interval) } catch { return }
            guard mine == generation, !Task.isCancelled, let fresh = try? await api.profile(username),
                  mine == generation, !Task.isCancelled else { return }
            if fresh.posts.items.map(\.id) != bundle?.posts.items.map(\.id) {
                // Page 1 over what is already shown: an appended page must survive the refresh (IGI-05).
                pages[IgTab.posts.rawValue] = IgPage.mergeFirstPage(fresh: fresh.posts, existing: pages[IgTab.posts.rawValue])
            }
            bundle = fresh
            guard fresh.refreshing else { break }
        }
        for key in Array(pages.keys) where key != IgTab.posts.rawValue {
            guard mine == generation, !Task.isCancelled else { return }
            if let tab = IgTab(rawValue: key) { await load(tab, username: username, refresh: true) }
        }
    }
    /// The link to show now: `forceResign` sends the path through the batched resign first, so the viewer's
    /// full-screen photo and its video are not handed an expired link (IGI-09).
    func freshURL(for path: String?, forceResign: Bool = false) async -> URL? {
        guard let path, !path.isEmpty else { return nil }
        if forceResign, let fresh = await resigned(path), !fresh.isEmpty { return absolute(fresh) }
        return absolute(path)
    }
    /// A new link for an expired one; nil when there is none. Tiles that ask within one window are sent as a single
    /// batch, and a link signed a moment ago is handed to its siblings from the map (IGI-08).
    func resigned(_ path: String) async -> String? {
        guard path.hasPrefix("/v1/instagram/"), api() != nil else { return nil }
        if let hit = resignedFresh[path], Date().timeIntervalSince(hit.at) < resignReuseSeconds { return hit.path }
        return await withCheckedContinuation { continuation in
            resignWaiters[path, default: []].append(continuation)
            scheduleResignFlush()
        }
    }
    private func scheduleResignFlush() {
        guard resignFlush == nil else { return }
        let window = resignWindow
        // Strong self: the continuations handed over must be resumed, whoever is waiting.
        resignFlush = Task {
            do { try await Task.sleep(for: window) } catch { }
            await self.flushResigned()
        }
    }
    private func flushResigned() async {
        resignFlush = nil
        let batch = resignWaiters
        resignWaiters = [:]
        guard !batch.isEmpty else { return }
        let now = Date()
        // Signed out mid-flight: the ones waiting are answered with nothing, never left suspended.
        let fresh = (try? await api()?.resign(Array(batch.keys))) ?? [:]
        for (path, waiters) in batch {
            let answer = fresh[path]
            if let answer { resignedFresh[path] = (answer, now) }
            for continuation in waiters { continuation.resume(returning: answer) }
        }
        for (path, hit) in resignedFresh where Date().timeIntervalSince(hit.at) > resignReuseSeconds {
            resignedFresh.removeValue(forKey: path)
        }
    }
    func load(_ tab: IgTab, username: String, more: Bool = false, refresh: Bool = false, highlight: IgHighlight? = nil) async {
        guard let api = api() else { return }
        let key = highlight?.id ?? tab.rawValue
        if tab == .highlights, highlight == nil {
            guard refresh || bundle?.highlights.isEmpty != false else { return }
            let mine = generation
            let token = startLoad(key); defer { finishLoad(key, token) }
            do {
                let tray = try await api.highlights(username)
                guard mine == generation, ownsLoad(key, token), !Task.isCancelled else { return }
                bundle?.highlights = tray; errors[key] = nil
            } catch { if mine == generation, ownsLoad(key, token) { failed(error, key: key) } }
            return
        }
        if more && (pages[key]?.exhausted == true || pages[key]?.nextCursor == nil) { return }
        if !more && !refresh && pages[key] != nil { return }
        let mine = generation
        let cursor = more ? pages[key]?.nextCursor : nil
        let token = startLoad(key); defer { finishLoad(key, token) }
        do {
            var result: IgPage
            if let highlight { result = try await api.highlightItems(highlight.id, cursor: cursor) }
            else { result = try await api.page(tab, username: username, cursor: cursor) }
            guard mine == generation, ownsLoad(key, token), !Task.isCancelled else { return }
            if more {
                let old = pages[key]?.items ?? []
                let known = Set(old.map(\.id))
                let fresh = result.items.filter { !known.contains($0.id) }
                if fresh.isEmpty || result.nextCursor == cursor { result.exhausted = true }
                result.items = old + fresh
            }
            if result.exhausted { result.nextCursor = nil }
            pages[key] = result; errors[key] = nil
        } catch { if mine == generation, ownsLoad(key, token) { failed(error, key: key) } }
    }
    func resolve(_ url: String) async -> [IgItem]? {
        guard let api = api() else { return nil }
        let token = startLoad("resolve"); defer { finishLoad("resolve", token) }
        do {
            let page = try await api.resolve(url)
            guard ownsLoad("resolve", token), !Task.isCancelled else { return nil }
            errors["resolve"] = nil
            return page.items
        } catch { if ownsLoad("resolve", token) { failed(error, key: "resolve") }; return nil }
    }
    func changeWatch(_ username: String, autoSave: Bool? = nil) async {
        guard let api = api(), !changingWatch else { return }
        changingWatch = true; defer { changingWatch = false }
        // This is the truth from here: no read that started earlier may write the list or the badges back (IGI-02).
        watchSeq += 1
        badgeSeq += 1
        let badgeIssued = badgeSeq
        do {
            if entry(username) != nil && autoSave == nil {
                try await api.unwatch(username)
                watched.removeAll { $0.username == username }
            } else {
                let updated = try await api.watch(username, autoSave: autoSave)
                watched.removeAll { $0.username == username }; watched.append(updated)
            }
            if applyBadges(try await api.badges(), issued: badgeIssued) { errors["watch"] = nil }
        } catch { failed(error, key: "watch") }
    }
    func setInterval(_ hours: Int) async {
        guard let api = api() else { return }
        // The pick applies at once, and a watch list that was already on its way may not slide the state back.
        watchSeq += 1
        settings.intervalHours = hours
        let token = startLoad("settings"); defer { finishLoad("settings", token) }
        do {
            let fresh = try await api.setWatchSettings(hours)
            guard ownsLoad("settings", token), !Task.isCancelled else { return }
            settings = fresh
            let issued = watchSeq
            if applyWatch(try await api.watchList(), issued: issued) { errors["settings"] = nil }
        } catch { if ownsLoad("settings", token) { failed(error, key: "settings") } }
    }
    func save(_ item: IgItem, username: String, child: IgChild? = nil) async {
        guard let api = api(), !saving else { return }
        saving = true; defer { saving = false }
        do {
            let result = try await api.save(InstagramText.saveItems(item, username: username, child: child))
            if let failure = result.failed.first {
                notice = failure.error == "expired" ? String(localized: "Couldn't save: the link expired.") : String(localized: "Couldn't save to the Gallery. Try again.")
            } else if !result.saved.isEmpty {
                notice = result.saved.allSatisfy(\.duplicate) ? String(localized: "Already in the Gallery") : String(localized: "Saved")
                pages[IgTab.archive.rawValue] = nil
            } else { notice = String(localized: "Couldn't save to the Gallery. Try again.") }
        } catch {
            failed(error, key: "save"); notice = errors["save"]
        }
    }
}

extension IgPage {
    /// The newest page laid over what is already shown: the fresh items first, everything the owner paged in below
    /// them kept with its cursor. A background refresh used to drop the pages scrolled to (IGI-05).
    static func mergeFirstPage(fresh: IgPage, existing: IgPage?) -> IgPage {
        guard let existing, !existing.items.isEmpty else { return fresh }
        let known = Set(fresh.items.map(\.id))
        let kept = existing.items.filter { !known.contains($0.id) }
        guard !kept.isEmpty else { return fresh }
        var merged = fresh
        merged.items = fresh.items + kept
        merged.nextCursor = existing.nextCursor
        merged.exhausted = existing.exhausted
        return merged
    }
}
