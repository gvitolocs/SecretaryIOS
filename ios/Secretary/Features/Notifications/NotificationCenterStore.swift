import Foundation
import Observation
import UserNotifications

/// The in-app notification center (synced with the server inbox), its
/// settings, and the local notifications this iPhone shows itself.
///
/// With APNs live ([`apnsActive`]) the server wakes this iPhone, so this class only keeps the inbox,
/// its badge and the settings: posting local copies of what Apple already delivered would show every
/// message twice. The rest is the fallback for a build or a server without remote push, where the app
/// cannot be woken by the server, so:
/// - while it runs (and on background refreshes) new inbox entries become local
///   notifications, once each (`lastAlerted`), never the backlog of a first sync;
/// - Lucina's timeline items alert at once when the chat is not in view;
/// - Lucina's reminders and calendar events are scheduled ahead, so they fire
///   even when the app is closed. Inbox entries for those are then skipped.
@Observable
@MainActor
final class NotificationCenterStore {
    private(set) var items: [AppNotification] = []
    private(set) var unread = 0
    private(set) var state: NotificationSettingsState?
    private(set) var authorization: UNAuthorizationStatus = .notDetermined
    private(set) var loaded = false
    /// This iPhone's APNs token reached the server (kept across launches).
    private(set) var apnsRegistered: Bool
    /// The token's trip to the server succeeded in *this* run, not a past launch's restored from defaults.
    @ObservationIgnored private var registeredThisSession = false
    /// Apple refused this iPhone's token in *this* run: nothing is delivered remotely until a later
    /// registration succeeds, whatever the server's (older, still-listed) subscription says.
    @ObservationIgnored private var apnsFailedThisSession = false
    var errorMessage: String?

    @ObservationIgnored private let api: () -> NotificationsClient
    @ObservationIgnored let notifier: LocalNotifier
    @ObservationIgnored private let defaults: UserDefaults
    /// The build carries the APNs entitlement (a fake in tests).
    @ObservationIgnored private let apnsBundleEnabled: () -> Bool
    /// Upcoming timed calendar events (EventKit, when calendar access is on).
    @ObservationIgnored var calendarEvents: () async -> [CalendarAlert] = { [] }
    @ObservationIgnored var onTransportError: ((APIError) -> Void)?
    /// A decision Lucina asks about (its options for the notification's buttons).
    @ObservationIgnored var decisionLookup: ((String) async -> DecisionItem?)?
    /// Timeline ids alerted from the stream (their inbox entries are skipped).
    @ObservationIgnored private var alertedTimeline: [String] = []

    static let lastAlertedKey = "secretary.notifications.lastAlerted"
    static let settingsCacheKey = "secretary.notifications.settings"
    static let scheduledKey = "secretary.notifications.scheduledReminders"
    static let apnsRegisteredKey = "secretary.notifications.apnsRegistered"
    static let presenceInterval: Duration = .seconds(45)
    /// Timeline items older than this are history, not news.
    static let freshness: TimeInterval = 120
    /// Timeline kinds the server's ingester never notifies (`notify::ingest::classify`): WhatsApp's own
    /// audit lines, a monitor alarm that pushed itself, a command trace. The local fallback skips them too.
    static let unalertedMetaKinds: Set<String> = ["whatsapp", "whatsapp_error", "whatsapp_activity", "monitor", "secret_run"]

    init(api: @escaping () -> NotificationsClient, notifier: LocalNotifier = LocalNotifier(), defaults: UserDefaults = .standard,
         apnsBundleEnabled: @escaping () -> Bool = { APNsAdapter.isEnabled }) {
        self.api = api
        self.notifier = notifier
        self.defaults = defaults
        self.apnsBundleEnabled = apnsBundleEnabled
        self.apnsRegistered = defaults.bool(forKey: Self.apnsRegisteredKey)
    }

    /// Apple delivers this iPhone's notifications: the local engine stands down.
    ///
    /// A token delivered in *this* run is trusted outright (the server took it just now, and its `subscriptions`
    /// list may not carry it yet). A token restored across launches from `UserDefaults` counts only while the
    /// server still lists a live `apns` subscription for this device — once it drops a dead one
    /// (`BadDeviceToken` / `Unregistered`), the local schedule takes the alerts back instead of going silent.
    /// A registration refused in *this* run ends it outright, whatever the server still lists.
    var apnsActive: Bool {
        guard !apnsFailedThisSession else { return false }
        guard apnsBundleEnabled(), (state?.apns?.enabled ?? cachedState?.apns?.enabled ?? false) else { return false }
        guard let s = state else { return apnsRegistered } // settings not back yet: trust the last delivered token
        // A live `apns` subscription only proves Apple reaches *this* iPhone when the server's answer names
        // this device: with no `currentDevice` the list proves nothing, and the local engine stays on.
        let liveSub: Bool
        if let deviceId = s.currentDevice?.id {
            liveSub = s.subscriptions.contains { $0.kind == "apns" && $0.service == "apns" && $0.failures == 0 && $0.deviceId == deviceId }
        } else {
            liveSub = false
        }
        return liveSub || (registeredThisSession && apnsRegistered)
    }

    /// The token's trip to the server came back (`APNsAdapter`), or did not.
    func setAPNsRegistered(_ registered: Bool) {
        apnsRegistered = registered
        registeredThisSession = registered
        apnsFailedThisSession = !registered
        if registered { defaults.set(true, forKey: Self.apnsRegisteredKey) } else { defaults.removeObject(forKey: Self.apnsRegisteredKey) }
    }

    // MARK: - Rules

    private struct SettingsCache: Codable {
        let settings: NotificationSettings
        let deviceId: String?
        /// Absent in a cache written before APNs was known: decodes as nil.
        var apnsEnabled: Bool?
    }

    private var cachedState: NotificationSettingsState? {
        guard let data = defaults.data(forKey: Self.settingsCacheKey) else { return nil }
        guard let cache = try? JSONDecoder().decode(SettingsCache.self, from: data) else { return nil }
        return NotificationSettingsState(settings: cache.settings, currentDevice: cache.deviceId.map { .init(id: $0, name: "") },
                                         apns: cache.apnsEnabled.map { .init(enabled: $0, environment: nil) })
    }

    private func cache(_ s: NotificationSettingsState) {
        if let data = try? JSONEncoder().encode(SettingsCache(settings: s.settings, deviceId: s.currentDevice?.id, apnsEnabled: s.apns?.enabled)) {
            defaults.set(data, forKey: Self.settingsCacheKey)
        }
    }

    /// The rules in force (the last settings seen, also offline and in background refreshes).
    var rules: NotificationRules {
        let s = state ?? cachedState
        return NotificationRules(settings: s?.settings ?? NotificationSettings(), deviceId: s?.currentDevice?.id)
    }

    // MARK: - Inbox

    func refresh(alert: Bool = true) async {
        do {
            let page = try await api().page()
            await apply(page, alert: alert)
            errorMessage = nil
        } catch {
            let e = APIError.wrap(error)
            errorMessage = e.userMessage
            onTransportError?(e)
        }
        loaded = true
    }

    /// Show the page; alert the entries that are new since the last alert.
    func apply(_ page: NotificationPage, alert: Bool) async {
        items = page.items
        unread = page.unread
        await notifier.center.setBadge(unread)
        guard let newest = page.items.map(\.id).max() else { return }
        let last = defaults.string(forKey: Self.lastAlertedKey)
        if newest > (last ?? "") { defaults.set(newest, forKey: Self.lastAlertedKey) }
        // A first sync shows the backlog in the list, without a burst of alerts.
        guard alert, let last else { return }
        // Apple pushed what arrived: posting it again here would be the owner's second banner.
        guard !apnsActive else { return }
        let fresh = page.items.filter { !$0.read && $0.id > last }.sorted { $0.id < $1.id }
        let previews = rules.settings.previews
        // What the server already pushed over APNs, queried once for the whole batch (not once per entry).
        let alreadyDelivered = await notifier.center.deliveredNotificationIds()
        for n in fresh where shouldPost(n) {
            await notifier.post(n, previews: previews, alreadyDelivered: alreadyDelivered)
        }
    }

    /// Reminder ids scheduled locally → due time (epoch seconds).
    private var scheduledReminders: [String: Double] {
        get { (defaults.dictionary(forKey: Self.scheduledKey) as? [String: Double]) ?? [:] }
        set { defaults.set(newValue, forKey: Self.scheduledKey) }
    }

    func shouldPost(_ n: AppNotification, now: Date = Date()) -> Bool {
        guard rules.shouldAlert(n.category, at: now) else { return false }
        if let t = n.timelineId, alertedTimeline.contains(t) { return false }
        switch n.category {
        case .reminder:
            // Already fired from the local schedule?
            let scheduled = scheduledReminders
            if let key = n.dedupKey, key.hasPrefix("reminder:"), scheduled[String(key.dropFirst("reminder:".count))] != nil { return false }
            let at = n.date.timeIntervalSince1970
            if scheduled.values.contains(where: { abs($0 - at) < 180 }) { return false }
        case .calendar:
            if let key = n.dedupKey, key.hasPrefix("cal:"), rules.allows(.calendar) {
                let parts = key.split(separator: ":")
                if parts.count == 3, let start = Double(parts[2]), start / 1000 > now.timeIntervalSince1970 - 3600 { return false }
            }
        default:
            break
        }
        return true
    }

    /// Timeline items from the live stream: Lucina's new ones alert when the chat is not in view.
    func consider(timeline: [TimelineItem], chatVisible: Bool, foreground: Bool = false, now: Date = Date()) async {
        guard !chatVisible else {
            alertedTimeline.append(contentsOf: timeline.map(\.id))
            trimAlerted()
            return
        }
        let rules = rules
        let remote = apnsActive
        for item in timeline where item.role == .lucina && !item.backfilled && !item.isLocal
            && now.timeIntervalSince(item.ts) < Self.freshness && !alertedTimeline.contains(item.id) {
            alertedTimeline.append(item.id)
            // Closed: Apple pushed every line, so alerting here is his second banner. In front the server holds
            // its message pushes back (`present()` skips `Category::LucinaMessage`), so these still alert here.
            if remote && !foreground { continue }
            if item.channel == .whatsapp { continue } // WhatsApp answers push themselves, elsewhere and on his iPhone
            if let kind = item.meta?.kind, Self.unalertedMetaKinds.contains(kind) { continue }
            if item.meta?.isDeviceCommand == true { continue } // the confirmation sheet handles these
            if item.meta?.isAgentChat == true { continue } // her chats with agents make no alert
            if item.meta?.isToolTrace == true { continue } // nor do a turn's tool-trace lines
            // Her question to the owner: a decision notification (buttons, opens the decision), not a chat line.
            // Its APNs push, if it came, is caught by the delivered check below, not by `foreground`.
            if item.meta?.kind == "decision", item.meta?.via == nil, let id = item.meta?.decisionId,
               let d = await decisionLookup?(id), d.isPending {
                guard rules.shouldAlert(.lucinaMessage, at: now) else { continue }
                if await !DecisionNotifier.delivered(id: id).isEmpty { continue }
                await DecisionNotifier.post(id: id, title: String(localized: "Decision needed: \(d.asker)"), body: d.question,
                                            options: d.options, previews: rules.settings.previews)
                continue
            }
            let category: NotificationCategory = item.meta?.isReminder == true ? .reminder : .lucinaMessage
            // A reminder the server pushes over APNs even while present: a local one here fires it twice.
            if remote && category == .reminder { continue }
            guard rules.shouldAlert(category, at: now), !item.text.isEmpty else { continue }
            await notifier.post(timelineId: item.id, category: category, text: item.text, previews: rules.settings.previews)
        }
        trimAlerted()
    }

    private func trimAlerted() {
        if alertedTimeline.count > 300 { alertedTimeline.removeFirst(alertedTimeline.count - 300) }
    }

    func markRead(_ ids: [String]) async {
        let fresh = ids.filter { id in items.contains { $0.id == id && !$0.read } }
        guard !fresh.isEmpty else { return }
        for i in items.indices where fresh.contains(items[i].id) { items[i].read = true }
        unread = max(0, unread - fresh.count)
        await notifier.center.setBadge(unread)
        if let r = try? await api().markRead(fresh) {
            unread = r.unread
            await notifier.center.setBadge(unread)
        }
    }

    func markAllRead() async {
        for i in items.indices { items[i].read = true }
        unread = 0
        await notifier.center.setBadge(0)
        if let r = try? await api().markAllRead() { unread = r.unread }
    }

    /// Tapped in the list: mark it read; the tab to show.
    func open(_ n: AppNotification) async -> AppModel.Tab {
        await markRead([n.id])
        return NotificationRoute.tab(for: n.route)
    }

    /// Tapped in Notification Center: a local notification's `userInfo`, or an APNs push's (which names the
    /// inbox entry `id` where the app's own write `notificationId`).
    func openFromSystem(userInfo: [AnyHashable: Any]) async -> AppModel.Tab {
        if let id = Self.notificationId(in: userInfo) {
            if items.isEmpty { await refresh(alert: false) }
            await markRead([id])
        }
        return NotificationRoute.tab(for: userInfo[LocalNotifier.routeKey] as? String ?? "/")
    }

    /// The inbox entry a tapped notification is about, under either key. (`AppDelegate`'s notification
    /// callbacks read it from off the main actor.)
    nonisolated static func notificationId(in userInfo: [AnyHashable: Any]) -> String? {
        (userInfo[LocalNotifier.idKey] as? String) ?? (userInfo["id"] as? String)
    }

    // MARK: - Settings

    func loadSettings() async {
        do {
            let s = try await api().settings()
            state = s
            cache(s)
        } catch {
            errorMessage = APIError.wrap(error).userMessage
        }
    }

    /// Optimistic save; the server's answer wins. Returns an error message.
    @discardableResult
    func update(_ change: (inout NotificationSettings) -> Void) async -> String? {
        guard var next = state else { return nil }
        let before = next
        change(&next.settings)
        next.settings.language = AppLanguage.effectiveCode
        state = next
        do {
            let saved = try await api().save(next.settings)
            state = saved
            cache(saved)
            await reschedule()
            return nil
        } catch {
            state = before
            return APIError.wrap(error).userMessage
        }
    }

    /// This iPhone's own switch (`devices[<device id>].enabled`).
    var thisDeviceEnabled: Bool {
        guard let id = state?.currentDevice?.id else { return true }
        return state?.settings.devices[id]?.enabled ?? true
    }

    func setThisDevice(enabled: Bool) async -> String? {
        guard let id = state?.currentDevice?.id else { return nil }
        return await update { s in
            var prefs = s.devices[id] ?? NotificationSettings.DevicePrefs()
            prefs.enabled = enabled
            s.devices[id] = prefs
        }
    }

    // MARK: - Permission, scheduling, presence

    func refreshAuthorization() async {
        authorization = await notifier.center.authorizationStatus()
    }

    /// From a button tap only.
    func requestAuthorization() async {
        _ = try? await notifier.center.requestAuthorization()
        await refreshAuthorization()
        if authorization == .authorized || authorization == .provisional {
            APNsAdapter.registerIfEnabled()
            await reschedule()
        }
    }

    /// Schedule Lucina's reminders and the calendar's events as local notifications.
    func reschedule(now: Date = Date()) async {
        let status = await notifier.center.authorizationStatus()
        authorization = status
        guard status == .authorized || status == .provisional else { return }
        // Apple pushes these on time: a local trigger of the same reminder or event fires it twice.
        if apnsActive {
            await notifier.removeScheduled()
            scheduledReminders = [:]
            return
        }
        let rules = rules
        if let reminders = try? await api().upcomingReminders() {
            let ids = await notifier.schedule(reminders: reminders, rules: rules, now: now)
            var map: [String: Double] = [:]
            for r in reminders where ids.contains("reminder.\(r.id)") { map[r.id] = r.dueAt.timeIntervalSince1970 }
            // Keep the ones that already fired in the last day (for inbox dedup).
            for (id, due) in scheduledReminders where due < now.timeIntervalSince1970 && due > now.timeIntervalSince1970 - 86_400 {
                map[id] = due
            }
            scheduledReminders = map
        }
        await notifier.schedule(events: await calendarEvents(), rules: rules, now: now)
    }

    /// Tells the server the app is in front, every 45 s, until cancelled.
    func presenceLoop() async {
        while !Task.isCancelled {
            try? await api().presence(active: true)
            try? await Task.sleep(for: Self.presenceInterval)
        }
        let api = api
        Task.detached { try? await api().presence(active: false) }
    }

    /// `BGAppRefreshTask`: sync the inbox (alerting new entries) and the schedules.
    func backgroundRefresh() async {
        await refresh(alert: true)
        await reschedule()
        BackgroundRefresh.schedule()
    }

    func reset() {
        items = []
        unread = 0
        state = nil
        loaded = false
        errorMessage = nil
        apnsRegistered = false
        registeredThisSession = false
        apnsFailedThisSession = false
        alertedTimeline = []
        defaults.removeObject(forKey: Self.lastAlertedKey)
        defaults.removeObject(forKey: Self.settingsCacheKey)
        defaults.removeObject(forKey: Self.scheduledKey)
        defaults.removeObject(forKey: Self.apnsRegisteredKey)
        Task { await notifier.removeAll() }
    }
}

extension NotificationCenterStore {
    /// While the app is in front: presence every 45 s and an inbox sync with it.
    func foregroundLoop() async {
        await refreshAuthorization()
        await loadSettings()
        await reschedule()
        await withTaskGroup(of: Void.self) { group in
            group.addTask { await self.presenceLoop() }
            group.addTask {
                while !Task.isCancelled {
                    await self.refresh(alert: true)
                    try? await Task.sleep(for: Self.presenceInterval)
                }
            }
        }
    }
}
