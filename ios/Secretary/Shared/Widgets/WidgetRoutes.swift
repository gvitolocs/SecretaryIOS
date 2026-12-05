import AppIntents
import Darwin
import Foundation

// Where a widget or control tap lands in the app. Widgets link to `secretary://open/<route>`;
// controls and widget buttons run `OpenSecretaryIntent`, which opens the app and goes to the same
// route. Routes are the app's web-style paths (`AppModel.open(route:)`), plus a few actions:
//   chat/compose      the chat with the keyboard up (Ask Lucina)
//   shopping/add      the Shopping tab's add field
//   weight/log        the quick weight entry sheet
//   gym/start         start (or resume) a workout
//   memos/record      the Memos screen; records only when the tap is fresh and the app active (MemoStartGate)
//   map/place?title=&address=&when=&end=&eventId=   the in-app place map for an event
//   films/play/<id>   play a film where it stopped
//   calendar?event=<id>&at=<ms>   the merged calendar event (id is percent-encoded)
//   countdowns        the Countdown plugin (pinned events of the countdown widget)
//   server-health     the Server plugin
//   chat/compose?text=<encoded>   compose a message with context from a plugin
//   approvals/<id>    an approval's card (the Live Activity's Details)
//   approvals/<id>?approve=1&hash=<payloadHash>   the card with its approve step (the activity's Approve, ApprovalLink)
enum WidgetRoute {
    static let scheme = "secretary"

    static func url(_ route: String) -> URL {
        let path = route.hasPrefix("/") ? String(route.dropFirst()) : route
        return URL(string: "\(scheme)://open/\(path)") ?? URL(string: "\(scheme)://open/chat")!
    }

    /// The route of a widget URL, nil for any other URL.
    static func route(from url: URL) -> String? {
        guard url.scheme == scheme, url.host == "open" else { return nil }
        // Still percent-encoded: an id may hold a `/` (the app decodes each segment itself).
        let path = url.path(percentEncoded: true)
        let route = path.count <= 1 ? "chat" : String(path.dropFirst())
        return url.query(percentEncoded: true).map { "\(route)?\($0)" } ?? route
    }

    static func segment(_ id: String) -> String {
        id.addingPercentEncoding(withAllowedCharacters: .alphanumerics.union(CharacterSet(charactersIn: "-_.~"))) ?? id
    }
}

/// Set by the app model when it is built; nil in the widget extension, which never runs
/// `OpenSecretaryIntent` itself (`openAppWhenRun` runs it in the app).
enum WidgetRouter {
    /// route, who asked (surface) and when the tap happened (`MemoClock`).
    @MainActor static var open: ((String, MemoStartSurface, TimeInterval) -> Void)?
    /// A route that arrived before the app model existed (the app is launched with only the memo
    /// recorder set up; the model is built with the first window). The model takes it when built.
    @MainActor static var pending: PendingRoute?

    /// Hands the app a `memos/record` route from `surface`, stamped with the tap's own time. Only the three
    /// button surfaces can start the microphone, and only if the stamp is fresh (MemoStartGate).
    @MainActor static func openRecorder(_ surface: MemoStartSurface) {
        let at = MemoClock.now()
        if let open { open("memos/record", surface, at) } else { pending = PendingRoute(route: "memos/record", via: surface, at: at) }
    }
}

/// What a memo-record route came from. Only a TAP on a record button on screen can start the microphone
/// (`isTap`); a link or an automation cannot prove one, so it opens the Memos screen with Record ready.
/// The raw value is the `via` of the debug events `memo.start` and `memo.start_refused`.
enum MemoStartSurface: String, Sendable {
    case inAppButton = "in_app_button"
    case widgetButton = "widget_button"
    case controlButton = "control_button"
    case link
    case siriOrShortcut = "siri_or_shortcut"

    var isTap: Bool {
        switch self {
        case .inAppButton, .widgetButton, .controlButton: return true
        case .link, .siriOrShortcut: return false
        }
    }
}

/// A monotonic clock (counts through sleep, unaffected by the owner or the network changing the date) for the age of a tap.
enum MemoClock {
    static func now() -> TimeInterval { TimeInterval(clock_gettime_nsec_np(CLOCK_MONOTONIC)) / 1e9 }
}

/// A route that waits for the app, with when its tap happened: a record route is fresh only for a few seconds.
struct PendingRoute: Sendable {
    let route: String
    let via: MemoStartSurface
    let at: TimeInterval?
}

/// Opens Secretary at a route. Used by the Control Center / Lock Screen controls and by widget
/// buttons that need the app (the compose field, the weight sheet, the recorder).
struct OpenSecretaryIntent: AppIntent {
    static let title: LocalizedStringResource = "Open Secretary"
    static let isDiscoverable = false
    static let openAppWhenRun = true

    @Parameter(title: "Route")
    var route: String

    init() { route = "chat" }

    init(_ route: String) { self.route = route }

    @MainActor
    func perform() async throws -> some IntentResult {
        let trace = DebugEvents.intent("open_secretary", ["route": route]); defer { trace.end() }
        if let open = WidgetRouter.open { open(route, .siriOrShortcut, MemoClock.now()) } else { WidgetRouter.pending = PendingRoute(route: route, via: .siriOrShortcut, at: MemoClock.now()) }
        return .result()
    }
}
