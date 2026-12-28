import UserNotifications
import XCTest
@testable import Secretary

/// Records what would go to `UNUserNotificationCenter`.
final class FakeScheduler: NotificationScheduling, @unchecked Sendable {
    var added: [UNNotificationRequest] = []
    var pending: [String] = []
    var removed: [String] = []
    var status: UNAuthorizationStatus = .authorized
    var badge = 0
    /// What is already on the lock screen (an APNs push's inbox id, say).
    var deliveredIds: Set<String> = []

    func add(_ request: UNNotificationRequest) async throws {
        added.append(request)
        if request.trigger != nil { pending.append(request.identifier) }
    }

    func pendingIdentifiers() async -> [String] { pending }

    func removePending(_ identifiers: [String]) {
        removed.append(contentsOf: identifiers)
        pending.removeAll { identifiers.contains($0) }
    }

    func authorizationStatus() async -> UNAuthorizationStatus { status }

    func requestAuthorization() async throws -> Bool { status = .authorized; return true }

    func setBadge(_ count: Int) async { badge = count }

    func deliveredNotificationIds() async -> Set<String> { deliveredIds }
}

final class NotificationModelTests: XCTestCase {
    func testPageDecodingSkipsUnknownCategoriesAndUnsafeRoutes() throws {
        let page = try Fixtures.decode(NotificationPage.self, """
        {"items": [
          {"id": "n_2", "ts": 1792654200000, "category": "reminder", "body": "Dentist", "route": "//evil.example", "read": false,
           "dedupKey": "reminder:42", "timelineId": "01JA"},
          {"id": "n_1", "ts": 1792654100000, "category": "weather", "body": "?", "route": "/", "read": false},
          {"id": "n_0", "ts": 1792654000000, "category": "shopping", "title": "Casa", "body": "Milk", "route": "/shopping", "read": true}
        ], "unread": 4, "nextBefore": null}
        """)
        XCTAssertEqual(page.items.map(\.id), ["n_2", "n_0"])
        XCTAssertEqual(page.items[0].route, "/")
        XCTAssertEqual(page.items[0].dedupKey, "reminder:42")
        XCTAssertEqual(page.items[1].displayTitle, "Casa")
        XCTAssertEqual(page.unread, 4)
        XCTAssertEqual(page.items[0].date.timeIntervalSince1970, 1_792_654_200, accuracy: 0.001)
    }

    func testSettingsRoundTripKeepsUnknownCategoriesAndNullDnd() throws {
        let state = try Fixtures.decode(NotificationSettingsState.self, """
        {"settings": {"categories": {"lucina_message": false, "future_thing": true}, "quietHours": {"enabled": true, "start": "23:00", "end": "07:00"},
                      "timeZone": "Europe/Rome", "dndUntil": null, "calendarLeadMinutes": 15, "remindersBypassQuiet": true,
                      "digest": false, "previews": true, "language": "it", "devices": {"dev_1": {"enabled": false, "categories": {}}}},
         "subscriptions": [], "currentDevice": {"id": "dev_1", "name": "iPhone"}, "apns": {"enabled": false, "environment": null}}
        """)
        XCTAssertFalse(state.settings.isOn(.lucinaMessage))
        XCTAssertTrue(state.settings.isOn(.reminder), "missing keys take the default")
        XCTAssertFalse(state.settings.isOn(.system))
        XCTAssertEqual(state.currentDevice?.id, "dev_1")
        XCTAssertEqual(state.apns?.enabled, false)
        let json = try JSONSerialization.jsonObject(with: JSONEncoder().encode(state.settings)) as! [String: Any]
        XCTAssertTrue(json["dndUntil"] is NSNull, "null turns DND off on the server")
        XCTAssertEqual((json["categories"] as! [String: Bool])["future_thing"], true)
        XCTAssertEqual(json["calendarLeadMinutes"] as? Int, 15)
    }

    func testRoutesMapToTabs() {
        XCTAssertEqual(NotificationRoute.tab(for: "/"), .chat)
        XCTAssertEqual(NotificationRoute.tab(for: "/shopping"), .shopping)
        XCTAssertEqual(NotificationRoute.tab(for: "/gym/history/w-1"), .fitness)
        XCTAssertEqual(NotificationRoute.tab(for: "/weight"), .fitness)
        XCTAssertEqual(NotificationRoute.tab(for: "/memos/mm_1"), .plugins)
        XCTAssertEqual(NotificationRoute.tab(for: "/lucina"), .lucina)
        XCTAssertEqual(NotificationRoute.tab(for: "//evil.example/shopping"), .chat)
        XCTAssertEqual(NotificationRoute.tab(for: "https://evil.example"), .chat)
    }
}

final class NotificationRulesTests: XCTestCase {
    // 2026-10-22T21:00:00Z = 23:00 in Rome.
    let t23 = Date(timeIntervalSince1970: 1_792_702_800)

    func testCategoriesAndDeviceOverrides() {
        var s = NotificationSettings()
        s.set(.shopping, false)
        s.devices["dev_1"] = .init(enabled: true, categories: ["calendar": false])
        s.devices["dev_2"] = .init(enabled: false, categories: [:])
        XCTAssertFalse(NotificationRules(settings: s).allows(.shopping))
        XCTAssertFalse(NotificationRules(settings: s).allows(.presence), "off by default")
        XCTAssertTrue(NotificationRules(settings: s, deviceId: "dev_9").allows(.calendar))
        XCTAssertFalse(NotificationRules(settings: s, deviceId: "dev_1").allows(.calendar))
        XCTAssertTrue(NotificationRules(settings: s, deviceId: "dev_1").allows(.reminder))
        XCTAssertFalse(NotificationRules(settings: s, deviceId: "dev_2").allows(.reminder))
    }

    func testQuietHoursWrapMidnightAndDnd() {
        var s = NotificationSettings()
        XCTAssertFalse(NotificationRules(settings: s).isQuiet(at: t23))
        s.quietHours = .init(enabled: true, start: "22:30", end: "07:30")
        let rules = NotificationRules(settings: s)
        XCTAssertTrue(rules.isQuiet(at: t23))
        XCTAssertTrue(rules.isQuiet(at: t23.addingTimeInterval(8 * 3600)))   // 07:00
        XCTAssertFalse(rules.isQuiet(at: t23.addingTimeInterval(9 * 3600)))  // 08:00
        XCTAssertFalse(rules.shouldAlert(.lucinaMessage, at: t23))
        XCTAssertTrue(rules.shouldAlert(.reminder, at: t23), "reminders still come through")
        s.remindersBypassQuiet = false
        XCTAssertFalse(NotificationRules(settings: s).shouldAlert(.reminder, at: t23))
        var d = NotificationSettings()
        d.dndUntil = Int64((t23.timeIntervalSince1970 + 60) * 1000)
        XCTAssertTrue(NotificationRules(settings: d).isQuiet(at: t23))
        XCTAssertFalse(NotificationRules(settings: d).isQuiet(at: t23.addingTimeInterval(61)))
        XCTAssertEqual(NotificationRules.minutes("07:05"), 425)
        XCTAssertNil(NotificationRules.minutes("7:05"))
    }
}

@MainActor
final class LocalNotifierTests: XCTestCase {
    let now = Date(timeIntervalSince1970: 1_792_654_200) // 2026-10-22 09:30 Rome

    func testRemindersAreScheduledAndStaleOnesRemoved() async {
        let fake = FakeScheduler()
        fake.pending = ["reminder.old", "calendar.x.1", "other"]
        let notifier = LocalNotifier(center: fake)
        let ids = await notifier.schedule(reminders: [
            UpcomingReminder(id: "r2", text: "Later", dueAt: now.addingTimeInterval(7200)),
            UpcomingReminder(id: "r1", text: "Dentist", dueAt: now.addingTimeInterval(600)),
            UpcomingReminder(id: "past", text: "Gone", dueAt: now.addingTimeInterval(-60)),
        ], rules: NotificationRules(), now: now)
        XCTAssertEqual(ids, ["reminder.r1", "reminder.r2"])
        XCTAssertEqual(fake.removed, ["reminder.old"])
        XCTAssertEqual(fake.added.count, 2)
        let first = fake.added[0]
        XCTAssertEqual(first.content.body, "Dentist")
        XCTAssertEqual(first.content.threadIdentifier, "reminder")
        let trigger = first.trigger as? UNCalendarNotificationTrigger
        XCTAssertEqual(trigger.flatMap { Calendar.current.date(from: $0.dateComponents) }, now.addingTimeInterval(600))
    }

    func testRemindersOffOrQuietAreNotScheduled() async {
        let fake = FakeScheduler()
        let notifier = LocalNotifier(center: fake)
        var s = NotificationSettings()
        s.set(.reminder, false)
        let none = await notifier.schedule(reminders: [UpcomingReminder(id: "r", text: "x", dueAt: now.addingTimeInterval(60))],
                                           rules: NotificationRules(settings: s), now: now)
        XCTAssertEqual(none, [])
        var q = NotificationSettings()
        q.quietHours = .init(enabled: true, start: "09:00", end: "12:00")
        q.remindersBypassQuiet = false
        let quiet = await notifier.schedule(reminders: [UpcomingReminder(id: "r", text: "x", dueAt: now.addingTimeInterval(60))],
                                            rules: NotificationRules(settings: q), now: now)
        XCTAssertEqual(quiet, [])
    }

    func testCalendarFiresLeadMinutesBefore() async {
        let fake = FakeScheduler()
        let notifier = LocalNotifier(center: fake)
        var s = NotificationSettings()
        s.calendarLeadMinutes = 15
        let soon = CalendarAlert(id: "E1", title: "Stand-up", start: now.addingTimeInterval(3600))
        let tooSoon = CalendarAlert(id: "E2", title: "Now", start: now.addingTimeInterval(300))
        let ids = await notifier.schedule(events: [soon, tooSoon], rules: NotificationRules(settings: s), now: now)
        XCTAssertEqual(ids, [LocalNotifier.calendarId(soon)])
        let trigger = fake.added.first?.trigger as? UNCalendarNotificationTrigger
        XCTAssertEqual(trigger.flatMap { Calendar.current.date(from: $0.dateComponents) }, now.addingTimeInterval(2700))
        XCTAssertTrue(fake.added.first?.content.body.hasPrefix("Stand-up · ") == true)
    }

    func testInboxPostCarriesRouteAndId() async {
        let fake = FakeScheduler()
        let notifier = LocalNotifier(center: fake)
        await notifier.post(AppNotification(id: "n_1", date: now, category: .shopping, body: "Milk", route: "/shopping"), previews: false)
        let r = fake.added[0]
        XCTAssertEqual(r.identifier, "inbox.n_1")
        XCTAssertNil(r.trigger)
        XCTAssertEqual(r.content.userInfo[LocalNotifier.routeKey] as? String, "/shopping")
        XCTAssertEqual(r.content.userInfo[LocalNotifier.idKey] as? String, "n_1")
        XCTAssertNotEqual(r.content.body, "Milk", "previews off")
    }

    func testInboxPostSkipsWhatIsAlreadyOnTheLockScreen() async {
        let fake = FakeScheduler()
        fake.deliveredIds = ["n_1"]
        let notifier = LocalNotifier(center: fake)
        await notifier.post(AppNotification(id: "n_1", date: now, category: .shopping, body: "Milk", route: "/shopping"), previews: true)
        XCTAssertTrue(fake.added.isEmpty, "the server's push of the same entry got there first")
        await notifier.post(AppNotification(id: "n_2", date: now, category: .shopping, body: "Bread", route: "/shopping"), previews: true)
        XCTAssertEqual(fake.added.map(\.identifier), ["inbox.n_2"])
    }
}

@MainActor
final class NotificationCenterStoreTests: XCTestCase {
    var defaults: UserDefaults!

    override func setUp() {
        super.setUp()
        defaults = UserDefaults(suiteName: "notif-tests-\(UUID().uuidString)")
        StubURLProtocol.requests = []
    }

    override func tearDown() {
        StubURLProtocol.handler = nil
        defaults = nil
        super.tearDown()
    }

    private func page(_ items: [(String, String, Bool)], unread: Int) throws -> NotificationPage {
        let rows = items.map { id, cat, read in
            #"{"id":"\#(id)","ts":\#(Int(Date().timeIntervalSince1970 * 1000)),"category":"\#(cat)","body":"b \#(id)","route":"/","read":\#(read),"timelineId":"T\#(id)"}"#
        }
        return try Fixtures.decode(NotificationPage.self, #"{"items":[\#(rows.joined(separator: ","))],"unread":\#(unread)}"#)
    }

    func testFirstSyncDoesNotAlertTheBacklogThenNewOnesAlertOnce() async throws {
        let fake = FakeScheduler()
        let store = NotificationCenterStore(api: { NotificationsClient(client: StubURLProtocol.makeClient()) },
                                            notifier: LocalNotifier(center: fake), defaults: defaults)
        await store.apply(try page([("n_002", "lucina_message", false), ("n_001", "system", false)], unread: 2), alert: true)
        XCTAssertTrue(fake.added.isEmpty)
        XCTAssertEqual(fake.badge, 2)
        await store.apply(try page([("n_004", "lucina_message", false), ("n_003", "shopping", true), ("n_002", "lucina_message", false)], unread: 2), alert: true)
        XCTAssertEqual(fake.added.map(\.identifier), ["inbox.n_004"])
        await store.apply(try page([("n_004", "lucina_message", false)], unread: 1), alert: true)
        XCTAssertEqual(fake.added.count, 1, "alerted once")
    }

    func testTimelineAlertsWhenChatIsNotInViewAndSkipsTheInboxCopy() async throws {
        let fake = FakeScheduler()
        let store = NotificationCenterStore(api: { NotificationsClient(client: StubURLProtocol.makeClient()) },
                                            notifier: LocalNotifier(center: fake), defaults: defaults)
        let now = Date()
        let lucina = TimelineItem(id: "Tn_006", ts: now, channel: .telegram, role: .lucina, text: "Ciao!")
        let old = TimelineItem(id: "Told", ts: now.addingTimeInterval(-3600), channel: .telegram, role: .lucina, text: "Vecchio")
        let mine = TimelineItem(id: "Tme", ts: now, channel: .ios, role: .user, text: "hi")
        await store.consider(timeline: [lucina, old, mine], chatVisible: false, now: now)
        XCTAssertEqual(fake.added.map(\.identifier), ["tl.Tn_006"])
        await store.consider(timeline: [lucina], chatVisible: false, now: now)
        XCTAssertEqual(fake.added.count, 1)
        let visible = TimelineItem(id: "Tn_007", ts: now, channel: .web, role: .lucina, text: "Visto")
        await store.consider(timeline: [visible], chatVisible: true, now: now)
        XCTAssertEqual(fake.added.count, 1, "the chat is in view")

        await store.apply(try page([("n_005", "system", false)], unread: 1), alert: true) // first sync
        await store.apply(try page([("n_007", "lucina_message", false), ("n_006", "lucina_message", false)], unread: 2), alert: true)
        XCTAssertEqual(fake.added.count, 1, "both were already shown from the stream")
    }

    func testLucinasChatsWithAgentsMakeNoLocalAlert() async throws {
        let fake = FakeScheduler()
        let store = NotificationCenterStore(api: { NotificationsClient(client: StubURLProtocol.makeClient()) },
                                            notifier: LocalNotifier(center: fake), defaults: defaults)
        let now = Date()
        func item(_ id: String, _ meta: TimelineMeta?) -> TimelineItem {
            var i = TimelineItem(id: id, ts: now, channel: .web, role: .lucina, text: "Giuseppe should look at this")
            i.meta = meta
            return i
        }
        var mcp = TimelineMeta()
        mcp.via = "mcp"
        mcp.caller = "some-new-provider"
        var reach = TimelineMeta()
        reach.kind = "reach"
        var reminder = TimelineMeta()
        reminder.kind = "reminder"
        reminder.via = "mcp"
        var trace = TimelineMeta()
        trace.kind = "tool"
        await store.consider(timeline: [item("Tagent", mcp), item("Treach", reach), item("Ttrace", trace)],
                             chatVisible: false, now: now)
        XCTAssertTrue(fake.added.isEmpty, "agent chat stays in the chat")
        await store.consider(timeline: [item("Tme", nil), item("Trem", reminder)], chatVisible: false, now: now)
        XCTAssertEqual(fake.added.map(\.identifier), ["tl.Tme", "tl.Trem"], "messages to him still alert")
    }

    func testMarkReadSendsIdsAndTakesTheServerCount() async throws {
        StubURLProtocol.handler = { request in
            if request.url?.path == "/v1/notifications/read" { return .init(body: #"{"updated":1,"unread":0}"#) }
            return .init(status: 404, body: "{}")
        }
        let fake = FakeScheduler()
        let store = NotificationCenterStore(api: { NotificationsClient(client: StubURLProtocol.makeClient()) },
                                            notifier: LocalNotifier(center: fake), defaults: defaults)
        await store.apply(try page([("n_1", "reminder", false), ("n_0", "reminder", true)], unread: 1), alert: false)
        let tab = await store.open(store.items[0])
        XCTAssertEqual(tab, .chat)
        XCTAssertEqual(store.unread, 0)
        XCTAssertTrue(store.items[0].read)
        let sent = StubURLProtocol.requests.first { $0.url?.path == "/v1/notifications/read" }
        let body = try JSONSerialization.jsonObject(with: sent?.httpBody ?? Data()) as? [String: [String]]
        XCTAssertEqual(body?["ids"], ["n_1"])
        XCTAssertEqual(sent?.value(forHTTPHeaderField: "Authorization"), "Bearer sec_test")
        XCTAssertEqual(fake.badge, 0)
    }

    func testSystemTapNamesTheEntryUnderEitherKey() async throws {
        XCTAssertEqual(NotificationCenterStore.notificationId(in: [LocalNotifier.idKey: "n_9"]), "n_9")
        XCTAssertEqual(NotificationCenterStore.notificationId(in: ["id": "n_8"]), "n_8", "a server push's key")
        XCTAssertNil(NotificationCenterStore.notificationId(in: [LocalNotifier.routeKey: "/shopping"]))

        StubURLProtocol.handler = { request in
            request.url?.path == "/v1/notifications/read" ? .init(body: #"{"updated":1,"unread":0}"#) : .init(body: "{}")
        }
        let fake = FakeScheduler()
        let store = NotificationCenterStore(api: { NotificationsClient(client: StubURLProtocol.makeClient()) },
                                           notifier: LocalNotifier(center: fake), defaults: defaults, apnsBundleEnabled: { false })
        await store.apply(try page([("n_8", "shopping", false)], unread: 1), alert: false)
        let tab = await store.openFromSystem(userInfo: ["id": "n_8", LocalNotifier.routeKey: "/shopping"])
        XCTAssertEqual(tab, .shopping)
        XCTAssertTrue(store.items[0].read, "the push's banner was the owner reading it")
        XCTAssertEqual(store.unread, 0)
        let sent = StubURLProtocol.requests.first { $0.url?.path == "/v1/notifications/read" }
        let body = try JSONSerialization.jsonObject(with: sent?.httpBody ?? Data()) as? [String: [String]]
        XCTAssertEqual(body?["ids"], ["n_8"])
    }

    // MARK: - APNs live: the local engine stands down

    /// A store where Apple delivers: the build carries the entitlement, this iPhone's token reached the
    /// server, and the server says APNs is on.
    private func remoteStore(_ fake: FakeScheduler) async -> NotificationCenterStore {
        StubURLProtocol.handler = { request in
            guard request.url?.path == "/v1/notifications/settings" else { return .init(body: "{}") }
            return .init(body: #"{"settings":{},"currentDevice":{"id":"dev_1","name":"iPhone"},"apns":{"enabled":true,"environment":"development"}}"#)
        }
        let store = NotificationCenterStore(api: { NotificationsClient(client: StubURLProtocol.makeClient()) },
                                           notifier: LocalNotifier(center: fake), defaults: defaults, apnsBundleEnabled: { true })
        XCTAssertFalse(store.apnsActive, "no token at the server yet")
        store.setAPNsRegistered(true)
        await store.loadSettings()
        XCTAssertTrue(store.apnsActive)
        return store
    }

    /// A store whose token is known only from a past launch (`apnsRegistered` restored from `UserDefaults`, never
    /// set in this run), with the settings answer stubbed to `body`. So `apnsActive` must lean on the server's own
    /// subscription list, not on the remembered flag.
    private func restoredStore(_ fake: FakeScheduler, settings body: String) async -> NotificationCenterStore {
        defaults.set(true, forKey: NotificationCenterStore.apnsRegisteredKey)
        StubURLProtocol.handler = { request in
            guard request.url?.path == "/v1/notifications/settings" else { return .init(body: "{}") }
            return .init(body: body)
        }
        let store = NotificationCenterStore(api: { NotificationsClient(client: StubURLProtocol.makeClient()) },
                                           notifier: LocalNotifier(center: fake), defaults: defaults, apnsBundleEnabled: { true })
        XCTAssertTrue(store.apnsRegistered, "the token's trip to the server survived the launch")
        await store.loadSettings()
        return store
    }

    func testAPNsLiveKeepsTheInboxWithoutPostingCopies() async throws {
        let fake = FakeScheduler()
        let store = await remoteStore(fake)
        await store.apply(try page([("n_002", "lucina_message", false)], unread: 2), alert: true)
        await store.apply(try page([("n_004", "lucina_message", false), ("n_003", "shopping", false)], unread: 3), alert: true)
        XCTAssertTrue(fake.added.isEmpty, "Apple pushed them: a local copy is his second banner")
        XCTAssertEqual(store.items.map(\.id), ["n_004", "n_003"])
        XCTAssertEqual(store.unread, 3)
        XCTAssertEqual(fake.badge, 3)
        XCTAssertEqual(defaults.string(forKey: NotificationCenterStore.lastAlertedKey), "n_004", "the cursor still moves")
    }

    func testAPNsLiveRecordsTheStreamWithoutAlertingFromIt() async throws {
        let fake = FakeScheduler()
        let store = await remoteStore(fake)
        let now = Date()
        let lucina = TimelineItem(id: "Tn_1", ts: now, channel: .telegram, role: .lucina, text: "Ciao!")
        await store.consider(timeline: [lucina], chatVisible: false, now: now)
        XCTAssertTrue(fake.added.isEmpty, "the push carried this line already")
        // Offline again for the next sync: the line is still the one Apple showed, not news twice.
        store.setAPNsRegistered(false)
        await store.consider(timeline: [lucina], chatVisible: false, now: now)
        XCTAssertTrue(fake.added.isEmpty)
    }

    func testAPNsLiveClosedAppAlertsNothingFromTheStream() async throws {
        let fake = FakeScheduler()
        let store = await remoteStore(fake) // apnsActive, registered in this run
        let now = Date()
        let lucina = TimelineItem(id: "Tn_1", ts: now, channel: .telegram, role: .lucina, text: "Ciao!")
        await store.consider(timeline: [lucina], chatVisible: false, foreground: false, now: now)
        XCTAssertTrue(fake.added.isEmpty, "not in front: Apple pushed the line, a local one is his second banner")
    }

    func testAPNsLiveForegroundAlertsMessagesButNotReminders() async throws {
        let fake = FakeScheduler()
        let store = await remoteStore(fake)
        let now = Date()
        // In front the server's `present()` skips LucinaMessage, so the app alerts her message itself.
        let msg = TimelineItem(id: "Tm_1", ts: now, channel: .telegram, role: .lucina, text: "Ciao!")
        await store.consider(timeline: [msg], chatVisible: false, foreground: true, now: now)
        XCTAssertEqual(fake.added.map(\.identifier), ["tl.Tm_1"], "present: the app shows what APNs withheld")
        // A reminder, though, the server pushes over APNs even while present: no local copy (it would fire twice).
        var reminderMeta = TimelineMeta()
        reminderMeta.kind = "reminder"
        var reminder = TimelineItem(id: "Tr_1", ts: now, channel: .telegram, role: .lucina, text: "Dentist")
        reminder.meta = reminderMeta
        await store.consider(timeline: [reminder], chatVisible: false, foreground: true, now: now)
        XCTAssertEqual(fake.added.count, 1, "Apple pushes reminders too, even while present")
    }

    // MARK: - Server subscription feedback for apnsActive

    func testRestoredTokenWithLiveSubscriptionStaysActive() async throws {
        let fake = FakeScheduler()
        let store = await restoredStore(fake, settings: #"{"settings":{},"subscriptions":[{"id":"p_1","kind":"apns","deviceId":"dev_1","label":"iPhone","service":"apns","failures":0}],"currentDevice":{"id":"dev_1","name":"iPhone"},"apns":{"enabled":true,"environment":"development"}}"#)
        XCTAssertTrue(store.apnsActive, "the server lists a live subscription it will push to")
    }

    func testRestoredTokenWithDroppedSubscriptionFallsBackToLocal() async throws {
        let fake = FakeScheduler()
        // The server no longer has this device's token (a BadDeviceToken / Unregistered pruned it): a token
        // remembered only from a past launch must not silence the local engine.
        let empty = await restoredStore(fake, settings: #"{"settings":{},"subscriptions":[],"currentDevice":{"id":"dev_1","name":"iPhone"},"apns":{"enabled":true,"environment":"development"}}"#)
        XCTAssertFalse(empty.apnsActive, "no live subscription: local notifications carry everything again")
        // A subscription that is failing, or for another device, is no live one for this iPhone either.
        let failing = await restoredStore(fake, settings: #"{"settings":{},"subscriptions":[{"id":"p_1","kind":"apns","deviceId":"dev_1","label":"iPhone","service":"apns","failures":3}],"currentDevice":{"id":"dev_1","name":"iPhone"},"apns":{"enabled":true,"environment":"development"}}"#)
        XCTAssertFalse(failing.apnsActive, "a subscription that keeps failing is no proof Apple delivers")
        let other = await restoredStore(fake, settings: #"{"settings":{},"subscriptions":[{"id":"p_1","kind":"apns","deviceId":"dev_9","label":"iPad","service":"apns","failures":0}],"currentDevice":{"id":"dev_1","name":"iPhone"},"apns":{"enabled":true,"environment":"development"}}"#)
        XCTAssertFalse(other.apnsActive, "the live subscription belongs to another device")
    }

    func testRestoredTokenWithoutACurrentDeviceFallsBackToLocal() async throws {
        let fake = FakeScheduler()
        // The settings answer names no device: which install that live subscription belongs to is unknown,
        // so it cannot stand down the local engine.
        let store = await restoredStore(fake, settings: #"{"settings":{},"subscriptions":[{"id":"p_1","kind":"apns","deviceId":"dev_1","label":"iPhone","service":"apns","failures":0}],"apns":{"enabled":true,"environment":"development"}}"#)
        XCTAssertFalse(store.apnsActive, "no currentDevice: the subscription could be another iPhone's")
    }

    func testRegistrationRefusedThisRunTakesTheLocalScheduleBack() async throws {
        let fake = FakeScheduler()
        let store = await remoteStore(fake)
        XCTAssertTrue(store.apnsActive)
        // Apple refused the token (`didFailToRegisterForRemoteNotifications...`): nothing arrives remotely,
        // whatever the server's settings still list, so the reminders are armed locally again.
        store.setAPNsRegistered(false)
        XCTAssertFalse(store.apnsActive, "a refused registration ends APNs for this run")
        let base = Date(timeIntervalSince1970: 1_792_654_200) // 2026-10-22 09:30 Rome
        StubURLProtocol.handler = { request in
            request.url?.path == "/v1/reminders"
                ? .init(body: #"{"reminders":[{"id":"r9","text":"Dentist","dueAt":"2026-10-22T07:40:00Z","status":"pending"}]}"#)
                : .init(body: "{}")
        }
        await store.reschedule(now: base)
        XCTAssertEqual(fake.added.map(\.identifier), ["reminder.r9"], "the local schedule is re-armed")
    }

    func testAPNsLiveTakesTheLocalScheduleBack() async throws {
        let fake = FakeScheduler()
        fake.pending = ["reminder.r1", "calendar.e1.1", "other"]
        defaults.set(["r1": Date().timeIntervalSince1970 + 600], forKey: NotificationCenterStore.scheduledKey)
        let store = await remoteStore(fake)
        await store.reschedule()
        XCTAssertEqual(fake.removed, ["reminder.r1", "calendar.e1.1"], "Apple pushes these on time")
        XCTAssertEqual(fake.pending, ["other"])
        XCTAssertTrue(fake.added.isEmpty, "and nothing is scheduled again")
        XCTAssertFalse(StubURLProtocol.requests.contains { $0.url?.path == "/v1/reminders" })
        XCTAssertEqual(defaults.dictionary(forKey: NotificationCenterStore.scheduledKey)?.isEmpty, true)
    }

    func testAPNsStateSurvivesALaunchAndSigningOut() async throws {
        let first = await remoteStore(FakeScheduler())
        XCTAssertTrue(first.apnsActive)
        // A relaunch: the token is known from the last run, and the settings answer has not come back yet.
        let second = NotificationCenterStore(api: { NotificationsClient(client: StubURLProtocol.makeClient()) },
                                            notifier: LocalNotifier(center: FakeScheduler()), defaults: defaults,
                                            apnsBundleEnabled: { true })
        XCTAssertTrue(second.apnsRegistered, "the token's trip to the server survived the launch")
        XCTAssertTrue(second.apnsActive, "the cached settings still say Apple delivers")
        second.reset()
        XCTAssertFalse(second.apnsRegistered)
        XCTAssertFalse(defaults.bool(forKey: NotificationCenterStore.apnsRegisteredKey))
        XCTAssertFalse(second.apnsActive, "signed out: the local engine is ready to work again")
    }

    func testLocalEngineSkipsWhatsatsappAndMachineLines() async throws {
        let fake = FakeScheduler()
        let store = NotificationCenterStore(api: { NotificationsClient(client: StubURLProtocol.makeClient()) },
                                           notifier: LocalNotifier(center: fake), defaults: defaults, apnsBundleEnabled: { false })
        let now = Date(timeIntervalSince1970: 1_792_654_200) // 2026-10-22 09:30 Rome: outside quiet hours
        func item(_ id: String, channel: TimelineChannel, kind: String?) -> TimelineItem {
            var i = TimelineItem(id: id, ts: now, channel: channel, role: .lucina, text: "A line")
            if let kind { var m = TimelineMeta(); m.kind = kind; i.meta = m }
            return i
        }
        await store.consider(timeline: [item("Tw", channel: .whatsapp, kind: nil),
                                        item("Ta", channel: .web, kind: "whatsapp_activity"),
                                        item("Tm", channel: .web, kind: "monitor"),
                                        item("Ts", channel: .web, kind: "secret_run"),
                                        item("To", channel: .web, kind: "message")], chatVisible: false, now: now)
        XCTAssertEqual(fake.added.map(\.identifier), ["tl.To"], "what the server never notifies stays quiet here too")
    }
}
