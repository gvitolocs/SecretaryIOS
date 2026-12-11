import Foundation

// The iOS half of the gateway's `BRIDGE_JS` (`crates/secretary-server/src/plugins.rs`, LT-C007). A plugin page
// is served with `SANDBOX_CSP`: an opaque origin and `connect-src 'none'`, so it can reach nothing itself. The
// bridge script the gateway splices into it turns a relative `api/…` fetch into a message to
// `window.webkit.messageHandlers.secretaryPlugin`, and this app answers it with the device token and posts the
// reply back with the request id.
//
// A page can ask for anything, so everything here is refused before a request leaves the phone: only the pane's
// own main frame, only this plugin's own relay prefix, only the five methods, only a JSON body, and only plain
// path segments — no `..`, no escape, no backslash. What is left is built again from the gateway's own address,
// segment by segment, and refused if the result is not this plugin's `api/` on the host the pane came from.

/// A validated call from a plugin page, and the answer's shape.
enum PluginBridge {
    /// The name `BRIDGE_JS` posts to.
    static let handlerName = "secretaryPlugin"
    /// The page-side function that settles its pending fetch.
    static let replyFunction = "__secretaryPluginReply"
    /// The methods a pane may use. `HEAD` would need a body-less answer, `OPTIONS` is not a call.
    static let allowedMethods: Set<String> = ["GET", "POST", "PUT", "PATCH", "DELETE"]
    /// `plugins.rs::MAX_BODY`.
    static let maxBodyBytes = 2 * 1024 * 1024
    /// A bridge request id is `"p1"`, `"p2"`, … from the page's own counter.
    static let maxIdBytes = 64

    /// One call the app will make for a page.
    struct Call: Equatable, Sendable {
        /// The page's request id, answered back to it.
        var id: String
        var method: String
        /// The relay path, prefix and all: `/v1/plugins/<id>/api/<rest>`.
        var path: String
        var body: String? = nil
        var contentType: String? = nil
    }

    /// Why a message is refused. `code` and `message` go back to the page in the gateway's envelope.
    enum Refusal: String, Equatable, Sendable {
        case notThisPane
        case malformed
        case badMethod
        case badPath
        case badBody
        case badContentType

        var code: String {
            switch self {
            case .notThisPane: return "plugin_bridge_frame"
            case .malformed: return "plugin_bridge_message"
            case .badMethod: return "plugin_bridge_method"
            case .badPath: return "plugin_bridge_path"
            case .badBody: return "plugin_bridge_body"
            case .badContentType: return "plugin_bridge_content_type"
            }
        }

        var status: Int {
            switch self {
            case .notThisPane, .badPath: return 403
            case .badMethod: return 405
            case .malformed, .badBody, .badContentType: return 400
            }
        }

        var message: String {
            switch self {
            // The plugin's author reads these, in the page's own console: English, like the server's error texts.
            case .notThisPane: return "Only the plugin page itself may call the bridge."
            case .malformed: return "The bridge message is not a request."
            case .badMethod: return "Only GET, POST, PUT, PATCH and DELETE are allowed."
            case .badPath: return "The call must stay inside this plugin's own api/."
            case .badBody: return "The request body is not text this app can send."
            case .badContentType: return "Only a JSON body is allowed."
            }
        }
    }

    enum Outcome: Equatable, Sendable {
        case call(Call)
        /// `nil` id: a message without a usable request id cannot be answered, so it is dropped.
        case refused(id: String?, reason: Refusal)
    }

    /// `plugins.rs::valid_plugin_id`: one safe segment, `[a-z0-9][a-z0-9-]{0,63}`.
    static func isPluginId(_ id: String) -> Bool {
        guard let first = id.unicodeScalars.first, id.utf8.count <= 64 else { return false }
        guard (48...57).contains(first.value) || (97...122).contains(first.value) else { return false }
        return id.unicodeScalars.allSatisfy { scalar in
            (48...57).contains(scalar.value) || (97...122).contains(scalar.value) || scalar.value == 45
        }
    }

    /// What `BRIDGE_JS` was told to call: `plugins.rs::api_relay`, the same path the store relays on.
    static func relayPrefix(_ pluginId: String) -> String { DynamicPluginsAPI.apiPath(pluginId) }

    /// A message from a pane, checked against the plugin whose pane sent it.
    static func validate(_ message: Any?, isMainFrame: Bool, framePath: String?, pluginId: String) -> Outcome {
        let fields = message as? [String: Any]
        // "this frame of this pane": a child frame, or a page that walked out, gets nothing.
        guard isMainFrame, framePath.map({ paneStaysHere($0, pluginId: pluginId) }) ?? true else {
            return .refused(id: fields?["id"] as? String, reason: .notThisPane)
        }
        guard let fields, let id = fields["id"] as? String, !id.isEmpty, id.utf8.count <= maxIdBytes else {
            return .refused(id: nil, reason: .malformed)
        }
        guard let method = fields["method"] as? String, allowedMethods.contains(method.uppercased()) else {
            return .refused(id: id, reason: .badMethod)
        }
        guard let raw = fields["path"] as? String, let path = relayPath(raw, pluginId: pluginId) else {
            return .refused(id: id, reason: .badPath)
        }
        var body: String?
        if let text = fields["body"] as? String, !text.isEmpty {
            guard text.utf8.count <= maxBodyBytes else { return .refused(id: id, reason: .badBody) }
            body = text
        } else if let given = fields["body"], !(given is NSNull), !(given is String) {
            // A Blob, a FormData, an ArrayBuffer: nothing the relay can carry.
            return .refused(id: id, reason: .badBody)
        }
        let type = (fields["contentType"] as? String)?.trimmingCharacters(in: .whitespaces) ?? ""
        guard type.isEmpty || isJSON(type) else { return .refused(id: id, reason: .badContentType) }
        return .call(Call(id: id, method: method.uppercased(), path: path, body: body, contentType: type.isEmpty ? nil : type))
    }

    /// The pane's own address: the same path the store loaded it at (`DynamicPluginsAPI.uiPath`).
    static func panePath(_ pluginId: String) -> String { DynamicPluginsAPI.uiPath(pluginId) }

    /// Whether a frame is the pane itself or a page under its `ui/`.
    static func isPanePath(_ path: String, pluginId: String) -> Bool {
        let root = panePath(pluginId)
        return path == root || path == String(root.dropLast()) || path.hasPrefix(root)
    }

    /// The relay path a page may use: this plugin's `api/`, plain segments, and nothing else.
    static func relayPath(_ raw: String, pluginId: String) -> String? {
        let prefix = relayPrefix(pluginId)
        guard isPluginId(pluginId), raw.hasPrefix(prefix) else { return nil }
        guard let mark = raw.firstIndex(of: "?") else {
            return isSafeRest(String(raw.dropFirst(prefix.count))) ? raw : nil
        }
        let head = String(raw[..<mark])
        let query = String(raw[raw.index(after: mark)...])
        guard !query.isEmpty, query.unicodeScalars.allSatisfy({ CharacterSet.urlQueryAllowed.contains($0) }),
              isSafeRest(String(head.dropFirst(prefix.count))) else { return nil }
        return raw
    }

    /// `plugins.rs::safe_rest`, and stricter about the spelling: no empty segment, no `.` and no `..`, nothing
    /// outside `A-Za-z0-9-._~:@`. A `%` is refused outright rather than decoded and then judged, so a
    /// double-written escape has nowhere to hide a `..`.
    static func isSafeRest(_ rest: String) -> Bool {
        let trimmed = rest.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        if trimmed.isEmpty { return true }
        return accepts(trimmed)
    }

    private static func accepts(_ value: String) -> Bool {
        guard value.utf8.count <= 512 else { return false }
        return value.split(separator: "/", omittingEmptySubsequences: false).allSatisfy { segment in
            !segment.isEmpty && segment != "." && segment != ".."
                && segment.utf8.allSatisfy { byte in
                    (48...57).contains(byte) || (65...90).contains(byte) || (97...122).contains(byte)
                        || byte == 45 || byte == 46 || byte == 95 || byte == 126 || byte == 58 || byte == 64
                }
        }
    }

    /// An address that steers the pane or the relay is only trusted while it is spelled plainly: `URL.path`
    /// decodes an escape, so `%2e%2e` and `%2f` are refused as written, and so is a backslash.
    static func isPlainPath(_ encodedPath: String) -> Bool {
        let lower = encodedPath.lowercased()
        return !lower.contains("%2e") && !lower.contains("%2f") && !encodedPath.contains("\\")
    }

    /// Whether a frame or a navigation stays inside this plugin's own page: the plain address of its `ui/`,
    /// with no `.` or `..` segment written into it either.
    static func paneStaysHere(_ encodedPath: String, pluginId: String) -> Bool {
        guard isPlainPath(encodedPath) else { return false }
        let segments = encodedPath.split(separator: "/", omittingEmptySubsequences: true)
        guard !segments.contains(where: { $0 == "." || $0 == ".." }) else { return false }
        return isPanePath(encodedPath, pluginId: pluginId)
    }

    /// The plugin a relay path names, out of its own segments: the third of `/v1/plugins/<id>/api/…`.
    static func pluginId(ofRelayPath path: String) -> String? {
        let parts = path.split(separator: "/", omittingEmptySubsequences: true).map(String.init)
        guard parts.count >= 4, parts[0] == "v1", parts[1] == "plugins", parts[3] == "api" else { return nil }
        return parts[2]
    }

    /// Where a relay call really lands: the gateway's own scheme, host and port, with the path's segments
    /// appended one at a time the way Foundation builds an address. `nil` is a refusal and nothing is sent —
    /// the prefix has to be this plugin's `api/` on the gateway, whatever the page wrote.
    static func relayURL(base: URL, pluginId: String, path: String) -> URL? {
        guard isPluginId(pluginId), let allowed = relayPath(path, pluginId: pluginId) else { return nil }
        guard let scheme = base.scheme?.lowercased(), scheme == "https" || scheme == "http" else { return nil }
        guard let host = base.host else { return nil }
        var components = URLComponents()
        components.scheme = scheme
        components.host = host
        components.port = base.port
        guard var url = components.url else { return nil }
        let prefix = relayPrefix(pluginId)
        let (head, _) = DynamicPluginsAPI.split(allowed)
        for segment in head.split(separator: "/", omittingEmptySubsequences: true) {
            url = url.appendingPathComponent(String(segment))
        }
        guard let written = URLComponents(url: url, resolvingAgainstBaseURL: false)?.percentEncodedPath,
              url.host?.lowercased() == host.lowercased(), url.port == base.port, url.scheme?.lowercased() == scheme,
              written == String(prefix.dropLast()) || written.hasPrefix(prefix) else { return nil }
        return url
    }

    /// `application/json`, with or without parameters, and `application/x+json` from a versioned API.
    static func isJSON(_ contentType: String) -> Bool {
        guard let head = contentType.lowercased().split(separator: ";").first else { return false }
        let base = head.trimmingCharacters(in: .whitespaces)
        return base == "application/json" || base.hasSuffix("+json")
    }

    /// `{"error":{"code","message"}}`, the shape every app already reads.
    static func errorBody(code: String, message: String) -> String {
        let json: [String: Any] = ["error": ["code": code, "message": message]]
        guard let data = try? JSONSerialization.data(withJSONObject: json),
              let text = String(data: data, encoding: .utf8) else {
            return "{\"error\":{\"code\":\"bridge\",\"message\":\"refused\"}}"
        }
        return text
    }

    /// The answer, in the page's own callback. The arguments go through JSON, so nothing in a body, an id or a
    /// type can end the call and run something else.
    static func replyScript(_ id: String, reply: PluginReply) -> String? {
        guard !id.isEmpty, id.utf8.count <= maxIdBytes else { return nil }
        let arguments: [Any] = [id, reply.status, reply.ok, reply.body, reply.contentType]
        guard let data = try? JSONSerialization.data(withJSONObject: arguments),
              let json = String(data: data, encoding: .utf8) else { return nil }
        return "if (window.\(replyFunction)) window.\(replyFunction).apply(null, \(json));"
    }

    /// A refusal, answered to the id it came with (a message with no id is dropped).
    static func refusalScript(_ id: String?, reason: Refusal) -> String? {
        guard let id else { return nil }
        return replyScript(id, reply: PluginReply(status: reason.status, ok: false, body: errorBody(code: reason.code,
                                                                                                    message: reason.message),
                                                  contentType: "application/json"))
    }
}
