import Foundation

// The unified conversation with Lucina across every channel (iOS, web, Telegram,
// Discord, Alexa): `GET /v1/timeline` pages and the `GET /v1/timeline/stream` SSE feed.
// This file holds the wire types and the pure logic (merge/dedupe, SSE parsing) so it
// can be unit-tested without a network.

enum TimelineChannel: String, Codable, CaseIterable, Sendable {
    case telegram, discord, web, ios, alexa, whatsapp, other

    init(raw: String) { self = TimelineChannel(rawValue: raw.lowercased()) ?? .other }

    var symbol: String {
        switch self {
        case .web: return "globe"
        case .ios: return "iphone"
        case .telegram: return "paperplane"
        case .discord: return "gamecontroller"
        case .alexa: return "homepod"
        case .whatsapp: return "message"
        case .other: return "ellipsis.bubble"
        }
    }

    var label: String {
        switch self {
        case .web: return "Web"
        case .ios: return "iPhone"
        case .telegram: return "Telegram"
        case .discord: return "Discord"
        case .alexa: return "Alexa"
        case .whatsapp: return "WhatsApp"
        case .other: return "Other"
        }
    }
}

struct TimelineAttachment: Codable, Equatable, Hashable, Sendable {
    let kind: String
    var name: String?
    var mime: String? = nil
    var mediaId: String? = nil
    var url: String? = nil
    var bytes: Int64? = nil
    /// Base64 ThumbHash from lucina-media, when known (contract v1.1).
    var thumbhash: String? = nil
    var width: Int? = nil
    var height: Int? = nil
    var durationMs: Int? = nil
    /// A shared location.
    var lat: Double? = nil
    var lon: Double? = nil
    /// A voice note (`kind == "voice"`): base64 of up to 64 loudness bytes, and its words.
    var waveform: String? = nil
    var transcript: String? = nil

    init(kind: String, name: String? = nil, mime: String? = nil, mediaId: String? = nil, url: String? = nil, bytes: Int64? = nil,
         thumbhash: String? = nil, width: Int? = nil, height: Int? = nil, durationMs: Int? = nil, lat: Double? = nil, lon: Double? = nil,
         waveform: String? = nil, transcript: String? = nil) {
        self.kind = kind; self.name = name; self.mime = mime; self.mediaId = mediaId; self.url = url; self.bytes = bytes
        self.thumbhash = thumbhash; self.width = width; self.height = height; self.durationMs = durationMs; self.lat = lat; self.lon = lon
        self.waveform = waveform; self.transcript = transcript
    }

    private enum CodingKeys: String, CodingKey {
        case kind, name, mime, mediaId, url, bytes, thumbhash, width, height, durationMs, lat, lon, waveform, transcript
    }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = (try? c.decode(String.self, forKey: .kind)) ?? "file"
        name = try? c.decode(String.self, forKey: .name)
        mime = try? c.decode(String.self, forKey: .mime)
        mediaId = try? c.decode(String.self, forKey: .mediaId)
        url = try? c.decode(String.self, forKey: .url)
        bytes = try? c.decode(Int64.self, forKey: .bytes)
        thumbhash = try? c.decode(String.self, forKey: .thumbhash)
        width = try? c.decode(Int.self, forKey: .width)
        height = try? c.decode(Int.self, forKey: .height)
        durationMs = try? c.decode(Int.self, forKey: .durationMs)
        lat = try? c.decode(Double.self, forKey: .lat)
        lon = try? c.decode(Double.self, forKey: .lon)
        waveform = try? c.decode(String.self, forKey: .waveform)
        transcript = try? c.decode(String.self, forKey: .transcript)
    }

    var normalizedKind: String { kind.lowercased() == "photo" ? "image" : kind.lowercased() }
    var isImage: Bool { normalizedKind == "image" }
    var isVideo: Bool { normalizedKind == "video" }
    var isVisual: Bool { isImage || isVideo }
    var isAudio: Bool { ["audio", "voice"].contains(normalizedKind) }
    /// A voice note (the chat's mic button, or Telegram's voice messages): the waveform bubble.
    var isVoice: Bool { normalizedKind == "voice" }
    /// Not a file part: links, plain text and locations ride along as their own attachments.
    var isFilePart: Bool { !["link", "text", "location"].contains(normalizedKind) }

    /// Coordinates from `lat`/`lon`, or a `geo:` URL.
    var coordinate: (lat: Double, lon: Double)? {
        if let lat, let lon { return (lat, lon) }
        guard let url, url.lowercased().hasPrefix("geo:") else { return nil }
        let parts = url.dropFirst(4).split(separator: ";").first?.split(separator: ",") ?? []
        guard parts.count >= 2, let lat = Double(parts[0]), let lon = Double(parts[1]) else { return nil }
        return (lat, lon)
    }

    static func symbol(for kind: String) -> String {
        switch kind.lowercased() {
        case "image", "photo": return "photo"
        case "video": return "video"
        case "audio", "voice": return "waveform"
        case "pdf": return "doc.richtext"
        case "document": return "doc.text"
        case "contact": return "person.crop.circle"
        case "location": return "mappin.and.ellipse"
        case "text": return "text.quote"
        case "link": return "link"
        case "calendar": return "calendar"
        case "archive": return "doc.zipper"
        case "code": return "chevron.left.forwardslash.chevron.right"
        case "spreadsheet": return "tablecells"
        case "presentation": return "rectangle.on.rectangle.angled"
        default: return "doc"
        }
    }
}

/// A button on a proactive message: a feedback tap (`useful`, `not_now`, `stop`) or an
/// in-app link (`route`).
struct ProactiveAction: Codable, Equatable, Hashable, Sendable {
    let id: String
    let label: String
    var route: String?
    var feedback: Bool?

    static let feedbackIds = ["useful", "not_now", "stop"]
    var isFeedback: Bool { feedback == true && Self.feedbackIds.contains(id) }
}

struct TimelineMeta: Codable, Equatable, Hashable, Sendable {
    var device: String?
    var deviceName: String?
    var via: String?
    var caller: String?
    var chatTitle: String?
    var guildName: String?
    var channelName: String?
    var isDm: Bool?
    var kind: String?
    /// With `kind == "tool"`: the tool Lucina called for this step, and whether it succeeded.
    var tool: String?
    var ok: Bool?
    /// `{id, type, args}` when `kind == "device_command"`.
    var command: JSONValue?
    /// With `kind == "avatar_outfit"`: the outfit / hairstyle Lucina put on (neither: back to automatic).
    var outfit: String?
    var hair: String?
    /// With `kind == "note"`: the note Lucina saved or read.
    var slug: String?
    /// With `kind == "proactive"` (Lucina reached out on her own): `po_…`, `low|normal|high`,
    /// what it is about, why she wrote, and the buttons.
    var outreachId: String?
    var priority: String?
    var topic: String?
    var why: String?
    var actions: [ProactiveAction]?
    /// With `kind == "proactive"`: the place of the event she is reminding of (a `place` block without
    /// `type`), shown as a map card under the message.
    var place: Place?
    /// With `kind == "share"`: the share (files from the share sheet or the chat composer) behind the item.
    var shareId: String?
    /// With `kind == "decision"`: the decision (`dc-…`) Lucina asks about.
    var decisionId: String?
    /// On Lucina's reply to a voice note: what she heard, and whether she wants it read aloud.
    var transcript: String?
    var voiceReply: Bool?

    var isReminder: Bool { kind == "reminder" }
    var isProactive: Bool {
        guard kind == "proactive", let id = outreachId else { return false }
        return id.count == 29 && id.hasPrefix("po_")
            && id.dropFirst(3).allSatisfy { ("0"..."9").contains($0) || ("A"..."Z").contains($0) && !"ILOU".contains($0) }
    }
    var isDeviceCommand: Bool { kind == "device_command" }
    /// Lucina talking with an agent, not to the owner: it stays in the chat and alerts nobody
    /// (same rule as secretary-server's `notify::ingest::agent_chat`).
    var isAgentChat: Bool { !isReminder && (via?.isEmpty == false || kind == "reach") }
    /// A tool-trace line ("🔧 media search … → ok"): part of a turn, never an alert of its own.
    var isToolTrace: Bool { kind == "tool" }
    var isShare: Bool { kind == "share" && shareId?.isEmpty == false }

    init(chatTitle: String? = nil, guildName: String? = nil, channelName: String? = nil, isDm: Bool? = nil, kind: String? = nil) {
        self.chatTitle = chatTitle
        self.guildName = guildName
        self.channelName = channelName
        self.isDm = isDm
        self.kind = kind
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        device = c.lenientOptional(String.self, .device)
        deviceName = c.lenientOptional(String.self, .deviceName)
        via = c.lenientOptional(String.self, .via)
        caller = c.lenientOptional(String.self, .caller)
        chatTitle = c.lenientOptional(String.self, .chatTitle)
        guildName = c.lenientOptional(String.self, .guildName)
        channelName = c.lenientOptional(String.self, .channelName)
        isDm = c.lenientOptional(Bool.self, .isDm)
        kind = c.lenientOptional(String.self, .kind)
        tool = c.lenientOptional(String.self, .tool)
        ok = c.lenientOptional(Bool.self, .ok)
        command = c.lenientOptional(JSONValue.self, .command)
        outfit = c.lenientOptional(String.self, .outfit)
        hair = c.lenientOptional(String.self, .hair)
        slug = c.lenientOptional(String.self, .slug)
        outreachId = c.lenientOptional(String.self, .outreachId)
        priority = c.lenientOptional(String.self, .priority)
        topic = c.lenientOptional(String.self, .topic)
        why = c.lenientOptional(String.self, .why)
        actions = c.lenientOptional([ProactiveAction].self, .actions)
        place = Place.parse(c.lenientOptional(JSONValue.self, .place))
        shareId = c.lenientOptional(String.self, .shareId)
        transcript = c.lenientOptional(String.self, .transcript)
        voiceReply = c.lenientOptional(Bool.self, .voiceReply)
    }

    private enum CodingKeys: String, CodingKey {
        case device, deviceName, via, caller, chatTitle, guildName, channelName, isDm, kind, tool, ok, command, outfit, hair, slug
        case outreachId, priority, topic, why, actions, place, shareId, transcript, voiceReply
    }
}

/// One message in the timeline. Server items have server ids; optimistic ones made on
/// this phone start with `local-` and carry a `localStatus` until the server's copy
/// replaces them.
struct TimelineItem: Codable, Identifiable, Equatable, Sendable {
    enum Role: String, Codable, Sendable { case user, lucina }
    enum LocalStatus: String, Codable, Sendable { case sending, sent, error }

    let id: String
    var ts: Date
    var channel: TimelineChannel
    var role: Role
    var text: String
    var clientMessageId: String?
    var replyTo: String?
    var attachments: [TimelineAttachment]
    var meta: TimelineMeta?
    var backfilled: Bool
    /// Lucina message format v1 (`meta.format == "v1"`): bubbles, widgets and buttons.
    var rich: RichMessage?

    // Local only (never on the wire).
    var localStatus: LocalStatus?
    var localError: String?

    var isLocal: Bool { id.hasPrefix(TimelineItem.localPrefix) }

    static let localPrefix = "local-"

    init(id: String, ts: Date, channel: TimelineChannel, role: Role, text: String, clientMessageId: String? = nil,
         replyTo: String? = nil, attachments: [TimelineAttachment] = [], meta: TimelineMeta? = nil, backfilled: Bool = false,
         localStatus: LocalStatus? = nil, localError: String? = nil, rich: RichMessage? = nil) {
        self.id = id
        self.ts = ts
        self.channel = channel
        self.role = role
        self.text = text
        self.clientMessageId = clientMessageId
        self.replyTo = replyTo
        self.attachments = attachments
        self.meta = meta
        self.backfilled = backfilled
        self.localStatus = localStatus
        self.localError = localError
        self.rich = rich
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(FlexibleID.self, forKey: .id).value
        ts = Self.decodeDate(c) ?? Date(timeIntervalSince1970: 0)
        channel = TimelineChannel(raw: c.lenient(String.self, .channel, "other"))
        // Items with a role other than user/lucina are skipped (docs: timeline item).
        guard let role = Role(rawValue: c.lenient(String.self, .role, "")) else {
            throw DecodingError.dataCorruptedError(forKey: .role, in: c, debugDescription: "unsupported role")
        }
        self.role = role
        text = c.lenient(String.self, .text, "")
        clientMessageId = c.lenientOptional(String.self, .clientMessageId)
        replyTo = c.lenientOptional(FlexibleID.self, .replyTo)?.value
        attachments = c.lenient([TimelineAttachment].self, .attachments, [])
        meta = c.lenientOptional(TimelineMeta.self, .meta)
        backfilled = c.lenient(Bool.self, .backfilled, false)
        // From the server: inside meta. From this phone's cache: under `rich`.
        rich = RichMessage.parse(c.lenientOptional(JSONValue.self, .meta)) ?? c.lenientOptional(RichMessage.self, .rich)
        localStatus = c.lenientOptional(LocalStatus.self, .localStatus)
        localError = c.lenientOptional(String.self, .localError)
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id)
        try c.encode(ts.timeIntervalSince1970 * 1000, forKey: .ts)
        try c.encode(channel.rawValue, forKey: .channel)
        try c.encode(role.rawValue, forKey: .role)
        try c.encode(text, forKey: .text)
        try c.encodeIfPresent(clientMessageId, forKey: .clientMessageId)
        try c.encodeIfPresent(replyTo, forKey: .replyTo)
        if !attachments.isEmpty { try c.encode(attachments, forKey: .attachments) }
        try c.encodeIfPresent(meta, forKey: .meta)
        if backfilled { try c.encode(true, forKey: .backfilled) }
        try c.encodeIfPresent(localStatus, forKey: .localStatus)
        try c.encodeIfPresent(localError, forKey: .localError)
        try c.encodeIfPresent(rich, forKey: .rich)
    }

    private enum CodingKeys: String, CodingKey {
        case id, ts, channel, role, text, clientMessageId, replyTo, attachments, meta, backfilled, localStatus, localError, rich
    }

    /// `ts` as an ISO 8601 string (with or without fractions) or epoch milliseconds.
    private static func decodeDate(_ c: KeyedDecodingContainer<CodingKeys>) -> Date? {
        if let ms = c.lenientOptional(Double.self, .ts) { return Date(timeIntervalSince1970: ms / 1000) }
        guard let text = c.lenientOptional(String.self, .ts) else { return nil }
        let fractional = ISO8601DateFormatter()
        fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = fractional.date(from: text) { return date }
        return ISO8601DateFormatter().date(from: text)
    }
}

/// The client or channel shown beneath a message; the stored channel stays unchanged.
struct MessageSource: Equatable, Sendable {
    let label: String
    let symbol: String

    static func mcp(caller: String?) -> MessageSource {
        let normalized = caller?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""
        if normalized.hasPrefix("claude-code") || normalized == "claude code" {
            return MessageSource(label: "Claude Code", symbol: "sparkle")
        }
        if normalized == "claude-desktop" {
            return MessageSource(label: "Claude Desktop", symbol: "sparkle")
        }
        if normalized.hasPrefix("claude") {
            return MessageSource(label: "Claude", symbol: "sparkle")
        }
        if normalized.hasPrefix("chatgpt") || normalized.hasPrefix("openai") {
            return MessageSource(label: "ChatGPT", symbol: "bubble.left.and.bubble.right")
        }
        if normalized.hasPrefix("grok") || normalized.hasPrefix("xai") {
            return MessageSource(label: "Grok", symbol: "bolt")
        }
        if normalized.hasPrefix("codex") {
            return MessageSource(label: "Codex", symbol: "chevron.left.forwardslash.chevron.right")
        }
        if normalized.hasPrefix("cursor") || normalized == "www" {
            return MessageSource(label: "Cursor", symbol: "cursorarrow.rays")
        }
        if normalized.hasPrefix("gemini") {
            return MessageSource(label: "Gemini", symbol: "star")
        }
        if normalized.hasPrefix("mistral") {
            return MessageSource(label: "Mistral", symbol: "wind")
        }
        return MessageSource(label: normalized.isEmpty ? "MCP" : "MCP · \(caller ?? "")", symbol: "puzzlepiece.extension")
    }
}

extension TimelineItem {
    var isMcp: Bool { meta?.via == "mcp" || legacyMcp != nil }

    var source: MessageSource {
        if meta?.via == "mcp" { return .mcp(caller: meta?.caller) }
        if let legacyMcp { return .mcp(caller: legacyMcp.caller) }

        var label = channel.label
        if let meta {
            if channel == .discord {
                if meta.isDm == true {
                    label = "Discord DM"
                } else {
                    let place = [meta.guildName, meta.channelName.map { "#\($0)" }].compactMap { $0 }.joined(separator: " ")
                    label = place.isEmpty ? "Discord" : String(localized: "Discord · \(place)")
                }
            } else if channel == .telegram, let title = meta.chatTitle, meta.isDm != true {
                label = "Telegram · \(title)"
            }
        }
        return MessageSource(label: label, symbol: channel.symbol)
    }

    var displayText: String {
        let shown = legacyMcp?.text ?? text
        return Self.hidesVoiceCaption(shown, attachments: attachments) ? "" : shown
    }

    /// True for the caption the share router used to write for voice notes ("📎 voice-note.wav"): the item has a
    /// voice attachment and every name after the clip is a voice attachment's name. A real caption stays.
    static func hidesVoiceCaption(_ text: String, attachments: [TimelineAttachment]) -> Bool {
        let names = Set(attachments.filter(\.isVoice).compactMap { $0.name?.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty })
        guard attachments.contains(where: \.isVoice) else { return false }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let prefix = "\u{1F4CE} "
        guard trimmed.hasPrefix(prefix) else { return false }
        let listed = trimmed.dropFirst(prefix.count).split(separator: ",", omittingEmptySubsequences: false)
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
        return !listed.isEmpty && listed.allSatisfy { !$0.isEmpty && names.contains($0) }
    }

    private var legacyMcp: (caller: String, text: String)? {
        let prefix = "[via Lucina MCP, from "
        guard meta?.via == nil, role == .user, text.hasPrefix(prefix) else { return nil }
        let remainder = text.dropFirst(prefix.count)
        guard let closing = remainder.range(of: "] ") else { return nil }
        let caller = String(remainder[..<closing.lowerBound]).trimmingCharacters(in: .whitespacesAndNewlines)
        return (caller, String(remainder[closing.upperBound...]))
    }
}

struct TimelinePage: Decodable, Equatable, Sendable {
    /// Newest first, as the server sends them.
    let items: [TimelineItem]
    /// Cursor for the next older page; nil when there is none.
    let nextBefore: String?

    let cursor: String?
    let hasMore: Bool

    init(items: [TimelineItem], nextBefore: String?, cursor: String? = nil, hasMore: Bool = false) {
        self.cursor = cursor
        self.hasMore = hasMore
        self.items = items
        self.nextBefore = nextBefore
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        // One odd item must not hide the page: undecodable ones are skipped.
        items = (try c.decodeIfPresent([Lossy<TimelineItem>].self, forKey: .items) ?? []).compactMap(\.value)
        nextBefore = c.lenientOptional(FlexibleID.self, .nextBefore)?.value
        cursor = c.lenientOptional(String.self, .cursor)
        hasMore = c.lenient(Bool.self, .hasMore, false)
    }

    private enum CodingKeys: String, CodingKey { case items, nextBefore, cursor, hasMore }
}

enum TimelineMerge {
    struct Result: Equatable {
        /// Oldest first, for display.
        var items: [TimelineItem]
        /// Local ids that a server item replaced: `[local id: server id]` (to move job cards).
        var replaced: [String: String]
    }

    /// Merges server items into what is shown:
    /// - dedupe by id (the incoming copy wins, so edits and backfills update in place);
    /// - an incoming **user** item drops the optimistic local bubble with the same
    ///   `clientMessageId`;
    /// - an incoming **Lucina** item drops the local reply placeholder for the same
    ///   `clientMessageId` or the same `replyTo`;
    /// - the result is ordered by time (user before Lucina on a tie, then by id).
    ///
    /// The rules run in the Rust core (`ChatKernel`, `merge`); this side picks the bodies: the last incoming copy of an
    /// id (users before Lucina, as the kernel processes them), else the current one, then the kernel's reply-to updates.
    static func merge(_ current: [TimelineItem], _ incoming: [TimelineItem]) -> Result {
        var body: [String: TimelineItem] = [:]
        for item in current { body[item.id] = item }
        for item in incoming where item.role == .user { body[item.id] = item }
        for item in incoming where item.role == .lucina { body[item.id] = item }
        let answer: [String: Any]
        do {
            answer = try ChatKernel.call(["op": "merge", "current": current.map(ChatKernel.key),
                                          "incoming": incoming.map(ChatKernel.key)])
        } catch {
            // Only a malformed request can fail; keep every item rather than drop the incoming ones.
            ChatKernel.logger.fault("merge: \(String(describing: error), privacy: .public)")
            assertionFailure("chat kernel: \(error)")
            return Result(items: sorted(Array(body.values)), replaced: [:])
        }
        for update in answer["reply_to_updates"] as? [[String: Any]] ?? [] {
            guard let id = update["id"] as? String, let replyTo = update["reply_to"] as? String else { continue }
            body[id]?.replyTo = replyTo
        }
        var replaced: [String: String] = [:]
        for pair in answer["replaced"] as? [[String: Any]] ?? [] {
            guard let local = pair["local"] as? String, let server = pair["server"] as? String else { continue }
            replaced[local] = server
        }
        let ids = answer["ids"] as? [String] ?? []
        return Result(items: ids.compactMap { body[$0] }, replaced: replaced)
    }

    static func sorted(_ items: [TimelineItem]) -> [TimelineItem] {
        items.sorted { a, b in
            if a.ts != b.ts { return a.ts < b.ts }
            if a.role != b.role { return a.role == .user }
            return a.id < b.id
        }
    }
}

/// One Server-Sent Event.
struct SSEEvent: Equatable, Sendable {
    var event: String
    var data: String
    var id: String?
    var retry: Int?
}

/// A line-by-line SSE parser (WHATWG rules): `field: value` lines accumulate, a blank
/// line dispatches, `:` lines are comments, `data` lines join with newlines.
struct SSEParser {
    private var event = ""
    private var data: [String] = []
    private var id: String?
    private var retry: Int?
    private var sawField = false
    /// The last `id` seen (sent back as `Last-Event-ID` on reconnect).
    private(set) var lastEventId: String?

    /// Feeds one line without its terminator. Returns an event when the line was blank
    /// and something was pending.
    mutating func feed(_ rawLine: String) -> SSEEvent? {
        let line = rawLine.hasSuffix("\r") ? String(rawLine.dropLast()) : rawLine
        if line.isEmpty { return dispatch() }
        if line.hasPrefix(":") { return nil }
        let field: Substring
        var value: Substring
        if let colon = line.firstIndex(of: ":") {
            field = line[..<colon]
            value = line[line.index(after: colon)...]
            if value.hasPrefix(" ") { value = value.dropFirst() }
        } else {
            field = Substring(line)
            value = ""
        }
        switch field {
        case "event": event = String(value); sawField = true
        case "data": data.append(String(value)); sawField = true
        case "id":
            if !value.contains("\0") { id = String(value); lastEventId = String(value) }
            sawField = true
        case "retry": retry = Int(value); sawField = true
        default: break
        }
        return nil
    }

    private mutating func dispatch() -> SSEEvent? {
        defer {
            event = ""
            data = []
            id = nil
            retry = nil
            sawField = false
        }
        guard sawField, !data.isEmpty || retry != nil else { return nil }
        return SSEEvent(event: event.isEmpty ? "message" : event, data: data.joined(separator: "\n"), id: id, retry: retry)
    }

    /// Splits a chunk of bytes into lines (LF, CRLF or lone CR), keeping a partial tail.
    static func lines(from buffer: inout [UInt8]) -> [String] {
        var out: [String] = []
        var start = 0
        var index = 0
        while index < buffer.count {
            let byte = buffer[index]
            if byte == 0x0D, index + 1 == buffer.count { break } // maybe half of a CRLF: wait for more
            if byte == 0x0A || byte == 0x0D {
                out.append(String(decoding: buffer[start..<index], as: UTF8.self))
                if byte == 0x0D, index + 1 < buffer.count, buffer[index + 1] == 0x0A { index += 1 }
                start = index + 1
            }
            index += 1
        }
        buffer.removeFirst(start)
        return out
    }
}

/// Decodes a value or nil, so one bad element doesn't fail a whole array.
struct Lossy<Value: Decodable>: Decodable {
    let value: Value?

    init(from decoder: Decoder) throws {
        value = try? Value(from: decoder)
    }
}
