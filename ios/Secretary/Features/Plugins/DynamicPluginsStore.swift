import Foundation
import Observation
import SwiftUI

// Dynamic plugins: plugins the owner installs on the gateway without rebuilding this app. The contract is
// `crates/secretary-server/src/plugins.rs` on the server's `lt-dynamic-plugins-server` branch (LT-C007):
// `GET /v1/plugins` answers what is installed and what Lucina offers, `POST /v1/plugins/install` takes exactly
// one of `lucinaId`, `sourceUrl` and `bundle`, `DELETE /v1/plugins/{id}` removes one. Every route is owner-only
// and device-authenticated, so the app's own Bearer token is all the auth there is.
//
// A plugin's page and its fetch bridge are in PluginPaneView.swift and PluginBridge.swift.

/// Where a plugin came from. A kind this app does not know decodes to `.other`.
enum PluginSourceKind: String, Decodable, Equatable, Sendable {
    case lucina
    case manifestUrl = "manifest_url"
    case bundle
    case other

    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = PluginSourceKind(rawValue: raw) ?? .other
    }

    var title: LocalizedStringKey {
        switch self {
        case .lucina: return "On Lucina"
        case .manifestUrl: return "From a URL"
        case .bundle: return "A bundle"
        case .other: return "Unknown source"
        }
    }
}

/// One installed plugin: `InstalledPlugin::summary()`, the page itself left out.
struct DynamicPlugin: Decodable, Identifiable, Equatable, Hashable, Sendable {
    let id: String
    let name: String
    var version: String
    var description: String
    var icon: String?
    /// Where its page lives at the source (`/ui/` unless it says otherwise).
    var uiPath: String
    /// Where its API lives at the source (`/api` unless it says otherwise).
    var apiPrefix: String
    var sourceKind: PluginSourceKind
    var sourceUrl: String?
    /// Its own API origin, for a manifest plugin that has one.
    var apiBase: String?
    var enabled: Bool
    var installedAt: String
    /// Whether the gateway kept its page. `lucina` plugins are proxied live instead.
    var hasInlineUi: Bool

    private enum CodingKeys: String, CodingKey {
        case id, name, version, description, icon, uiPath, apiPrefix, sourceKind
        case sourceUrl, apiBase, enabled, installedAt, hasInlineUi
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? id
        version = try c.decodeIfPresent(String.self, forKey: .version) ?? ""
        description = try c.decodeIfPresent(String.self, forKey: .description) ?? ""
        icon = try c.decodeIfPresent(String.self, forKey: .icon)
        uiPath = try c.decodeIfPresent(String.self, forKey: .uiPath) ?? "/ui/"
        apiPrefix = try c.decodeIfPresent(String.self, forKey: .apiPrefix) ?? "/api"
        sourceKind = try c.decodeIfPresent(PluginSourceKind.self, forKey: .sourceKind) ?? .other
        sourceUrl = try c.decodeIfPresent(String.self, forKey: .sourceUrl)
        apiBase = try c.decodeIfPresent(String.self, forKey: .apiBase)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? true
        installedAt = try c.decodeIfPresent(String.self, forKey: .installedAt) ?? ""
        hasInlineUi = try c.decodeIfPresent(Bool.self, forKey: .hasInlineUi) ?? false
    }

    /// Whether tapping the row has anything to show.
    var hasPage: Bool { sourceKind == .lucina || hasInlineUi }

    var isLucina: Bool { sourceKind == .lucina }

    /// `v1.2` beside the name, when the server gave one.
    var versionLabel: String? { version.isEmpty ? nil : "v\(version)" }
}

/// One line of Lucina's catalog: what her machine offers, whether it answers, whether it is installed.
struct LucinaPluginOffer: Decodable, Identifiable, Equatable, Sendable {
    let id: String
    var name: String
    var version: String?
    var description: String?
    var online: Bool
    var installed: Bool

    private enum CodingKeys: String, CodingKey {
        case id, name, version, description, online, installed
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? id
        version = try c.decodeIfPresent(String.self, forKey: .version)
        description = try c.decodeIfPresent(String.self, forKey: .description)
        online = try c.decodeIfPresent(Bool.self, forKey: .online) ?? false
        installed = try c.decodeIfPresent(Bool.self, forKey: .installed) ?? false
    }
}

/// `GET /v1/plugins`.
struct DynamicPluginsList: Decodable, Equatable, Sendable {
    var plugins: [DynamicPlugin]
    var catalog: [LucinaPluginOffer]

    private enum CodingKeys: String, CodingKey { case plugins, catalog }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        plugins = try c.decodeIfPresent([DynamicPlugin].self, forKey: .plugins) ?? []
        catalog = try c.decodeIfPresent([LucinaPluginOffer].self, forKey: .catalog) ?? []
    }
}

/// `bundle` in an install body: HTML the owner handed over, kept inline by the gateway.
struct PluginBundle: Encodable, Equatable, Sendable {
    var id: String
    var name: String
    var version: String
    var description: String? = nil
    var icon: String? = nil
    var html: String

    /// An id the server accepts for a bundle (`plugins.rs::valid_plugin_id`), from the name the owner typed.
    static func suggestedId(from name: String) -> String {
        var out = ""
        for character in name.lowercased() {
            if character.isASCII, character.isLetter || character.isNumber {
                out.append(character)
            } else if out.last != "-", !out.isEmpty {
                out.append("-")
            }
        }
        while let first = out.first, !first.isASCII || (!first.isLetter && !first.isNumber) {
            out.removeFirst()
        }
        while out.last == "-" {
            out.removeLast()
        }
        return String(out.prefix(64))
    }
}

/// The install body, in its three shapes. The server takes `deny_unknown_fields` and wants exactly one source.
struct PluginInstallRequest: Encodable, Equatable, Sendable {
    var lucinaId: String?
    var sourceUrl: String?
    var bundle: PluginBundle?

    static func fromLucina(_ id: String) -> Self { Self(lucinaId: id, sourceUrl: nil, bundle: nil) }

    static func fromManifest(_ url: String) -> Self { Self(lucinaId: nil, sourceUrl: url, bundle: nil) }

    static func fromBundle(_ bundle: PluginBundle) -> Self { Self(lucinaId: nil, sourceUrl: nil, bundle: bundle) }
}

/// A plugin's answer, as the bridge hands it back to the page.
struct PluginReply: Equatable, Sendable {
    var status: Int
    var ok: Bool
    var body: String
    var contentType: String
}

// MARK: - The calls

struct DynamicPluginsAPI: Sendable {
    let client: APIClient

    static let listPath = "/v1/plugins"
    static let installPath = "/v1/plugins/install"
    /// An install from a URL reads a manifest and a page off the internet: 20 s each, upstream.
    static let installTimeout: TimeInterval = 45
    /// A plugin call, either way (`plugins.rs::CALL_TIMEOUT`).
    static let relayTimeout: TimeInterval = 30
    /// `plugins.rs::MAX_HTML`.
    static let maxBundleBytes = 1024 * 1024

    static func pluginPath(_ id: String) -> String { "/v1/plugins/" + escaped(id) }

    /// The pane's address. The gateway keeps this route for every plugin, whatever `uiPath` says.
    static func uiPath(_ id: String) -> String { pluginPath(id) + "/ui/" }

    /// The relay `BRIDGE_JS` splices into a page (`plugins.rs::api_relay`).
    static func apiPath(_ id: String) -> String { pluginPath(id) + "/api/" }

    /// A plugin id is `[a-z0-9-]` on the server; anything else is encoded so it cannot make a new segment.
    static func escaped(_ id: String) -> String {
        id.addingPercentEncoding(withAllowedCharacters: Self.idCharacters) ?? id
    }

    static var idCharacters: CharacterSet {
        CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._")
    }

    /// `GET /v1/plugins`: the installed list and Lucina's catalog (empty while she is offline).
    func list() async throws -> DynamicPluginsList {
        try await client.get(Self.listPath, timeout: 20)
    }

    /// `POST /v1/plugins/install`: adding the same plugin again updates it in place.
    func install(_ request: PluginInstallRequest) async throws -> DynamicPlugin {
        struct Reply: Decodable { let plugin: DynamicPlugin }
        let reply: Reply = try await client.send("POST", Self.installPath, body: request, timeout: Self.installTimeout)
        return reply.plugin
    }

    /// `DELETE /v1/plugins/{id}`. A 404 means it was already gone.
    func remove(_ id: String) async throws {
        _ = try await client.send("DELETE", Self.pluginPath(id), body: nil)
    }

    /// A pane's `fetch`, made with this device's token. A non-2xx answer throws (the store turns it into a reply).
    func relay(method: String, path: String, body: String?, contentType: String?) async throws -> PluginReply {
        let (head, query) = Self.split(path)
        var headers: [String: String] = [:]
        if let contentType, !contentType.isEmpty { headers["Content-Type"] = contentType }
        let response = try await client.send(method, head, query: query, body: body.map { Data($0.utf8) },
                                             timeout: Self.relayTimeout, idempotent: method == "GET", headers: headers)
        return PluginReply(status: response.status, ok: true,
                           body: String(decoding: response.data, as: UTF8.self),
                           contentType: response.headers["content-type"] ?? "application/json")
    }

    /// `…/api/orders?page=2` into the path the client encodes and the query items it appends.
    static func split(_ path: String) -> (String, [URLQueryItem]) {
        guard let mark = path.firstIndex(of: "?") else { return (path, []) }
        return (String(path[..<mark]), queryItems(String(path[path.index(after: mark)...])))
    }

    static func queryItems(_ query: String) -> [URLQueryItem] {
        query.split(separator: "&", omittingEmptySubsequences: true).map { pair in
            let parts = pair.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
            return URLQueryItem(name: parts[0], value: parts.count > 1 ? parts[1] : nil)
        }
    }
}

// MARK: - The store

/// How far a plugin's own service answers. Only Lucina can say, and only about her own plugins.
enum PluginOnlineState: Equatable, Sendable {
    case online, offline, unknown
}

/// The plugins the owner installed on the gateway (`/v1/plugins`), and the pane's calls for one of them.
@Observable
@MainActor
final class DynamicPluginsStore {
    private(set) var installed: [DynamicPlugin] = []
    /// What Lucina's machine offers, installed or not.
    private(set) var catalog: [LucinaPluginOffer] = []
    private(set) var isLoading = false
    /// An install or a removal is in flight.
    private(set) var isWorking = false
    private(set) var hasLoaded = false
    /// The last list failed: a quiet banner over the list, the rows stay.
    var loadError: String?
    /// The last install or removal failed: the server's own sentence, shown where it was asked.
    var actionError: String?

    @ObservationIgnored var onTransportError: ((APIError) -> Void)?
    @ObservationIgnored private let api: () -> DynamicPluginsAPI?

    init(api: @escaping () -> DynamicPluginsAPI?) {
        self.api = api
    }

    var accessKey: String? { api()?.client.accessKey }

    /// What Lucina offers that is not installed yet.
    var offers: [LucinaPluginOffer] { catalog.filter { !$0.installed } }

    static let signedOutMessage = String(localized: "Sign in before you add a plugin.")

    // MARK: List

    func load() async {
        guard !isLoading, let api = api() else { return }
        isLoading = true
        defer { isLoading = false }
        do {
            let reply = try await api.list()
            installed = Self.byName(reply.plugins)
            catalog = reply.catalog
            hasLoaded = true
            loadError = nil
        } catch is CancellationError {
            return
        } catch {
            report(error, toAction: false)
        }
    }

    static func byName(_ plugins: [DynamicPlugin]) -> [DynamicPlugin] {
        plugins.sorted { $0.name.lowercased() != $1.name.lowercased()
            ? $0.name.lowercased() < $1.name.lowercased()
            : $0.id < $1.id }
    }

    func onlineState(of plugin: DynamicPlugin) -> PluginOnlineState {
        guard plugin.isLucina, let offer = catalog.first(where: { $0.id == plugin.id }) else { return .unknown }
        return offer.online ? .online : .offline
    }

    /// The pane's address: `GET /v1/plugins/<id>/ui/`, sandboxed and bridged by the gateway.
    func paneURL(for plugin: DynamicPlugin) -> URL? {
        guard let api = api(), PluginBridge.isPluginId(plugin.id) else { return nil }
        let base = api.client.baseURL.absoluteString.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        return URL(string: base + DynamicPluginsAPI.uiPath(plugin.id))
    }

    // MARK: Install and remove

    /// On Lucina: a service on her machine, installed by its id.
    func installFromLucina(_ id: String) async -> Bool {
        await install(.fromLucina(id))
    }

    /// From a public `https://` manifest, read once at install.
    func installFromURL(_ url: String) async -> Bool {
        let trimmed = url.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            actionError = String(localized: "Give the address of a plugin manifest.")
            return false
        }
        return await install(.fromManifest(trimmed))
    }

    /// A bundle: the HTML, with a name and an id to keep it under.
    func installBundle(name: String, id: String? = nil, version: String? = nil, html: String) async -> Bool {
        let trimmedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedName.isEmpty else {
            actionError = String(localized: "Give the bundle a name.")
            return false
        }
        guard !html.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            actionError = String(localized: "Paste the bundle's HTML, or pick its file.")
            return false
        }
        guard html.utf8.count <= DynamicPluginsAPI.maxBundleBytes else {
            actionError = String(localized: "This bundle is bigger than the 1 MB the server keeps.")
            return false
        }
        let bundle = PluginBundle(id: Self.firstFilled(id, PluginBundle.suggestedId(from: trimmedName)),
                                  name: trimmedName,
                                  version: Self.firstFilled(version, "1.0"),
                                  html: html)
        return await install(.fromBundle(bundle))
    }

    /// The owner's text when it says something, the fallback otherwise.
    static func firstFilled(_ given: String?, _ fallback: String) -> String {
        let value = given?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return value.isEmpty ? fallback : value
    }

    private func install(_ request: PluginInstallRequest) async -> Bool {
        guard let api = api() else {
            actionError = Self.signedOutMessage
            return false
        }
        isWorking = true
        defer { isWorking = false }
        do {
            let plugin = try await api.install(request)
            if let at = installed.firstIndex(where: { $0.id == plugin.id }) {
                installed[at] = plugin
            } else {
                installed = Self.byName(installed + [plugin])
            }
            if let at = catalog.firstIndex(where: { $0.id == plugin.id }) { catalog[at].installed = true }
            actionError = nil
            return true
        } catch {
            return report(error, toAction: true)
        }
    }

    func remove(id: String) async -> Bool {
        guard let api = api() else {
            actionError = Self.signedOutMessage
            return false
        }
        isWorking = true
        defer { isWorking = false }
        do {
            try await api.remove(id)
            installed.removeAll { $0.id == id }
            if let at = catalog.firstIndex(where: { $0.id == id }) { catalog[at].installed = false }
            actionError = nil
            return true
        } catch {
            return report(error, toAction: true)
        }
    }

    /// A refusal keeps the server's own sentence (`APIError.userMessage`); the message is where it shows.
    @discardableResult
    private func report(_ error: Error, toAction: Bool) -> Bool {
        let apiError = APIError.wrap(error)
        if toAction { actionError = apiError.userMessage } else { loadError = apiError.userMessage }
        if apiError.endsSession { onTransportError?(apiError) }
        return false
    }

    // MARK: The pane's calls

    /// A bridge call: made with this device's token, and always answered (a page waits on the id). The address is
    /// built again from the gateway and must come out as this plugin's own `api/` there — `pluginId` is the pane
    /// that asked, so a page cannot name another plugin and have this device call it.
    func relay(_ call: PluginBridge.Call, pluginId: String? = nil) async -> PluginReply {
        guard let api = api() else {
            return PluginReply.error(code: "signed_out", message: Self.signedOutMessage, status: 401)
        }
        let refusal = PluginBridge.Refusal.badPath
        guard let owner = pluginId ?? PluginBridge.pluginId(ofRelayPath: call.path),
              PluginBridge.relayURL(base: api.client.baseURL, pluginId: owner, path: call.path) != nil else {
            return PluginReply.error(code: refusal.code, message: refusal.message, status: refusal.status)
        }
        do {
            return try await api.relay(method: call.method, path: call.path, body: call.body, contentType: call.contentType)
        } catch {
            return PluginReply.error(APIError.wrap(error))
        }
    }
}

extension PluginReply {
    /// A plugin's own failure, or the app's, in the gateway's envelope so a page reads both the same way.
    static func error(_ error: APIError) -> PluginReply {
        Self.error(code: error.code, message: error.userMessage, status: error.status == 0 ? 502 : error.status)
    }

    static func error(code: String, message: String, status: Int = 502) -> PluginReply {
        PluginReply(status: status, ok: false, body: PluginBridge.errorBody(code: code, message: message),
                    contentType: "application/json")
    }
}
